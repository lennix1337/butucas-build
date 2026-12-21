//! Offline census of runs of `ExecuteIndirect` calls that one call could stand for (`victory replay
//! <folder> --ei-census`; no device, no GPU, no command changed). claude/ei-runs.
//!
//! The question: a command signature may carry root constants, root views and vertex and index buffer
//! views in each record (and, with a heap index in a root constant, a table could be named there too), so
//! a run of executions whose only differences are those could be one execution of many records. What the
//! earlier census (`VICTORY_REPLAY_X=census`) says is that nothing joins as things are, because root
//! constants lie between nearly every pair. This one says how long the runs would be if each kind of
//! difference stopped breaking them, one kind at a time, and what else still does.
//!
//! The frame is read as the layer's host lists (the replay plays those), so the root parameters seen are
//! the host's, per pipeline, and the passes of ours (argument clamp, compare and hash) are in them. Ours
//! are told by the pipeline name (`victory:`) and, for barriers, by naming only the clamps' scratch
//! buffers (`edit::find_clamps`); a barrier of unknown owner with one of our passes between the two
//! executions and no title work is also counted ours. Both are inferences, labelled so in the output.
//!
//! Levels (what may differ between two neighbours of a run; the signature, the argument buffer, the count
//! buffer, the pipeline, the root signature, the heaps and every fixed-function state must be equal, and
//! nothing may lie between them but state calls):
//! - `a`: root constants.
//! - `b`: a, root views (CBV, SRV, UAV), vertex and index buffers.
//! - `c`: b, descriptor tables, as heap indices in a root constant (same heap).
//! - `c+pso`: c, and the pipeline and root signature too. Not something D3D12 can do in one execution
//!   as far as this tree knows (no pipeline argument in a command signature); here to say how much the
//!   pipeline alone costs.
//!
//! Records must also lie at a constant step in one buffer (`step`); `any` leaves that out.
use super::dispatch_census::{Layout, Param, layout};
use super::*;
use std::collections::BTreeSet;

// Why a pair of neighbouring executions is not one run (a pair may have several).
const R_SIG: u32 = 1 << 0; // another signature, bind point or a count buffer
const R_ARGS: u32 = 1 << 1; // the same signature, another argument buffer (ours: scratch windows)
const R_PSO: u32 = 1 << 2;
const R_ROOT: u32 = 1 << 3; // another root signature (the host's is per pipeline)
const R_HEAPS: u32 = 1 << 4;
const R_FIXED: u32 = 1 << 5; // topology, viewport, scissor, blend, stencil, depth bounds, targets
const R_CONST: u32 = 1 << 6;
const R_VIEW: u32 = 1 << 7;
const R_VBIB: u32 = 1 << 8;
const R_TABLE: u32 = 1 << 9;
const R_THEAP: u32 = 1 << 10; // a table of another heap
const R_BARRIER: u32 = 1 << 11; // a barrier of the title's (or of unknown owner)
const R_BARRIER_OURS: u32 = 1 << 12;
const R_WORK: u32 = 1 << 13; // a draw or dispatch of the title's between
const R_WORK_OURS: u32 = 1 << 14; // a pass of ours between
const R_OTHER: u32 = 1 << 15; // copy, clear, query, resolve, discard, immediate write

const NAMES: [(u32, &str); 16] = [
    (R_SIG, "signature"),
    (R_ARGS, "args-buffer[ours]"),
    (R_PSO, "pipeline"),
    (R_ROOT, "root-signature"),
    (R_HEAPS, "heaps"),
    (R_FIXED, "fixed-function"),
    (R_CONST, "constants"),
    (R_VIEW, "views"),
    (R_VBIB, "vertex/index"),
    (R_TABLE, "tables"),
    (R_THEAP, "table-heap"),
    (R_BARRIER, "barrier"),
    (R_BARRIER_OURS, "barrier[ours]"),
    (R_WORK, "title-work"),
    (R_WORK_OURS, "work[ours]"),
    (R_OTHER, "copy/clear/other"),
];

