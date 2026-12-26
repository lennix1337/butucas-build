//! The copy queue of the pieces' bytes (`crate::pieces`, `VICTORY_PIECES`), ported from the fork CNF-Larp by
//! recklessfish, and what the reserved buffers' mappings need of the graphics queue (`crate::sparse::Sends`).
//!
//! Ahead of a submission, under the submission lock: the reserved buffers' mappings go to the graphics queue, a
//! fence of ours is signalled behind them, the copy queue waits for it and copies the waiting bytes from upload
//! memory into the buffers on the card, and its own fence is signalled behind them. The value is carried with the
//! submission, whose queues wait for it before its lists ([`behind`]). Taken with the submission, not read where
//! the lists are sent: a later value's mappings may be queued behind a wait this submission has to pass first.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{FINISHED, Host, async_compute, fail};

struct List {
    /// The submission it went ahead of.
    number: u64,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
}

struct Queue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// Signalled on the graphics queue behind the buffers' mappings.
    tiles: ID3D12Fence,
    tiles_waited: u64,
    lists: Vec<List>,
}

// SAFETY: free-threaded D3D12 objects, used under the lock.
unsafe impl Send for Queue {}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);
/// The fences, for the waits (set with the queue).
static FENCE: std::sync::OnceLock<Fences> = std::sync::OnceLock::new();
/// The last value signalled on the copy queue's fence, and on the mappings' fence.
static SENT: AtomicU64 = AtomicU64::new(0);
static TILES_SENT: AtomicU64 = AtomicU64::new(0);

/// Opt-in CPU-wall census of the pieces copy queue. The normal path does no
/// timing, allocations, logging or profile locking. `frame::current()` names
/// the most recently *begun* title frame, not a displayed Present; submission
/// and fence values are also logged for exact cross-thread joins.
fn profile_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIECES_QUEUE_PROFILE").is_some_and(|v| v == "1"))
}

/// Timing only: none of these values are GPU execution time or fence latency.
/// The wait/signal timings measure the host API's enqueue call, not completion.
struct CopyProfile {
    began: Instant,
    last: Instant,
    frame: u64,
    submission: u64,
    copy_fence: u64,
    tiles_fence_waited: u64,
    copies: u64,
    bytes: u64,
    recorded: u64,
    recorded_bytes: u64,
    runs: u64,
    /// The shortcut did not apply. For valid CopyUp inputs this means an
    /// overlapping destination; zero/overflowing ranges also take fallback.
    overlap_fallback: bool,
    tile_waits: u64,
    failed_runs: u64,
    queue_unavailable: bool,
    take_us: u64,
    sparse_us: u64,
    queue_lock_init_us: u64,
    tile_wait_enqueue_us: u64,
    planning_us: u64,
    record_execute_enqueue_us: u64,
    signal_enqueue_us: u64,
    retire_us: u64,
}

impl CopyProfile {
    fn new(submission: u64) -> Self {
        let began = Instant::now();
        Self {
            began,
            last: began,
            frame: crate::frame::current(),
            submission,
            copy_fence: 0,
            tiles_fence_waited: 0,
            copies: 0,
            bytes: 0,
            recorded: 0,
            recorded_bytes: 0,
            runs: 0,
            overlap_fallback: false,
            tile_waits: 0,
            failed_runs: 0,
            queue_unavailable: false,
            take_us: 0,
            sparse_us: 0,
            queue_lock_init_us: 0,
            tile_wait_enqueue_us: 0,
            planning_us: 0,
            record_execute_enqueue_us: 0,
            signal_enqueue_us: 0,
            retire_us: 0,
        }
    }

    fn lap(&mut self) -> u64 {
        let now = Instant::now();
        let us = now.duration_since(self.last).as_micros() as u64;
        self.last = now;
        us
    }
}

