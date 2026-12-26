//! The frame on a drawing and a compute queue, as the title meant it (`--two-queues`): its compute lists on a compute
//! queue, ordered against the drawing queue only by the title's own waits for memory values. A bound of async compute,
//! not the live path. The capture says which list is which (`queues.txt`) and which write each wait met (`deps.txt`).

use super::*;

/// A list by its submission and its place among the recorded lists of it.
type At = (usize, usize);

/// What the card is sent, in order. `true`: the compute queue.
enum Op {
    Run(bool, Vec<Option<ID3D12CommandList>>),
    Signal(bool, usize),
    Wait(bool, usize),
    /// A submission of the capture, or the copies before one, begins: no run is joined across it.
    Submission,
}

pub(super) struct Plan {
    ops: Vec<Op>,
    /// Each signalled once a run, with the value 1.
    fences: usize,
    /// The drawing queue's lists of state changes, which the plan sends.
    moves: Vec<Built>,
    note: String,
}

impl Plan {
    pub(super) fn moves(&self) -> impl Iterator<Item = &Built> {
        self.moves.iter()
    }

    pub(super) fn note(&self) -> String {
        self.note.clone()
    }
}

/// The waits of `deps.txt`, by place among the recorded lists.
#[derive(Default)]
struct Deps {
    /// The waiting list and the writing list.
    met: Vec<(At, At)>,
    /// Lists with a wait whose writer is not known.
    unknown: HashSet<At>,
}

/// The queue `to` waits for everything the other queue has been sent.
fn sync(ops: &mut Vec<Op>, fences: &mut usize, to: bool) {
    ops.push(Op::Signal(!to, *fences));
    ops.push(Op::Wait(to, *fences));
    *fences += 1;
}

/// The drawing queue's lists before and after each compute list, and what they hold.
#[derive(Default)]
pub(super) struct Handoffs {
    lists: HashMap<At, (Option<Built>, Option<Built>)>,
    compute: usize,
    before: (usize, usize),
    after: (usize, usize),
}

impl Player {
    /// The two files of a capture that knows the title's queues. An arm that needs them refuses to run without:
    /// with no `deps.txt` the compute lists would run with no wait at all.
    pub(super) fn queue_files(&self) -> Result<()> {
        for name in ["queues.txt", "deps.txt"] {
            if !self.folder.join(name).is_file() {
                bail!("this capture has no {name}: it does not say which queue the title meant (docs/replay.md)");
            }
        }
        Ok(())
    }

    /// Per submission, the queue the title meant for each recorded list: `c` the compute queue, `d` another. Empty
    /// if the capture has no `queues.txt`.
    pub(super) fn queue_tags(&self) -> Vec<Vec<char>> {
        let Ok(text) = std::fs::read_to_string(self.folder.join("queues.txt")) else {
            return Vec::new();
        };
        self.frame
            .submits
            .iter()
            .zip(text.lines().chain(std::iter::repeat("")))
            .map(|(s, line)| {
                let tags: Vec<char> = line.chars().collect();
                let recorded = s.lists.iter().enumerate().filter(|&(_, &l)| l != MISSING);
                recorded.map(|(at, _)| tags.get(at).copied().unwrap_or('d')).collect()
            })
            .collect()
    }