const OURS: u32 = R_ARGS | R_BARRIER_OURS | R_WORK_OURS;
const LEVEL_A: u32 = R_CONST;
const LEVEL_B: u32 = LEVEL_A | R_VIEW | R_VBIB;
const LEVEL_C: u32 = LEVEL_B | R_TABLE;
const LEVEL_P: u32 = LEVEL_C | R_PSO | R_ROOT;
// Pairs of one reordering span: all but the hard breakers (an upper bound that is not sound for blending,
// stores or order of draws).
const SPAN: u32 = LEVEL_P | R_SIG | R_ARGS | R_THEAP;

fn names(mask: u32) -> String {
    let v: Vec<_> = NAMES.iter().filter(|n| mask & n.0 != 0).map(|n| n.1).collect();
    if v.is_empty() { "none".into() } else { v.join("+") }
}

#[derive(Clone, Default, PartialEq)]
struct Root {
    sig: u32,
    consts: BTreeMap<(u32, u32), u32>,
    views: BTreeMap<u32, (u8, Va)>,
    tables: BTreeMap<u32, (u32, u32)>,
}

#[derive(Clone, Default, PartialEq)]
struct Fixed {
    topology: i32,
    viewports: Vec<[f32; 6]>,
    scissors: Vec<[i32; 4]>,
    blend: Option<[f32; 4]>,
    stencil: u32,
    bounds: Option<(f32, f32)>,
    targets: (Vec<Slot>, Option<Slot>),
}

#[derive(Clone, Default)]
struct State {
    pso: u32,
    heaps: Vec<u32>,
    fixed: Fixed,
    ib: Option<(Va, u32, i32)>,
    vb: BTreeMap<u32, (Va, u32, u32)>,
    roots: [Root; 2],
}

impl State {
    /// The state calls of a list; false for anything that is not one.
    fn apply(&mut self, c: &Cmd) -> bool {
        match c {
            Cmd::Pipeline { pso } => self.pso = *pso,
            Cmd::Heaps { heaps } => self.heaps.clone_from(heaps),
            Cmd::RootSignature { graphics, root } => {
                let r = &mut self.roots[usize::from(*graphics)];
                if r.sig != *root {
                    *r = Root { sig: *root, ..Root::default() };
                }
            }
            Cmd::Constants { graphics, param, offset, values } => {
                let r = &mut self.roots[usize::from(*graphics)];
                for (i, v) in values.iter().enumerate() {
                    r.consts.insert((*param, *offset + i as u32), *v);
                }
            }
            Cmd::RootView { graphics, kind, param, va } => {
                self.roots[usize::from(*graphics)].views.insert(*param, (*kind, va.clone()));
            }
            Cmd::Table { graphics, param, heap, slot } => {
                self.roots[usize::from(*graphics)].tables.insert(*param, (*heap, *slot));
            }
            Cmd::IndexBuffer { view } => self.ib.clone_from(view),
            Cmd::VertexBuffers { start, count, views } => {
                for i in 0..*count {
                    match views.as_ref().and_then(|v| v.get(i as usize)) {
                        Some(v) => self.vb.insert(start + i, v.clone()),
                        None => self.vb.remove(&(start + i)),
                    };
                }
            }
            Cmd::Topology { kind } => self.fixed.topology = *kind,
            Cmd::Viewports { all } => self.fixed.viewports.clone_from(all),
            Cmd::Scissors { all } => self.fixed.scissors.clone_from(all),
            Cmd::BlendFactor { factor } => self.fixed.blend = *factor,
            Cmd::StencilRef { value } => self.fixed.stencil = *value,
            Cmd::DepthBounds { min, max } => self.fixed.bounds = Some((*min, *max)),
            Cmd::Targets { colors, depth } => self.fixed.targets = (colors.clone(), *depth),
            _ => return false,
        }
        true
    }
}

/// What the kind of an execution's signature says.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Work {
    Draw,
    Indexed,
    Dispatch,
    Mesh,
}

impl Work {
    fn name(self) -> &'static str {
        match self {
            Work::Draw => "draw",
            Work::Indexed => "indexed draw",
            Work::Dispatch => "dispatch",
            Work::Mesh => "mesh",
        }
    }
}

struct Exec {
    sig: u32,
    args: u32,
    at: u64,
    most: u32,
    counted: bool,
    work: Work,
    ours: bool,
    state: State,
    /// What lay between it and the execution before it in its list.
    between: u32,
}

impl Exec {
    fn graphics(&self) -> bool {
        self.work != Work::Dispatch
    }
}