/// The frame is attributed at the beginning of each submission, not at its
/// completion. One frame may contain several submissions, including zero-copy
/// submissions. A submission that straddles a frame boundary is still counted
/// once, under its starting frame; its end frame is visible in the detailed line.
#[derive(Default)]
struct FrameProfile {
    frame: u64,
    first_submission: u64,
    last_submission: u64,
    submissions: u64,
    with_copies: u64,
    copies: u64,
    bytes: u64,
    recorded: u64,
    recorded_bytes: u64,
    runs: u64,
    overlap_fallbacks: u64,
    tile_waits: u64,
    failed_runs: u64,
    queue_unavailable: u64,
    take_us: u64,
    sparse_us: u64,
    queue_lock_init_us: u64,
    tile_wait_enqueue_us: u64,
    planning_us: u64,
    record_execute_enqueue_us: u64,
    signal_enqueue_us: u64,
    retire_us: u64,
    send_wall_us: u64,
}

impl FrameProfile {
    fn from_first(p: &CopyProfile, wall_us: u64) -> Self {
        let mut frame = Self {
            frame: p.frame,
            first_submission: p.submission,
            ..Self::default()
        };
        frame.add(p, wall_us);
        frame
    }

    fn add(&mut self, p: &CopyProfile, wall_us: u64) {
        debug_assert_eq!(self.frame, p.frame);
        self.last_submission = p.submission;
        self.submissions += 1;
        self.with_copies += u64::from(p.copies > 0);
        self.copies += p.copies;
        self.bytes += p.bytes;
        self.recorded += p.recorded;
        self.recorded_bytes += p.recorded_bytes;
        self.runs += p.runs;
        self.overlap_fallbacks += u64::from(p.overlap_fallback);
        self.tile_waits += p.tile_waits;
        self.failed_runs += p.failed_runs;
        self.queue_unavailable += u64::from(p.queue_unavailable);
        self.take_us += p.take_us;
        self.sparse_us += p.sparse_us;
        self.queue_lock_init_us += p.queue_lock_init_us;
        self.tile_wait_enqueue_us += p.tile_wait_enqueue_us;
        self.planning_us += p.planning_us;
        self.record_execute_enqueue_us += p.record_execute_enqueue_us;
        self.signal_enqueue_us += p.signal_enqueue_us;
        self.retire_us += p.retire_us;
        self.send_wall_us += wall_us;
    }

    fn log(self) {
        tracing::info!(
            target: "victory_gpu::host::pieces_queue",
            frame = self.frame,
            first_submission = self.first_submission,
            last_submission = self.last_submission,
            submissions = self.submissions,
            with_copies = self.with_copies,
            copies = self.copies,
            bytes = self.bytes,
            recorded_copies = self.recorded,
            recorded_bytes = self.recorded_bytes,
            runs = self.runs,
            overlap_fallbacks = self.overlap_fallbacks,
            tile_waits = self.tile_waits,
            failed_runs = self.failed_runs,
            queue_unavailable = self.queue_unavailable,
            take_us = self.take_us,
            sparse_send_us = self.sparse_us,
            queue_lock_init_us = self.queue_lock_init_us,
            tile_wait_enqueue_us = self.tile_wait_enqueue_us,
            planning_us = self.planning_us,
            record_execute_enqueue_us = self.record_execute_enqueue_us,
            signal_enqueue_us = self.signal_enqueue_us,
            retire_us = self.retire_us,
            send_wall_us = self.send_wall_us,
            "pieces copy queue per-frame CPU census (begun-frame attribution; not GPU time)"
        );
    }
}

static PROFILE_FRAMES: Mutex<Option<FrameProfile>> = Mutex::new(None);

