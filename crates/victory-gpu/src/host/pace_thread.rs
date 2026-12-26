//! The frame pacer's thread (`VICTORY_FRAME_PACER`, `crate::pacer` has the controller and the
//! rules): `victory-pace` waits until the card has finished a frame's picture, holds it to its beat
//! and presents it.
//!
//! **Why a queue of its own.** `Present` is queued on the swap chain's queue and the flip happens
//! when that queue reaches it. On the host's queue a held present would sit behind the next frame's
//! lists (flipping when those are done, not at the beat), unless the thread that sends the lists held
//! it too, which starves the card. So with the pacer on the swap chain is made on a direct queue of
//! its own, used for one copy and the `Present`:
//!
//! 1. The presenting thread composes the frame, on the host's queue as before, into a picture of
//!    ours ([`Chain::take`]; [`PICTURES`] of them) instead of the back buffer, and hands it over
//!    ([`Chain::hand`]) with the fence value its composite ends with.
//! 2. This thread waits for that fence: the frame is ready. It asks the controller for the release
//!    time and holds: high-resolution waitable timer at time-critical priority, then a short spin,
//!    cut short when the next frame is ready (never more than one frame held).
//! 3. It copies the picture into the back buffer on its queue and calls `Present`.
//!
//! Where the bytes are: the picture stays in the card's memory; one more full-screen copy on the
//! card a frame (14.7 MB at 1440p) and [`PICTURES`] pictures of VRAM (44 MB at 1440p).
//!
//! Who waits: only this thread holds. The title's thread is let go at the same moment as without
//! the pacer (when the composite is behind the sends, [`send_thread::queue_paced`]), so a hold does
//! not lengthen the title's frame; the presenting thread waits only when all pictures are in use,
//! as it would wait in `Present` with the card that far behind. This thread takes none of the host's
//! locks, so the presenting thread may wait for it with the presenter held.
//!
//! Not with frame generation (DLSS-G and XeSS-FG pace their own presents, the generated and the
//! rendered), Reflex (it exists to cut the delay this adds) or V-Sync (the display paces): the
//! swap chain is then made as before ([`eligible`]).
//!
//! What the screen shows. The chain does not ask for tearing and `Present` is called without it,
//! which DXGI requires for variable refresh: the display is taken as one of fixed refresh, which
//! shows a present at its next tick. So the evenness of the `Present` calls (the statistics'
//! "presented") reaches the screen only in whole refreshes. Variable refresh would need the
//! tearing flags and a way to know the display runs it now (else it tears); neither is here.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForMultipleObjects,
};

use super::*;
use crate::pacer::{Controller, Summary, Window};

/// Pictures the presenting thread composes into: one held or being copied, one waiting for the
/// card, one being composed.
const PICTURES: usize = 3;
/// A statistics line this often.
const SAY_EVERY: Duration = Duration::from_secs(5);

/// Whether a swap chain made now can be paced: the pacer asked for, and nothing else owns the
/// cadence of its presents. (Frame generation, Reflex and V-Sync are all fixed by the time the
/// swap chain is made: each needs a restart to turn on.)
pub(super) fn eligible() -> bool {
    if !crate::pacer::asked() {
        return false;
    }
    let why = if crate::xess::asked() || crate::fg::wanted() || crate::streamline::framegen_ready() {
        "frame generation paces its own presents"
    } else if crate::streamline::reflex_marking() {
        "Reflex is on, which exists to cut the delay the pacer adds"
    } else if super::present::present_interval() != 0 {
        "V-Sync paces the presents"
    } else {
        return true;
    };
    tracing::info!("frame pacer (VICTORY_FRAME_PACER=1) stands down: {why}");
    false
}

struct Picture {
    texture: Option<ID3D12Resource>,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// Handed to the thread and not presented yet.
    handed: bool,
    /// The pacer queue's fence value behind its last copy.
    flown: u64,
}