/// What a joined pair changes, and so what a record must carry.
#[derive(Default, Clone)]
struct Delta {
    consts: BTreeSet<(u32, u32)>,
    views: BTreeSet<u32>,
    tables: BTreeSet<u32>,
    vbib: BTreeSet<u32>,
}

impl Delta {
    fn merge(&mut self, o: &Delta) {
        self.consts.extend(&o.consts);
        self.views.extend(&o.views);
        self.tables.extend(&o.tables);
        self.vbib.extend(&o.vbib);
    }
    /// Dwords a record carries before the work argument: a root constant is 1, a view 2 (an address),
    /// a table 1 (a heap index), a vertex or index buffer view 4.
    fn dwords(&self) -> u32 {
        (self.consts.len() + 2 * self.views.len() + self.tables.len() + 4 * self.vbib.len()) as u32
    }
}

fn pair(p: &Exec, c: &Exec) -> (u32, Delta) {
    let mut m = c.between;
    let mut d = Delta::default();
    if p.sig != c.sig || p.graphics() != c.graphics() || p.counted || c.counted {
        m |= R_SIG;
    } else if p.args != c.args {
        m |= R_ARGS;
    }
    if p.state.pso != c.state.pso {
        m |= R_PSO;
    }
    if p.state.heaps != c.state.heaps {
        m |= R_HEAPS;
    }
    let g = usize::from(c.graphics());
    let (a, b) = (&p.state.roots[usize::from(p.graphics())], &c.state.roots[g]);
    if a.sig != b.sig {
        m |= R_ROOT;
    } else {
        for (k, v) in &b.consts {
            if a.consts.get(k) != Some(v) {
                d.consts.insert(*k);
            }
        }
        for (k, v) in &b.views {
            if a.views.get(k) != Some(v) {
                d.views.insert(*k);
            }
        }
        for (k, v) in &b.tables {
            match a.tables.get(k) {
                Some(w) if w == v => {}
                Some(w) if w.0 != v.0 => m |= R_THEAP,
                _ => {
                    d.tables.insert(*k);
                }
            }
        }
    }
    if c.graphics() {
        if p.state.fixed != c.state.fixed {
            m |= R_FIXED;
        }
        if p.state.ib != c.state.ib {
            d.vbib.insert(0);
        }
        for (k, v) in &c.state.vb {
            if p.state.vb.get(k) != Some(v) {
                d.vbib.insert(1 + k);
            }
        }
    }
    if !d.consts.is_empty() {
        m |= R_CONST;
    }
    if !d.views.is_empty() {
        m |= R_VIEW;
    }
    if !d.tables.is_empty() {
        m |= R_TABLE;
    }
    if !d.vbib.is_empty() {
        m |= R_VBIB;
    }
    (m, d)
}

const BUCKETS: [&str; 7] = ["1", "2", "3-4", "5-8", "9-16", "17-32", ">32"];

fn bucket(n: u32) -> usize {
    match n {
        0 | 1 => 0,
        2 => 1,
        3..=4 => 2,
        5..=8 => 3,
        9..=16 => 4,
        17..=32 => 5,
        _ => 6,
    }
}

#[derive(Default)]
struct Level {
    execs: u64,
    runs: u64,
    records: u64,
    longest: u32,
    hist: [u64; 7],
    // Executions by the length of the run they are in (what a run of 1 leaves untouched).
    in_hist: [u64; 7],
    payload: [u64; 6],
    payload_sum: u64,
    by_work: BTreeMap<Work, (u64, u64)>,
}

const PAYLOAD: [&str; 6] = ["0", "1-4", "5-8", "9-16", "17-32", ">32"];

fn payload_bucket(n: u32) -> usize {
    match n {
        0 => 0,
        1..=4 => 1,
        5..=8 => 2,
        9..=16 => 3,
        17..=32 => 4,
        _ => 5,
    }
}

