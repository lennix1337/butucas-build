//! The card's empty room (claude/empty-card): the frame with each work command issued more than once, so that one wait
//! serves several of them. A ceiling of two frames run through each other, which a title frame cannot take less than
//! half of. Replay only; the picture is wrong where drawing blends.
//!
//! Words of `VICTORY_REPLAY_X`, joined by `+`:
//!
//! - `x2`, `x3`, ..: how often each dispatch, draw and indirect execution is issued, back to back, with the same state
//!   and no barrier between.
//! - `onlyc`, `onlyg`: only those of compute, only those of graphics. Both together: neither.
//! - `cp`: copies, clears and resolves too.
//! - `later`: the further issues do not follow at once but stand at the end of the next run of work between two waits of
//!   the same submission, as the next frame's earlier pass would. Their state is set again for them and put back after.
//! - `fixargs`: every indirect execution reads the arguments it read in a run of the frame as it was, from a buffer of
//!   ours: a culling pass issued twice then does not double what runs after it. Alone it changes nothing but that.
//! - `stats`: the card's pipeline statistics of the frame's last run, in the notes (how much the shaders ran).

use std::sync::atomic::AtomicU32;

use super::args_census::{fence_in, fence_out};
use super::edit::PROBE;
use super::*;

/// The buffer the kept arguments of `fixargs` lie in.
const FIXED: u32 = u32::MAX - 78;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Times {
    pub n: u32,
    pub compute: bool,
    pub graphics: bool,
    pub copies: bool,
    pub later: bool,
}

/// Whether `word` is one of the words.
pub(super) fn has(words: Option<&str>, word: &str) -> bool {
    words.is_some_and(|x| x.split('+').any(|w| w == word))
}

impl Times {
    /// What the words ask for, if they ask for more than one issue.
    pub fn of(words: Option<&str>) -> Option<Times> {
        let n = words?.split('+').find_map(|w| w.strip_prefix('x').and_then(|n| n.parse::<u32>().ok()))?;
        (n > 1).then(|| Times {
            n,
            compute: !has(words, "onlyg"),
            graphics: !has(words, "onlyc"),
            copies: has(words, "cp"),
            later: has(words, "later"),
        })
    }

    /// Whether `c` is one of the commands issued again. `dispatches`: the signatures of indirect dispatches.
    pub fn takes(&self, c: &Cmd, dispatches: &HashSet<u32>) -> bool {
        match c {
            Cmd::Dispatch { .. } => self.compute,
            Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. } => self.graphics,
            Cmd::Indirect { signature, .. } => {
                if dispatches.contains(signature) { self.compute } else { self.graphics }
            }
            Cmd::CopyBuffer { .. }
            | Cmd::CopyTexture { .. }
            | Cmd::CopyResource { .. }
            | Cmd::Resolve { .. }
            | Cmd::ResolveRegion { .. }
            | Cmd::ClearDepth { .. }
            | Cmd::ClearTarget { .. }
            | Cmd::ClearUav { .. } => self.copies,
            _ => false,
        }
    }
}

/// What a command of state stands for: a later one of the same key replaces it.
type Key = (u8, bool, u32, u32);

fn key(c: &Cmd) -> Option<Key> {
    Some(match c {
        Cmd::Heaps { .. } => (0, false, 0, 0),
        Cmd::RootSignature { graphics, .. } => (1, *graphics, 0, 0),
        Cmd::Pipeline { .. } => (2, false, 0, 0),
        Cmd::Table { graphics, param, .. } | Cmd::RootView { graphics, param, .. } => (3, *graphics, *param, 0),
        Cmd::Constants { graphics, param, offset, .. } => (3, *graphics, *param, 1 + *offset),
        Cmd::IndexBuffer { .. } => (4, false, 0, 0),
        Cmd::VertexBuffers { start, .. } => (5, false, *start, 0),
        Cmd::Topology { .. } => (6, false, 0, 0),
        Cmd::Viewports { .. } => (7, false, 0, 0),
        Cmd::Scissors { .. } => (8, false, 0, 0),
        Cmd::BlendFactor { .. } => (9, false, 0, 0),
        Cmd::StencilRef { .. } => (10, false, 0, 0),
        Cmd::DepthBounds { .. } => (11, false, 0, 0),
        Cmd::Targets { .. } => (12, false, 0, 0),
        _ => return None,
    })
}

/// The state of a list, in the order it was last set.
#[derive(Clone, Default)]
struct Bound(Vec<(Key, Cmd)>);