impl Drop for CopyProfile {
    fn drop(&mut self) {
        let wall_us = self.began.elapsed().as_micros() as u64;
        tracing::info!(
            target: "victory_gpu::host::pieces_queue",
            frame = self.frame,
            end_frame = crate::frame::current(),
            submission = self.submission,
            copy_fence = self.copy_fence,
            tiles_fence_waited = self.tiles_fence_waited,
            copies = self.copies,
            bytes = self.bytes,
            recorded_copies = self.recorded,
            recorded_bytes = self.recorded_bytes,
            runs = self.runs,
            overlap_fallback = self.overlap_fallback,
            tile_waits = self.tile_waits,
            failed_runs = self.failed_runs,
            queue_unavailable = self.queue_unavailable,
            take_us = self.take_us,
            sparse_send_us = self.sparse_us,
            queue_lock_init_us = self.queue_lock_init_us,
            tile_wait_enqueue_us = self.tile_wait_enqueue_us,
            planning_us = self.planning_us,
            record_execute_enqueue_us = self.record_execute_enqueue_us,
            signal_enqueue_us = self.signal_enqueue_us,
            retire_us = self.retire_us,
            send_wall_us = wall_us,
            "pieces copy queue submission CPU wall (wait/signal are enqueue calls, not GPU waits)"
        );
        let finished = {
            let mut frames = PROFILE_FRAMES.lock().unwrap_or_else(|e| e.into_inner());
            if frames.as_ref().is_some_and(|frame| frame.frame == self.frame) {
                if let Some(frame) = frames.as_mut() {
                    frame.add(self, wall_us);
                }
                None
            } else {
                frames.replace(FrameProfile::from_first(self, wall_us))
            }
        };
        // Never hold the profile lock while writing the log. The last frame's
        // individual submission records remain available even if no new frame
        // arrives to flush its aggregate.
        if let Some(frame) = finished {
            frame.log();
        }
    }
}

struct Fences {
    copy: ID3D12Fence,
    tiles: ID3D12Fence,
}

// SAFETY: fences are free-threaded.
unsafe impl Send for Fences {}
// SAFETY: as above.
unsafe impl Sync for Fences {}

fn make(device: &ID3D12Device) -> windows::core::Result<Queue> {
    // SAFETY: plain object creation.
    unsafe {
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let tiles: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let _ = FENCE.set(Fences { copy: fence.clone(), tiles: tiles.clone() });
        Ok(Queue { queue, fence, tiles, tiles_waited: 0, lists: Vec::new() })
    }
}