impl Level {
    /// The runs of one list under `allowed`; `step`: records must lie at one step in one buffer.
    fn list(&mut self, ex: &[Exec], pairs: &[(u32, Delta)], allowed: u32, step: bool) {
        let mut i = 0;
        while i < ex.len() {
            let mut len = 1usize;
            let mut delta = Delta::default();
            let mut at_step: Option<u64> = None;
            while i + len < ex.len() {
                let (m, d) = &pairs[i + len - 1];
                if m & !allowed != 0 {
                    break;
                }
                if step {
                    let (p, c) = (&ex[i + len - 1], &ex[i + len]);
                    let d = c.at.wrapping_sub(p.at);
                    let most = u64::from(p.most.max(1));
                    let one = d / most;
                    if c.at <= p.at || d % most != 0 || at_step.is_some_and(|s| s != one) {
                        break;
                    }
                    at_step = Some(one);
                }
                delta.merge(d);
                len += 1;
            }
            let run = &ex[i..i + len];
            let records: u64 = run.iter().map(|e| u64::from(e.most)).sum();
            self.execs += len as u64;
            self.runs += 1;
            self.records += records;
            self.longest = self.longest.max(len as u32);
            self.hist[bucket(len as u32)] += 1;
            self.in_hist[bucket(len as u32)] += len as u64;
            let words = delta.dwords();
            self.payload[payload_bucket(words)] += 1;
            self.payload_sum += u64::from(words) * len as u64;
            let w = self.by_work.entry(run[0].work).or_default();
            w.0 += len as u64;
            w.1 += 1;
            i += len;
        }
    }

    fn print(&self, name: &str, line: &mut dyn FnMut(&str)) {
        let hist = |h: &[u64], labels: &[&str]| {
            h.iter().zip(labels).filter(|(n, _)| **n > 0).map(|(n, l)| format!("{l}:{n}")).collect::<Vec<_>>().join(" ")
        };
        line(&format!(
            "ei-runs {name}: executions {} runs {} (saved {}, mean run {:.2}, longest {}); run lengths {} | executions by run length {} | record dwords before the work argument, by run {} (mean {:.1} a record)",
            self.execs,
            self.runs,
            self.execs - self.runs,
            self.execs as f64 / self.runs.max(1) as f64,
            self.longest,
            hist(&self.hist, &BUCKETS),
            hist(&self.in_hist, &BUCKETS),
            hist(&self.payload, &PAYLOAD),
            self.payload_sum as f64 / self.execs.max(1) as f64,
        ));
        for (w, (e, r)) in &self.by_work {
            line(&format!("ei-runs {name}:   {}: executions {e} runs {r}", w.name()));
        }
    }
}

/// Dwords of a root signature as D3D12 charges them (constants as many, a view 2, a table 1).
fn dwords(l: &Layout) -> u32 {
    l.params
        .iter()
        .map(|p| match p {
            Param::Constants(n) => *n,
            Param::View(_) => 2,
            Param::Table => 1,
        })
        .sum()
}

