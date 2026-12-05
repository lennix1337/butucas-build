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
    // Taken first: every copy's chunks were taken before it was queued, so the mappings sent now hold them all.
    let copies = crate::pieces::take();
    crate::sparse::send(host);
    if copies.is_empty() {
        return SENT.load(Ordering::Acquire);
    }
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        match make(&host.device) {
            Ok(q) => *guard = Some(q),
            Err(e) => fail(format_args!("no copy queue for the pieces ({e})")),
        }
    }
    let Some(q) = guard.as_mut() else { return 0 };
    let tiles = TILES_SENT.load(Ordering::Acquire);
    if tiles > q.tiles_waited {
        q.tiles_waited = tiles;
        // SAFETY: our queue and fence, at a value whose signal is on the graphics queue.
        if let Err(e) = unsafe { q.queue.Wait(&q.tiles, tiles) } {
            fail(format_args!("the copy queue could not be told to wait for the tile mappings ({e})"));
        }
        crate::pieces::copies_waited();
    }
    let places: Vec<(usize, u64, u64)> = copies.iter().map(|c| (c.to.as_raw() as usize, c.at, c.len)).collect();
    let finished = FINISHED.load(Ordering::Acquire);
    for run in copy_runs(&places) {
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
            fail(format_args!("the pieces' bytes could not be sent on the copy queue ({e})"));
        }
    }
    let value = SENT.load(Ordering::Relaxed) + 1;
    // SAFETY: our queue and fence.
    if let Err(e) = unsafe { q.queue.Signal(&q.fence, value) } {
        fail(format_args!("the pieces' copy fence could not be signalled ({e})"));
    }
    SENT.store(value, Ordering::Release);
    crate::pieces::sent(&copies);
    // Until this submission has finished (it is counted started), whose queues run behind the copies: a piece's own
    // buffer may be let go before the copy into it has run.
    for c in copies {
        super::retire((c.from, c.to));
    }
    value
}

/// `queue` runs nothing sent to it from here on before the copy queue has reached `value`.
pub(super) fn behind(queue: &ID3D12CommandQueue, value: u64) {
    if value == 0 {
        return;
    }
    let Some(f) = FENCE.get() else { return };
    // SAFETY: a plain query.
    if unsafe { f.copy.GetCompletedValue() } >= value {
        return;
    }
    // SAFETY: a host queue and our fence, at a value whose signal is on the copy queue.
    if let Err(e) = unsafe { queue.Wait(&f.copy, value) } {
        fail(format_args!("a host queue could not be told to wait for the pieces' copy queue ({e})"));
    }
}

impl crate::sparse::Sends for Host {
    fn tiles_send(&self, unmaps: bool, send: impl FnOnce(&ID3D12CommandQueue)) {
        // Mappings taken out: behind every compute flight, which may still use them. New ones need no wait.
        if unmaps {
            async_compute::before_tiles(self);
        } else if async_compute::tracking() {
            super::send_thread::wait_idle();
        }
        send(&self.queue);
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

/// The copies (the buffer each writes, the offset there, bytes), in the order they were taken, as runs of indices: a
/// copy all of whose bytes later copies write is left out; a copy that writes a byte an earlier one of the run writes
/// begins the next run (copies of one list are not ordered among themselves).
fn copy_runs(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    #[derive(Default)]
    struct Spans(std::collections::BTreeMap<u64, u64>);
    impl Spans {
        fn covers(&self, from: u64, to: u64) -> bool {
            self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
        }
        fn meets(&self, from: u64, to: u64) -> bool {
            self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
        }
        fn add(&mut self, mut from: u64, mut to: u64) {
            if let Some((&a, &b)) = self.0.range(..=from).next_back()
                && b >= from
            {
                from = a;
                to = to.max(b);
            }
            let inside: Vec<u64> = self.0.range(from..=to).map(|(&a, _)| a).collect();
            for a in inside {
                if let Some(b) = self.0.remove(&a) {
                    to = to.max(b);
                }
            }
            self.0.insert(from, to);
        }
    }
    let mut later: HashMap<usize, Spans> = HashMap::new();
    let mut kept = vec![false; copies.len()];
    for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
        let later = later.entry(to).or_default();
        if !later.covers(at, at + len) {
            kept[i] = true;
            later.add(at, at + len);
        }
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut run: HashMap<usize, Spans> = HashMap::new();
    for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
        if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
            runs.push(Vec::new());
            run.clear();
        }
        run.entry(to).or_default().add(at, at + len);
        if let Some(last) = runs.last_mut() {
            last.push(i);
        }
    }
    runs
}