/// Ahead of submission `number`'s lists, under the submission lock: the mappings, then the waiting copies. Returns
/// the copy fence's value its lists have to be behind (0: none ever sent).
pub(super) fn send(host: &Host, number: u64) -> u64 {
    if !crate::pieces::wanted() {
        return 0;
    }
    let mut profile = profile_on().then(|| CopyProfile::new(number));
    // Taken first: every copy's chunks were taken before it was queued, so the mappings sent now hold them all.
    let copies = crate::pieces::take();
    if let Some(p) = profile.as_mut() {
        p.copies = copies.len() as u64;
        p.bytes = copies.iter().map(|c| c.len).sum();
        p.take_us = p.lap();
    }
    crate::sparse::send(host);
    if let Some(p) = profile.as_mut() {
        p.sparse_us = p.lap();
    }
    if copies.is_empty() {
        let value = SENT.load(Ordering::Acquire);
        if let Some(p) = profile.as_mut() {
            // Zero-copy submissions still inherit the previous copy fence.
            // This is a diagnostic join value, not a new GPU signal.
            p.copy_fence = value;
        }
        return value;
    }
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        match make(&host.device) {
            Ok(q) => *guard = Some(q),
            Err(e) => fail(format_args!("no copy queue for the pieces ({e})")),
        }
    }
    if let Some(p) = profile.as_mut() {
        p.queue_lock_init_us = p.lap();
    }
    let Some(q) = guard.as_mut() else {
        if let Some(p) = profile.as_mut() {
            p.queue_unavailable = true;
        }
        return 0;
    };
    let tiles = TILES_SENT.load(Ordering::Acquire);
    if tiles > q.tiles_waited {
        q.tiles_waited = tiles;
        if let Some(p) = profile.as_mut() {
            p.tiles_fence_waited = tiles;
        }
        let wait_at = profile.as_ref().map(|_| Instant::now());
        // SAFETY: our queue and fence, at a value whose signal is on the graphics queue.
        if let Err(e) = unsafe { q.queue.Wait(&q.tiles, tiles) } {
            fail(format_args!("the copy queue could not be told to wait for the tile mappings ({e})"));
        }
        if let (Some(p), Some(at)) = (profile.as_mut(), wait_at) {
            p.tile_waits += 1;
            p.tile_wait_enqueue_us += at.elapsed().as_micros() as u64;
        }
        crate::pieces::copies_waited();
    }
    let plan_at = profile.as_ref().map(|_| Instant::now());
    let places: Vec<(usize, u64, u64)> = copies.iter().map(|c| (c.to.as_raw() as usize, c.at, c.len)).collect();
    let runs = if let Some(p) = profile.as_mut() {
        copy_runs_profiled(&places, Some(&mut p.overlap_fallback))
    } else {
        copy_runs(&places)
    };
    if let (Some(p), Some(at)) = (profile.as_mut(), plan_at) {
        p.planning_us = at.elapsed().as_micros() as u64;
        p.runs = runs.len() as u64;
        p.recorded = runs.iter().map(|r| r.len() as u64).sum();
        p.recorded_bytes = runs.iter().flat_map(|r| r.iter()).map(|&i| copies[i].len).sum();
    }
    let finished = FINISHED.load(Ordering::Acquire);
    let record_at = profile.as_ref().map(|_| Instant::now());
    for run in runs {
        let sent = (|| -> windows::core::Result<()> {
            let kept = q.lists.iter().position(|l| l.number <= finished).map(|i| q.lists.swap_remove(i));
            // SAFETY: a list whose submission finished (its allocator may be reset), or new objects; live buffers
            // (retired below, once this submission has finished), ranges inside them.
            unsafe {
                let (allocator, list) = match kept {
                    Some(l) => {
                        l.allocator.Reset()?;
                        l.list.Reset(&l.allocator, None)?;
                        (l.allocator, l.list)
                    }
                    None => {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                        (allocator, list)
                    }
                };
                for copy in run.iter().map(|&i| &copies[i]) {
                    list.CopyBufferRegion(&copy.to, copy.at, &copy.from, copy.offset, copy.len);
                }
                list.Close()?;
                q.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                q.lists.push(List { number, allocator, list });
            }
            Ok(())
        })();
        if let Err(e) = sent {
            if let Some(p) = profile.as_mut() {
                p.failed_runs += 1;
            }
            fail(format_args!("the pieces' bytes could not be sent on the copy queue ({e})"));
        }
    }
    if let (Some(p), Some(at)) = (profile.as_mut(), record_at) {
        p.record_execute_enqueue_us = at.elapsed().as_micros() as u64;
    }
    let value = SENT.load(Ordering::Relaxed) + 1;
    let signal_at = profile.as_ref().map(|_| Instant::now());
    // SAFETY: our queue and fence.
    if let Err(e) = unsafe { q.queue.Signal(&q.fence, value) } {
        fail(format_args!("the pieces' copy fence could not be signalled ({e})"));
    }
    if let (Some(p), Some(at)) = (profile.as_mut(), signal_at) {
        p.copy_fence = value;
        p.signal_enqueue_us = at.elapsed().as_micros() as u64;
    }
    SENT.store(value, Ordering::Release);
    let retire_at = profile.as_ref().map(|_| Instant::now());
    crate::pieces::sent(&copies);
    // Until this submission has finished (it is counted started), whose queues run behind the copies: a piece's own
    // buffer may be let go before the copy into it has run. Its upload buffer is filled again only past this too.
    for c in copies {
        super::retire((c.from, c.to, c.held));
    }
    if let (Some(p), Some(at)) = (profile.as_mut(), retire_at) {
        p.retire_us = at.elapsed().as_micros() as u64;
    }
    value
}