    /// `deps.txt`: a line of four numbers for a wait whose writer the capture knows (the waiting list's submission
    /// and place, then the writer's), of two for one it does not. The file counts places among all lists of a
    /// submission; here only the recorded ones count. A writer that is not recorded is not known either.
    fn queue_deps(&self) -> Result<Deps> {
        let text = std::fs::read_to_string(self.folder.join("deps.txt")).context("deps.txt")?;
        let place = |submit: usize, at: usize| {
            let lists = &self.frame.submits.get(submit)?.lists;
            (lists.get(at) != Some(&MISSING) && at < lists.len())
                .then(|| (submit, lists[..at].iter().filter(|&&l| l != MISSING).count()))
        };
        let mut deps = Deps::default();
        for line in text.lines() {
            let n: Vec<usize> = line.split(' ').map(str::parse).collect::<Result<_, _>>().context("deps.txt")?;
            match *n.as_slice() {
                [a, b, c, d] => match (place(a, b), place(c, d)) {
                    (Some(wait), Some(write)) => deps.met.push((wait, write)),
                    (Some(wait), None) => {
                        deps.unknown.insert(wait);
                    }
                    (None, _) => {}
                },
                [a, b] => deps.unknown.extend(place(a, b)),
                _ => bail!("deps.txt: a line of neither two nor four numbers"),
            }
        }
        Ok(deps)
    }

