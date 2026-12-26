//! What the arguments of every `ExecuteIndirect` hold when it runs in the replay (`victory replay
//! <folder> --args-census`; claude/replay-true). The question is whether the replay runs the title's
//! indirect executions empty (records with a zero count of groups, vertices or instances), which
//! would make their card time in the replay smaller than the live one.
//!
//! Before each execution the replay copies the count word and the first records of its argument
//! buffer into a read-back buffer between two global enhanced barriers, so the values are those the execution reads, not the buffer's end state. Where the
//! argument buffer is a clamp's scratch window these are the clamped values the draw reads; the
//! title's own buffer is behind it. Nothing else in the frame changes, so the picture is the
//! replay's. Bytes: PC read-back only, 4 + up to 64 records per execution (about 1 KB at most).
use super::edit::{self, PROBE};
use super::*;

/// Records read of one execution (more are counted but not read).
const RECORDS: u32 = 64;

/// A global barrier from everything before to the copy stage, as the title's own barriers are
/// enhanced ones: a legacy transition names no stage, so a copy after the title's barrier for
/// indirect reads (sync after: the indirect stage only) could run before the shader write it reads
/// (the first version of this census read zeros that way: the picture was complete).
pub(super) fn fence_in() -> Cmd {
    // sync all -> copy (0x200), access unordered write, copy dest -> copy source (0x800).
    Cmd::EnhancedBarriers { groups: vec![EnhancedGroup::Global { all: vec![[1, 0x200, 0x10 | 0x400, 0x800]] }] }
}

/// And back: the copy stage to everything, the copy source to reads of every later kind.
pub(super) fn fence_out() -> Cmd {
    // sync copy -> all, access copy source -> unordered access and indirect argument.
    Cmd::EnhancedBarriers { groups: vec![EnhancedGroup::Global { all: vec![[0x200, 1, 0x800, 0x10 | 0x200]] }] }
}

/// One execution that was copied from.
struct Seen {
    submit: usize,
    sig: u32,
    work: &'static str,
    ours: bool,
    counted: bool,
    most: u32,
    pso: u32,
    at: u64,
    stride: u64,
    nrec: u32,
    /// Where its count word lies in the probe, and its records.
    count_off: u64,
    rec_off: u64,
    /// Where the first record read before the frame's first command lies (the title's buffers
    /// only; the capture's memory as the recording found it, the previous live frame's end).
    start_off: Option<u64>,
    args: u32,
    /// Its place among all indirect executions of the frame.
    place: usize,
}

#[derive(Default, Clone)]
struct Sum {
    execs: u64,
    /// Executions that run nothing: a count of 0, or no record with work.
    empty: u64,
    /// Executions with a count word that reads 0.
    zero_count: u64,
    records: u64,
    empty_records: u64,
    work: u128,
}

impl Sum {
    fn line(&self) -> String {
        format!(
            "{} executions, {} run nothing ({:.1}%; {} with a count of 0), {} records read, {} without work ({:.1}%), {:.0} groups or vertices an execution",
            self.execs,
            self.empty,
            100.0 * self.empty as f64 / self.execs.max(1) as f64,
            self.zero_count,
            self.records,
            self.empty_records,
            100.0 * self.empty_records as f64 / self.records.max(1) as f64,
            self.work as f64 / self.execs.max(1) as f64
        )
    }
}

