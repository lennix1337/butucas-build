//! The queue of texture slots due for a look (`TextureQueue`, `Due`, `Told`), the lock around it
//! (`QueueGuard`, counted per place) and the slots tabled or deferred for a later pass.
//! Runs on the list threads (`victory-list-*`) and the aside thread; the lock is taken for short turns only.
//! Must not do card work under the queue lock.
//! Neighbours: `texture_slots.rs`, `flip.rs`, `crate::draw::heap_textures` (the pass that drains it).

use super::*;

/// What the queue of textures picked by index knows of a title slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Waiting {
    /// The frame from which the slot is due.
    pub(super) due: u64,
    /// The frame it was written in.
    pub(super) written: u64,
    /// Which write of the queue put it here: the pass hands it back with
    /// what it did, so a slot written again meanwhile stays as written.
    pub(super) write: u64,
    /// Looks in a row that found nothing to upload (its memory not mapped,
    /// or no more of it than at the last upload).
    pub(super) looks: u8,
    /// Bytes of its memory that were mapped when it was last uploaded
    /// without all of it there; 0: not uploaded yet.
    pub(super) mapped: u64,
    /// For a slot uploaded whole and looked at again
    /// ([`TextureQueue::recheck`]): where its memory is (address, bytes),
    /// the fingerprint it had at the upload, how many looks found it
    /// unchanged, and the frame of the upload. A fingerprint of 0: none.
    pub(super) checked: (u64, u64, u64, u8, u64),
}

/// Which title slots the queue of textures picked by index holds, readable
/// without its lock: for each slot the write number of its entry (0: none).
/// Changed only by the queue itself, under its lock; read without it by the
/// places that would change nothing if they took it: a slot's record noted
/// that takes out a slot the queue does not hold, or keeps one it holds
/// (`seen`); a table read or a stale view that takes out a slot it does not
/// hold. Whoever reads a mark while the queue changes it sees the slot as
/// it was just before or just after: as if it had taken the lock a moment
/// earlier or later, which it may always have done.
///
/// The recording threads, the heaps' records thread and the draws note
/// every slot record they make here: the line split by place (18ff932) says
/// how many of the lock's takings changed nothing, and how long everyone
/// waited for it (33-44 s of other threads in a run of 150 s before, against
/// 3.8-5.2 s of the pass: coolfox-20261126-232343, -233017).
/// `VICTORY_QUEUE_MARKS=0`: the lock is taken every time, as before.
#[derive(Default)]
pub(crate) struct QueueMarks(Box<[std::sync::atomic::AtomicU64]>);

impl QueueMarks {
    pub(super) fn new(count: usize) -> Self {
        QueueMarks((0..count).map(|_| std::sync::atomic::AtomicU64::new(0)).collect())
    }

    /// Under the queue's lock: slot `index` holds the entry of write
    /// `write` (0: none).
    fn set(&self, index: u32, write: u64) {
        if let Some(mark) = self.0.get(index as usize) {
            mark.store(write, std::sync::atomic::Ordering::Release);
        }
    }