struct Pictures {
    pictures: Vec<Picture>,
    /// The last value signalled on the pacer queue's fence.
    signalled: u64,
}

struct Shared {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    state: Mutex<Pictures>,
    /// A picture was presented.
    presented: Condvar,
}

// SAFETY: D3D12 queues, fences, lists and resources are free-threaded; a picture's list and
// allocator are recorded only by the pacer thread while the picture is `handed`, under `state`.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

/// The pacer's side of one swap chain: its queue and its pictures. Dropped with the presenter,
/// after what was handed over has been presented.
pub(super) struct Chain(Arc<Shared>);

/// A composed frame to present at its beat.
#[derive(Clone)]
struct Job {
    chain: Arc<Shared>,
    picture: usize,
    swap_chain: IDXGISwapChain3,
    /// The host fence value the composite ends with (0: it has run).
    composed: u64,
    frame: u64,
    /// The title's flip tick (`VICTORY_PRESENT_DEADLINE`).
    deadline: Option<Instant>,
}

// SAFETY: as for `Shared`; the swap chain is presented by the pacer thread alone, and the
// presenting thread touches it only after `flush`.
unsafe impl Send for Job {}

struct Thread {
    jobs: Mutex<VecDeque<Job>>,
    /// A job was pushed, or a flush is waiting: wakes the thread from any of its waits.
    wake: usize,
}

static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
/// Frames handed over, and frames the thread is finished with.
static HANDED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
/// Threads waiting in [`Chain::flush`]: nothing is held meanwhile.
static FLUSHING: AtomicUsize = AtomicUsize::new(0);
/// The last window's figures, for the F1 menu.
static LAST: Mutex<Option<Summary>> = Mutex::new(None);

fn thread() -> Option<&'static Thread> {
    THREAD
        .get_or_init(|| {
            // SAFETY: an unnamed auto-reset event of ours, never closed.
            let wake = unsafe { CreateEventW(None, false, false, None) }.ok()?.0 as usize;
            match std::thread::Builder::new().name("victory-pace".into()).spawn(worker) {
                Ok(_) => Some(Thread { jobs: Mutex::new(VecDeque::new()), wake }),
                Err(e) => {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-PACER", "no thread for the frame pacer: frames are presented as they come");
                    None
                }
            }
        })
        .as_ref()
}

fn wake(thread: &Thread) {
    // SAFETY: our event, open for the process's life.
    let _ = unsafe { SetEvent(HANDLE(thread.wake as *mut _)) };
}

/// Lines for the F1 menu while frames are paced: the true ready times beside the shown ones.
pub(super) fn menu_lines() -> Option<[String; 2]> {
    let s = (*LAST.lock().unwrap_or_else(|e| e.into_inner()))?;
    Some([
        format!("PACER  P95 READY {:.1}  PRESENTED {:.1} MS", s.ready.p95, s.shown.p95),
        format!("PACER  ADDS {:.1} MS (P95 {:.0})", s.wait, s.wait_p95),
    ])
}