impl Bound {
    fn get(&self, key: Key) -> Option<&Cmd> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, c)| c)
    }

    fn set(&mut self, key: Key, c: &Cmd) {
        // As D3D12 has it: other descriptor heaps make the tables stale, another root signature every argument of its side.
        let other = self.get(key) != Some(c);
        if key.0 == 0 && other {
            self.0.retain(|(k, c)| !(k.0 == 3 && matches!(c, Cmd::Table { .. })));
        }
        if key.0 == 1 && other {
            self.0.retain(|(k, _)| !(k.0 == 3 && k.1 == key.1));
        }
        self.0.retain(|(k, _)| *k != key);
        self.0.push((key, c.clone()));
    }

    /// Puts into `out` what makes a list whose state is `self` have all of `want`.
    fn become_(&mut self, want: &Bound, out: &mut Vec<Cmd>) {
        // Heaps, root signatures and the pipeline first, then the rest in the order it was set.
        for rank in 0..4u8 {
            for (k, c) in want.0.iter().filter(|(k, _)| k.0.min(3) == rank) {
                if self.get(*k) != Some(c) {
                    out.push(c.clone());
                    self.set(*k, c);
                }
            }
        }
    }
}

/// One work waiting to be issued again, with the state it ran with.
type Held = (Bound, Cmd);

/// How many commands were moved, and the changes between compute and graphics work before and after.
#[derive(Default)]
pub(super) struct Later {
    pub moved: u32,
    pub switches: [u32; 2],
}

/// Changes between compute and graphics among the shader works of a list, in order.
fn switches(cmds: &[Cmd], compute: &HashSet<u32>, last: &mut Option<bool>) -> u32 {
    let mut pso = NONE;
    let mut n = 0;
    for c in cmds {
        if let Cmd::Pipeline { pso: p } = c {
            pso = *p;
        }
        if c.runs_shaders() {
            let is = compute.contains(&pso);
            n += u32::from(last.is_some_and(|l| l != is));
            *last = Some(is);
        }
    }
    n
}

/// `later`: each submission with the further issues of a run of work put at the end of the next run, the last run's at the
/// submission's end (descriptor versions are a submission's). `state_args`: signatures whose records set state, which
/// an execution then leaves unset.
pub(super) fn later(
    t: Times,
    submits: &mut [Vec<Vec<Cmd>>],
    dispatches: &HashSet<u32>,
    compute: &HashSet<u32>,
    state_args: &HashSet<u32>,
) -> Later {
    let mut done = Later::default();
    let (mut before, mut after) = (None, None);
    for lists in submits.iter_mut() {
        // The held works of the run before, and of the one now going.
        let (mut held, mut going): (Vec<Held>, Vec<Held>) = (Vec::new(), Vec::new());
        let mut ran = false;
        let count = lists.len();
        for (l, cmds) in lists.iter_mut().enumerate() {
            done.switches[0] += switches(cmds, compute, &mut before);
            let mut now = Bound::default();
            let mut out = Vec::with_capacity(cmds.len() * 2);
            let issue = |held: &mut Vec<Held>, now: &mut Bound, out: &mut Vec<Cmd>, moved: &mut u32| {
                if held.is_empty() {
                    return;
                }
                let live = now.clone();
                for _ in 1..t.n {
                    for (state, work) in held.iter() {
                        now.become_(state, out);
                        out.push(work.clone());
                        *moved += 1;
                    }
                }
                held.clear();
                now.become_(&live, out);
            };
            for c in std::mem::take(cmds) {
                if c.is_barrier() && ran {
                    issue(&mut held, &mut now, &mut out, &mut done.moved);
                    std::mem::swap(&mut held, &mut going);
                    ran = false;
                }
                if let Some(k) = key(&c) {
                    now.set(k, &c);
                }
                if c.works() {
                    ran = true;
                    if t.takes(&c, dispatches) {
                        going.push((now.clone(), c.clone()));
                    }
                }
                let resets = matches!(&c, Cmd::Indirect { signature, .. } if state_args.contains(signature));
                out.push(c);
                if resets {
                    now.0.retain(|(k, _)| !matches!(k.0, 3..=5));
                }
            }
            if l + 1 == count {
                issue(&mut held, &mut now, &mut out, &mut done.moved);
                issue(&mut going, &mut now, &mut out, &mut done.moved);
            }
            done.switches[1] += switches(&out, compute, &mut after);
            *cmds = out;
        }
    }
    done
}

/// The pipeline statistics of the lists, one query each.
pub(super) struct Stats {
    heap: ID3D12QueryHeap,
    pub next: AtomicU32,
}

const QUERIES: u32 = 4096;
/// `D3D12_QUERY_DATA_PIPELINE_STATISTICS1`, in words.
const WORDS: usize = 14;

impl Stats {
    pub fn new(device: &ID3D12Device) -> Result<Stats> {
        let mut heap: Option<ID3D12QueryHeap> = None;
        let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1, Count: QUERIES, NodeMask: 0 };
        // SAFETY: plain creation.
        unsafe { device.CreateQueryHeap(&desc, &mut heap)? };
        Ok(Stats { heap: heap.context("no pipeline statistics")?, next: AtomicU32::new(0) })
    }

    /// Starts the query of a list; its number.
    ///
    /// # Safety
    /// An open direct list.
    pub unsafe fn begin(&self, list: &ID3D12GraphicsCommandList) -> Option<u32> {
        let at = self.next.fetch_add(1, Ordering::Relaxed);
        if at >= QUERIES {
            return None;
        }
        // SAFETY: the caller's; a query of the heap.
        unsafe { list.BeginQuery(&self.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, at) };
        Some(at)
    }

    /// # Safety
    /// The list [`Self::begin`] was given, still open.
    pub unsafe fn end(&self, list: &ID3D12GraphicsCommandList, at: u32) {
        // SAFETY: the caller's.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, at) };
    }
}