    /// The write of slot `index`'s entry (0: none); `None`: not known here
    /// (past the marks), the queue knows.
    pub(super) fn get(&self, index: u32) -> Option<u64> {
        Some(self.0.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// Whether the queue's marks ([`QueueMarks`]) spare its lock
/// (`VICTORY_QUEUE_MARKS=0`: not).
pub(super) fn queue_marks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_MARKS").is_none_or(|v| v != "0"))
}

/// The queue's lock was not taken at place `site` (`super::super::queue_site`), as
/// nothing would have changed: counted in `super::super::QUEUE_LOCK`, by the
/// thread in batches (these happen hundreds of thousands of times in five
/// seconds, on many threads at once).
pub(super) fn not_taken(site: usize) {
    use super::super::queue_site::COUNT;
    const BATCH: u32 = 64;
    thread_local! {
        static NOT_TAKEN: std::cell::Cell<[u32; COUNT]> = const { std::cell::Cell::new([0; COUNT]) };
    }
    NOT_TAKEN.with(|n| {
        let mut counts = n.get();
        counts[site] += 1;
        if counts[site] >= BATCH {
            super::super::QUEUE_LOCK[3][site].fetch_add(u64::from(counts[site]), std::sync::atomic::Ordering::Relaxed);
            counts[site] = 0;
        }
        n.set(counts);
    });
}

/// Whether a slot's record of a texture object the host renders to or writes
/// (a target, depth or unordered access texture: not `resource::title_fills`)
/// is queued for the pass over textures picked by index, as any texture
/// (`VICTORY_QUEUE_HOST_TEXTURES=0`: it is not; the slot leaves the queue as
/// a buffer view's would).
///
/// The pass takes such a slot and finds nothing to bring up to date: it
/// neither makes nor uploads anything for it, and takes it out
/// (`draw.rs` `heap_textures`, the first of its "nothing to bring up to
/// date"). The title writes such views into its tables' slots every frame,
/// so they are queued again and again, take the queue's lock, and stand
/// among the slots due (58,978 of 90,699 slots the pass took in 5 s of a
/// cutscene found nothing to do, coolfox-20261126-233017 18:02:23; the line
/// of 18ff932 says how many of those were such views). Off by default: the
/// slots due are fewer, so a pass reaches others sooner, the catch-up budget
/// (`VICTORY_TEXTURE_CATCHUP`, by the count due) starts less often, and a
/// bake's pass is asked less often (the queue's write count).
pub(crate) fn queue_host_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_HOST_TEXTURES").is_none_or(|v| v != "0"))
}

/// Records of textures the host writes left out of the queue
/// ([`queue_host_textures`]) since the start, counted by each thread in
/// batches.
pub(crate) static HOST_TEXTURES_LEFT_OUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn host_texture_left_out() {
    const BATCH: u32 = 64;
    thread_local! {
        static N: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    N.with(|n| {
        let now = n.get() + 1;
        if now >= BATCH {
            HOST_TEXTURES_LEFT_OUT.fetch_add(u64::from(now), std::sync::atomic::Ordering::Relaxed);
            n.set(0);
        } else {
            n.set(now);
        }
    });
}

/// Whether the recording threads' writes of the texture queue
/// ([`HostHeap::queue_texture`]) that find its lock taken are left in a list
/// ([`Deferred`]) for the next thread to take it, instead of waiting for it
/// (`VICTORY_QUEUE_DEFER=1`; off: they wait, as before). The pass over the
/// slots due holds the lock 1-5 ms at a time (`due_and_census`), and every
/// descriptor copy of five recording threads noted its slot behind it.
/// Not measured in the game yet.
fn queue_defer() -> bool {
    crate::asked_for!("VICTORY_QUEUE_DEFER")
}

/// Since the start: writes left in the list, ops applied from it by the
/// thread that held the lock, and the times a thread took a non-empty list
/// (`VICTORY_QUEUE_DEFER=1`).
pub(crate) static DEFERRED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// What a write of title slot `index` asks of the queue of textures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QueueOp {
    /// [`TextureQueue::written`].
    Written { index: u32, frame: u64, due: u64, seen: bool },
    /// [`TextureQueue::remove`].
    Remove { index: u32 },
}

/// The ops that did not get the queue's lock, in the order they were asked
/// (one list under a lock of its own, held for a push or a take only: the
/// order of the list is the ticket, so no two ops of one slot swap places).
/// Whoever holds the queue's lock applies the list before anything else
/// ([`Deferred::drain_into`]), so every reader under the lock sees the queue
/// as if each op had been applied when it was asked. What reads the queue's
/// marks without the lock ([`QueueMarks`]) may see a slot as it was before
/// the list was applied, so [`HostHeap::queued`] answers `None` (ask the
/// queue) and [`HostHeap::queue_texture`] trusts neither marks nor bits
/// while the list is not empty or being applied (`draining`). The bits read
/// lock-free elsewhere can still lag: at worst a slot stays queued that a
/// draw had read (one more upload look, no wrong picture).
#[derive(Default)]
pub(super) struct Deferred {
    ops: Mutex<Vec<QueueOp>>,
    /// `ops.len()`, readable without its lock.
    len: std::sync::atomic::AtomicUsize,
    /// A taken list is being applied (set before `len` is cleared, cleared
    /// after the last op is applied; only the holder of the queue's lock
    /// writes it): until then the marks still lag the queue.
    draining: std::sync::atomic::AtomicBool,
}

impl Deferred {
    pub(super) fn pending(&self) -> bool {
        self.len.load(std::sync::atomic::Ordering::Acquire) != 0 || self.draining.load(std::sync::atomic::Ordering::Acquire)
    }

    fn push(&self, op: QueueOp) {
        let mut ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        ops.push(op);
        self.len.store(ops.len(), std::sync::atomic::Ordering::Release);
    }

    /// Under the queue's lock: applies the list in order.
    pub(super) fn drain_into(&self, queue: &mut TextureQueue) {
        if !self.pending() {
            return;
        }
        let ops = {
            let mut ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
            self.draining.store(true, std::sync::atomic::Ordering::Release);
            self.len.store(0, std::sync::atomic::Ordering::Release);
            std::mem::take(&mut *ops)
        };
        if ops.is_empty() {
            self.draining.store(false, std::sync::atomic::Ordering::Release);
            return;
        }
        DEFERRED[1].fetch_add(ops.len() as u64, std::sync::atomic::Ordering::Relaxed);
        DEFERRED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for op in ops {
            queue.apply(op);
        }
        self.draining.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Applies `op` to `queue` if its lock is free (after the list of ops that
/// were left), else leaves it in `deferred`; a lock freed meanwhile takes
/// the list at once. The guard, when the lock was taken for `op`.
pub(super) fn lock_or_defer<'a>(
    queue: &'a Mutex<TextureQueue>,
    deferred: &Deferred,
    op: QueueOp,
) -> Option<std::sync::MutexGuard<'a, TextureQueue>> {
    use std::sync::TryLockError::{Poisoned, WouldBlock};
    let mut q = match queue.try_lock() {
        Ok(q) => q,
        Err(Poisoned(e)) => e.into_inner(),
        Err(WouldBlock) => {
            deferred.push(op);
            DEFERRED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // The holder may have drained just before the push.
            match queue.try_lock() {
                Ok(mut q) => deferred.drain_into(&mut q),
                Err(Poisoned(e)) => deferred.drain_into(&mut e.into_inner()),
                Err(WouldBlock) => {}
            }
            return None;
        }
    };
    deferred.drain_into(&mut q);
    q.apply(op);
    Some(q)
}

/// The queue of title slots whose texture view waits to be brought up to
/// date for shaders that pick textures by index: which are due, and in
/// which order (no host heap needed, so it is tested without one).
#[derive(Default)]
pub(crate) struct TextureQueue {
    pub(super) slots: std::collections::BTreeMap<u32, Waiting>,
    /// The slots in `slots`, as bits that are read without the queue's
    /// lock ([`HostHeap::note_fast`]); changed under it, with `slots`.
    pub(super) bits: std::sync::Arc<Slots>,
    pub(super) writes: u64,
    /// Slots held back because the card had no room for the host copy
    /// they need ([`TextureQueue::hold`]), each with the write it was
    /// held as.
    pub(super) held: std::collections::BTreeMap<u32, u64>,
    /// What `slots` holds, for reading without the lock (the host heap
    /// keeps the same; none in tests made without a heap).
    pub(super) marks: std::sync::Arc<QueueMarks>,
}

impl TextureQueue {
    /// Slot `index` holds `waiting` now (in the bits and the marks too).
    fn put(&mut self, index: u32, waiting: Waiting) {
        self.bits.put(index);
        self.marks.set(index, waiting.write);
        self.slots.insert(index, waiting);
    }