impl Chain {
    /// The pacer's queue and lists. `None` (said once) if the card refuses them or no thread can
    /// be made: the swap chain is then made on the host's queue, as without the pacer.
    pub(super) fn new(host: &Host) -> Option<Chain> {
        thread()?;
        let made = (|| -> windows::core::Result<Shared> {
            // SAFETY: plain object creation on the host's device.
            unsafe {
                // High priority: its one copy goes in front of the next frame's work.
                let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                    ..Default::default()
                })?;
                let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                let pictures = (0..PICTURES)
                    .map(|_| {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(Picture { texture: None, allocator, list, handed: false, flown: 0 })
                    })
                    .collect::<windows::core::Result<Vec<_>>>()?;
                Ok(Shared { queue, fence, state: Mutex::new(Pictures { pictures, signalled: 0 }), presented: Condvar::new() })
            }
        })();
        match made {
            Ok(shared) => {
                tracing::info!("frame pacer on (VICTORY_FRAME_PACER=1): early frames are held to an even beat, which adds delay");
                Some(Chain(Arc::new(shared)))
            }
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-PACER", "the frame pacer's queue was not made: frames are presented as they come");
                None
            }
        }
    }

    /// The queue the swap chain is made on.
    pub(super) fn queue(&self) -> &ID3D12CommandQueue {
        &self.0.queue
    }

    /// A picture no present is using, of the swap chain's size and format, in the common state
    /// (what a back buffer is in before and after a frame). Waits for one when the card is that far
    /// behind. Called by the presenting thread only.
    pub(super) fn take(&self, host: &Host, width: u32, height: u32, format: DXGI_FORMAT) -> Option<(usize, ID3D12Resource)> {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        let index = loop {
            // The free picture whose copy is furthest back.
            let free = (0..state.pictures.len()).filter(|&i| !state.pictures[i].handed).min_by_key(|&i| state.pictures[i].flown);
            if let Some(i) = free {
                break i;
            }
            state = self.0.presented.wait(state).unwrap_or_else(|e| e.into_inner());
        };
        let flown = state.pictures[index].flown;
        drop(state);
        self.wait_copied(flown);
        // (Only this thread takes pictures: it is still free.)
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        let picture = &mut state.pictures[index];
        // SAFETY: a live resource of ours.
        let fits = picture.texture.as_ref().is_some_and(|t| unsafe {
            let d = t.GetDesc();
            (d.Width, d.Height, d.Format) == (u64::from(width), height, format)
        });
        if !fits {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: a filled description and a live out pointer.
            let ok = unsafe {
                host.device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut made,
                )
            };
            if let Err(e) = ok {
                tracing::warn!(error = %e, width, height, id = "E-GPU-HOST-PACER", "the frame pacer's picture was not made: nothing shown");
                return None;
            }
            picture.texture = made;
        }
        Some((index, picture.texture.clone()?))
    }

    /// Hands picture `picture`, composed by work that ends at host fence value `composed`, to be
    /// presented on `swap_chain` at its beat. Called by the presenting thread, in the place of
    /// `Present`.
    pub(super) fn hand(&self, picture: usize, swap_chain: IDXGISwapChain3, composed: u64, frame: u64, deadline: Option<Instant>) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).pictures[picture].handed = true;
        HANDED.fetch_add(1, Ordering::AcqRel);
        let job = Job { chain: self.0.clone(), picture, swap_chain, composed, frame, deadline };
        // Behind the sends where presents are, so that the title is let go at the same moment.
        let behind = job.clone();
        if !(send_thread::present_behind() && send_thread::queue_paced(move || push(behind))) {
            push(job);
        }
    }

    /// Returns once everything handed over has been presented and the card is through with it,
    /// without holding it: before the swap chain is resized or let go.
    pub(super) fn flush(&self) {
        let Some(thread) = thread() else { return };
        let want = HANDED.load(Ordering::Acquire);
        FLUSHING.fetch_add(1, Ordering::AcqRel);
        wake(thread);
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        while DONE.load(Ordering::Acquire) < want {
            // (A time limit: the count is not under this lock.)
            state = self.0.presented.wait_timeout(state, Duration::from_millis(5)).unwrap_or_else(|e| e.into_inner()).0;
        }
        let signalled = state.signalled;
        drop(state);
        FLUSHING.fetch_sub(1, Ordering::AcqRel);
        self.wait_copied(signalled);
    }

    /// Returns once the pacer's queue has passed `value`.
    fn wait_copied(&self, value: u64) {
        // SAFETY: our fence; a null event makes the call block until the value is reached.
        unsafe {
            if self.0.fence.GetCompletedValue() < value && let Err(e) = self.0.fence.SetEventOnCompletion(value, HANDLE::default()) {
                fail(format_args!("the frame pacer's copy could not be waited for ({e})"));
            }
        }
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.flush();
    }
}

fn push(job: Job) {
    let Some(thread) = thread() else { return };
    thread.jobs.lock().unwrap_or_else(|e| e.into_inner()).push_back(job);
    wake(thread);
}