impl Player {
    /// The sum of the statistics of the lists as they last ran.
    pub(super) fn statistics(&mut self) -> Result<String> {
        let Some(stats) = &self.stats else {
            return Ok(String::new());
        };
        let n = stats.next.load(Ordering::Relaxed).min(QUERIES);
        let size = u64::from(n.max(1)) * WORDS as u64 * 8;
        let (back, data) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_READBACK, size, D3D12_RESOURCE_FLAG_NONE)?;
        self.worker.run(|list| {
            // SAFETY: an open list; `n` queries were begun and ended, and the buffer holds them.
            unsafe { list.ResolveQueryData(&stats.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, 0, n.max(1), &back, 0) };
        })?;
        // SAFETY: the mapping of the resolved words.
        let words = unsafe { std::slice::from_raw_parts(data.cast::<u64>(), n as usize * WORDS) };
        let mut sum = [0u64; WORDS];
        for q in words.as_chunks::<WORDS>().0 {
            for (s, w) in sum.iter_mut().zip(q) {
                *s += w;
            }
        }
        let names = ["IAVertices", "IAPrimitives", "VS", "GS", "GSPrimitives", "CInvocations", "CPrimitives", "PS", "HS", "DS", "CS", "AS", "MS", "MSPrimitives"];
        let all: Vec<String> = names.iter().zip(sum).map(|(n, v)| format!("{n}={v}")).collect();
        Ok(format!("statistics of {n} lists: {}", all.join(" ")))
    }

    /// `fixargs`: runs the frame once as it is, keeps what every indirect execution read, and makes them read that.
    pub(super) fn fix_args(&mut self, o: &Options, submits: &mut [Vec<Vec<Cmd>>]) -> Result<String> {
        let strides: HashMap<u32, u64> = self.frame.signatures.iter().map(|s| (s.id, u64::from(s.stride))).collect();
        let width = |id: u32| self.objects.get(&id).map_or(0, |o| self.frame.resources[o.index].desc.width);
        let mut probe = submits.to_vec();
        let mut at = 0u64;
        // (Submission, list, command, where the records and the count are kept.)
        let mut kept: Vec<(usize, usize, usize, u64, Option<u64>)> = Vec::new();
        for (s, lists) in submits.iter().enumerate() {
            for (l, cmds) in lists.iter().enumerate() {
                let mut out = Vec::with_capacity(cmds.len());
                for (i, c) in cmds.iter().enumerate() {
                    if let Cmd::Indirect { signature, most, args, at: from, count, count_at } = c
                        && *args != ZEROS
                        && let Some(&stride) = strides.get(signature)
                    {
                        let len = (u64::from(*most) * stride).min(width(*args).saturating_sub(*from)) & !3;
                        let counted = (*count != NONE).then_some(at);
                        if counted.is_some() {
                            out.push(fence_in());
                            out.push(Cmd::CopyBuffer { dst: PROBE, dst_at: at, src: *count, src_at: *count_at, len: 4 });
                            out.push(fence_out());
                            at += 4;
                        }
                        if len > 0 {
                            out.push(fence_in());
                            out.push(Cmd::CopyBuffer { dst: PROBE, dst_at: at, src: *args, src_at: *from, len });
                            out.push(fence_out());
                            kept.push((s, l, i, at, counted));
                            at += len;
                        }
                    }
                    out.push(c.clone());
                }
                probe[s][l] = out;
            }
        }
        let bytes = self.probed(o, &probe, at)?;
        let (from, data) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_UPLOAD, at.max(4), D3D12_RESOURCE_FLAG_NONE)?;
        // SAFETY: the mapping holds `at` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
        let (to, _) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_DEFAULT, at.max(4), D3D12_RESOURCE_FLAG_NONE)?;
        self.worker.run(|list| {
            // SAFETY: an open list; two buffers of this size (promoted from the common state, and back after).
            unsafe { list.CopyBufferRegion(&to, 0, &from, 0, at.max(4)) };
        })?;
        self.extra.insert(FIXED, to);
        for &(s, l, i, records, counted) in &kept {
            if let Cmd::Indirect { args, at, count, count_at, .. } = &mut submits[s][l][i] {
                *args = FIXED;
                *at = records;
                if let Some(c) = counted {
                    *count = FIXED;
                    *count_at = c;
                }
            }
        }
        // (The run above ended as a run of the frame does.)
        Ok(format!("fixargs: {} indirect executions read {} KB kept from a run of the frame", kept.len(), at >> 10))
    }
}