    /// Slot `index` leaves the queue; whether it was there.
    pub(super) fn take_out(&mut self, index: u32) -> bool {
        self.bits.remove(index);
        let was = self.slots.remove(&index).is_some();
        if was {
            self.marks.set(index, 0);
        }
        was
    }

    /// A texture view was written into slot `index` in `frame`, due from
    /// frame `due`. `seen`: it was not written, a draw or the pass made
    /// the host slot from a view the queue may hold already, which then
    /// stays as it is.
    pub(super) fn written(&mut self, index: u32, frame: u64, due: u64, seen: bool) {
        if seen && self.slots.contains_key(&index) {
            return;
        }
        self.writes += 1;
        let write = self.writes;
        self.put(index, Waiting { due, written: frame, write, looks: 0, mapped: 0, checked: (0, 0, 0, 0, 0) });
    }

    pub(super) fn remove(&mut self, index: u32) {
        self.take_out(index);
    }

    /// `op`, as a thread that held the lock would have made it.
    fn apply(&mut self, op: QueueOp) {
        match op {
            QueueOp::Written { index, frame, due, seen } => self.written(index, frame, due, seen),
            QueueOp::Remove { index } => self.remove(index),
        }
    }

    /// Up to `max` slots due at `frame`, each with its write number, in
    /// the order to serve them:
    /// - first the ones looked at before (their memory was not mapped, or
    ///   only part of it): the look is a query, and memory that has
    ///   arrived since is what the title streamed in last;
    /// - then the others, the newest write first and the oldest next, in
    ///   turns: slot order served the low slots of a backlog of
    ///   25,000-40,000 while the textures of the shot on screen waited
    ///   (run 52: 98% of the drawn pixels had no colour texture in the
    ///   first 3D frames).
    #[cfg(test)]
    pub(super) fn due(&self, frame: u64, max: usize) -> Vec<(u32, u64)> {
        let (due, _) = self.due_and_census(frame);
        due.order(max)
    }

    /// [`TextureQueue::due`]'s slots, not in order yet, and
    /// [`TextureQueue::census`], in one look at every slot: what the queue's
    /// lock is held for. The order is made after it is let go
    /// ([`Due::order`]). Ordered under the lock, the queue of some 40,000
    /// slots in the first gameplay area kept it 1-5 ms a pass, and the
    /// title's recording threads, whose every descriptor copy notes its slot
    /// here, waited that long behind it (run timeline, 2026-11-26).
    pub(super) fn due_and_census(&self, frame: u64) -> (Due, [u64; 6]) {
        let mut due = Due::default();
        let mut c = [self.slots.len() as u64, 0, 0, 0, 0, 0];
        for (&index, w) in &self.slots {
            let again = w.checked.2 != 0;
            if w.mapped > 0 {
                c[3] += 1;
            } else if again {
                c[5] += 1;
            } else if w.looks > 0 {
                c[2] += 1;
            }
            if w.due <= frame {
                c[1] += 1;
                if !again {
                    c[4] = c[4].max(frame.saturating_sub(w.written));
                }
                if w.looks > 0 || w.mapped > 0 {
                    // (Only these can wait for a look again: `recheck`
                    // leaves a look, `partly` some bytes mapped.)
                    due.again.push((w.written, index, w.write, Some(w.checked).filter(|c| c.2 != 0)));
                } else {
                    due.fresh.push((w.written, index, w.write));
                }
            }
        }
        (due, c)
    }
}

/// What [`TextureQueue::recheck`] noted of a slot uploaded whole: where its
/// memory is (address, bytes), its fingerprint, the looks that found it
/// unchanged, the frame of the upload.
pub(crate) type Checked = (u64, u64, u64, u8, u64);

/// What the pass over textures picked by index found of a slot it took, as
/// told to the queue ([`HostHeap::texture_slots_told`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Told {
    /// Up to date ([`HostHeap::texture_slot_done`]): due again from frame
    /// `.0` with `.1` bytes of its memory there, or not until written.
    Done(Option<(u64, u64)>),
    /// Uploaded whole, looked at again ([`HostHeap::texture_slot_recheck`]):
    /// from frame, memory (address, bytes), fingerprint, looks, upload frame.
    Recheck(u64, (u64, u64), u64, u8, u64),
    /// Nothing to upload now ([`HostHeap::texture_slot_later`]): frame, most.
    Later(u64, u64),
    /// No room on the card ([`HostHeap::texture_slot_held`]): until frame.
    Held(u64),
}

/// The slots due, taken from the queue ([`TextureQueue::due_and_census`]):
/// (frame written, slot, write number) of those looked at before, with what
/// [`TextureQueue::checked`] says of them, and of the others.
#[derive(Default)]
pub(super) struct Due {
    again: Vec<(u64, u32, u64, Option<Checked>)>,
    fresh: Vec<(u64, u32, u64)>,
}

impl Due {
    /// Up to `max` of them, in the order [`TextureQueue::due`] serves them.
    #[cfg(test)]
    fn order(self, max: usize) -> Vec<(u32, u64)> {
        self.ordered(max).0
    }