    pub(super) fn make_compute_queue(&mut self) -> Result<()> {
        if self.compute.is_some() {
            return Ok(());
        }
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() };
        // SAFETY: plain creation.
        let queue: ID3D12CommandQueue = unsafe { self.device.CreateCommandQueue(&desc)? };
        // SAFETY: a queue.
        self.compute_frequency = unsafe { queue.GetTimestampFrequency()? } as f64;
        self.compute = Some(Worker::new(&self.device, &queue)?);
        Ok(())
    }

    /// A list of the drawing queue that makes these state changes; none for no change.
    fn move_list(&self, moves: &[(u32, u32, i32, i32)], heap: &ID3D12QueryHeap, next: &mut u32) -> Result<Option<Built>> {
        let all: Vec<D3D12_RESOURCE_BARRIER> = moves
            .iter()
            .filter_map(|&(res, sub, from, to)| Some(gpu::transition(self.resource(res)?, sub, from as u32, to as u32)))
            .collect();
        if all.is_empty() {
            return Ok(None);
        }
        let open = self.open(heap, next)?;
        // SAFETY: an open list; barriers of live resources.
        unsafe { barriers(&open.1, &all) };
        Ok(Some(self.close(open, heap, next, Vec::new())?))
    }

    pub(super) fn make_handoff(
        &self,
        at: At,
        handoff: &edit::Handoff,
        heap: &ID3D12QueryHeap,
        next: &mut u32,
        into: &mut Handoffs,
    ) -> Result<()> {
        let before = self.move_list(&handoff.pre, heap, next)?;
        let after = self.move_list(&handoff.post, heap, next)?;
        into.compute += 1;
        into.before.0 += handoff.pre.len();
        into.before.1 += usize::from(before.is_some());
        into.after.0 += handoff.post.len();
        into.after.1 += usize::from(after.is_some());
        into.lists.insert(at, (before, after));
        Ok(())
    }

    /// The lists of each queue in the order of the capture. The title's queues wait for each other only through memory
    /// values its lists write and wait for: where a list waits for a write of a list of the other queue, it waits for
    /// that list's fence; a wait on the same queue is the queue's order. The handoffs go with it: a texture a compute
    /// list needs out of the pixel-shader state is moved by the drawing queue before it, and moved back on the drawing
    /// queue before the first of its lists that waits for a compute list at or after it (or at the frame's end), so
    /// the drawing queue waits for nothing of ours.
    ///
    /// Three orders are not the title's, and all cost overlap. A compute list waits for the lists before it in its own
    /// submission that are on the drawing queue (the layer's copies of changed bytes and its state changes). The copies that stand for the CPU's writes have no
    /// recorded moment inside their submission: the drawing queue waits for every compute list before them, and the
    /// compute lists after them wait for them. A wait whose writer is not known waits for everything the other queue
    /// was sent before it.
    ///
    /// Lists of the layer on the drawing queue in an earlier submission have no fence towards a compute list but these
    /// and the title's.
    pub(super) fn make_plan(
        &self,
        steps: &[(Option<Built>, Vec<Built>)],
        tags: &[Vec<char>],
        mut handoffs: Handoffs,
    ) -> Result<Plan> {
        // Joins the queue's last `ExecuteCommandLists` if nothing has ordered that queue since and no submission has
        // begun since: what a list leaves must have decayed when the next submission's copies write it, as in the
        // one-queue run.
        fn run(ops: &mut Vec<Op>, compute: bool, list: &Built) -> Result<()> {
            let list = Some(list.list.cast::<ID3D12CommandList>()?);
            for op in ops.iter_mut().rev() {
                match op {
                    Op::Run(c, lists) if *c == compute => {
                        lists.push(list);
                        return Ok(());
                    }
                    Op::Run(..) => {}
                    Op::Signal(c, _) | Op::Wait(c, _) if *c != compute => {}
                    Op::Signal(..) | Op::Wait(..) | Op::Submission => break,
                }
            }
            ops.push(Op::Run(compute, vec![list]));
            Ok(())
        }
        fn fence(count: &mut usize) -> usize {
            *count += 1;
            *count - 1
        }
        // (A list that was not recorded takes its waits with it: what stood behind them would run unordered.)
        if self.frame.submits.iter().any(|s| s.lists.contains(&MISSING)) {
            bail!("--two-queues: lists of the frame were not recorded, and their waits with them; not run");
        }
        let compute_of = |at: At| tags.get(at.0).and_then(|t| t.get(at.1)) == Some(&'c');
        let mut fences = 0usize;
        // A fence for each list that a list of the other queue waits for.
        let mut writers: HashMap<At, usize> = HashMap::new();
        let mut waiters: HashMap<At, Vec<At>> = HashMap::new();
        let mut crossing = 0usize;
        let deps = self.queue_deps()?;
        for &(wait, write) in &deps.met {
            if compute_of(wait) != compute_of(write) {
                writers.entry(write).or_insert_with(|| fence(&mut fences));
                waiters.entry(wait).or_default().push(write);
                crossing += 1;
            }
        }
        if handoffs.compute > 0 && crossing == 0 {
            bail!("--two-queues: deps.txt has no wait between the queues; compute lists with no wait at all are not run");
        }
        let mut ops: Vec<Op> = Vec::new();
        let mut moves: Vec<Built> = Vec::new();
        // Lists that move textures back, by the place of their compute list in the order of the capture.
        let mut pending: Vec<(usize, Built)> = Vec::new();
        let mut order: HashMap<At, usize> = HashMap::new();
        // The newest copies of the CPU's writes that no compute list has waited for yet.
        let mut delta_fence = None;
        // Compute lists that the drawing queue may not have waited for.
        let mut computing = false;
        let (mut copies, mut unknown, mut own) = (0usize, 0usize, 0usize);
        for (i, (delta, lists)) in steps.iter().enumerate() {
            if let Some(d) = delta {
                if computing {
                    sync(&mut ops, &mut fences, false);
                    computing = false;
                    copies += 1;
                    for (_, p) in pending.drain(..) {
                        run(&mut ops, false, &p)?;
                        moves.push(p);
                    }
                }
                ops.push(Op::Submission);
                run(&mut ops, false, d)?;
                let h = fence(&mut fences);
                ops.push(Op::Signal(false, h));
                delta_fence = Some(h);
            }
            ops.push(Op::Submission);
            // Whether a drawing-queue list of this submission stands that no compute list has waited for.
            let mut lists_drawn = false;
            for (k, b) in lists.iter().enumerate() {
                let compute = compute_of((i, k));
                order.insert((i, k), order.len());
                if compute && let Some(h) = delta_fence.take() {
                    ops.push(Op::Wait(true, h));
                }
                let (before, after) = handoffs.lists.remove(&(i, k)).unwrap_or((None, None));
                if let Some(p) = before {
                    run(&mut ops, false, &p)?;
                    let h = fence(&mut fences);
                    ops.push(Op::Signal(false, h));
                    ops.push(Op::Wait(true, h));
                    moves.push(p);
                }
                // The lists of the layer in front of a compute list in its submission (the changed bytes it reads, the
                // state changes of its textures) are on the drawing queue and no wait of the title's knows them.
                if compute && lists_drawn {
                    sync(&mut ops, &mut fences, true);
                    lists_drawn = false;
                    own += 1;
                }
                lists_drawn |= !compute;
                let mut newest = None;
                for write in waiters.remove(&(i, k)).unwrap_or_default() {
                    // (A writer later in the order has not signalled: the file is not of this capture.)
                    let Some(&at) = order.get(&write) else { bail!("deps.txt names a writer that comes after its waiter") };
                    ops.push(Op::Wait(compute, writers[&write]));
                    newest = newest.max(Some(at));
                }
                if deps.unknown.contains(&(i, k)) {
                    sync(&mut ops, &mut fences, compute);
                    unknown += 1;
                    if !compute {
                        computing = false;
                        newest = Some(order[&(i, k)]);
                    }
                }
                if !compute && let Some(newest) = newest {
                    // (Waits for a compute list: what compute lists up to it changed is moved back first.)
                    let mut j = 0;
                    while j < pending.len() {
                        if pending[j].0 <= newest {
                            let (_, p) = pending.remove(j);
                            run(&mut ops, false, &p)?;
                            moves.push(p);
                        } else {
                            j += 1;
                        }
                    }
                }
                run(&mut ops, compute, b)?;
                computing |= compute;
                if let Some(&h) = writers.get(&(i, k)) {
                    ops.push(Op::Signal(compute, h));
                }
                if let Some(p) = after {
                    pending.push((order[&(i, k)], p));
                }
            }
        }
        if !pending.is_empty() {
            let h = fence(&mut fences);
            ops.push(Op::Signal(true, h));
            ops.push(Op::Wait(false, h));
            ops.push(Op::Submission);
            for (_, p) in pending {
                run(&mut ops, false, &p)?;
                moves.push(p);
            }
        }
        let note = format!(
            "--two-queues: {} lists on the compute queue; {crossing} waits between the queues; {unknown} lists wait for everything before them (writer not known); {own} times a compute list waits for the drawing queue's lists before it in its submission; the drawing queue waits for every compute list at {copies} copies of the CPU's writes; the drawing queue moves {} textures out of the pixel-shader state before them (in {} lists) and {} back after them (in {} lists); {fences} fences; {} calls of `ExecuteCommandLists`",
            handoffs.compute,
            handoffs.before.0,
            handoffs.before.1,
            handoffs.after.0,
            handoffs.after.1,
            ops.iter().filter(|op| matches!(op, Op::Run(..))).count()
        );
        Ok(Plan { ops, fences, moves, note })
    }

    /// Sends the plan and waits for both queues.
    pub(super) fn send_plan(&mut self, plan: &Plan) -> Result<()> {
        let drawing = self.worker.queue.clone();
        let computing = self.compute.as_ref().context("no compute queue")?.queue.clone();
        let queue = |compute: bool| if compute { &computing } else { &drawing };
        // SAFETY: closed lists whose last run has finished; fences made for this run, so no value of the run before
        // is met.
        unsafe {
            let fences: Vec<ID3D12Fence> = (0..plan.fences)
                .map(|_| self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE))
                .collect::<windows::core::Result<_>>()?;
            for op in &plan.ops {
                match op {
                    Op::Run(c, lists) => queue(*c).ExecuteCommandLists(lists),
                    Op::Signal(c, f) => queue(*c).Signal(&fences[*f], 1)?,
                    Op::Wait(c, f) => queue(*c).Wait(&fences[*f], 1)?,
                    Op::Submission => {}
                }
            }
            self.compute.as_mut().context("no compute queue")?.idle().context("the compute queue was lost")?;
            self.worker.idle().context("the card was lost running the frame")?;
        }
        Ok(())
    }
}