/// `queue` runs nothing sent to it from here on before the copy queue has reached `value`.
pub(super) fn behind(queue: &ID3D12CommandQueue, value: u64) {
    if value == 0 {
        return;
    }
    let Some(f) = FENCE.get() else { return };
    behind_copy(queue, &f.copy, value);
}

fn behind_copy(queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) {
    let query_at = profile_on().then(Instant::now);
    // SAFETY: live fence; plain completion query.
    let completed = unsafe { fence.GetCompletedValue() };
    let query_us = query_at.map_or(0, |at| at.elapsed().as_micros() as u64);
    if completed >= value {
        if query_at.is_some() {
            tracing::info!(
                target: "victory_gpu::host::pieces_queue",
                frame = crate::frame::current(),
                copy_fence = value,
                completed_fence = completed,
                wait_enqueued = false,
                fence_query_us = query_us,
                wait_enqueue_us = 0,
                "pieces consumer fence already complete (frame observed, not the submitting frame)"
            );
        }
        return;
    }
    let wait_at = query_at.map(|_| Instant::now());
    // SAFETY: a host queue and our fence, at a value whose signal is on the copy queue.
    if let Err(e) = unsafe { queue.Wait(fence, value) } {
        fail(format_args!("a host queue could not be told to wait for the pieces' copy queue ({e})"));
    }
    if let Some(at) = wait_at {
        tracing::info!(
            target: "victory_gpu::host::pieces_queue",
            frame = crate::frame::current(),
            copy_fence = value,
            completed_fence = completed,
            wait_enqueued = true,
            fence_query_us = query_us,
            wait_enqueue_us = at.elapsed().as_micros() as u64,
            "pieces consumer fence wait enqueued (not GPU wait time)"
        );
    }
}

/// An unmap must follow the copy queue's already published work. The copy
/// signal was enqueued after waiting for an older mapping signal, already
/// on the direct queue; the new mapping signal comes after this call.
/// Under the submission lock, no future copy can enter this dependency.
fn send_tiles(
    queue: &ID3D12CommandQueue,
    unmaps: bool,
    copies: Option<(&ID3D12Fence, u64)>,
    send: impl FnOnce(&ID3D12CommandQueue),
) {
    if unmaps && let Some((fence, value)) = copies && value != 0 {
        behind_copy(queue, fence, value);
    }
    send(queue);
}

impl crate::sparse::Sends for Host {
    fn tiles_send(&self, unmaps: bool, send: impl FnOnce(&ID3D12CommandQueue)) {
        // Mappings taken out: behind every compute flight and every prior
        // copy that may still use them. New ones need no wait.
        if unmaps {
            if async_compute::tracking() {
                async_compute::before_tiles(self);
            } else {
                // `before_tiles` returns early with the switch off, and the
                // unmap is then made inline on the queue: a list still held
                // by the send thread (handed over, not yet executed) would
                // come after it and read tiles that are gone. `wait_idle`
                // returns at once when the thread holds nothing.
                super::send_thread::wait_idle();
            }
        } else if async_compute::tracking() {
            super::send_thread::wait_idle();
        }
        send_tiles(&self.queue, unmaps, FENCE.get().map(|f| (&f.copy, SENT.load(Ordering::Acquire))), send);
        // Compute submissions from here on go behind the mappings.
        if async_compute::tracking()
            && let Some(v) = async_compute::signal_after(self)
        {
            async_compute::note_tiles(v);
        }
    }

    fn geometry_tiles_sent(&self) {
        let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            match make(&self.device) {
                Ok(q) => *guard = Some(q),
                Err(e) => fail(format_args!("no copy queue for the pieces ({e})")),
            }
        }
        drop(guard);
        let Some(f) = FENCE.get() else { return };
        let value = TILES_SENT.load(Ordering::Relaxed) + 1;
        // SAFETY: our queue and a fence of ours.
        if let Err(e) = unsafe { self.queue.Signal(&f.tiles, value) } {
            fail(format_args!("the tile mappings' fence could not be signalled ({e})"));
        }
        TILES_SENT.store(value, Ordering::Release);
    }
}