    /// [`Due::order`], and beside it what [`TextureQueue::checked`] said of
    /// each when they were taken.
    #[cfg(test)]
    pub(super) fn ordered(self, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
        self.ordered_by(max, false)
    }

    /// [`Due::ordered`]; with `first` (`VICTORY_TEXTURE_FIRST_UPLOAD`) in
    /// three bands instead: the slots never looked at, then those looked
    /// at that were not uploaded whole (memory not there, or only in part),
    /// and last the looks again at slots uploaded whole (`known` is
    /// `Some`). Each band keeps its own order (newest write first, and for
    /// the never looked at the oldest in turns), so a pass that stops at
    /// its time cuts the looks again first: a slot with nothing yet shows
    /// the neutral texture until it is served, and a look again at one that
    /// shows its texture only keeps it up to date.
    pub(super) fn ordered_by(self, max: usize, first: bool) -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
        let Due { mut again, mut fresh } = self;
        // By the number of the write, counted over the run.
        again.sort_unstable_by_key(|a| std::cmp::Reverse(a.2));
        fresh.sort_unstable_by_key(|a| std::cmp::Reverse(a.2));
        if first {
            // (A stable partition: `again` stays sorted in both parts.)
            let (looks, partly): (Vec<_>, Vec<_>) = again.into_iter().partition(|a| a.3.is_some());
            let mut order: Vec<(u32, u64)> = Vec::new();
            let (mut new, mut old) = (0, fresh.len());
            while new < old && order.len() < max {
                order.push((fresh[new].1, fresh[new].2));
                new += 1;
                if new < old && order.len() < max {
                    old -= 1;
                    order.push((fresh[old].1, fresh[old].2));
                }
            }
            let mut known: Vec<Option<Checked>> = vec![None; order.len()];
            for a in partly.iter().chain(&looks) {
                if order.len() >= max {
                    break;
                }
                order.push((a.1, a.2));
                known.push(a.3);
            }
            return (order, known);
        }
        let mut order: Vec<(u32, u64)> = again.iter().map(|&(_, index, write, _)| (index, write)).collect();
        let mut known: Vec<Option<Checked>> = again.iter().map(|a| a.3).collect();
        let (mut new, mut old) = (0, fresh.len());
        while new < old && order.len() < max {
            order.push((fresh[new].1, fresh[new].2));
            new += 1;
            if new < old && order.len() < max {
                old -= 1;
                order.push((fresh[old].1, fresh[old].2));
            }
        }
        order.truncate(max);
        known.resize(order.len(), None);
        (order, known)
    }
}

impl TextureQueue {
    /// The entry of `index` if it is still the write the pass was handed.
    fn same(&mut self, index: u32, write: u64) -> Option<&mut Waiting> {
        self.slots.get_mut(&index).filter(|w| w.write == write)
    }

    /// Slot `index` is up to date: out of the queue until written again.
    pub(super) fn done(&mut self, index: u32, write: u64) {
        if self.same(index, write).is_some() {
            self.take_out(index);
        }
    }

    /// A terminal receipt needs the old entry for its served counters and
    /// then removes that same write. Under the queue lock one occupied
    /// entry suffices for both, instead of get, get_mut and remove.
    pub(super) fn served_done(&mut self, index: u32, write: u64, frame: u64, entry: bool) {
        if !entry {
            self.note_served(index, write, frame);
            self.done(index, write);
            return;
        }
        if let std::collections::btree_map::Entry::Occupied(held) = self.slots.entry(index)
            && held.get().write == write
        {
            Self::note_waiting_served(held.get(), frame);
            // The same publication order as take_out: bit, slot, mark.
            self.bits.remove(index);
            held.remove();
            self.marks.set(index, 0);
        }
    }

    /// Nothing to upload at slot `index` now: looked at again after 1, 2,
    /// 4, ... frames, at most `most`.
    pub(super) fn later(&mut self, index: u32, write: u64, frame: u64, most: u64) {
        if let Some(w) = self.same(index, write) {
            w.due = frame + (1u64 << w.looks.min(16)).min(most.max(1));
            w.looks = w.looks.saturating_add(1);
        }
    }