/// The thread's own waits.
struct Waits {
    timer: HANDLE,
    /// The host fence reached the value of the frame waited for, or of the next one.
    composed: HANDLE,
}

impl Waits {
    fn new() -> windows::core::Result<Waits> {
        // SAFETY: an unnamed timer and an unnamed auto-reset event of ours.
        unsafe {
            Ok(Waits {
                timer: CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?,
                composed: CreateEventW(None, false, false, None)?,
            })
        }
    }

    /// Waits for the fence event, the thread's wake, or `timer` from now (`None`: no timer).
    fn any(&self, wake: HANDLE, timer: Option<Duration>) {
        let handles = [wake, self.composed, self.timer];
        let mut count = 2;
        if let Some(after) = timer {
            let due = -((after.as_nanos() / 100) as i64);
            // SAFETY: this thread's timer; `due` lives through the call.
            if unsafe { SetWaitableTimer(self.timer, &due, 0, None, None, false) }.is_err() {
                // (Without the timer the wait below would run past the beat.)
                std::thread::sleep(after);
                return;
            }
            count = 3;
        }
        // SAFETY: live handles of ours. The time limit only bounds a wait whose event was lost.
        unsafe { WaitForMultipleObjects(&handles[..count], false, 100) };
    }

    /// Whether the host fence has reached `value`; if not, `composed` is set to fire when it does.
    fn reached(&self, host: &Host, value: u64) -> bool {
        // SAFETY: the host's fence and our event.
        unsafe {
            if host.fence.GetCompletedValue() >= value {
                return true;
            }
            if let Err(e) = host.fence.SetEventOnCompletion(value, self.composed) {
                fail(format_args!("a frame could not be waited for by the pacer ({e})"));
            }
            false
        }
    }
}

/// The thread: one job at a time, in the order handed over.
fn worker() {
    crate::cores::keep_on_fast_cores("victory-pace");
    let Some(host) = host() else {
        fail(format_args!("no host device for the frame pacer's thread"));
    };
    let waits = match Waits::new() {
        Ok(waits) => waits,
        Err(e) => fail(format_args!("the frame pacer's timer could not be made ({e})")),
    };
    // (Waits until the call of `thread()` that started us has stored it.)
    let Some(thread) = thread() else { return };
    let wake = HANDLE(thread.wake as *mut _);
    let epoch = Instant::now();
    let ns = |at: Instant| at.saturating_duration_since(epoch).as_nanos() as u64;
    let mut controller = Controller::new();
    let mut window = Window::default();
    let mut said = Instant::now();
    let mut display = crate::monitor::refresh_interval().unwrap_or_default();
    loop {
        let job = thread.jobs.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        let Some(job) = job else {
            waits.any(wake, None);
            continue;
        };
        while !waits.reached(host, job.composed) {
            waits.any(wake, None);
        }
        let ready = Instant::now();
        let cap = crate::frame::interval().max(display).as_nanos() as u64;
        let mut release = epoch + Duration::from_nanos(controller.ready(ns(ready), cap));
        // At the title's cap the frame stands for a flip tick, as without the pacer.
        if let Some(tick) = job.deadline.filter(|_| crate::frame::deadline_on()) {
            release = release.max(tick);
        }
        if release > ready {
            window.held += 1;
            let _boost = crate::frame::Boost::new();
            let spin = crate::frame::spin();
            loop {
                if FLUSHING.load(Ordering::Acquire) > 0 {
                    break;
                }
                // The next frame is ready: this one goes now.
                let next = thread.jobs.lock().unwrap_or_else(|e| e.into_inner()).front().map(|j| j.composed);
                if next.is_some_and(|value| waits.reached(host, value)) {
                    window.cut += 1;
                    break;
                }
                let left = release.saturating_duration_since(Instant::now());
                if left <= spin {
                    while Instant::now() < release {
                        std::hint::spin_loop();
                    }
                    break;
                }
                waits.any(wake, Some(left - spin));
            }
        }
        let shown = Instant::now();
        present(&job);
        controller.released(ns(shown));
        window.frame(ns(ready), ns(shown));
        // The job's hold on the swap chain goes before the frame counts as done: `flush` may be
        // waiting to let go of it.
        let chain = job.chain.clone();
        drop(job);
        DONE.fetch_add(1, Ordering::Release);
        chain.presented.notify_all();
        if said.elapsed() >= SAY_EVERY {
            said = Instant::now();
            // (The mode or the monitor may change while the title runs.)
            display = crate::monitor::refresh_interval().unwrap_or_default();
            if let Some(s) = window.take() {
                say(&s);
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
            }
        }
    }
}