/// Whether nonempty destination ranges are disjoint by resource identity.
/// An overflowing range cannot use the shortcut; callers supply valid
/// resource offsets, and the general planner still owns such invalid input.
fn copies_disjoint(copies: &[(usize, u64, u64)]) -> bool {
    let mut ordered = Vec::with_capacity(copies.len());
    for &(buffer, at, len) in copies {
        if len == 0 {
            return false;
        }
        let Some(end) = at.checked_add(len) else {
            return false;
        };
        ordered.push((buffer, at, end));
    }
    ordered.sort_unstable_by_key(|&(buffer, at, _)| (buffer, at));
    ordered.windows(2).all(|pair| pair[0].0 != pair[1].0 || pair[0].2 <= pair[1].1)
}

/// The copies (the buffer each writes, the offset there, bytes), in the order they were taken, as runs of indices: a
/// copy all of whose bytes later copies write is left out; a copy that writes a byte an earlier one of the run writes
/// begins the next run (copies of one list are not ordered among themselves).
fn copy_runs(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    copy_runs_profiled(copies, None)
}

/// The optional output records entry to the general overlap planner, without
/// another overlap scan or any different order of GPU commands.
fn copy_runs_profiled(copies: &[(usize, u64, u64)], overlap_fallback: Option<&mut bool>) -> Vec<Vec<usize>> {
    if copies.is_empty() {
        return Vec::new();
    }
    if copies.len() == 1 {
        return vec![vec![0]];
    }
    // The copy queue may record disjoint destinations in one list. Avoid
    // constructing write maps when no pair of copies can overlap; preserve
    // the input order, as the general path does.
    if copies_disjoint(copies) {
        return vec![(0..copies.len()).collect()];
    }
    if let Some(fallback) = overlap_fallback {
        *fallback = true;
    }
    #[derive(Default)]
    struct Spans(std::collections::BTreeMap<u64, u64>);
    impl Spans {
        fn covers(&self, from: u64, to: u64) -> bool {
            self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
        }
        fn meets(&self, from: u64, to: u64) -> bool {
            self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
        }
        fn add(&mut self, mut from: u64, mut to: u64, scratch: &mut Vec<u64>) {
            if let Some((&a, &b)) = self.0.range(..=from).next_back()
                && b >= from
            {
                from = a;
                to = to.max(b);
            }
            scratch.clear();
            scratch.extend(self.0.range(from..=to).map(|(&a, _)| a));
            for &a in scratch.iter() {
                if let Some(b) = self.0.remove(&a) {
                    to = to.max(b);
                }
            }
            self.0.insert(from, to);
        }
    }
    let mut scratch = Vec::new();
    let mut later: HashMap<usize, Spans> = HashMap::new();
    let mut kept = vec![false; copies.len()];
    for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
        let later = later.entry(to).or_default();
        if !later.covers(at, at + len) {
            kept[i] = true;
            later.add(at, at + len, &mut scratch);
        }
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut run: HashMap<usize, Spans> = HashMap::new();
    for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
        if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
            runs.push(Vec::new());
            run.clear();
        }
        run.entry(to).or_default().add(at, at + len, &mut scratch);
        if let Some(last) = runs.last_mut() {
            last.push(i);
        }
    }
    runs
}

#[cfg(test)]
mod copy_runs_tests {
    use super::*;