    /// The card has no room for the host copy slot `index` needs: it is
    /// not handed out again before frame `due`, or before the card has
    /// room again ([`TextureQueue::room`]). Nothing else of it changes: it
    /// is not a slot "waiting for its memory", and when it is due it has
    /// its old place among the slots never looked at. (It stayed due, so
    /// every pass on a full card looked at the same few hundred slots
    /// again and stopped there, and the slots behind them were never
    /// reached: the ones whose host copy exists and only wants bringing up
    /// to date, and the ones whose memory went, which is what lets host
    /// copies go and makes room.)
    pub(super) fn hold(&mut self, index: u32, write: u64, due: u64) {
        if let Some(w) = self.same(index, write) {
            w.due = w.due.max(due);
            self.held.insert(index, write);
        }
    }

    /// The card has room again at `frame`: the slots held back for lack of
    /// it are due now, as if they had never been held. Returns how many.
    pub(super) fn room(&mut self, frame: u64) -> usize {
        let held = std::mem::take(&mut self.held);
        let mut back = 0;
        for (index, write) in held {
            if let Some(w) = self.same(index, write) {
                w.due = w.due.min(frame);
                back += 1;
            }
        }
        back
    }

    /// Slot `index` was uploaded with `mapped` bytes of its memory there,
    /// not all of it: looked at again from frame `due`.
    pub(super) fn partly(&mut self, index: u32, write: u64, due: u64, mapped: u64) {
        if let Some(w) = self.same(index, write) {
            (w.due, w.looks, w.mapped) = (due, 0, mapped.max(1));
        }
    }

    /// Slot `index` was uploaded whole from memory `at` (address, bytes)
    /// with fingerprint `print`: looked at again from frame `due`, for a
    /// title that fills a texture's memory after it wrote the view (the
    /// `looks`-th such look; `uploaded` is the upload's frame).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn recheck(&mut self, index: u32, write: u64, due: u64, at: (u64, u64), print: u64, looks: u8, uploaded: u64) {
        if let Some(w) = self.same(index, write) {
            (w.due, w.looks, w.mapped) = (due, 1, 0);
            w.checked = (at.0, at.1, print, looks, uploaded);
        }
    }

    /// What [`TextureQueue::recheck`] noted of slot `index`, if it is
    /// waiting for such a look.
    pub(super) fn checked(&self, index: u32) -> Option<(u64, u64, u64, u8, u64)> {
        self.slots.get(&index).map(|w| w.checked).filter(|c| c.2 != 0)
    }

    /// The memory slot `index`'s texture lies in was mapped, unmapped or
    /// written in `frame`: the slot is looked at from frame `due` as one
    /// written now, whatever was known of it (a pass at work on it does
    /// not take it out).
    pub(super) fn changed(&mut self, index: u32, frame: u64, due: u64) {
        self.writes += 1;
        let write = self.writes;
        let due = self.slots.get(&index).map_or(due, |w| w.due.min(due));
        self.put(index, Waiting { due, written: frame, write, looks: 0, mapped: 0, checked: (0, 0, 0, 0, 0) });
    }

    /// Bytes of slot `index`'s memory that were mapped at its last upload
    /// (0: not uploaded, or all of it was).
    pub(super) fn mapped(&self, index: u32) -> u64 {
        self.slots.get(&index).map_or(0, |w| w.mapped)
    }

    /// For the frame line (made with the slots due, by
    /// [`TextureQueue::due_and_census`]): slots in the queue; of them due at `frame`;
    /// waiting for their memory (looked at, never uploaded); uploaded in
    /// part; the frames the oldest due one not uploaded yet has waited
    /// since its write; and the slots uploaded whole that wait for a look
    /// again ([`TextureQueue::recheck`]). (Those were counted as waiting
    /// for their memory, and their writes as the oldest: 19,023 of a
    /// cutscene's 19,277 "waiting for their memory" were such slots,
    /// coolfox-20261126-223059 17:02:04, where 1,700 looks in all had found
    /// memory not there.)
    #[cfg(test)]
    pub(super) fn census(&self, frame: u64) -> [u64; 6] {
        let mut c = [self.slots.len() as u64, 0, 0, 0, 0, 0];
        for w in self.slots.values() {
            let again = w.checked.2 != 0;
            if w.mapped > 0 {
                c[3] += 1;
            } else if again {
                c[5] += 1;
            } else if w.looks > 0 {
                c[2] += 1;
            }
            if w.due <= frame {
                c[1] += 1;
                if !again {
                    c[4] = c[4].max(frame.saturating_sub(w.written));
                }
            }
        }
        c
    }

    /// The pass serves slot `index` (as handed out with `write`) in
    /// `frame`: if it was not served before (not uploaded in part, not
    /// waiting for a look again), counted in [`SERVED`]: at its first look,
    /// by the frames it was due and not taken; after looks that found its
    /// memory not there, by the frames since its write.
    fn note_served(&self, index: u32, write: u64, frame: u64) {
        let Some(w) = self.slots.get(&index).filter(|w| w.write == write) else {
            return;
        };
        Self::note_waiting_served(w, frame);
    }

    fn note_waiting_served(w: &Waiting, frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        if w.mapped > 0 || w.checked.2 != 0 {
            return;
        }
        let (which, frames) = if w.looks == 0 {
            (0, frame.saturating_sub(w.due.max(w.written)))
        } else {
            (3, frame.saturating_sub(w.written))
        };
        SERVED[which].fetch_add(1, Relaxed);
        SERVED[which + 1].fetch_add(frames, Relaxed);
        SERVED[which + 2].fetch_max(frames, Relaxed);
    }
}