/// Copies the job's picture into the back buffer on the pacer's queue and presents it.
fn present(job: &Job) {
    let shared = &*job.chain;
    // The picture is `handed`: nothing else touches its list or texture until that is cleared, so
    // the lock is not held across the calls below (`Present` can wait for the display).
    let (texture, allocator, list) = {
        let state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let picture = &state.pictures[job.picture];
        (picture.texture.clone(), picture.allocator.clone(), picture.list.clone())
    };
    // SAFETY: our swap chain, queue and fence; the list and its allocator are free (their last
    // copy was waited for in `take`); the picture's composite has run (`composed`) and left it in
    // the common state, which is the present state.
    let copied = unsafe {
        (|| -> windows::core::Result<()> {
            let Some(texture) = texture.as_ref() else { return Ok(()) };
            let back: ID3D12Resource = job.swap_chain.GetBuffer(job.swap_chain.GetCurrentBackBufferIndex())?;
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            list.ResourceBarrier(&[
                transition(texture, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.CopyResource(&back, texture);
            list.ResourceBarrier(&[
                transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
                transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
            ]);
            list.Close()?;
            shared.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            Ok(())
        })()
    };
    match copied {
        Ok(()) => {
            let _call = crate::freeze::call("Present (the frame pacer)", 0);
            // SAFETY: only this thread presents this chain; the presenting thread waits in `flush`
            // before it resizes or lets go of it.
            super::present::note_present_result(job.frame, "pacer", unsafe { job.swap_chain.Present(0, DXGI_PRESENT(0)) });
        }
        Err(e) => tracing::warn!(error = %e, frame = job.frame, id = "E-GPU-HOST-PACER", "the frame pacer could not copy a frame to the screen"),
    }
    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    state.signalled += 1;
    let value = state.signalled;
    // SAFETY: our queue and fence.
    if let Err(e) = unsafe { shared.queue.Signal(&shared.fence, value) } {
        fail(format_args!("the frame pacer's queue could not be followed by a signal ({e})"));
    }
    let picture = &mut state.pictures[job.picture];
    picture.flown = value;
    picture.handed = false;
}

/// The statistics line: the true ready times (the card done with the picture) beside those of the
/// `Present` calls (the screen's are coarser, see above), so that the pacing flatters nothing. The layer's frame-time lines and the captures'
/// figures are of the unpaced times too: they are taken where the frame is composed.
fn say(s: &Summary) {
    tracing::info!(
        target: "victory_gpu::frames",
        "frame pacer, 5 s: {} frames; ready (card done) p50 {:.1} p95 {:.1} p99 {:.1} ms, step p50 {:.1}, over 50 ms {}; presented p50 {:.1} p95 {:.1} p99 {:.1} ms, step p50 {:.1}, over 50 ms {}; added wait mean {:.1} p95 {:.1} ms; held {}, cut by the next frame {}",
        s.frames,
        s.ready.p50, s.ready.p95, s.ready.p99, s.ready.step, s.ready.over_50,
        s.shown.p50, s.shown.p95, s.shown.p99, s.shown.step, s.shown.over_50,
        s.wait, s.wait_p95, s.held, s.cut
    );
}