/// Counts runs of executions in the frame's host lists; see the module's text.
pub fn run(folder: &Path, line: &mut dyn FnMut(&str)) -> Result<()> {
    let frame = Frame::read(&find(folder)?.join("frame.bin"))?;
    let signatures: HashMap<_, _> = frame.signatures.iter().map(|s| (s.id, s)).collect();
    let layouts: HashMap<_, _> = frame.roots.iter().filter_map(|(id, b)| layout(&b.0).map(|l| (*id, l))).collect();
    let ours_pso: HashSet<u32> = frame.pipelines.iter().filter(|p| p.name.starts_with("victory:")).map(|p| p.id).collect();
    let clamp_pso: HashSet<u32> = frame.pipelines.iter().filter(|p| p.name == CLAMP).map(|p| p.id).collect();

    let mut levels: Vec<(&str, u32, bool, Level)> = vec![
        ("a  constants, records anywhere", LEVEL_A, false, Level::default()),
        ("a  constants, constant step", LEVEL_A, true, Level::default()),
        ("b  + views, vertex/index, anywhere", LEVEL_B, false, Level::default()),
        ("b  + views, vertex/index, constant step", LEVEL_B, true, Level::default()),
        ("c  + tables as heap indices, anywhere", LEVEL_C, false, Level::default()),
        ("c  + tables as heap indices, constant step", LEVEL_C, true, Level::default()),
        ("c+pso  + pipeline and root signature (not possible in one execution), anywhere", LEVEL_P, false, Level::default()),
    ];
    let mut pair_total = 0u64;
    let mut reason_pairs = [0u64; 16];
    let mut combos: BTreeMap<u32, u64> = BTreeMap::new();
    let (mut unblock_c, mut unblock_p, mut blocked_c, mut blocked_p) = (0u64, 0u64, 0u64, 0u64);
    let (mut spans, mut span_keys, mut execs, mut ours_execs, mut records) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut headroom = [0u64; 5];
    let mut lists_with = 0u64;
    let mut kinds: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut cross = [0u64; 3];
    let (mut occurrences, mut missing) = (0u64, 0u64);

    let mut gone: Vec<String> = Vec::new();
    for (si, s) in frame.submits.iter().enumerate() {
        for (pos, &l) in s.lists.iter().enumerate() {
            occurrences += 1;
            if l == MISSING {
                missing += 1;
                gone.push(format!("{si}.{pos}/{}", s.lists.len()));
                continue;
            }
            let list = frame.lists.get(l as usize).context("ei census: list id absent")?;
            let cmds = Cmd::all(&list.commands.0)?;
            let mut next = 0;
            let scratch: HashSet<u32> = edit::find_clamps(&cmds, &clamp_pso, &mut next).iter().map(|c| c.scratch).collect();
            let mut st = State::default();
            let mut ex: Vec<Exec> = Vec::new();
            // What lies between the last execution and now.
            let (mut between, mut maybe_ours, mut ours_work) = (0u32, false, false);
            for c in &cmds {
                if st.apply(c) {
                    continue;
                }
                match c {
                    Cmd::Indirect { signature, most, args, at, count, .. } => {
                        let Some(sig) = signatures.get(signature) else {
                            between |= R_OTHER;
                            continue;
                        };
                        let work = sig.args.iter().find_map(|a| match a[0] as i32 {
                            0 => Some(Work::Draw),
                            1 => Some(Work::Indexed),
                            2 => Some(Work::Dispatch),
                            10 => Some(Work::Mesh),
                            _ => None,
                        });
                        let Some(work) = work else {
                            between |= R_OTHER;
                            continue;
                        };
                        if maybe_ours && ours_work && between & R_WORK == 0 {
                            between |= R_BARRIER_OURS;
                        } else if maybe_ours {
                            between |= R_BARRIER;
                        }
                        *kinds.entry(work.name()).or_default() += 1;
                        // Signatures that carry state already would make the census read what they set.
                        let carried = sig.args.iter().filter(|a| !matches!(a[0] as i32, 0..=2 | 10)).count();
                        cross[0] += u64::from(carried > 0);
                        let first = ex.is_empty();
                        ex.push(Exec {
                            sig: *signature,
                            args: *args,
                            at: *at,
                            most: *most,
                            counted: *count != NONE,
                            work,
                            ours: ours_pso.contains(&st.pso),
                            state: st.clone(),
                            between: if first { 0 } else { between },
                        });
                        between = 0;
                        maybe_ours = false;
                        ours_work = false;
                    }
                    Cmd::Barriers { all } => {
                        let mine = !all.is_empty()
                            && all.iter().all(|b| match b {
                                Barrier::Transition { res, .. } | Barrier::Uav { res, .. } => scratch.contains(res),
                                Barrier::Alias { .. } => false,
                            });
                        let global = !all.is_empty() && all.iter().all(|b| matches!(b, Barrier::Uav { res, .. } if *res == NONE));
                        if mine {
                            between |= R_BARRIER_OURS;
                        } else if global {
                            maybe_ours = true;
                        } else {
                            between |= R_BARRIER;
                        }
                    }
                    Cmd::EnhancedBarriers { .. } => between |= R_BARRIER,
                    Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::Dispatch { .. } | Cmd::DispatchMesh { .. } => {
                        if ours_pso.contains(&st.pso) {
                            between |= R_WORK_OURS;
                            ours_work = true;
                        } else {
                            between |= R_WORK;
                        }
                    }
                    _ => between |= R_OTHER,
                }
            }
            if ex.is_empty() {
                continue;
            }
            lists_with += 1;
            // A global unordered-access barrier is counted the title's unless a pass of ours came with it
            // (resolved at the next execution above); one left at the list's end touches no pair.
            let pairs: Vec<(u32, Delta)> = ex.windows(2).map(|w| pair(&w[0], &w[1])).collect();
            for e in &ex {
                execs += 1;
                ours_execs += u64::from(e.ours);
                records += u64::from(e.most);
                let root = e.state.roots[usize::from(e.graphics())].sig;
                if let Some(l) = layouts.get(&root) {
                    let d = dwords(l);
                    headroom[match d {
                        0..=16 => 0,
                        17..=32 => 1,
                        33..=48 => 2,
                        49..=60 => 3,
                        _ => 4,
                    }] += 1;
                } else {
                    cross[1] += 1;
                }
            }
            for (m, _) in &pairs {
                pair_total += 1;
                for (i, n) in NAMES.iter().enumerate() {
                    reason_pairs[i] += u64::from(m & n.0 != 0);
                }
                *combos.entry(*m).or_default() += 1;
                for (allowed, unblock, blocked) in [(LEVEL_C, &mut unblock_c, &mut blocked_c), (LEVEL_P, &mut unblock_p, &mut blocked_p)] {
                    let left = m & !allowed;
                    if left != 0 {
                        *blocked += 1;
                        *unblock += u64::from(left & !OURS == 0);
                    }
                }
            }
            for (_, allowed, step, level) in &mut levels {
                level.list(&ex, &pairs, *allowed, *step);
            }
            // The reordering bound: executions of one stretch with no hard breaker between, grouped by
            // what one execution can hold (pipeline, root signature, signature, argument buffer).
            let mut keys: HashSet<(u32, u32, u32, u32)> = HashSet::new();
            let mut open = false;
            for (i, e) in ex.iter().enumerate() {
                if i == 0 || pairs[i - 1].0 & !SPAN != 0 {
                    span_keys += keys.len() as u64;
                    keys.clear();
                    spans += 1;
                    open = true;
                }
                keys.insert((e.state.pso, e.state.roots[usize::from(e.graphics())].sig, e.sig, e.args));
            }
            if open {
                span_keys += keys.len() as u64;
            }
        }
    }

    line(&format!("ei census: lists not recorded (submission.position/lists in it): {}", gone.join(" ")));
    line(&format!(
        "ei census: list occurrences {occurrences} (missing {missing}), lists with executions {lists_with}, executions {execs} ({records} records; of ours {ours_execs}), consecutive pairs {pair_total}; executions by kind {kinds:?}; signatures that carry state {} of them; root signatures not parsed {}",
        cross[0], cross[1]
    ));
    line(&format!(
        "ei census: root dwords of the root signature at each execution (D3D12 charges a constant 1 each, a view 2, a table 1; budget 64): up to 16: {}, 17-32: {}, 33-48: {}, 49-60: {}, 61-64: {}",
        headroom[0], headroom[1], headroom[2], headroom[3], headroom[4]
    ));
    let mut why = String::new();
    for (i, n) in NAMES.iter().enumerate() {
        let _ = write!(why, " {}={}", n.1, reason_pairs[i]);
    }
    line(&format!("ei census: pairs by what lies or changes between them (a pair may count in several):{why}"));
    let mut top: Vec<_> = combos.into_iter().collect();
    top.sort_by_key(|(m, n)| (std::cmp::Reverse(*n), *m));
    for (m, n) in top.into_iter().take(16) {
        line(&format!("ei census:   {n:>6} pairs: {}", names(m)));
    }
    line(&format!(
        "ei census: pairs left blocked at c {blocked_c}, of which only by what is ours {unblock_c}; at c+pso {blocked_p}, of which only by what is ours {unblock_p} (ours = {}: inferred from pipeline names and clamp scratch buffers; the host root signature is per pipeline, so root-signature breaks follow the pipeline's)",
        names(OURS)
    ));
    for (name, _, _, level) in &levels {
        level.print(name, line);
    }
    line(&format!(
        "ei census: reordering bound, not sound (blending, stores and draw order): {spans} stretches with no barrier, work, copy or fixed-function change between executions hold {span_keys} distinct (pipeline, root signature, signature, argument buffer) groups of {execs} executions"
    ));
    line("ei census: the saving of a level is (executions - runs) times the price of one command, about 1.2 us of card time (docs/tried.md, the floor of the command stream) plus what the list thread no longer does for them; runs of 1 save nothing");
    Ok(())
}