/// `VICTORY_QUEUE_FINISH_ENTRY=1`: use a single tree lookup for a terminal
/// receipt, without changing when a slot is served, or the write that may
/// be removed. M1 had 47,674 host-written texture slots with nothing to
/// update in the last five-second window; all take this terminal path.
fn finish_entry() -> bool {
    crate::asked_for!("VICTORY_QUEUE_FINISH_ENTRY")
}

/// Slots of textures picked by index the pass served for the first time,
/// since the last 5-second line: at their first look, with the frames they
/// had been due before the pass took them (in all, and the most); after
/// looks that found their memory not there, with the frames since their
/// write (in all, and the most). ([`TextureQueue::note_served`].)
pub(crate) static SERVED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The queue of textures picked by index, locked by place `site`
/// (`super::super::queue_site`): for the places that hold it for many slots at a
/// time, how long it was held is counted when it is let go.
pub(super) struct QueueGuard<'a> {
    queue: std::sync::MutexGuard<'a, TextureQueue>,
    held: Option<(usize, std::time::Instant)>,
}

impl std::ops::Deref for QueueGuard<'_> {
    type Target = TextureQueue;
    fn deref(&self) -> &TextureQueue {
        &self.queue
    }
}

impl std::ops::DerefMut for QueueGuard<'_> {
    fn deref_mut(&mut self) -> &mut TextureQueue {
        &mut self.queue
    }
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        if let Some((site, since)) = self.held {
            super::super::QUEUE_LOCK[2][site].fetch_add(since.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl HostHeap {
    /// The queue of textures picked by index, locked by place `site`
    /// (`super::super::queue_site`); the lock taken, a wait for it, and how long
    /// the places that hold it for many slots held it are counted
    /// (`super::super::LOCK_WAITS`, `super::super::QUEUE_LOCK`).
    pub(super) fn queue(&self, site: usize) -> QueueGuard<'_> {
        use super::super::queue_site::{DUE, MADE_DUE, STALE};
        use std::sync::atomic::Ordering::Relaxed;
        let queue = match self.textures.try_lock() {
            Ok(queue) => queue,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let queue = self.textures.lock().unwrap_or_else(|e| e.into_inner());
                super::super::QUEUE_LOCK[1][site].fetch_add(super::super::waited(0, started), Relaxed);
                queue
            }
        };
        let mut queue = queue;
        // Whatever the switch says now: a list left while it was on is
        // applied before anything newer (one atomic load when empty).
        self.deferred.drain_into(&mut queue);
        super::super::QUEUE_LOCK[0][site].fetch_add(1, Relaxed);
        let held = matches!(site, DUE | MADE_DUE | STALE).then(|| (site, std::time::Instant::now()));
        QueueGuard { queue, held }
    }

    /// Whether the queue holds title slot `index`, by its marks
    /// ([`QueueMarks`]), without its lock; `None`: ask the queue (the marks
    /// are not used, or do not reach the slot).
    pub(super) fn queued(&self, index: u32) -> Option<bool> {
        // Ops waiting in the list (or being applied from it) are not in the
        // marks yet: ask the queue.
        if !queue_marks() || self.deferred.pending() {
            return None;
        }
        self.marks.get(index).map(|write| write != 0)
    }

    /// Up to `max` title slots whose texture view is due at `frame`, each
    /// with its write number, in the order to serve them
    /// ([`TextureQueue::due`]), and the queue's counts
    /// ([`TextureQueue::census`]).
    #[cfg(test)]
    pub(crate) fn texture_slots_due(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, [u64; 6]) {
        let (due, census) = self.queue(super::super::queue_site::DUE).due_and_census(frame);
        (if max == 0 { Vec::new() } else { due.order(max) }, census)
    }

    /// Up to `max` title slots whose texture view is due at `frame`, each
    /// with its write number, in the order to serve them
    /// ([`TextureQueue::due`]); beside each slot what
    /// [`TextureQueue::checked`] said of it then, read in the same take of
    /// the lock (the pass asked it slot by slot, under the lock each time);
    /// and the queue's counts ([`TextureQueue::census`]).
    pub(crate) fn texture_slots_due_known(
        &self,
        frame: u64,
        max: usize,
        first_uploads_first: bool,
    ) -> (Vec<(u32, u64)>, Vec<Option<Checked>>, [u64; 6]) {
        let (due, census) = self.queue(super::super::queue_site::DUE).due_and_census(frame);
        let (order, known) =
            if max == 0 { (Vec::new(), Vec::new()) } else { due.ordered_by(max, first_uploads_first) };
        (order, known, census)
    }

    /// The write of the entry the queue holds for title slot `index`, by its
    /// marks (0: none; [`QueueMarks`]); `None`: not known so (ask the queue).
    pub(crate) fn texture_slot_write(&self, index: u32) -> Option<u64> {
        if !queue_marks() {
            return None;
        }
        self.marks.get(index)
    }

    /// What the pass found of slots it took, each with the write it was
    /// handed and the frame it was found in, told under one take of the
    /// lock, as [`HostHeap::texture_slot_done`], `_recheck`, `_later` and
    /// `_held` tell it one at a time. Leaves `told` empty.
    pub(crate) fn texture_slots_told(&self, told: &mut Vec<(u32, u64, u64, Told)>) {
        if told.is_empty() {
            return;
        }
        let entry = finish_entry();
        let mut textures = self.queue(super::super::queue_site::TELL);
        for (index, write, frame, what) in told.drain(..) {
            match what {
                Told::Done(None) => textures.served_done(index, write, frame, entry),
                Told::Done(Some((due, mapped))) => {
                    textures.note_served(index, write, frame);
                    textures.partly(index, write, due, mapped);
                }
                Told::Recheck(due, at, print, looks, uploaded) => {
                    textures.note_served(index, write, frame);
                    textures.recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(at, most) => textures.later(index, write, at, most),
                Told::Held(due) => textures.hold(index, write, due),
            }
        }
    }

    /// A number that changes when a slot is written or made due anew, and
    /// whether memory was noted since a pass last took the notes.
    pub(crate) fn texture_news(&self) -> (u64, bool) {
        let writes = self.queue(super::super::queue_site::OTHER).writes;
        let noted = |ranges: &Mutex<Vec<(u64, u64)>>| !ranges.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        (writes, noted(&REMAPPED) || noted(&PAGE_WRITTEN) || noted(&BAKE_PAGE_WRITTEN))
    }

    /// Every title slot of the queue that is due at `frame`, and whether
    /// it was uploaded before (in part, or whole and waiting for another
    /// look): for the card accounting line
    /// (`crate::resource::card_accounting`).
    pub(crate) fn texture_slots_all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        let textures = self.queue(super::super::queue_site::OTHER);
        textures
            .slots
            .iter()
            .filter(|(_, w)| w.due <= frame)
            .map(|(&index, w)| (index, w.mapped > 0 || w.checked.2 != 0))
            .collect()
    }

    /// The texture view of title slot `index` (as handed out with `write`)
    /// was brought up to date: due again from frame `again` (uploaded with
    /// that many bytes of its memory there, not all), or not until the
    /// slot is written again.
    pub(crate) fn texture_slot_done(&self, index: u32, write: u64, again: Option<(u64, u64)>) {
        let entry = finish_entry();
        let mut textures = self.queue(super::super::queue_site::TELL);
        let served = crate::frame::current();
        match again {
            Some((frame, mapped)) => {
                textures.note_served(index, write, served);
                textures.partly(index, write, frame, mapped);
            }
            None => textures.served_done(index, write, served, entry),
        }
    }

    /// Title slot `index` was uploaded whole: see [`TextureQueue::recheck`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn texture_slot_recheck(
        &self,
        index: u32,
        write: u64,
        due: u64,
        at: (u64, u64),
        print: u64,
        looks: u8,
        uploaded: u64,
    ) {
        let mut textures = self.queue(super::super::queue_site::TELL);
        textures.note_served(index, write, crate::frame::current());
        textures.recheck(index, write, due, at, print, looks, uploaded);
    }

    /// See [`TextureQueue::checked`].
    pub(crate) fn texture_slot_checked(&self, index: u32) -> Option<(u64, u64, u64, u8, u64)> {
        self.queue(super::super::queue_site::TELL).checked(index)
    }

    /// Nothing to upload at title slot `index` now (its memory is not
    /// mapped, or no more of it than before): looked at again after 1, 2,
    /// 4, ... frames, at most `most`.
    pub(crate) fn texture_slot_later(&self, index: u32, write: u64, frame: u64, most: u64) {
        let mut textures = self.queue(super::super::queue_site::TELL);
        textures.later(index, write, frame, most);
    }

    /// See [`TextureQueue::hold`].
    pub(crate) fn texture_slot_held(&self, index: u32, write: u64, due: u64) {
        self.queue(super::super::queue_site::TELL).hold(index, write, due);
    }

    /// See [`TextureQueue::room`].
    pub(crate) fn texture_slots_room(&self, frame: u64) -> usize {
        self.queue(super::super::queue_site::MADE_DUE).room(frame)
    }

    /// Bytes of title slot `index`'s memory that were mapped when it was
    /// last uploaded in part (0: not uploaded, or whole).
    pub(crate) fn texture_slot_mapped(&self, index: u32) -> u64 {
        self.queue(super::super::queue_site::TELL).mapped(index)
    }

    /// Title slot `index` is a table's ([`HostHeap::tabled`]). `read`: a
    /// draw read it through the table and brought what it views up to
    /// date, so the slot leaves the queue of textures picked by index; the
    /// caller makes the host slot in place ([`HostHeap::mirror`]), as the
    /// pass would have, for a shader that picks it by index all the same.
    pub(crate) fn texture_slot_tabled(&self, index: u32, read: bool) {
        self.tabled_in(index, read, crate::frame::current());
    }

    /// [`HostHeap::texture_slot_tabled`] in frame `frame`.
    pub(super) fn tabled_in(&self, index: u32, read: bool, frame: u64) {
        self.tabled_in_as(index, read, frame, tabled_reread());
    }

    /// [`HostHeap::tabled_in`], with [`tabled_reread`] as `reread` says.
    pub(super) fn tabled_in_as(&self, index: u32, read: bool, frame: u64, reread: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(stamp) = self.tabled.get(index as usize) else {
            return;
        };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        let old = stamp.load(Relaxed);
        if !read {
            if old & !TABLED_READ != now {
                stamp.store(now, Relaxed);
            }
            return;
        }
        // Once per slot and frame: tables are read by every draw.
        if old != now | TABLED_READ {
            stamp.store(now | TABLED_READ, Relaxed);
            if tabled_out() {
                let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
                self.deferred.drain_into(&mut textures);
                if textures.take_out(index) {
                    TABLED_WRITES[1].fetch_add(1, Relaxed);
                }
            }
        } else if tabled_out() && reread && self.queued(index) == Some(true) {
            // Read again in the frame of its first read, and queued since
            // that read (the title wrote it again, due `TABLED_GRACE` frames
            // on): this draw brought it up to date too. Asked by the marks
            // alone (without them, every read would take the lock).
            let mut textures = self.queue(super::super::queue_site::TABLE);
            if textures.take_out(index) {
                TABLED_WRITES[1].fetch_add(1, Relaxed);
                TABLED_WRITES[2].fetch_add(1, Relaxed);
            }
        }
    }

    /// Whether title slot `index` is in the queue of textures picked by
    /// index, by its marks ([`QueueMarks`]; false if they are not used).
    pub(crate) fn texture_slot_queued(&self, index: u32) -> bool {
        self.queued(index) == Some(true)
    }

    /// Whether title slot `index` was a table's within the last
    /// [`TABLED_FRAMES`] frames before `frame` (never, if such slots are
    /// to be queued as any other).
    pub(super) fn tabled_lately(&self, index: u32, frame: u64) -> bool {
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        tabled_out() && stamp != 0 && u64::from(now.wrapping_sub(stamp)) <= TABLED_FRAMES
    }

    /// What `tabled` holds for title slot `index`; 0: never a table's.
    pub(super) fn tabled_stamp(&self, index: u32) -> u32 {
        self.tabled
            .get(index as usize)
            .map_or(0, |s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The queue's part of a write of title slot `index` in `frame`:
    /// `texture`, whether it now holds a view of a texture the title may
    /// fill; `seen` as for [`HostHeap::note_buffer`].
    pub(super) fn queue_texture(&self, index: u32, texture: bool, seen: bool, frame: u64) {
        // Not a texture view, and not in the queue: nothing to take out, and
        // no need for the queue's lock (every thread that writes or makes a
        // slot comes by it).
        // `VICTORY_QUEUE_DEFER=1`: with writes waiting in the list, the bits
        // and marks lag the queue, so they decide nothing here.
        let defer = queue_defer();
        // Also with the switch off now: a list left while it was on.
        let lagging = self.deferred.pending();
        if !texture && note_fast() && !lagging && !self.queued.has(index) {
            return;
        }
        let stamp = if tabled_out() { self.tabled_stamp(index) } else { 0 };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        // A table's slot lately: the draw that reads it uploads its
        // texture, so its write waits for that draw.
        let lately = stamp != 0 && u64::from(now.wrapping_sub(stamp & !TABLED_READ)) <= TABLED_FRAMES;
        // Made now by a draw of this frame that read it through a table:
        // up to date.
        let read_now = seen && stamp == now | TABLED_READ;
        let keeps = texture && !read_now;
        // Nothing changes when a slot made (not written) is one the queue
        // holds: it stays as it is (`TextureQueue::written`); or when the
        // slot is to leave a queue that does not hold it. (A write always
        // changes the queue.)
        let unchanged_if_queued = match (keeps, seen) {
            (true, true) => Some(true),
            (true, false) => None,
            (false, _) => Some(false),
        };
        if !lagging && unchanged_if_queued.is_some() && self.queued(index) == unchanged_if_queued {
            not_taken(super::super::queue_site::WRITE);
            return;
        }
        if defer {
            // The try-lock, or the list: this thread never waits for the
            // pass that holds the lock for milliseconds.
            let op = if keeps {
                let due = if lately && !seen {
                    TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    frame + TABLED_GRACE
                } else {
                    0
                };
                QueueOp::Written { index, frame, due, seen }
            } else {
                QueueOp::Remove { index }
            };
            if lock_or_defer(&self.textures, &self.deferred, op).is_some() {
                super::super::QUEUE_LOCK[0][super::super::queue_site::WRITE].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        }
        let mut textures = crate::slowmake::timed(crate::slowmake::TEXTURES_LOCK, || self.queue(super::super::queue_site::WRITE));
        if keeps {
            let due = if lately && !seen {
                TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                frame + TABLED_GRACE
            } else {
                0
            };
            textures.written(index, frame, due, seen);
        } else {
            textures.remove(index);
        }
    }

    /// Title slot `index` lies in a table a draw reads or had made afresh:
    /// what it holds is the draw's to make ([`HostHeap::copied_tabled`]).
    pub(crate) fn slot_tabled(&self, index: u32) {
        self.tabled_in(index, false, crate::frame::current());
    }
}