impl Player {
    pub fn args_census(&mut self, o: &Options, say: &mut dyn FnMut(String)) -> Result<()> {
        self.set_merging(o.merge)?;
        let mut report = Report::default();
        let mut submits = self.edited(o, &mut report, &[]);
        let clamp_pso = self.pipelines_named(CLAMP);
        let names: HashMap<u32, String> = self.frame.pipelines.iter().map(|p| (p.id, p.name.clone())).collect();
        let sigs: HashMap<u32, (u64, Vec<u32>)> = self
            .frame
            .signatures
            .iter()
            .map(|s| (s.id, (u64::from(s.stride), s.args.iter().map(|a| a[0]).collect())))
            .collect();
        let width = |id: u32| -> u64 {
            self.objects.get(&id).map_or(0, |o| self.frame.resources[o.index].desc.width)
        };
        let mut seen: Vec<Seen> = Vec::new();
        let mut at = 0u64;
        let mut head: Vec<Cmd> = Vec::new();
        let mut place = 0;
        for (n, lists) in submits.iter_mut().enumerate() {
            for cmds in lists.iter_mut() {
                let mut next = 0;
                let scratch: HashSet<u32> =
                    edit::find_clamps(cmds, &clamp_pso, &mut next).iter().map(|c| c.scratch).collect();
                let mut pso = NONE;
                let mut out = Vec::with_capacity(cmds.len());
                for c in std::mem::take(cmds) {
                    if let Cmd::Pipeline { pso: p } = &c {
                        pso = *p;
                    }
                    if let Cmd::Indirect { signature, most, args, at: from, count, count_at } = &c
                        && let Some((stride, kinds)) = sigs.get(signature)
                    {
                        let work = kinds.iter().find_map(|k| match *k as i32 {
                            0 => Some("draw"),
                            1 => Some("indexed draw"),
                            2 => Some("dispatch"),
                            10 => Some("mesh"),
                            _ => None,
                        });
                        if let Some(work) = work
                            && *stride >= 12
                            && *args != NONE
                        {
                            let room = width(*args).saturating_sub(*from);
                            let nrec = (*most).min(RECORDS).min((room / stride) as u32);
                            let counted = *count != NONE;
                            let count_off = at;
                            if counted {
                                // The count lives in its own buffer, or in the argument buffer.
                                out.push(fence_in());
                                out.push(Cmd::CopyBuffer { dst: PROBE, dst_at: at, src: *count, src_at: *count_at, len: 4 });
                                out.push(fence_out());
                                at += 4;
                            }
                            let rec_off = at;
                            if nrec > 0 {
                                out.push(fence_in());
                                out.push(Cmd::CopyBuffer {
                                    dst: PROBE,
                                    dst_at: at,
                                    src: *args,
                                    src_at: *from,
                                    len: u64::from(nrec) * stride,
                                });
                                out.push(fence_out());
                                at += u64::from(nrec) * stride;
                            }
                            let ours = scratch.contains(args);
                            let start_off = (!ours && nrec > 0).then(|| {
                                head.push(fence_in());
                                head.push(Cmd::CopyBuffer { dst: PROBE, dst_at: at, src: *args, src_at: *from, len: *stride });
                                head.push(fence_out());
                                at += stride;
                                at - stride
                            });
                            seen.push(Seen {
                                start_off,
                                args: *args,
                                place,
                                submit: n,
                                sig: *signature,
                                work,
                                ours: scratch.contains(args),
                                counted,
                                most: *most,
                                pso,
                                at: *from,
                                stride: *stride,
                                nrec,
                                count_off,
                                rec_off,
                            });
                        }
                    }
                    place += usize::from(matches!(c, Cmd::Indirect { .. }));
                    out.push(c);
                }
                *cmds = out;
            }
        }
        if let Some(first) = submits.first_mut().and_then(|l| l.first_mut()) {
            head.append(first);
            *first = head;
        }
        let bytes = self.probed(o, &submits, at)?;
        let gone: Vec<String> = self
            .frame
            .submits
            .iter()
            .enumerate()
            .filter(|(_, s)| s.lists.contains(&MISSING))
            .map(|(i, s)| format!("{i}:{}of{}", s.lists.iter().filter(|l| **l == MISSING).count(), s.lists.len()))
            .collect();
        say(format!("lists not recorded (submission:missing of lists): {}", gone.join(" ")));
        say(format!("{} executions copied from, {} KB read back", seen.len(), at >> 10));
        report.notes.drain(..).for_each(&mut *say);
        let word = |off: u64| -> u32 {
            let o = off as usize;
            u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };
        let frames: Vec<usize> = self.frame.presents.iter().map(|p| p.submits as usize).collect();
        let frame_of = |submit: usize| frames.iter().position(|&end| submit < end).unwrap_or(frames.len());
        // (kind, ours, frame) and signature and pipeline sums.
        let mut by_kind: BTreeMap<(String, bool, usize), Sum> = BTreeMap::new();
        let mut by_sig: BTreeMap<(u32, bool), Sum> = BTreeMap::new();
        let mut by_pso: BTreeMap<String, Sum> = BTreeMap::new();
        let mut firsts: Vec<String> = Vec::new();
        // The title's executions by work kind: first record empty at the start of the frame and when it runs.
        let mut idle: Vec<String> = Vec::new();
        let mut start_vs: BTreeMap<&str, [u64; 4]> = BTreeMap::new();
        let mut buffers: BTreeMap<u32, (u64, u64, u64)> = BTreeMap::new();
        for s in &seen {
            let eff = if s.counted { word(s.count_off).min(s.most) } else { s.most };
            let read = eff.min(s.nrec);
            let (mut recs, mut empty_recs, mut work) = (0u64, 0u64, 0u128);
            for r in 0..read {
                let base = (s.rec_off + u64::from(r) * s.stride) as usize;
                let at = base + s.stride as usize - 4 * if s.work == "indexed draw" { 5 } else if s.work == "draw" { 4 } else { 3 };
                let w = |i: usize| u32::from_le_bytes([bytes[at + i * 4], bytes[at + i * 4 + 1], bytes[at + i * 4 + 2], bytes[at + i * 4 + 3]]);
                let (none, amount) = match s.work {
                    "draw" | "indexed draw" => (w(0) == 0 || w(1) == 0, u128::from(w(0)) * u128::from(w(1))),
                    _ => (w(0) == 0 || w(1) == 0 || w(2) == 0, u128::from(w(0)) * u128::from(w(1)) * u128::from(w(2))),
                };
                recs += 1;
                empty_recs += u64::from(none);
                work += amount;
            }
            if let Some(so) = s.start_off {
                let a = (so + s.stride - 4 * if s.work == "indexed draw" { 5 } else if s.work == "draw" { 4 } else { 3 }) as usize;
                let w = |i: usize| u32::from_le_bytes([bytes[a + i * 4], bytes[a + i * 4 + 1], bytes[a + i * 4 + 2], bytes[a + i * 4 + 3]]);
                let start_empty = match s.work {
                    "draw" | "indexed draw" => w(0) == 0 || w(1) == 0,
                    _ => w(0) == 0 || w(1) == 0 || w(2) == 0,
                };
                let e = start_vs.entry(s.work).or_default();
                e[0] += 1;
                e[1] += u64::from(start_empty);
                e[2] += u64::from(empty_recs > 0);
                e[3] += u64::from(start_empty && empty_recs == 0);
                let b = buffers.entry(s.args).or_default();
                b.0 += 1;
                b.1 += u64::from(empty_recs > 0);
                b.2 += u64::from(start_empty);
            }
            let nothing = eff == 0 || (read > 0 && empty_recs == recs && s.most <= RECORDS);
            if nothing {
                idle.push(s.place.to_string());
            }
            let add = |m: &mut Sum| {
                m.execs += 1;
                m.empty += u64::from(nothing);
                m.zero_count += u64::from(s.counted && eff == 0);
                m.records += recs;
                m.empty_records += empty_recs;
                m.work += work;
            };
            add(by_kind.entry((s.work.to_owned(), s.ours, frame_of(s.submit))).or_default());
            add(by_sig.entry((s.sig, s.ours)).or_default());
            add(by_pso.entry(names.get(&s.pso).cloned().unwrap_or_else(|| format!("pso {}", s.pso))).or_default());
            if firsts.len() < 12 && !s.ours && s.most > RECORDS {
                firsts.push(format!("    submission {} signature {} {} most {} from {:#x}: read {read} of {eff}", s.submit, s.sig, s.work, s.most, s.at));
            }
        }
        say("the first executions in the order they run (submission, work, pipeline, argument buffer and place, count, first record's three words when it runs, and at the start of the frame):".into());
        for s in seen.iter().take(60) {
            let eff = if s.counted { word(s.count_off).min(s.most) } else { s.most };
            let r = |off: u64| (0..3).map(|i| word(off + 4 * i)).collect::<Vec<_>>();
            let here = if s.nrec > 0 { r(s.rec_off + s.stride - 12) } else { Vec::new() };
            let was = s.start_off.map(|o| r(o + s.stride - 12));
            say(format!(
                "  sub {} {} {} {} +{:#x} {} count {eff}/{}: {here:?} start {was:?}",
                s.submit,
                s.work,
                names.get(&s.pso).map_or("?", |n| n.as_str()),
                if s.ours { "ours".to_owned() } else { self.called(s.args) },
                s.at,
                if s.ours { "(clamped)" } else { "" },
                s.most
            ));
        }
        say("by kind of work (ours = the argument buffer is a clamp's scratch window), by title frame:".into());
        for ((w, ours, f), m) in &by_kind {
            say(format!("  {w:13} {} frame {f}: {}", if *ours { "ours " } else { "title" }, m.line()));
        }
        say("by signature:".into());
        for ((sig, ours), m) in &by_sig {
            let kind = sigs.get(sig).map_or(String::new(), |(st, k)| format!("stride {st} kinds {k:?}"));
            say(format!("  signature {sig:4} {} {kind}: {}", if *ours { "ours " } else { "title" }, m.line()));
        }
        say("by pipeline, the ten with the most executions:".into());
        let mut p: Vec<_> = by_pso.iter().collect();
        p.sort_by_key(|(_, m)| std::cmp::Reverse(m.execs));
        for (name, m) in p.iter().take(10) {
            say(format!("  {name}: {}", m.line()));
        }
        say("title executions: [executions, first record empty at the start of the frame, empty when it runs, empty at the start but not when it runs]:".into());
        for (w, e) in &start_vs {
            say(format!("  {w}: {e:?}"));
        }
        say("title argument buffers (resource: executions, empty when run, empty at start):".into());
        let mut b: Vec<_> = buffers.iter().collect();
        b.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
        for (id, v) in b.iter().take(12) {
            say(format!("  {} (id {id}): {} executions, {} empty when run, {} empty at the start", self.called(**id), v.0, v.1, v.2));
        }
        for f in firsts {
            say(f);
        }
        // `VICTORY_REPLAY_EMPTY_OUT=<file>`: the places of those that run nothing, for `VICTORY_REPLAY_SKIP_EMPTY`.
        if let Some(file) = std::env::var_os("VICTORY_REPLAY_EMPTY_OUT") {
            std::fs::write(&file, idle.join("\n"))?;
        }
        // `VICTORY_REPLAY_ARGS_OUT=<file>`: place, work and the words of each record an execution runs, for `VICTORY_REPLAY_DIRECT`.
        if let Some(file) = std::env::var_os("VICTORY_REPLAY_ARGS_OUT") {
            let mut out = String::new();
            for s in seen.iter().filter(|s| s.most <= RECORDS) {
                let eff = if s.counted { word(s.count_off).min(s.most) } else { s.most };
                let words = if s.work == "indexed draw" { 5 } else if s.work == "draw" { 4 } else { 3 };
                out += &format!("{} {}", s.place, words);
                out += if s.work == "mesh" { " mesh" } else { " other" };
                for r in 0..eff.min(s.nrec) {
                    let end = s.rec_off + u64::from(r + 1) * s.stride;
                    let all: Vec<String> = (0..words).map(|i| word(end - 4 * (words - i)).to_string()).collect();
                    out += &format!(" {}", all.join(","));
                }
                out.push('\n');
            }
            std::fs::write(&file, out)?;
        }
        Ok(())
    }
}