    #[test]
    fn unmaps_wait_for_prior_copy_without_blocking_its_mapping_signal() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        // SAFETY: isolated device, queues and fences owned by this test.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(crate::host::test_adapter().as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                return;
            }
            let device = device.unwrap();
            let queue = |kind| -> ID3D12CommandQueue {
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).unwrap()
            };
            let direct = queue(D3D12_COMMAND_LIST_TYPE_DIRECT);
            let copy = queue(D3D12_COMMAND_LIST_TYPE_COPY);
            let fence = || -> ID3D12Fence { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };
            let tiles = fence();
            let copied = fence();
            let gate = fence();
            let unmap_event = CreateEventW(None, false, false, None).unwrap();
            let done_event = CreateEventW(None, false, false, None).unwrap();

            // Old mappings were queued first; hold their copy behind a CPU
            // gate so that an incorrectly ordered unmap can pass it.
            direct.Signal(&tiles, 1).unwrap();
            copy.Wait(&tiles, 1).unwrap();
            copy.Wait(&gate, 1).unwrap();
            copy.Signal(&copied, 1).unwrap();
            // The production unmap wrapper: its callback's signal stands for
            // completion of the queue operation, and for the next mapping.
            send_tiles(&direct, true, Some((&copied, 1)), |q| q.Signal(&tiles, 2).unwrap());
            copy.Wait(&tiles, 2).unwrap();
            copy.Signal(&copied, 2).unwrap();
            tiles.SetEventOnCompletion(2, unmap_event).unwrap();
            let premature = WaitForSingleObject(unmap_event, 200).0 == 0;
            // Always release the gate before asserting so failed tests do
            // not leave a blocked GPU queue behind.
            gate.Signal(1).unwrap();
            copied.SetEventOnCompletion(2, done_event).unwrap();
            let completed = WaitForSingleObject(done_event, 10_000).0 == 0;
            let _ = windows::Win32::Foundation::CloseHandle(unmap_event);
            let _ = windows::Win32::Foundation::CloseHandle(done_event);
            assert!(!premature, "unmap ran before prior copy finished");
            assert!(completed && copied.GetCompletedValue() == 2, "old mapping, copy, unmap and next copy form no cycle");
        }
    }

    #[test]
    fn profile_reports_the_general_planner_only_for_overlap_fallback() {
        for case in [
            &[][..],
            &[(1, 0, 4)][..],
            &[(1, 0, 4), (1, 4, 4), (2, 0, 4)][..],
        ] {
            let mut fallback = false;
            assert_eq!(copy_runs_profiled(case, Some(&mut fallback)), copy_runs(case));
            assert!(!fallback, "no overlapping destinations: {case:?}");
        }
        // An earlier write fully overwritten by a later copy still enters
        // the general planner even if it ultimately records a single run.
        for case in [
            &[(1, 0, 8), (1, 0, 8)][..],
            &[(1, 0, 8), (1, 4, 8)][..],
        ] {
            let mut fallback = false;
            assert_eq!(copy_runs_profiled(case, Some(&mut fallback)), copy_runs(case));
            assert!(fallback, "overlapping destinations: {case:?}");
        }
    }

    #[test]
    fn frame_census_accounts_for_zero_copy_submissions_and_multiple_runs() {
        let mut first = std::mem::ManuallyDrop::new(CopyProfile::new(41));
        first.frame = 7;
        first.copies = 3;
        first.bytes = 1024;
        first.recorded = 2;
        first.recorded_bytes = 768;
        first.runs = 2;
        first.overlap_fallback = true;
        first.tile_waits = 1;
        first.planning_us = 35;
        first.signal_enqueue_us = 4;
        let mut frame = FrameProfile::from_first(&first, 80);

        let mut empty = std::mem::ManuallyDrop::new(CopyProfile::new(42));
        empty.frame = 7;
        empty.take_us = 5;
        empty.sparse_us = 6;
        frame.add(&empty, 16);

        assert_eq!((frame.frame, frame.first_submission, frame.last_submission), (7, 41, 42));
        assert_eq!((frame.submissions, frame.with_copies), (2, 1));
        assert_eq!((frame.copies, frame.recorded, frame.runs, frame.bytes), (3, 2, 2, 1024));
        assert_eq!(frame.recorded_bytes, 768);
        assert_eq!((frame.overlap_fallbacks, frame.tile_waits), (1, 1));
        assert_eq!((frame.planning_us, frame.signal_enqueue_us), (35, 4));
        assert_eq!((frame.take_us, frame.sparse_us, frame.send_wall_us), (5, 6, 96));
        // ManuallyDrop keeps this pure aggregation test from writing telemetry
        // through the production Drop hook.
    }

    // The original planner, kept only as an oracle for the disjoint fast path.
    fn reference(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
        fn merge(map: &mut std::collections::BTreeMap<u64, u64>, mut from: u64, mut to: u64) {
            if let Some((&a, &b)) = map.range(..=from).next_back()
                && b >= from
            {
                from = a;
                to = to.max(b);
            }
            let inside: Vec<_> = map.range(from..=to).map(|(&a, _)| a).collect();
            for a in inside {
                if let Some(b) = map.remove(&a) {
                    to = to.max(b);
                }
            }
            map.insert(from, to);
        }
        let mut later: HashMap<usize, std::collections::BTreeMap<u64, u64>> = HashMap::new();
        let mut kept = vec![false; copies.len()];
        for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
            let spans = later.entry(to).or_default();
            if !spans
                .range(..=at)
                .next_back()
                .is_some_and(|(_, &end)| end >= at + len)
            {
                kept[i] = true;
                merge(spans, at, at + len);
            }
        }
        let mut runs: Vec<Vec<usize>> = Vec::new();
        let mut run: HashMap<usize, std::collections::BTreeMap<u64, u64>> = HashMap::new();
        for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
            if runs.is_empty()
                || run.get(&to).is_some_and(|spans| {
                    spans.range(..at + len).next_back().is_some_and(|(_, &end)| end > at)
                })
            {
                runs.push(Vec::new());
                run.clear();
            }
            merge(run.entry(to).or_default(), at, at + len);
            runs.last_mut().unwrap().push(i);
        }
        runs
    }

    #[test]
    fn copy_runs_preserves_the_reference_order_and_overlaps() {
        let fixed: &[&[(usize, u64, u64)]] = &[
            &[],
            &[(1, 10, 20)],
            &[(1, 0, 10), (1, 10, 20), (2, 0, 100)],
            &[(1, 0, 100), (1, 5, 5), (1, 20, 30)],
            &[(1, 10, 20), (1, 10, 20)],
            &[(1, 10, 0), (1, 10, 20)],
            &[(1, 0, 0), (1, 0, 0)],
            &[(1, 0, 256), (1, 64, 64), (1, 128, 32), (1, 192, 64)],
            &[(1, 0, 4), (1, 4, 8), (1, 12, 4)],
            &[(1, u64::MAX - 63, 32), (1, u64::MAX - 31, 31)],
            &[(1, u64::MAX - 127, 96), (1, u64::MAX - 95, 64)],
            // Different resource pointers are distinct identities to both
            // planners. Physical heap alias safety is the caller's contract.
            &[(1, 0, 64), (2, 0, 64), (1, 48, 16)],
        ];
        for &case in fixed {
            assert_eq!(copy_runs(case), reference(case), "fixed case: {case:?}");
        }

        // Overflow and empty spans cannot use the disjoint shortcut. The
        // planner's other path is only defined for valid resource ranges.
        assert!(!copies_disjoint(&[(1, u64::MAX - 3, 8), (2, 0, 4)]));
        assert!(!copies_disjoint(&[(1, 8, 0), (2, 0, 4)]));
        assert!(!copies_disjoint(&[(1, 0, 64), (1, 32, 16)]));
        assert!(copies_disjoint(&[(1, u64::MAX - 63, 32), (1, u64::MAX - 31, 31)]));

        let mut seed = 0x1234_5678_9abc_def0u64;
        for _ in 0..2000 {
            let mut next = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let count = (next() % 64) as usize;
            let mut case = Vec::with_capacity(count);
            for _ in 0..count {
                let buffer = (next() % 6) as usize;
                let at = next() % 512;
                let len = next() % 96;
                case.push((buffer, at, len));
            }
            assert_eq!(copy_runs(&case), reference(&case), "random case: {case:?}");
        }
    }
}
