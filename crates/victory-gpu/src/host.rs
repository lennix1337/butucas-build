//! The host GPU: one D3D12 device and direct queue (decision 0007), and a
//! window to present on.
//!
//! shortcut: every submission is waited for, so CPU and GPU never overlap
//! (unless `VICTORY_LATE_WAIT=1`, see [`late`]);
//! overlap them with per-submission fences once more than clears run.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

/// Resource states without the console's own bits (compression hints from
/// bit 25 up), which the host rejects.
pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

/// A console state as a host texture state: PC bits only, and none of the
/// buffer-only ones the console allows on textures (vertex, constant and
/// index buffer, stream out, indirect arguments, as in "generic read").
pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

/// Render target views live only until their command is recorded, so a
/// ring of host descriptors is enough.
const RTV_RING: u32 = 1024;

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The last value signalled on `fence`, behind the submission lock.
    submitted: Mutex<u64>,
    event: HANDLE,
    rtvs: ID3D12DescriptorHeap,
    rtv_size: u32,
    /// A ring of depth views, used as `rtvs`.
    dsvs: ID3D12DescriptorHeap,
    dsv_size: u32,
    next_dsv: AtomicU32,
    /// With `VICTORY_D3D12_DEBUG` set (diagnostics builds): the debug
    /// layer's messages.
    messages: Option<ID3D12InfoQueue>,
    next_rtv: AtomicU32,
    presenter: Mutex<Option<Presenter>>,
    /// The adapter the device is on, for its memory budget
    /// ([`Host::video_memory`]); `None` if the system does not name it.
    adapter: Option<IDXGIAdapter3>,
    /// 1-descriptor shader-visible fallback heaps bound when a command list
    /// omits a view or sampler heap while using directly-indexed root signatures.
    fallback_view: OnceLock<Option<ID3D12DescriptorHeap>>,
    fallback_sampler: OnceLock<Option<ID3D12DescriptorHeap>>,
}

// SAFETY: D3D12 devices, queues, fences and descriptor heaps are
// free-threaded; the event handle is only waited on under `submitted`.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

/// Host objects the title let go of while a submission may still use them
/// (a texture its descriptors name, a descriptor slot's old resource), by
/// the submission count they wait for. The title's descriptor writes and
/// releases reach the host at once, from its own threads, while the host
/// runs a submission: freeing there is a GPU page fault on the freed
/// texture (a device hang).
static RETIRED: Mutex<std::collections::VecDeque<(u64, Retired)>> = Mutex::new(std::collections::VecDeque::new());
/// Submissions started and finished (waited for).
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A retired object, dropped on whatever thread finishes the submission.
#[allow(dead_code)]
enum Retired {
    Any(Box<dyn std::any::Any>),
    /// What a descriptor slot showed: 20,000 a frame, without a box each.
    Resource(ID3D12Resource),
}
// SAFETY: what is retired is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, dropped once.
unsafe impl Send for Retired {}

/// Milliseconds since the first call.
pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// [`now_ms`] to the system's tick (16 ms): a few nanoseconds, where the
/// performance counter's are 25. For what is noted tens of thousands of
/// times a frame and read in tenths of a second.
pub(crate) fn coarse_ms() -> u64 {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    // The same beginning as `now_ms`.
    static BEGAN: OnceLock<u64> = OnceLock::new();
    // SAFETY: a plain query.
    let now = unsafe { GetTickCount64() };
    now.saturating_sub(*BEGAN.get_or_init(|| now.saturating_sub(now_ms())))
}

/// This moment, for telling later how long ago it was ([`long_ago`]): the
/// frames begun so far (high half, `crate::frame::current`) and tenths of a
/// second since the start. Host copies of title memory, staging buffers and
/// host textures note when they were last used with it.
pub(crate) fn moment() -> u64 {
    (crate::frame::current() << 32) | ((coarse_ms() / 100) & 0xffff_ffff)
}

/// Whether `moment` lies at least `ms` milliseconds and `frames` frames
/// back. Both: at seconds per frame, what every frame uses is not touched
/// for seconds, and at many frames per second not for many frames. (A title
/// that never waits for frames has no frame count: nothing is then idle.)
pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

/// Available physical RAM on the host in bytes, from `GlobalMemoryStatusEx`.
pub(crate) fn available_physical_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPhys)
}

/// How long host copies of textures the title fills must have been idle to
/// be let go, in milliseconds, and how many bytes of them go at most (the
/// longest idle first): none but those of ten minutes while what is in use
/// of the card (`used`: with the holes in our own blocks, which neither
/// targets nor buffers can use, and with what is kept free for others) is under 88 % of its budget, else enough to come
/// down to 85 %. `VICTORY_TEXTURE_KEEP=0`: [`vram_idle_ms`]' older rule,
/// all that are idle; `=1`: that rule with its two longer times.
///
/// (By those times everything idle for 2.5 s went from 75 % of the budget
/// on: 61,000 of them in the first 300 s of session play-1125-0203, at 78 to
/// 80 %, of which 13,000 were made and uploaded again.)
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn vram_keep(budget: u64, used: u64) -> (u64, u64) {
    vram_keep_for(budget, used, crate::residency::pressured())
}

pub(crate) fn vram_keep_for(budget: u64, used: u64, pressured: bool) -> (u64, u64) {
    const GIB: u64 = 1 << 30;
    const KEPT_MS: u64 = 600_000;
    const IDLE_MS: u64 = 5_000;
    const SHORT_MS: u64 = 1_500;
    if budget == 0 {
        return (IDLE_MS, u64::MAX);
    }
    let share = |percent: u64| budget / 100 * percent;
    // On 12 GiB (and smaller) cards or when host RAM is already pressured,
    // start evicting idle textures earlier so DXGI does not demote pages over
    // PCIe into system RAM.
    let (warn_pct, target_pct, urgent_pct) = if pressured || budget <= 12 * GIB {
        (82, 78, 90)
    } else {
        (88, 85, 95)
    };
    if used < share(warn_pct) {
        (KEPT_MS, u64::MAX)
    } else if used < share(urgent_pct) {
        (IDLE_MS, used - share(target_pct))
    } else {
        (SHORT_MS, used - share(target_pct))
    }
}

/// [`vram_keep`] around the texture queue's line `line` (`crate::resource::room_line`,
/// with `VICTORY_ROOM_LINE=1`) instead of the 12 GiB / pressure rule: none go
/// while `used` is 2 % of the budget under it or more, those idle 5 s go down
/// to 5 % under it while it is under 5 % over it, those idle 1.5 s above that.
pub(crate) fn vram_keep_below(budget: u64, used: u64, line: u64) -> (u64, u64) {
    const KEPT_MS: u64 = 600_000;
    const IDLE_MS: u64 = 5_000;
    const SHORT_MS: u64 = 1_500;
    if budget == 0 {
        return (IDLE_MS, u64::MAX);
    }
    let step = budget / 100;
    let aim = line.saturating_sub(5 * step);
    if used < line.saturating_sub(2 * step) {
        (KEPT_MS, u64::MAX)
    } else if used < line + 5 * step {
        (IDLE_MS, used.saturating_sub(aim))
    } else {
        (SHORT_MS, used.saturating_sub(aim))
    }
}

/// Effective idle timeout (in milliseconds) for VRAM-backed host textures,
/// scaled down under VRAM pressure. Never returns less than 1,000 ms so
/// handles not yet recorded into a list or slot remain protected.
///
/// With room on the card nothing has to go: in session play-1125-0127 88,000
/// of them (31 GB) went after 5 s with 7 GB of the card free, and 24,700
/// (12 GB) had to be made and uploaded again.
/// `VICTORY_TEXTURE_KEEP=0`: 5 s there too, as before.
pub(crate) fn vram_idle_ms(video_memory: Option<[u64; 4]>) -> u64 {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_KEEP").is_none_or(|v| v != "0"));
    vram_idle_for(video_memory, keep)
}

fn vram_idle_for(video_memory: Option<[u64; 4]>, keep: bool) -> u64 {
    const KEPT_MS: u64 = 600_000;
    const LONG_MS: u64 = 30_000;
    const NORMAL_MS: u64 = 5_000;
    const MODERATE_MS: u64 = 2_500;
    const HIGH_MS: u64 = 1_000;
    let Some([budget, used, ..]) = video_memory else {
        return NORMAL_MS;
    };
    if budget == 0 {
        return NORMAL_MS;
    }
    let used_pct = (u128::from(used) * 100) / u128::from(budget);
    if used_pct >= 85 {
        HIGH_MS
    } else if used_pct >= 75 {
        MODERATE_MS
    } else if !keep {
        NORMAL_MS
    } else if used_pct >= 68 {
        LONG_MS
    } else {
        KEPT_MS
    }
}

/// Whether memory the card was given stays with it while there is room (on
/// by default; `VICTORY_KEEP_FREED=0`: it is given back as before). A shader
/// that reads past a view (a raw load through a typed, structured or
/// constant buffer view has no end on AMD: `indirect::tests::raw_loads_past_views`)
/// or through a slot that shows wrong data reads whatever lies there, and
/// nothing happens; where memory was given back it is a page fault, and the
/// device is lost. Both losses of 2026-11-25 were reads in memory given back
/// seconds before (a block of textures; a list's scratch and a window of
/// title memory). Kept are: empty blocks of textures ([`crate::pool`]) below
/// 85 % of the card's budget, windows of title memory and staging buffers
/// for five minutes with 12 GiB of the PC's memory free, and 1 GiB of
/// scratch chunks.
pub(crate) fn keep_freed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_FREED").is_none_or(|v| v != "0"))
}

/// Effective idle timeout (in milliseconds) for system-RAM caches (staging
/// buffers, loose shadows, and the mapped pipeline library), scaled down
/// when free physical RAM is low. Never returns less than 2,000 ms.
/// With plenty of it five minutes ([`keep_freed`]).
pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    let effective = match (avail_phys, crate::residency::headroom()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    ram_idle_for(effective, keep_freed() && !crate::residency::limited_host_ram())
}

fn ram_idle_for(avail_phys: Option<u64>, keep: bool) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const KEPT_MS: u64 = 300_000;
    if keep && avail_phys.is_some_and(|avail| avail >= 12 * GIB) {
        return KEPT_MS;
    }
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(avail) = avail_phys else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// How many references are held on a host object (its COM count): ours
/// all, since the host's views and commands hold none. A buffer or texture
/// with one is held by its owner alone: no descriptor slot keeps it
/// (`HostHeap::kept`) and no list (`HostList::keep`).
pub(crate) fn references(object: &impl Interface) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = object.as_raw();
    // SAFETY: a live COM object, whose first three methods are those of
    // `IUnknown` (query, add a reference, release one); the pair leaves the
    // count as it was, and the release returns it. The first is not called.
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

/// Once a second, before a submission starts: lets go of what nothing
/// names any more (copies of windows of title memory, staging buffers,
/// host copies of textures the title fills).
/// `VICTORY_SWEEP=0` keeps everything, as before.
/// `require_post` is used when flights are still in the air. A sweep may
/// proceed then only if the worker actually accepted it; a failed worker
/// startup or send must return to the caller for a settled retry.
fn sweep(require_post: bool) -> bool {
    // The in-place probe and census, if asked for (`VICTORY_INPLACE_PROBE`).
    crate::inplace::tick();
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP").is_none_or(|v| v != "0")) {
        return true;
    }
    // `VICTORY_SWEEP_SPREAD` (off by default; live with `VICTORY_AB`): the
    // sweep's six parts (the profile p4-1129-1516 has the sweep at 1.9 % of
    // the submitting thread, some 19 ms in one go each second, 0.8 % of it
    // `references` on idle textures) run one to a submission, from the second's
    // mark, not all before one submission. The parts are independent calls
    // made on this thread between submissions either way; the same work is
    // done, a second's sweep only ends a few submissions later.
    static STEP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let spread = crate::toggled_off!("VICTORY_SWEEP_SPREAD");
    if require_post && spread {
        return false;
    }
    let step = STEP.load(Ordering::Relaxed);
    if spread && step != 0 {
        sweep_part(step);
        STEP.store(if step >= 6 { 0 } else { step + 1 }, Ordering::Relaxed);
        return true;
    }
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 1000
        || LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return true;
    }
    if spread {
        sweep_part(1);
        STEP.store(2, Ordering::Relaxed);
        return true;
    }
    if sweep_worker::on() && sweep_worker::post() {
        return true;
    }
    if require_post {
        // Only the submitting thread calls `sweep` under the submission lock.
        // Restore the due time so the caller's settled fallback can do the
        // sweep now; otherwise a failed worker would defer memory recovery.
        let _ = LAST.compare_exchange(now, last, Ordering::Relaxed, Ordering::Relaxed);
        return false;
    }
    for step in 1..=6 {
        sweep_part(step);
    }
    true
}

/// Part `step` (1 to 6) of [`sweep`].
fn sweep_part(step: u32) {
    // (Its parts are spans of the timeline: one sweep a second took 24 ms of
    // the submitting thread in run a5b-ab2.)
    match step {
        1 => {
            let _part = crate::timeline::span("sweep: the book checked");
            #[cfg(feature = "diagnostics")]
            crate::book::check();
            let _part = crate::timeline::span("sweep: residency and idle lists");
            crate::residency::refresh();
            if crate::residency::pressured() {
                trim_spare_chunks();
                crate::list::trim_idle();
            } else if crate::residency::limited_host_ram() {
                crate::list::trim_idle();
            }
        }
        2 => {
            let _part = crate::timeline::span("sweep: the pools' room");
            crate::pool::room(host().and_then(|h| h.video_memory()));
        }
        3 => {
            let _part = crate::timeline::span("sweep: the pipeline library");
            crate::pipeline::trim_library();
        }
        4 => {
            let _part = crate::timeline::span("sweep: idle copies of windows");
            crate::shadow::let_go_idle();
        }
        5 => {
            let _part = crate::timeline::span("sweep: idle staging buffers");
            crate::texture::let_go_idle();
        }
        _ => {
            let _part = crate::timeline::span("sweep: idle host textures");
            crate::resource::let_go_idle();
        }
    }
}

/// The number of the newest submission begun, and of the newest of which all
/// before it have finished too.
pub(crate) fn submissions() -> (u64, u64) {
    (STARTED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire))
}

/// Drops `object` once every submission running now has finished: at once
/// if none is.
pub(crate) fn retire<T: 'static>(object: T) {
    // (Those the title made and the host has not begun get the next numbers.)
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    RETIRED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back((started, Retired::Any(Box::new(object))));
}

/// The number after which nothing running or queued now may still use
/// what is let go now: done once [`buried`] reaches it.
pub(crate) fn next_submission() -> u64 {
    STARTED.load(Ordering::Acquire) + crate::queue::queued() + 1
}

/// The newest submission that what was let go before it is safe from, as
/// [`bury`] reckons it ([`bury_lag`] after the newest finished).
pub(crate) fn buried() -> u64 {
    FINISHED.load(Ordering::Acquire).saturating_sub(bury_lag())
}

/// [`retire`] for a resource.
pub(crate) fn retire_resource(object: ID3D12Resource) {
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push_back((started, Retired::Resource(object)));
}

/// What a thread has let go through [`retire_resource_batched`] and not yet
/// handed to [`RETIRED`], each with the submission number it waits for. Handed
/// over when the thread's batch ends (a new submission number, or
/// [`RETIRE_BATCH_MOST`] entries) and when the thread exits: nobody else
/// holds them, and the card may still read a resource in it.
struct RetirePending(Vec<(u64, Retired)>);

impl RetirePending {
    /// Hands what is pending to the shared queue under one lock.
    fn give_over(&mut self) {
        if self.0.is_empty() {
            return;
        }
        RETIRED.lock().unwrap_or_else(|e| e.into_inner()).extend(self.0.drain(..));
    }
}

impl Drop for RetirePending {
    fn drop(&mut self) {
        // (Not dropped here: the card may still read these; they wait in the
        // shared queue for the submissions they name.)
        self.give_over();
    }
}

/// Most entries a thread keeps before it hands them over.
const RETIRE_BATCH_MOST: usize = 256;

thread_local! {
    /// This thread's pending retirements ([`RetirePending`]).
    static RETIRE_PENDING: std::cell::RefCell<RetirePending> = const { std::cell::RefCell::new(RetirePending(Vec::new())) };
}

/// `VICTORY_RETIRE_BATCH`: resources the descriptor slots let go
/// ([`retire_resource_batched`]) are gathered by the thread and queued for
/// burying many at a time. Off by default; read per call in a diagnostics
/// build that names it in `VICTORY_AB` (flipping is safe: each retirement
/// stands alone, and what a thread gathered is handed over by the next one
/// it makes with a new submission number, or when it exits).
pub(crate) fn retire_batch() -> bool {
    crate::toggled_off!("VICTORY_RETIRE_BATCH")
}

/// [`retire_resource`] for the descriptor slots: every dynamic slot a table
/// makes lets go of what it held (the slot was last used by an older list),
/// and with the queue behind one lock every recording thread waited at it for
/// each descriptor (profile prof2-1128-0019: `HostHeap::keep` was 10.9 % of
/// the list threads' CPU, 6.4 % of it the lock, taken once per descriptor).
/// With `VICTORY_RETIRE_BATCH` the thread keeps what it lets go while the
/// submission number stays the same and hands it over under one lock. The
/// number each resource waits for is the one it had when it was let go, so
/// nothing is dropped earlier than before; [`bury`] reads the queue in order
/// and a batch handed over late only delays what stands behind it. Runs on
/// the recording threads.
pub(crate) fn retire_resource_batched(object: ID3D12Resource) {
    if !retire_batch() {
        return retire_resource(object);
    }
    let started = STARTED.load(Ordering::Acquire) + crate::queue::queued();
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    let mut object = Some(object);
    // Err: the thread is ending and its storage gone; `object` stays.
    let _ = RETIRE_PENDING.try_with(|pending| {
        let mut pending = pending.borrow_mut();
        // `VICTORY_LT_RETIRE_COARSE=1` (off by default; live with `VICTORY_AB`):
        // the batch is handed over when its oldest entry waits for a
        // submission 8 or more before the newest, not at every new number
        // (a list sent is a new number, so a thread handed over once per
        // list). Each entry keeps the number it was let go at, so nothing
        // is buried earlier than before; the queue is read in order and
        // entries of several threads already interleave, so an entry that
        // arrives later only waits for it. At most 256 entries and 8
        // submissions of a thread's let-go resources stay a little longer.
        let handover = if crate::asked_for!("VICTORY_LT_RETIRE_COARSE") {
            pending.0.first().is_some_and(|(at, _)| started.saturating_sub(*at) >= 8)
        } else {
            pending.0.last().is_some_and(|(at, _)| *at != started)
        };
        if handover || pending.0.len() >= RETIRE_BATCH_MOST {
            pending.give_over();
        }
        if let Some(object) = object.take() {
            pending.0.push((started, Retired::Resource(object)));
        }
    });
    if let Some(object) = object {
        RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push_back((started, Retired::Resource(object)));
    }
}

/// How many submissions later than it could (the last one that may use it
/// has finished) an object let go is dropped, and a host list that has run
/// is reset, about two frames: the device losses of the night of 2026-11-25
/// were page faults in memory nothing of ours named any more, at no command
/// in particular. Objects let go while nothing runs wait as well: lists
/// recorded and not yet sent may name them. `VICTORY_BURY_LAG=0`: not.
fn bury_lag() -> u64 {
    static LAG: OnceLock<u64> = OnceLock::new();
    *LAG.get_or_init(|| {
        let default = if crate::residency::limited_host_ram() { 16 } else { 64 };
        std::env::var("VICTORY_BURY_LAG").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    })
}

/// Drops what waited for submissions up to `finished` ([`bury_lag`]). The
/// numbers come in order, but for threads that overtake each other: one of
/// those is dropped a little later than it could be.
fn bury(finished: u64) {
    let finished = finished.saturating_sub(bury_lag());
    let done: Vec<(u64, Retired)> = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let n = retired.iter().take_while(|(at, _)| *at <= finished).count();
        if n == 0 {
            return;
        }
        retired.drain(..n).collect()
    };
    // Releasing them frees card and PC memory in the kernel: on the thread
    // that lands flights it held up the next landing, and so the title's
    // fence (run tl3: 24 ms a frame of that thread after the title was
    // told). A thread of its own lets them go.
    static ASIDE: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Vec<(u64, Retired)>>>>> = OnceLock::new();
    let aside = ASIDE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<(u64, Retired)>>();
        std::thread::Builder::new()
            .name("victory-bury".into())
            .spawn(move || {
                // Nothing waits for it: under the title's recorders with `VICTORY_HELPERS_LOW`.
                crate::cores::register_off_chain_thread();
                rx.into_iter().for_each(drop)
            })
            .ok()?;
        Some(Mutex::new(tx))
    });
    match aside {
        Some(tx) => {
            if let Err(back) = tx.lock().unwrap_or_else(|e| e.into_inner()).send(done) {
                drop(back.0);
            }
        }
        None => drop(done),
    }
}

/// Objects [`retire`] dropped at once (no submission was running) and
/// kept until a running submission finished, since the start.
static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the layer did to the host's objects lately, newest last (sweeps
/// that let host copies go, pipeline library calls, saves and trims): said
/// once when the host device is removed ([`log_removal_context`]), with
/// what the submitting thread and the pipeline workers were doing at that
/// moment. A device the driver removes "internally" names no command, and
/// the pass that happens to notice first names only the view it was at:
/// the three such losses of runs 72, 73 and 82 each came within 5 ms of a
/// pipeline library call that no line of the log tied to them.
/// `VICTORY_TRAIL=0`: nothing is kept and nothing is said.
static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
/// The entries kept.
const TRAIL_MOST: usize = 96;
/// Periodic idle sweep lines kept apart from [`TRAIL`] so once-per-second
/// sweeps do not push out structural events and slow submissions before a crash.
static SWEEP_TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
const SWEEP_TRAIL_MOST: usize = 12;

fn trail_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TRAIL").is_none_or(|v| v != "0"))
}

/// Microseconds since the first call.
pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// The calling thread, as the log's other lines name threads.
pub(crate) fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

fn push_trail(
    ring: &Mutex<std::collections::VecDeque<(u64, u32, String)>>,
    limit: usize,
    what: impl FnOnce() -> String,
) {
    if !trail_on() {
        return;
    }
    let entry = (now_us(), thread_id(), what());
    let mut trail = ring.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= limit {
        trail.pop_front();
    }
    trail.push_back(entry);
}

/// Notes something done to the host's objects ([`TRAIL`]); `what` is only
/// run when the trail is kept.
pub(crate) fn trail(what: impl FnOnce() -> String) {
    push_trail(&TRAIL, TRAIL_MOST, what);
}

/// Notes an idle sweep pass ([`SWEEP_TRAIL`]) without displacing structural events in [`TRAIL`].
pub(crate) fn trail_sweep(what: impl FnOnce() -> String) {
    push_trail(&SWEEP_TRAIL, SWEEP_TRAIL_MOST, what);
}

/// What the submitting thread is doing (0 nothing: between submissions,
/// 1 preparing one, 2 waiting for the card to run it, 3 copying back what
/// it wrote), the lists of that submission, and since when ([`now_us`]).
static SUBMITTING: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}

/// When a poll of the host device last found it alive ([`now_us`] plus one;
/// 0: none yet). Kept by the awake thread (`awake.rs`: it asks the device each
/// time a send it made has run, some 500 times a second while the title
/// submits), so that the first failure of a removal can be placed within a few
/// milliseconds. The passes that poll while they make views or textures
/// (`draw.rs`) notice a removal after it happened, wherever it was in the
/// frame: what they were doing is no sign of its cause.
static LAST_ALIVE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A poll of the host device found it alive.
pub(crate) fn note_alive() {
    LAST_ALIVE_US.store(now_us() + 1, Ordering::Relaxed);
}

/// What the submitting thread was doing when the host device went, the
/// pipeline library's state, and the trail. Flights already sent may still
/// be on the card even when this thread is between submissions.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let alive = match LAST_ALIVE_US.load(Ordering::Relaxed) {
        0 => "no poll of the awake thread found the device alive".to_string(),
        at => format!("the device was last found alive {:.1} ms before this line (the awake thread's poll)", ms(at - 1)),
    };
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    let mut text = format!(
        "the submitting thread was {phase}, of {} lists, for {:.1} ms; {alive}; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::library_removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed),
        FINISHED.load(Ordering::Relaxed),
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    let sweeps = SWEEP_TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if !sweeps.is_empty() {
        let _ = write!(text, "; the last {} idle sweeps, newest last:", sweeps.len());
        for (at, thread, what) in sweeps.iter() {
            let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
        }
    }
    text
}

/// Says [`removal_context`] in the log, once: called by whoever finds the
/// host device removed.
pub(crate) fn log_removal_context() {
    // Held to the end: a second thread that finds the device removed waits here until the first has said all,
    // so its own failure does not end the run with the data half said.
    static SAID: Mutex<bool> = Mutex::new(false);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if std::mem::replace(&mut *said, true) {
        return;
    }
    // The runtime's own data first and in every build: the context below reads the pipeline
    // library's file (up to 2 s of page-ins on a PC short of memory), and the run ends at the
    // first failure that reports (the removal of the 4th of December: its context line never
    // came out).
    if let Some(host) = host() {
        // SAFETY: a plain query.
        let reason = unsafe { host.device.GetDeviceRemovedReason() }.err().map_or(0, |e| e.code().0 as u32);
        let mut data = host.removal_data(&[]);
        // A removal the runtime calls "unknown" (no hang, no fault, no page fault) leaves no
        // faulting address: the card's memory as the system counted it is the one number that
        // tells a card that was full (the 4th of December removals ran at 9+ of 12 GB with the PC
        // short of memory) from a fault of ours. It is asked here, after the removal, which the
        // adapter still answers.
        if let Some([own, shared]) = host.video_memory_groups() {
            data.push_str(&format!(
                "; card memory in use {} of {} MB (PC's shared {} of {} MB)",
                own[1] >> 20,
                own[0] >> 20,
                shared[1] >> 20,
                shared[0] >> 20
            ));
        }
        tracing::error!(
            reason = format_args!("{reason:#x}"),
            id = "E-GPU-HOST-DEVICE-REMOVED-DATA",
            "device-removed data{}",
            if data.is_empty() { "; none" } else { &data }
        );
    }
    if trail_on() {
        tracing::error!(id = "E-GPU-HOST-WHEN-HOST-DEVICE-WENT", "when the host device went: {}", removal_context());
    }
}

/// Time spent in submissions since the last frame-rate line, in
/// microseconds: preparing them on the CPU (title memory copies, texture
/// detiling), then waiting for the GPU.
static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// After submissions: shader-written ranges compared and copied back into
/// title memory (microseconds, bytes that differed), since the last
/// frame-rate line.
static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// The card's clock, for the frame line of every run, in microseconds since
/// the last one: how long the card had nothing of ours queued; how much of
/// that while the thread that holds the submission lock was working (the
/// card idle behind us: preparing and copying back are done with the card
/// standing); and how long that thread stood waiting for the card.
///
/// Every send of lists to the queue is followed by a signal on a fence of
/// the clock's own ([`Host::card_sent`]). A thread of the clock waits for
/// the newest signal and notes the moment the card reached it with nothing
/// newer sent; the next send ends that idle stretch.
static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the thread that holds the submission lock: the microseconds it has
/// worked so far (preparing, copying back; not its waits for the card), and
/// since when it works now ([`now_us`] plus one; 0: it does not).
static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The thread that holds the submission lock starts (`on`) or stops
/// working; whether it worked until now.
fn working(on: bool) -> bool {
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

/// [`WORKING`] as of now: microseconds worked so far.
fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 { (now_us() + 1).saturating_sub(since) } else { 0 };
    WORKING[0].load(Ordering::Relaxed) + now
}

/// The last value the host queue's fence was told to reach (a signal is sent
/// right after the flight's lists; the value is noted just before it, so it
/// may be one the card is still to be given). What a landing that runs on a
/// queue of its own waits for ([`signalled`]).
static LAST_SIGNALLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The host queue's fence and the last value signalled on it: a queue that
/// waits for it runs after every flight submitted so far (flights not yet
/// recorded into the host queue are not in it).
pub(crate) fn signalled() -> Option<(ID3D12Fence, u64)> {
    let host = host()?;
    Some((host.fence.clone(), LAST_SIGNALLED.load(Ordering::Acquire)))
}

/// The thread that holds the submission lock stood waiting for the card
/// from `since` until now ([`CARD_CLOCK_US`]).
fn stood(since: std::time::Instant) {
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// What [`CARD_CLOCK_US`] is measured with.
struct CardClock {
    fence: ID3D12Fence,
    /// Signals sent so far; and, while the card has reached the last of
    /// them, since when and what [`worked`] said then.
    state: Mutex<(u64, Option<(std::time::Instant, u64)>)>,
    sent: std::sync::Condvar,
}

// SAFETY: a fence (free-threaded) behind a lock.
unsafe impl Send for CardClock {}
// SAFETY: as above.
unsafe impl Sync for CardClock {}

/// The clock's thread: waits for the newest signal sent and notes when the
/// card got there with nothing newer behind it.
fn card_clock_watch(clock: &'static CardClock) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.0 == seen {
                state = clock.sent.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.0
        };
        // SAFETY: the clock's fence and this thread's event.
        unsafe {
            if clock.fence.SetEventOnCompletion(target, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.0 == target && state.1.is_none() {
            state.1 = Some((std::time::Instant::now(), worked()));
        }
    }
}

/// For the frame-rate line: [`CARD_CLOCK_US`] per frame, `ms` being the
/// frame's time.
fn card_clock_line(frames: f64, ms: f64) {
    let [idle, behind, stood] = [0, 1, 2].map(|i| CARD_CLOCK_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
    tracing::info!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest while the title \
         had not submitted; the submitting thread stood waiting for the card {stood:.1} ms",
        if ms > 0.0 { (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0) } else { 0.0 }
    );
}

/// Of the preparing: title memory copies (microseconds, bytes) and texture
/// refreshes (microseconds, bytes hashed), since the last frame-rate line.
pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 4] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Host buffers made since the start, as (count, bytes): in the upload heap
/// (staging, list scratch), shared with the processor (host copies of title
/// memory) and the graphics card's own (indirect arguments, twins' copies).
/// For the memory line: against what is alive, they show what was let go.
pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// What of that is alive now, for the memory line (`MADE` counts what was
/// ever made: 42,607 upload buffers, 77.9 GB, in five minutes of run 60,
/// and nothing said how many were alive): host lists; the lists' scratch
/// chunks and their bytes; of those, the chunks no list holds (kept for the
/// next list, [`Spare`]) and their bytes; chunks taken from those kept
/// instead of made, since the start; and the lists' other upload buffers
/// (texture data copied from buffers, scratch too big for a chunk) and
/// their bytes.
pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// The most host lists alive at once since the start: the driver keeps the
/// memory of a list and its allocator after they are let go (some 0.7 MB
/// each made, more as commands are recorded), for lists made later.
pub(crate) static ALIVE_PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// About host lists, for the memory line: lists made by the host since the
/// start; preludes made (a list's second allocator and list, made when it
/// first needs one, [`lazy_prelude`]); and, in diagnostics builds, the
/// bytes the process's private memory grew by while lists were being made
/// (what a list costs: host objects with the driver's command memory; 631
/// lists were alive in run 65, each with a prelude it may never use).
/// Then the lists alive that were never reset since they were made: the
/// host sides of title lists the title made and has not used (a host list
/// cost 0.68 MB of private memory in run 69: 431 MB for the 632 the title
/// makes at its start).
pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The process's private bytes.
pub(crate) fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

/// What the runtime does when the host GPU fails for good: report it like a
/// crash and end the run. The console has no such state, and carrying on
/// draws nothing at seconds per frame.
static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

/// Sets what a host GPU failure does (the runtime's crash report).
pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

/// Ends the run on a host GPU failure: what failed, the removal reason and
/// the debug layer's first error, if any (`VICTORY_D3D12_DEBUG=1` in a
/// diagnostics build names the command).
pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    let mut text = what.to_string();
    if let Some(host) = host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            text.push_str(&format!("; device removed: {e}"));
            log_removal_context();
            text.push_str(&host.removal_data(&[]));
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; a diagnostics build with VICTORY_D3D12_DEBUG=1 names the command",
            ),
            None => {}
        }
    }
    tracing::error!(id = "E-GPU-HOST-EVENT", "{text}");
    // Tests have no log: the reason goes to their output.
    #[cfg(test)]
    eprintln!("host GPU failure: {text}");
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}

/// Lets the runtime's background shader work (the driver compiling shaders
/// again on the "D3D Background Thread"s) run, or stops it. It can change
/// while the title runs (`VICTORY_AB=..,VICTORY_D3D12_BACKGROUND_OFF`).
/// Whether the runtime took it.
#[cfg(windows)]
pub(crate) fn background_work(device: &ID3D12Device, allowed: bool) -> bool {
    let Ok(device6) = device.cast::<ID3D12Device6>() else {
        return false;
    };
    let mode = if allowed {
        D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED
    } else {
        D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK
    };
    // SAFETY: a call on a live device, with no event or cancel token.
    unsafe { device6.SetBackgroundProcessingMode(mode, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, None) }.is_ok()
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

/// The host GPU if it is made already.
#[cfg(feature = "diagnostics")]
pub(crate) fn made_host() -> Option<&'static Host> {
    HOST.get()?.as_ref()
}

/// The queue waits that stand for something the CPU signals (the card
/// stands there, doing nothing of ours), for `card_split`'s line. Only the
/// heaps' wait is stamped (see `card_split` for why not the others).
#[derive(Clone, Copy)]
pub(crate) enum WaitSite {
    /// The heaps' records under `HEAPS_ON_CARD`.
    Heaps,
}

/// `queue.Wait(fence, value)`; with `VICTORY_GPU_TIMING_LISTS` in a
/// diagnostics build, the card's clock is read just before and after it
/// (`card_split`). With the switch off it is the plain call.
///
/// # Safety
///
/// As `ID3D12CommandQueue::Wait`.
pub(crate) unsafe fn queue_wait(
    queue: &ID3D12CommandQueue,
    site: WaitSite,
    fence: &ID3D12Fence,
    value: u64,
) -> windows::core::Result<()> {
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the caller's.
        unsafe { card_split::wait(queue, site, fence, value) }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = site;
        // SAFETY: the caller's.
        unsafe { queue.Wait(fence, value) }
    }
}

impl Host {
    pub(crate) fn hudless_copy_completed(&self) -> u64 {
        // SAFETY: this is the live direct-queue submission fence.
        unsafe { self.fence.GetCompletedValue() }
    }
}

/// The host GPU, created on first use; `None` without one (a run then
/// behaves as before: nothing executes).
pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => Some(host),
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-D3D12-DEVICE-COMMAND", "no host D3D12 device; command lists will not run");
            None
        }
    })
    .as_ref()
}

fn create() -> windows::core::Result<Host> {
    // SAFETY: plain D3D12 object creation with valid descriptions.
    unsafe {
        // The debug layer only in builds with diagnostics.
        let debug = cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_DEBUG");
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, id = "E-GPU-HOST-D3D12-DEBUG-LAYER", "no D3D12 debug layer"),
            }
            // GPU-based validation (`VICTORY_D3D12_GBV`): out-of-range
            // descriptor heap indices and the like become messages naming
            // the command instead of page faults. Without state tracking
            // (directly indexed textures are not transitioned).
            if crate::switch::on("VICTORY_D3D12_GBV")
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::info!("GPU-based validation on");
            }
        }
        // Diagnostics: device-removed data (the command that faulted, the
        // faulting address), read when the device is removed.
        if dred_any() || dred_page_faults() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                if dred_on() || dred_light() {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                if dred_light()
                    && let Ok(settings) = dred.cast::<ID3D12DeviceRemovedExtendedDataSettings1>()
                {
                    // Light keeps the operation counters without the optional marker contexts.
                    settings.SetBreadcrumbContextEnablement(D3D12_DRED_ENABLEMENT_FORCED_OFF);
                }
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                tracing::info!(
                    breadcrumbs = dred_on() || dred_light(),
                    markers = dred_on(),
                    "crash tracing on (device-removed data)"
                );
            } else if dred_any() {
                tracing::warn!(id = "E-GPU-HOST-CRASH-TRACING-ASKED-THERE", "crash tracing asked for and not there: no device-removed data settings");
            } else {
                tracing::info!("device-removed data not there: a removal will name its reason only");
            }
        }
        let mut device: Option<ID3D12Device> = None;
        // Diagnostics: the software adapter, on which a shader's wild access
        // is an access violation in this process (a crash report with the
        // address and instruction) instead of a GPU fault and driver reset.
        if cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_WARP") {
            let adapter = warp_adapter()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
            tracing::info!("host device on the software adapter (WARP)");
        } else {
            // Tests: the fastest card, as the game runs on, not the first one
            // DXGI lists (an integrated GPU on a PC with two).
            #[cfg(test)]
            D3D12CreateDevice(test_adapter().as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device)?;
            #[cfg(not(test))]
            D3D12CreateDevice(chosen_adapter().and_then(|a| a.cast::<windows::core::IUnknown>().ok()).as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device)?;
            // Whether a GPU hang ends the run or freezes the PC (#1054).
            crate::tdr::log();
        }
        let device = device.ok_or_else(windows::core::Error::empty)?;
        // Before anything is made with it (`VICTORY_RECORD`).
        #[cfg(feature = "diagnostics")]
        crate::replay::record::from_env(&device);
        // `VICTORY_D3D12_BACKGROUND=0`: the runtime's background work (the
        // driver compiling shaders again on the "D3D Background Thread"s,
        // for minutes after pipelines were made or loaded) is switched off.
        // An experiment: while those threads ran, the same shot took
        // 1,000-1,200 ms a frame, and 830-950 ms from the moment they
        // stopped (run 54, 08:32:01 to 08:32:06). Left as it is by default:
        // whether the card is slower with the shaders it then keeps is not
        // known.
        if std::env::var_os("VICTORY_D3D12_BACKGROUND").is_some_and(|v| v == "0") {
            let ok = background_work(&device, false);
            tracing::info!(ok, "the host's background shader work is switched off (VICTORY_D3D12_BACKGROUND=0)");
        }
        // the widest wave the GPU runs: 32 (NVIDIA) gets console wave64 compute programs whose
        // cross-lane code stays in 32-lane halves translated for waves of 32
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
        {
            tracing::info!(min = o1.WaveLaneCountMin, max = o1.WaveLaneCountMax, "host wave lanes");
            victory_shader::emit::set_host_max_wave(o1.WaveLaneCountMax);
            // (RDNA has waves of 32 and 64, the vendor's older cards of 64 alone.)
            let amd = crate::indirect::amd(&device);
            victory_shader::emit::set_host_rdna(amd && o1.WaveLaneCountMin == 32 && o1.WaveLaneCountMax == 64);
        }
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        // Streamline is given the device (DLSS, `VICTORY_DLSS`); for frame
        // generation (`VICTORY_FRAMEGEN`) the direct queue is made through
        // its device proxy.
        let queue: ID3D12CommandQueue = match crate::streamline::device_made(&device) {
            Some(queue) => queue,
            None => device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?,
        };
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let rtvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let dsvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })?;
        let dsv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        tracing::info!("host D3D12 device ready");
        Ok(Host {
            device,
            queue,
            fence,
            submitted: Mutex::new(0),
            event,
            rtvs,
            rtv_size,
            dsvs,
            dsv_size,
            next_dsv: AtomicU32::new(0),
            messages,
            next_rtv: AtomicU32::new(0),
            presenter: Mutex::new(None),
            adapter,
            fallback_view: OnceLock::new(),
            fallback_sampler: OnceLock::new(),
        })
    }
}

impl Host {
    /// The driver's version, as the system counts it (0: not known).
    pub(crate) fn driver(&self) -> i64 {
        let adapter = self.adapter.as_ref();
        // SAFETY: a plain query.
        adapter.map_or(0, |a| unsafe { a.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or(0))
    }
}

/// The adapter the tests that run on a card make their device on: the
/// high-performance one (`EnumAdapterByGpuPreference`), `None` (the default
/// adapter) when DXGI has no such listing. A PC with an integrated GPU and a
/// discrete card lists the integrated one first, which `D3D12CreateDevice(None, ..)`
/// takes.
#[cfg(test)]
pub(crate) fn test_adapter() -> Option<windows::core::IUnknown> {
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory
            .EnumAdapterByGpuPreference::<IDXGIAdapter>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .ok()?
            .cast()
            .ok()
    }
}

/// `VICTORY_ADAPTER=<part of a card's name>`: the card the title runs on, the first whose name holds
/// that text (no difference of case). Unset, empty or held by no card: `None`, the system's first.
pub(crate) fn chosen_adapter() -> Option<windows::Win32::Graphics::Dxgi::IDXGIAdapter1> {
    let asked = std::env::var("VICTORY_ADAPTER").ok().filter(|a| !a.trim().is_empty())?.trim().to_lowercase();
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: windows::Win32::Graphics::Dxgi::IDXGIFactory1 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        (0..).map_while(|i| factory.EnumAdapters1(i).ok()).find(|a| {
            a.GetDesc1().is_ok_and(|d| String::from_utf16_lossy(&d.Description).to_lowercase().contains(&asked))
        })
    }
}

/// DXGI may return hardware for `EnumWarpAdapter` (notably under Proton).
/// Reject it before creating a device in diagnostics' software-only mode.
pub(crate) fn warp_adapter() -> windows::core::Result<IDXGIAdapter> {
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter()?;
        let desc = adapter.cast::<IDXGIAdapter1>()?.GetDesc1()?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
            tracing::warn!(
                vendor = format_args!("{:#x}", desc.VendorId),
                flags = format_args!("{:#x}", desc.Flags),
                id = "E-GPU-HOST-DXGI-DID-IDENTIFY-WARP",
                "DXGI did not identify the WARP adapter as software; refusing device"
            );
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
        Ok(adapter)
    }
}

#[cfg(test)]
mod tests;
mod budget_retry;

/// The batches of clamped records in one scratch buffer
/// ([`HostList::batch_place`]).
const BATCHES: u32 = 8;

/// A host command list (its allocator: [`allocators`]).
pub(crate) struct HostList {
    /// The queue the list's type runs on (`VICTORY_ASYNC_COMPUTE`): a list
    /// can only run on a queue of its own type (a compute list on the direct
    /// queue removes the device, checked with `examples/list_type_probe.rs`),
    /// so it is fixed when the list is made. Direct for every list unless
    /// the switch is on and the title's list is a compute list.
    pub(crate) engine: two_queues::Engine,
    /// With barriers held and joined (`rec`).
    pub(crate) list: rec::Rec,
    /// Work for submission time, in recorded order.
    deferred: crate::light::Light<Deferred>,
    /// Upload memory for data the list's draws make (expanded vertices),
    /// reused after a reset.
    scratch: crate::light::Light<Scratch>,
    /// Host texture states the list assumes, by host copy: at its start and
    /// at its end. Lists are recorded on many threads and run in submission
    /// order, so the transitions from a texture's real state are made at
    /// submission, in `prelude`. Holding the copies keeps every texture the
    /// list names alive until it is reset, even if the title releases the
    /// resource first.
    states: crate::light::Light<States>,
    /// What the list does with depth textures that have a colour twin, by
    /// twin ([`TwinUse`]).
    twins: crate::light::Light<std::collections::HashMap<usize, TwinUse>>,
    /// The list that runs those transitions just before this one, taken
    /// from [`PRELUDES`] when the list is submitted with such transitions
    /// and given back when it is reset ([`lazy_prelude`]).
    prelude: Mutex<Option<StatePrelude>>,
    /// With `VICTORY_ASYNC_COMPUTE`, of a compute list: the direct list that
    /// moves textures out of the states a compute queue cannot leave
    /// (render target, depth, pixel shader read, ...) before the list's
    /// prelude, taken and given back as [`HostList::prelude`] is.
    handoff: Mutex<Option<StatePrelude>>,
    /// The pipelines the list binds, for reports of slow submissions.
    pipelines: std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>,
    /// What its indirect executions ran, for the report of a removed device.
    #[cfg(feature = "diagnostics")]
    indirects: indirects::Shared,
    /// Mapped indirect-work budget and clamp notes, zeroed per recording.
    budget: budget_retry::RetryBudget<(ID3D12Resource, usize)>,
    /// The same words in the card's own memory ([`card_budget`]), which the
    /// clamp uses instead when there is one: zeroed in the list before its
    /// first clamp, its notes copied to `budget` when the list closes.
    card_budget: OnceLock<Option<ID3D12Resource>>,
    /// Device-local scratch buffer for clamped indirect arguments (`indirect`),
    /// grown to the largest indirect execution recorded on the list.
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    /// Scratch buffers of the batched clamps (`crate::indirect::batch`), and
    /// how many batches of this recording have a place in them.
    batch_args: Mutex<(Vec<ID3D12Resource>, u32)>,
    /// Current D3D12 state of the unified BVH arena buffer if this list used it
    /// under `VICTORY_BVH_FAST_MEM=1` (returned to `COMMON` at `close`).
    arena_state: Mutex<Option<(ID3D12Resource, D3D12_RESOURCE_STATES)>>,
    /// What the list moved on the card out of the card's own memory (`place.rs`).
    card_fill: Mutex<place::CardFill>,
    /// Refreshes of host copies that a thread of ours is still finding, and
    /// where among the list's steps they belong ([`aside`]).
    coming: Mutex<Option<(usize, std::sync::Arc<aside::Coming>)>>,
    /// Another number each time something changes that what a draw reads
    /// depends on ([`HostList::changed_something`]); no two lists have the
    /// same.
    epoch: std::sync::atomic::AtomicU64,
    /// Pipelines this list has put in `Deferred::bound` already, by address, in
    /// a small table without a lock (`VICTORY_BIND_PIPELINE_MEMO`). An entry
    /// is only ever set after the pipeline is in the set, and the table is
    /// cleared with the set (`reset`), so a hit says what the set would.
    bound_seen: [std::sync::atomic::AtomicUsize; 8],
    /// The key `first_use_heap` last found taken (`VICTORY_HEAP_BUFFERS_MEMO`);
    /// cleared with `Deferred::textures` (`reset`).
    heap_seen: std::sync::atomic::AtomicUsize,
    /// Keys `first_use` found taken (`VICTORY_LT_FIRST_USE_MEMO`), in a small
    /// table without a lock; cleared with `Deferred::textures` (`reset`).
    use_seen: [std::sync::atomic::AtomicUsize; 4],
    /// Some depth twin of the list may be marked `writing`
    /// (`VICTORY_TWINS_WRITTEN_FLAG`): set where the mark is, cleared where
    /// `twins_written` takes every mark off.
    twins_writing: std::sync::atomic::AtomicBool,
    /// The title calls that may record into the list ([`HostList::title_call`]).
    title_calls: std::sync::atomic::AtomicU64,
    /// The run of indirect executions the list's last one belongs to
    /// ([`crate::indirect::merge`]), and its execution if it is held back.
    indirect_run: crate::light::Light<Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>>,
    /// Whether an execution is held back.
    holding: std::sync::atomic::AtomicBool,
    /// The upscaling (`crate::streamline`) recorded in the list, noted for
    /// the present after its submission; 0 for none.
    upscale: std::sync::atomic::AtomicU64,
    /// The copy of the colour without the interface (`crate::streamline`)
    /// recorded in the list, noted likewise; 0 for none.
    hudless: std::sync::atomic::AtomicU64,
    /// Left open and empty, as made or reset, for the title's next reset
    /// ([`HostList::leave_open`]): that reset finds nothing to undo. The
    /// list's title calls and epoch then, each plus one (0: not left open).
    left_open: [std::sync::atomic::AtomicU64; 2],
    /// Counts the list in [`ALIVE`] while it lives.
    _alive: Counted,
    /// The texts of the markers `note_op` set, in order (for device-removed
    /// data without marker texts), with the host GPU range a copy reads.
    #[cfg(feature = "diagnostics")]
    notes: std::sync::Arc<Mutex<Vec<Note>>>,
    /// With `VICTORY_GPU_TIMING`: a GPU timestamp before each noted command
    /// and at the end, and where they are read back.
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
    /// Whether the last recording of the list ended in a resolve into the
    /// read-back buffer: the heap and buffer outlive resets, so without it a
    /// list recorded with timing off and read with timing on (a live
    /// `VICTORY_AB` flip) would show the previous use's stamps.
    #[cfg(feature = "diagnostics")]
    resolved: std::sync::atomic::AtomicBool,
    /// With `VICTORY_GPU_TIMING_LISTS` (or either timing): the timestamps at
    /// the list's and its prelude's first and last command (`card_time`).
    #[cfg(feature = "diagnostics")]
    list_stamps: OnceLock<Option<card_time::ListStamps>>,
    /// Which of those the current recording holds (`card_time`'s bits).
    #[cfg(feature = "diagnostics")]
    list_stamped: std::sync::atomic::AtomicU8,
    /// An event of `VICTORY_MARKS` is open in the list.
    #[cfg(feature = "diagnostics")]
    marked: std::sync::atomic::AtomicBool,
}

impl Drop for HostList {
    fn drop(&mut self) {
        crate::streamline::hudless_discarded(*self.hudless.get_mut());
    }
}


/// An allocator and a closed list of its own.
type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

/// A list's prelude, whose allocator is shared with others ([`allocators`]).
type StatePrelude = std::sync::Arc<allocators::Pooled>;

/// Whether the new host list each of the title's lists gets when it is
/// submitted is left open for the title's next reset ([`HostList::leave_open`];
/// `VICTORY_FRESH_OPEN=0`: closed at once and reset again, as before). What
/// runs on the card is the same: those lists are empty either way.
fn fresh_open() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRESH_OPEN").is_none_or(|v| v != "0"))
}

/// Since the last frame line: host lists left open ([`fresh_open`]), the
/// title's resets that found one so and did nothing to it, and those closed
/// after all (submitted again without a reset, or recorded into before it).
static FRESH_OPEN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`FRESH_OPEN`], for the frame-rate line.
fn fresh_open_line(frames: f64) {
    let [open, kept, closed] = [0, 1, 2].map(|i| FRESH_OPEN[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if open + kept + closed > 0.0 {
        tracing::info!(
            "new host lists for the title's lists left open per frame (VICTORY_FRESH_OPEN=0: closed at once): {open:.1}, \
             {kept:.1} resets of the title found them so and had nothing to undo, {closed:.2} closed after all"
        );
    }
}

/// Whether a host list's prelude is made when the list first needs one. A
/// prelude runs the texture transitions and twin copies a list needs before
/// it; lists that name no texture never have one, and every host list was
/// made with one all the same: twice the host objects per list, for the
/// title's 630 lists and for every list made anew.
/// `VICTORY_LAZY_PRELUDE=0`: made with the list, as before.
fn lazy_prelude() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAZY_PRELUDE").is_none_or(|v| v != "0"))
}

/// Preludes no list holds: a list takes one when it is submitted with
/// transitions and gives it back at its reset, when it has run. The driver
/// keeps some 0.7 MB for each allocator and list made, and does not give it
/// back to the system when they are let go: a prelude kept by every host
/// list alive, idle ones and those the title holds, was some 1,300 of them
/// (run ram1). Past [`PRELUDES_KEPT`] spare ones, they are let go.
static PRELUDES: Mutex<Vec<StatePrelude>> = Mutex::new(Vec::new());
/// The same for compute lists (`VICTORY_ASYNC_COMPUTE`): a prelude runs on the
/// queue of the list it is for, so its type is that list's.
static PRELUDES_COMPUTE: Mutex<Vec<StatePrelude>> = Mutex::new(Vec::new());
const PRELUDES_KEPT: usize = 64;

/// The pool of preludes of the type `engine` runs.
fn prelude_pool_of(engine: two_queues::Engine) -> &'static Mutex<Vec<StatePrelude>> {
    match engine {
        two_queues::Engine::Direct => &PRELUDES,
        two_queues::Engine::Compute => &PRELUDES_COMPUTE,
    }
}

/// The D3D12 list type that runs on queue `engine`.
pub(crate) fn list_type(engine: two_queues::Engine) -> D3D12_COMMAND_LIST_TYPE {
    match engine {
        two_queues::Engine::Direct => D3D12_COMMAND_LIST_TYPE_DIRECT,
        two_queues::Engine::Compute => D3D12_COMMAND_LIST_TYPE_COMPUTE,
    }
}

/// Whether preludes go back to [`PRELUDES`] at their list's reset
/// (`VICTORY_PRELUDE_POOL=0`: each list keeps its own, as before).
fn prelude_pool() -> bool {
    crate::toggled!("VICTORY_PRELUDE_POOL")
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Timestamps per list (diagnostics); commands past them are not timed.
#[cfg(feature = "diagnostics")]
const STAMPS: u32 = 4096;

/// A marker's text and the host range its command reads (diagnostics).
#[cfg(feature = "diagnostics")]
type Note = (String, Option<(u64, u64)>);

type States = std::collections::HashMap<
    usize,
    (u32, u32, std::sync::Arc<crate::resource::HostTexture>),
>;

/// What a list does with a depth texture that has a colour twin
/// ([`crate::resource::Twin`]). Lists are recorded on many threads and run
/// in submission order, so a list cannot know which side an earlier list
/// leaves behind: it notes which sides it uses as it finds them, and its
/// prelude copies one side into the other at submission if that side is
/// behind then. From its first use of a side on, the list knows.
struct TwinUse {
    /// The depth texture (the title resource's host copy) and its twin.
    depth: std::sync::Arc<crate::resource::HostTexture>,
    twin: std::sync::Arc<crate::resource::Twin>,
    /// The sides (depth texture, twin) the list uses as it finds them.
    needs: [bool; 2],
    /// Whether each side lacks what the other was written last, where the
    /// list is now; `None`: as the list found it.
    behind: [Option<bool>; 2],
    /// The draw or dispatch being prepared writes the twin.
    writing: bool,
    /// The depth plane's twin holds what the plane lacks although the list
    /// copied the twins since: the plane's pass waits for the list's close.
    late: bool,
}

/// The pass that draws the twin of a depth plane into the plane: one
/// triangle over each mip of each slice, its pixel shader writing the
/// twin's texel as the depth, with the depth test "always" and no stencil
/// (the stencil plane is copied through a buffer and not touched here).
///
/// A 16-bit twin holds whole steps of 1/65535, and the depth written is
/// the step times the float nearest 1/65535 (0x37800080). That is how
/// The title's tiled lighting computes the depth of the
/// rectangles it then draws with the test "equal", one class of materials
/// a draw (all six of its vertex shaders multiply the class number by that
/// constant), so the pass and the draw give the host the same float, and
/// the host turns the same float into the same 24 bits. The step divided
/// by 65535 is another float for 512 of the 65,536 steps (none under 257),
/// and lands in another 24-bit step for 127 of them (none under 385).
const PLANE_CORNERS: &str = r#"
float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;
const PLANE_STEPS: &str = r#"
#define RS "DescriptorTable(SRV(t0), visibility = SHADER_VISIBILITY_PIXEL)"
Texture2DArray<uint> twin : register(t0);
[RootSignature(RS)]
float plane(float4 p : SV_Position) : SV_Depth {
    return float(twin.Load(int4(int2(p.xy), 0, 0))) * asfloat(0x37800080);
}
"#;
const PLANE_FLOATS: &str = r#"
#define RS "DescriptorTable(SRV(t0), visibility = SHADER_VISIBILITY_PIXEL)"
Texture2DArray<float> twin : register(t0);
[RootSignature(RS)]
float plane(float4 p : SV_Position) : SV_Depth {
    return twin.Load(int4(int2(p.xy), 0, 0));
}
"#;

/// Views of twins the pass reads, in a heap of ours used as a ring.
/// shortcut: a view must last until its list has run; with one or two
/// passes a frame the ring is far from coming round.
const PLANE_VIEWS: u32 = 256;

/// What the pass draws with: the heap of its views of twins, and per kind
/// of twin (16-bit steps or floats) and depth format the root signature
/// and pipeline, made when first needed (`None`: the host refused).
struct PlanePass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

/// The pass's root signature and pipeline for one kind of twin and one
/// depth format.
type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for PlanePass {}
// SAFETY: as above.
unsafe impl Sync for PlanePass {}

fn plane_pass() -> Option<&'static PlanePass> {
    static PASS: OnceLock<Option<PlanePass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain heap creation and queries.
        unsafe {
            let views: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: PLANE_VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            Some(PlanePass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: host.device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                made: Mutex::default(),
            })
        }
    })
    .as_ref()
}

/// Compiles function `entry` of `source` for `target` with the system's
/// compiler, as the indirect-argument clamp is (`crate::indirect`).
pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("victory"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!(id = "E-GPU-HOST-SHADER-OURS", "a shader of ours: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

impl PlanePass {
    /// The root signature and pipeline for a twin of 16-bit steps (`steps`)
    /// or of floats and the depth format `format`.
    fn pipeline(&self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (steps, format.0)) {
            return pipeline.clone();
        }
        let pipeline = match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    id = "E-GPU-HOST-PIPELINE-DRAW-DEPTH-PLANE",
                    "no pipeline to draw a depth plane from its twin: such planes stay as they are"
                );
                None
            }
        };
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let vs = compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        // SAFETY: the root signature is inside the pixel shader; the
        // description points at live data and never releases its pointer.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &ps[..])?;
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                // Every texel is written; stencil stays off.
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                DSVFormat: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
            Ok((root, pipeline))
        }
    }
}

/// Records into `list` the pass that draws `plane`, the twin of the depth
/// plane of `depth`, into that plane: `depth` in the depth-write state,
/// `plane` readable by pixel shaders. The pass sets the list's descriptor
/// heap, graphics root signature, pipeline, depth target, viewport,
/// scissor and topology and puts none of them back: it is for a list that
/// records nothing of the title's after it.
fn record_plane_pass(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    plane: &ID3D12Resource,
) {
    let (Some(host), Some(pass)) = (host(), plane_pass()) else {
        return;
    };
    // SAFETY: live resources.
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    // An R16 typeless twin (53) holds steps, read as R16_UINT (57); an R32
    // typeless one floats, read as R32_FLOAT (41). The depth view names
    // the depth-stencil format of the texture's family (44: 45, 19: 20).
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = pass.pipeline(steps, format) else {
        return;
    };
    let slices = u32::from(of.DepthOrArraySize);
    let mips = u32::from(of.MipLevels);
    if slices == 0 || mips == 0 {
        return;
    }
    // No draw in this pass changes the bound heap, root signature, PSO or
    // topology, so bind them once rather than once per subresource.
    // SAFETY: this list is open and the pass owns the objects for its lifetime.
    unsafe {
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&root);
        list.SetPipelineState(&pipeline);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
    }
    for slice in 0..slices {
        for mip in 0..mips {
            let slot = pass.next.fetch_add(1, Ordering::Relaxed) % PLANE_VIEWS;
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT(if steps { 57 } else { 41 }),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: mip,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
            let target = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
                ..Default::default()
            };
            let target = host.dsv(depth, Some(&target));
            let (width, height) = ((of.Width >> mip).max(1) as u32, (of.Height >> mip).max(1));
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: pass.cpu + (slot * pass.step) as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.gpu + u64::from(slot * pass.step),
            };
            // SAFETY: an open list; a slot of our heap; live resources and
            // objects (the pass's own live as long as the process).
            unsafe {
                host.device
                    .CreateShaderResourceView(plane, Some(&view), cpu);
                list.SetGraphicsRootDescriptorTable(0, gpu);
                list.OMSetRenderTargets(0, None, false, Some(&target));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                }]);
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Records into `list` the copy of a depth texture into its colour twin
/// (`colour`) or of the twin into the depth texture, both already in their
/// copy states: whole textures of one size in one format family, which the
/// host copies as they are; or, for the twin of a stencil plane, that plane
/// alone, through the twin's buffer.
fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    twin: &crate::resource::Twin,
    colour: bool,
) {
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    // shortcut: the depth plane's twin is not given the plane (that is a
    // pass the other way: the plane read by a shader, the twin as its
    // target). The twin then lacks what draws and clears wrote to the
    // plane since shaders last wrote the twin. In the title
    // nothing writes that plane but the twin's pass (its 192 draws against
    // it only test, run 29), so the twin lacks nothing. Counted.
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
    }
    let slow = |site: &'static str| {
        move || {
            format!(
                "{site}: from {} to {}{}",
                crate::copyskip::describe_texture(from),
                crate::copyskip::describe_texture(to),
                twin.through
                    .as_ref()
                    .map_or_else(String::new, |t| format!(" through {}", crate::copyskip::describe_through(t)))
            )
        }
    };
    let Some(through) = &twin.through else {
        let started = crate::copyskip::start();
        // SAFETY: an open list and two live textures.
        unsafe { list.CopyResource(to, from) };
        crate::copyskip::stop(started, "twin copy (CopyResource)", slow("whole texture"));
        return;
    };
    // A stencil plane and its twin: each mip and slice of the plane goes
    // into the buffer, laid out as the host lays the plane out for copies,
    // and from the buffer into the other texture, whole subresources both
    // times. In the depth texture the stencil plane's subresources follow
    // the depth plane's; the twin has the one plane.
    let Some(host) = host() else { return };
    // SAFETY: a live texture.
    let of = unsafe { depth.GetDesc() };
    let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
    let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); planes as usize];
    // SAFETY: a plain query writing `planes` footprints.
    unsafe {
        host.device.GetCopyableFootprints(
            &of,
            planes,
            planes,
            0,
            Some(rows.as_mut_ptr()),
            None,
            None,
            None,
        );
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let placed = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(through) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, source, dest) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: an open list and live resources; the buffer was made as big
    // as these footprints, and rests in the common state between copies.
    unsafe {
        list.ResourceBarrier(&[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            let started = crate::copyskip::start();
            list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None);
            crate::copyskip::stop(started, "twin copy (stencil plane into the buffer)", slow("subresource"));
        }
        list.ResourceBarrier(&[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            let started = crate::copyskip::start();
            list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None);
            crate::copyskip::stop(started, "twin copy (buffer into the stencil twin)", slow("subresource"));
        }
        list.ResourceBarrier(&[transition(through, source, common)]);
    }
}

/// Whether device-removed data is on (`VICTORY_D3D12_DRED`, diagnostics
/// builds).
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_DRED") && !dred_faults() && !dred_light())
}

/// `VICTORY_D3D12_DRED=light` (off unless exactly `light`, read once, every build):
/// automatic breadcrumbs and the faulting address, without per-command marker texts or the
/// debug layer. The runtime's counters still cost work; this is for a diagnostic run. List
/// names are set once at creation, so a report from another thread can identify them too.
pub(crate) fn dred_light() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_D3D12_DRED").is_some_and(|v| v == "light"))
}

/// The faulting address of a removed device, asked for in every build: a removal the driver does
/// not log (no timeout event, no driver line) names itself only through this and the device's
/// state. Page-fault data keeps the recent allocations' names and ranges, no breadcrumbs, so it
/// costs next to nothing (`VICTORY_D3D12_DRED=faults` of a diagnostics build was kept on while
/// the title played). `VICTORY_D3D12_DRED=0` leaves it off.
pub(crate) fn dred_page_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_D3D12_DRED").is_none_or(|v| v != "0"))
}

/// Any of the three.
pub(crate) fn dred_any() -> bool {
    dred_on() || dred_light() || dred_faults()
}

/// Whether only the faulting address of a removed device is kept
/// (`VICTORY_D3D12_DRED=faults`): no breadcrumbs, no markers and no texts, so
/// it costs next to nothing and can stay on while the title is played.
pub(crate) fn dred_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("VICTORY_D3D12_DRED").is_some_and(|v| v == "faults")
    })
}

/// The lists alive while device-removed data is on, by the number their name
/// ends in, with their marker texts and the pipelines they bind: a report made
/// on another thread than the one that submits has no lists of its own.
#[cfg(feature = "diagnostics")]
#[allow(clippy::type_complexity)]
static LIST_NOTES: Mutex<
    std::collections::BTreeMap<
        u32,
        (
            std::sync::Weak<Mutex<Vec<Note>>>,
            std::sync::Weak<Mutex<std::collections::BTreeSet<String>>>,
            std::sync::Weak<Mutex<indirects::Indirects>>,
        ),
    >,
> = Mutex::new(std::collections::BTreeMap::new());

/// The number in the name of a list of ours ("victory host list 7", which the
/// debug layer ends with a note of its own in brackets).
#[cfg(feature = "diagnostics")]
fn list_number(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("victory host list ")?;
    let digits = rest.split(' ').next()?;
    (rest.len() == digits.len() || rest[digits.len()..].starts_with(" (")).then(|| digits.parse().ok()).flatten()
}

/// Indirect mesh dispatches since the last frame line: the largest group
/// count a record asked for, and the groups asked in all (from the lists'
/// budget buffers, a run late).
static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Indirect records that ran empty for want of their list's budget, and the
/// largest cost of one (told from 2^22 on), likewise.
static BUDGET_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a list's indirect-work budget lives in the card's own memory
/// (`VICTORY_INDIRECT_CARD_BUDGET=0` keeps it in memory the CPU maps, as
/// before). The clamp charges it with atomics, at least two in a row for
/// every clamp; in mapped memory on a card of its own each of them
/// crosses the bus.
fn card_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_CARD_BUDGET").is_none_or(|v| v != "0"))
}

/// Whether each list of a submission runs and is timed on its own, slow
/// ones logged with their commands (`VICTORY_GPU_TIMING`, diagnostics
/// builds; the commands are noted with `VICTORY_D3D12_DRED` on), from
/// `VICTORY_GPU_TIMING_AT` seconds on (0). With `VICTORY_GPU_TIMING_SYNC=1`
/// every list waits for the card; without, lists run in flights and their
/// times are read as they land.
#[cfg(feature = "diagnostics")]
fn timing_full() -> bool {
    static ON: OnceLock<(bool, u64)> = OnceLock::new();
    let (on, at) = *ON.get_or_init(|| {
        let at = std::env::var("VICTORY_GPU_TIMING_AT").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
        (crate::switch::on("VICTORY_GPU_TIMING"), (at * 1e3) as u64)
    });
    on && now_ms() >= at
}

/// `VICTORY_GPU_TIMING_LITE=1` (diagnostics builds, off by default, live
/// through `VICTORY_AB`): the card's time per command at a cost a capture
/// can carry. A timestamp before each noted command and one resolve per
/// host list, as `VICTORY_GPU_TIMING`, but each command is named by its
/// kind and pipeline only (not the targets, views and bound words of every
/// draw, which made a timed frame twice as long), the lists of a submission
/// are not split to run one by one, and slow lists are not logged. The sums
/// are the same lines (`the card's time by command ...`) the capture report
/// reads. Where the bytes are: the card writes the stamps (8 bytes a
/// command) into a read-back buffer of the list, resolved once when the
/// list closes, and the PC reads them when the flight has landed; nothing
/// goes back to the card.
#[cfg(feature = "diagnostics")]
fn timing_lite() -> bool {
    crate::asked_for!("VICTORY_GPU_TIMING_LITE")
}

/// Whether a timestamp goes before each noted command (either mode).
#[cfg(feature = "diagnostics")]
fn timing() -> bool {
    timing_full() || timing_lite()
}

/// Whether commands are named briefly: lite, and not the full timing.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_light() -> bool {
    timing_lite() && !timing_full() || marks()
}

/// `VICTORY_MARKS=1` (diagnostics builds, off by default, read once): each command of the title
/// is in an event named by its kind and programs, from where it is recorded to the next one, so a
/// GPU profiler outside (Nsight's GPU Trace) has the card's time by program.
#[cfg(feature = "diagnostics")]
fn marks() -> bool {
    crate::asked_for!("VICTORY_MARKS")
}

/// Names a host object for the device-removed report, which names the
/// allocations a page fault hit (only with device-removed data on), or for
/// the frame recorder (`VICTORY_RECORD`).
pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "diagnostics")]
    if crate::book::on()
        && let Ok(resource) = object.cast::<ID3D12Resource>()
    {
        let text = text();
        crate::book::made(&resource, || text.clone());
        return name_it(object, || text);
    }
    name_it(object, text);
}

fn name_it(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() {
        let text = text();
        crate::replay::record::name(object, &text);
        if (dred_any() || dred_page_faults())
            && let Ok(object) = object.cast::<ID3D12Object>()
        {
            // SAFETY: a plain call on a live object.
            let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text)) };
        }
        return;
    }
    // Page-fault data (on by default) lists allocations by these names.
    if (dred_any() || dred_page_faults())
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
struct Counted {
    /// Not reset since it was made.
    fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn new() -> Counted {
        let alive = ALIVE[0].fetch_add(1, Ordering::Relaxed) + 1;
        ALIVE_PEAK.fetch_max(alive, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The list is reset: it is in use.
    fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping.
struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    /// The buffer's GPU address, asked once when the chunk is made (the
    /// constant buffer views of a list's scratch use it without asking for
    /// each: `VICTORY_DESCRIPTOR_FAST`).
    gpu: u64,
    /// In card memory the CPU maps ([`scratch_on_card`]).
    _card: Option<ScratchOnCard>,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

const SCRATCH_CHUNK: u64 = 4 << 20;
/// A list's first chunk when the chunks are shared ([`scratch_pool`]): most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
const SCRATCH_FIRST: u64 = 256 << 10;
/// The most bytes of chunks kept while no list holds them.
const SPARE_MOST: u64 = 128 << 20;
/// The same with [`keep_freed`].
const SPARE_KEPT: u64 = 1 << 30;
/// The same on a PC with 32 GB or less with `VICTORY_SPARE_CHUNKS_WIDE=1`
/// (off by default, flips with `VICTORY_AB`). At 128 MiB a frame's burst
/// of chunks given back went past it, and those chunks were made again,
/// each made resident and waited for: 88,500 chunks made in 7 minutes,
/// about 840 MB of new upload memory a second, the largest source of
/// waits for new memory left (wide1b-1128-0522). Memory pressure still
/// drops them all ([`trim_spare_chunks`]).
const SPARE_WIDE: u64 = 512 << 20;

/// Whether lists share their scratch chunks: a list takes a chunk when it
/// first needs one, a small one first, and gives all of them back when it
/// is reset or dropped, for the next list. Before, a list kept every chunk
/// it ever took (4 MiB each) for as long as it lived, used or not, and the
/// host lists of held submissions, which live for one submission, each
/// made theirs anew: some 57 upload buffers of 4 MiB made, zeroed and
/// freed per frame of gameplay (run 60).
/// `VICTORY_SCRATCH_POOL=0`: chunks of 4 MiB kept by their list, as before.
fn scratch_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_POOL").is_none_or(|v| v != "0"))
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
    /// The first of `kept` nobody took since the last [`Spare::unused`].
    untouched: usize,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0, untouched: 0 }
    }

    /// What lay here since the last call without being taken: the rest is what the lists turn
    /// over, and would be made again at once.
    fn unused(&mut self) -> Vec<(T, u64)> {
        let n = self.untouched.min(self.kept.len());
        let out: Vec<(T, u64)> = self.kept.drain(..n).collect();
        self.bytes -= out.iter().map(|(_, s)| *s).sum::<u64>();
        self.untouched = self.kept.len();
        out
    }

    /// A kept thing of `size` bytes, the one given last.
    fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.untouched = self.untouched.min(at);
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Scratch chunks no list holds.
static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// A scratch chunk of `size` bytes: one kept ([`SPARE`]) or a new one.
fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    if scratch_pool()
        && let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    let (buffer, data, card) = match scratch_on_card(host, size) {
        Some((buffer, data, card)) => (buffer, data, Some(card)),
        None => {
            let (buffer, data) = host.upload_buffer(size)?;
            (buffer, data, None)
        }
    };
    name(&buffer, || "list scratch".into());
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        _card: card,
    })
}

/// Bytes of scratch chunks in card memory the CPU maps, counted while held.
struct ScratchOnCard(u64);

static SCRATCH_ON_CARD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Drop for ScratchOnCard {
    fn drop(&mut self) {
        SCRATCH_ON_CARD.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// A scratch chunk in card memory the CPU maps (a resizable BAR), up to
/// `VICTORY_SCRATCH_BAR_MB` of them (0, the default: none) while a fifth of the
/// card's budget stays free. What a list writes there (its draws' constant
/// buffers, fills, indirect arguments) goes over the bus once, when the CPU
/// writes it, and not at every read a shader misses its cache with: 280 MB a
/// frame were read over the bus, at 89 W of the card's 220 (m5-1129-1426).
/// The CPU only writes it, as it does upload memory.
fn scratch_on_card(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8, ScratchOnCard)> {
    static MOST: OnceLock<u64> = OnceLock::new();
    let vmem = host.video_memory();
    let most = *MOST.get_or_init(|| {
        let asked = crate::switch::parsed::<u64>("VICTORY_SCRATCH_BAR_MB").unwrap_or(0) << 20;
        if let Some([budget, ..]) = vmem
            && crate::residency::small_card(budget)
        {
            // On 8-10 GB cards, cap BAR scratch to 1/16 of the VRAM budget
            // (~450 MiB on 8 GB) to leave room for textures and targets.
            let capped = asked.min(budget / 16);
            if capped < asked {
                tracing::info!(
                    vram_budget_mb = budget >> 20,
                    asked_mb = asked >> 20,
                    capped_mb = capped >> 20,
                    "small card: capping VICTORY_SCRATCH_BAR_MB to leave VRAM for textures"
                );
            }
            return capped;
        }
        asked
    });
    if most == 0 {
        return None;
    }
    if let Some([budget, used, ..]) = vmem {
        let share = if crate::residency::small_card(budget) { 75 } else { 80 };
        if used + size > budget / 100 * share {
            return None;
        }
    }
    let counted = ScratchOnCard(size);
    if SCRATCH_ON_CARD.fetch_add(size, Ordering::Relaxed) + size > most {
        return None;
    }
    let (buffer, data) = host.mapped_card_buffer(size, false)?;
    Some((buffer, data, counted))
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`SPARE_MOST`] and
/// without the pool.
fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            let back = if scratch_pool() {
                let limit = if keep_freed() && !crate::residency::limited_host_ram() {
                    SPARE_KEPT
                } else if crate::asked_for!("VICTORY_SPARE_CHUNKS_WIDE") && !crate::residency::small_host_ram() {
                    SPARE_WIDE
                } else {
                    SPARE_MOST
                };
                spare.give(chunk, size, limit)
            } else {
                Some(chunk)
            };
            match back {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// Whether the upload buffers of lists ([`HostList::upload`]: the zeros of
/// a new texture's levels, the source of a buffer to texture copy) are kept
/// when their list is reset and given to the next list that asks for one
/// of the class (`VICTORY_UPLOAD_POOL=1`; off by default: one committed
/// buffer made, made resident, mapped and freed for each copy, as before).
/// A run counted 125,000 of them in 4.5 minutes, every one a `MakeResident`
/// of 0.3 ms on average and up to 767 ms in a freeze (`ab-spread-1127-2307`,
/// 37.7 s in all, on list threads, which a frame waits behind).
fn upload_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UPLOAD_POOL").is_some_and(|v| v == "1"))
}

/// Whether the read-back buffers of lists (a title's texture to buffer copy,
/// `list.rs` `read_back`, and the textures copied back, [`crate::texback`])
/// are made in the classes of [`upload_class`], kept when their list is
/// reset and given to the next copy that asks for one of the class
/// (`VICTORY_READBACK_POOL=1`; off by default: one committed read-back
/// buffer of the exact size made and freed for each copy, as before). A run
/// made about 65,000 of them in 7 minutes (spare1-1128-0554), some 5 a
/// frame, each a driver allocation with its residency inside
/// `CreateCommittedResource` on the recording or closing thread, and a free
/// on the thread that resets the list. What one costs was not measured
/// (the creation is not one of the waits [`resident`] times); a diagnostics
/// build times it in the read-back line ([`read_back_line`]).
pub(crate) fn readback_pool() -> bool {
    crate::asked_for!("VICTORY_READBACK_POOL")
}

/// The size a list's upload buffer is made with: four classes to each
/// octave (1.25, 1.5, 1.75 and 2 times a power of two) from 64 KiB to
/// 16 MiB (a copy only uses the first `size` bytes), so that buffers given
/// back fit the next ask and a buffer is at most a fifth bigger than the
/// ask (a power of two alone made 5 MiB into 8); larger ones are not pooled.
fn upload_class(size: u64) -> Option<u64> {
    const MOST: u64 = 16 << 20;
    const LEAST: u64 = 64 << 10;
    if size > MOST {
        return None;
    }
    if size <= LEAST {
        return Some(LEAST);
    }
    // The classes of the octave `size` is in are an eighth of the power of
    // two over it, times 5, 6, 7 and 8.
    let step = size.next_power_of_two() / 8;
    Some(size.next_multiple_of(step).max(LEAST))
}

/// Kept things in buckets of (kind, class): a take is a pop, and a give
/// past the limit drops the oldest kept things (of any bucket) until it
/// fits.
struct Pool<T> {
    buckets: std::collections::HashMap<(bool, u64), std::collections::VecDeque<(u64, T)>>,
    bytes: u64,
    /// Counts the gives, so that the oldest kept thing can be found.
    seq: u64,
    /// `seq` at the last [`Pool::unused`].
    looked: u64,
}

impl<T> Pool<T> {
    fn new() -> Self {
        Pool {
            buckets: std::collections::HashMap::new(),
            bytes: 0,
            seq: 0,
            looked: 0,
        }
    }

    /// As [`Spare::unused`].
    fn unused(&mut self) -> Vec<T> {
        let mut out = Vec::new();
        for (key, q) in &mut self.buckets {
            while q.front().is_some_and(|(n, _)| *n <= self.looked) {
                self.bytes -= key.1;
                out.extend(q.pop_front().map(|(_, t)| t));
            }
        }
        self.looked = self.seq;
        out
    }

    /// The thing of the bucket given last.
    fn take(&mut self, kind: bool, class: u64) -> Option<T> {
        let got = self.buckets.get_mut(&(kind, class))?.pop_back()?;
        self.bytes -= class;
        Some(got.1)
    }

    /// Keeps `thing` (`class` bytes), dropping the oldest kept ones while
    /// the kept bytes would pass `most`. What comes back is for the caller
    /// to free outside the lock (`thing` itself if it alone is over `most`).
    fn give(&mut self, kind: bool, class: u64, thing: T, most: u64) -> Vec<T> {
        let mut out = Vec::new();
        if class > most {
            out.push(thing);
            return out;
        }
        while self.bytes + class > most {
            // The few buckets (kinds times classes) are scanned, which
            // happens only on a give past the limit.
            let oldest = self
                .buckets
                .iter()
                .filter_map(|(k, q)| q.front().map(|(n, _)| (*n, *k)))
                .min()
                .map(|(_, k)| k);
            let Some(key) = oldest else { break };
            if let Some((_, old)) = self.buckets.get_mut(&key).and_then(|q| q.pop_front()) {
                self.bytes -= key.1;
                out.push(old);
            }
        }
        self.seq += 1;
        self.bytes += class;
        self.buckets.entry((kind, class)).or_default().push_back((self.seq, thing));
        out
    }

    /// Everything kept, for the caller to free outside the lock.
    fn drain(&mut self) -> Vec<T> {
        self.bytes = 0;
        self.buckets.drain().flat_map(|(_, q)| q.into_iter().map(|(_, t)| t)).collect()
    }
}

/// Upload buffers no list holds, with their mapping (kept mapped). Two
/// kinds, each in buckets of its own: `false` plain upload heap buffers
/// ([`Host::upload_buffer`], generic-read state) and `true` the shared
/// write-back ones of `VICTORY_CARD_STEPS=2` ([`Host::shared_buffer`],
/// shader-writable, common state).
static SPARE_UPLOADS: LazyLock<Mutex<Pool<(ID3D12Resource, usize)>>> = LazyLock::new(|| Mutex::new(Pool::new()));
/// The most bytes of upload buffers kept.
const SPARE_UPLOADS_MOST: u64 = 256 << 20;
/// Made (a `MakeResident` paid) and taken from the pool (one avoided), since
/// the start: plain made, plain taken, shared made, shared taken.
static UPLOAD_POOL: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A list was reset: its upload buffers are kept for the next lists when
/// the pool is on (and nothing else holds them), else freed. Any thread.
///
/// Contract: a buffer given here comes back with whatever its last list
/// left in it, so callers of [`HostList::upload`] write every byte they
/// then read (the zeros or the copied source), and never count on the
/// zeros of a new buffer. Its state is the one a new buffer starts in: an
/// upload buffer cannot leave generic-read, and a shared one decays to
/// common at the end of the submission that used it (buffers always do).
/// Its flights are done: the count of references is one only when no
/// step, descriptor or list still names it.
fn give_uploads(uploads: Vec<(ID3D12Resource, usize, u64, bool)>) {
    if uploads.is_empty() || !upload_pool() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
        for (buffer, data, size, shared) in uploads {
            // A buffer a descriptor or another list still names stays theirs.
            if upload_class(size) != Some(size) || references(&buffer) != 1 {
                freed.push((buffer, data));
            } else {
                freed.extend(spare.give(shared, size, (buffer, data), SPARE_UPLOADS_MOST));
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// Read-back buffers no list holds ([`readback_pool`]), of one kind
/// (`false`) in the buckets of [`upload_class`]. They are in the PC's
/// memory (a read-back heap is CPU-cached system memory), not the card's.
static SPARE_READBACKS: LazyLock<Mutex<Pool<ID3D12Resource>>> = LazyLock::new(|| Mutex::new(Pool::new()));
/// The most bytes of read-back buffers kept. A frame turns over some 5 of
/// them (two of 64 KiB for the exposure metering, the rest the ocean's of
/// about 384 to 768 KiB), so this is many frames' worth and bounds the commit.
const SPARE_READBACKS_MOST: u64 = 32 << 20;
/// Since the last frame line, with [`readback_pool`]: read-back buffers
/// made in a class, taken from the pool, given back to it, and let go
/// (not of a class, still named elsewhere, or dropped past the limit).
static READBACK_POOL: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// Since the last frame line, every read-back buffer made
/// ([`Host::read_back_buffer`], pooled or not): how many, and the
/// microseconds `CreateCommittedResource` took for them.
#[cfg(feature = "diagnostics")]
static READBACK_MADE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a read-back buffer `width` bytes wide that `refs` references
/// name is kept for the pool, and in which class: only one made in a class
/// ([`Host::read_back_kept`]) and held by nothing else.
fn keep_read_back(width: u64, refs: u32) -> Option<u64> {
    (upload_class(width) == Some(width) && refs == 1).then_some(width)
}

/// A list was reset (or let go): its read-back buffers are kept for the
/// next copies, with [`readback_pool`] on (the caller checks it first).
///
/// Contract. They are given back on the thread that resets the host list,
/// from [`Deferred`]'s drop: victory-late-wait in `land()` for flights
/// landed `bury_lag()` submissions ago, after `settle` waited for the
/// flight's fence; the queue thread after a submission it waited for; or the
/// title's thread in its list's reset (`list.rs`), which only comes after
/// the title's fence was signalled, and that signal follows [`read_backs`]
/// in the landing pass. So:
/// - no CPU read is under way: [`read_backs`] and `texback::land` hold the
///   list's `deferred()` lock across their loop, and the drop runs under
///   that same lock when the list's `Deferred` is replaced;
/// - no queued copy still writes one: a list recorded and not yet run
///   still holds its `Deferred`, a list that never ran (dropped in
///   recycle) wrote nothing, and the reset that drops it resets the D3D12
///   list right after, so its old recording never runs again.
///
/// A read-back buffer stays in the copy-destination state for life (its
/// heap allows no other), so the next list needs no transition. Its old
/// bytes stay in it, and that is harmless: both readers read only bytes
/// their own copy wrote ([`read_backs`] the `rows` rows of `row` bytes at a
/// pitch of 256, `Layout::tile` the texels of each footprint, never the
/// padding at the end of a row).
fn give_read_backs(backs: impl Iterator<Item = ID3D12Resource>) {
    let mut freed = Vec::new();
    {
        let mut spare = SPARE_READBACKS.lock().unwrap_or_else(|e| e.into_inner());
        for buffer in backs {
            // SAFETY: a live buffer of ours; a description is no kernel call.
            let width = unsafe { buffer.GetDesc() }.Width;
            match keep_read_back(width, references(&buffer)) {
                Some(class) => {
                    READBACK_POOL[2].fetch_add(1, Ordering::Relaxed);
                    freed.extend(spare.give(false, class, buffer, SPARE_READBACKS_MOST));
                }
                None => freed.push(buffer),
            }
        }
    }
    READBACK_POOL[3].fetch_add(freed.len() as u64, Ordering::Relaxed);
    // Freed outside the lock.
    drop(freed);
}

/// [`READBACK_POOL`] and, in a diagnostics build, [`READBACK_MADE`], for
/// the frame-rate line.
fn read_back_line(frames: f64) {
    let [made, taken, given, let_go] = [0, 1, 2, 3].map(|i| READBACK_POOL[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if made + taken + given + let_go > 0.0 {
        tracing::info!(
            "read-back buffers per frame (VICTORY_READBACK_POOL=1): {made:.1} made, {taken:.1} from the pool, {given:.1} given back, {let_go:.1} let go"
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let [count, us] = [0, 1].map(|i| READBACK_MADE[i].swap(0, Ordering::Relaxed) as f64 / frames);
        if count > 0.0 {
            tracing::info!(
                "read-back buffers made per frame, pooled or not: {count:.1}, {:.3} ms in CreateCommittedResource",
                us / 1000.0
            );
        }
    }
}

/// Whether the hash buffer of a copy in the card's memory (its "before",
/// made the first time shader writes are declared for it, in the card plan
/// of `Host::card_before`) is cut from a block of the card's buffer pool
/// (`crate::pool::card_buffer`) and not made as a committed buffer of its
/// own (`VICTORY_UAV_POOL=1`; off by default: a committed buffer, as before).
///
/// A committed one pays a `MakeResident` and a wait for the card to map it
/// ([`resident`], [`mapped`]) on victory-submit, under the card work and,
/// with the relay, the queue-order lock; a piece pays nothing per piece (its
/// 64 MiB block paid them once). In the window of cs2-1128-0757 these were
/// all the unordered-access buffers we made, 2.7 a second (0.08 a frame,
/// each 64 KiB for a few hundred bytes of hashes), from copies let go and
/// made again; about 0.025 ms a frame, so this is expected to be flat.
///
/// A piece comes back to the pool only when its last reference goes, and is
/// cut again only after [`buried`] passes the submission it was let go at
/// (`pool::release_piece`), so no flight still reads or writes it; the
/// blocks are bounded and trimmed under card pressure by `pool::room`. Its
/// old bytes are harmless: a "before" made now goes into the plan's `whole`
/// list, and the hash pass writes the hash of every piece of the copy
/// (`card_run(0, MAX)`, the shader's mode 0 stores without reading) before
/// any compare reads one; the slack entries past the last piece are never
/// read. Without the buffer pool (`VICTORY_BUFFER_POOL` off) or with no room
/// for a piece, the committed buffer is made as before.
///
/// The per-list indirect batch buffers (`HostList::batch_place`) and card
/// scratch chunks (`HostList::card_fill`) are cut the same way: each was
/// already reused with the last recording's bytes (the list keeps its
/// batches, `CARD_SPARE` keeps the chunks), every batch place is written by
/// its clamp pass and every chunk range by its copy before a draw reads it.
/// (A world entry on an RTX 3060, diagnostics log: 51.6 committed buffers a
/// frame made before, 0 to 0.23 after; not measured on the reference card.)
///
/// The other makers of [`Host::uav_buffer`] keep fresh, zeroed buffers:
/// the ambient buffers (they accumulate), and the
/// card side of a copy when no piece is to be had (its callers count on the
/// zeros). The bounce, alias, twin and budget buffers are written whole
/// before they are read, but are made only while loading.
pub(crate) fn uav_pool() -> bool {
    crate::asked_for!("VICTORY_UAV_POOL") || crate::pool::blocks_ahead() > 0
}

/// Since the last frame line: committed unordered-access buffers made
/// ([`Host::uav_buffer`], every caller), and, of the hash buffers of
/// [`uav_pool`], those cut from a block and those that fell back to a
/// committed buffer (counted in the first as well).
static UAV_POOL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`UAV_POOL`], for the frame-rate line: with [`uav_pool`] on, or in a
/// diagnostics build (so both phases of an A/B show it).
fn uav_line(frames: f64) {
    let [made, cut, fell] = [0, 1, 2].map(|i| UAV_POOL[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if (cfg!(feature = "diagnostics") || uav_pool()) && made + cut + fell > 0.0 {
        tracing::info!(
            "unordered-access buffers per frame (VICTORY_UAV_POOL=1): {made:.2} made committed, {cut:.2} cut from blocks, {fell:.2} fell back to committed"
        );
    }
}

/// Drops spare scratch chunks kept idle when host memory is pressured: those no list took since
/// the last second's call (`VICTORY_SPARE_LOW=0`: all of them, as before). All of them, each
/// second, were freed on the submitting thread (20 ms of it a second) and made again by the
/// lists of the next frames: with under 4 GiB of commit left one frame a second took 60 to
/// 130 ms (nb2-1130-1550), and no memory was won.
fn trim_spare_chunks() {
    send::trim_idle();
    let low = crate::toggled!("VICTORY_SPARE_LOW");
    let idle_uploads = {
        let mut spare = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
        if low { spare.unused() } else { spare.drain() }
    };
    // Freed outside the lock.
    drop(idle_uploads);
    if readback_pool() {
        let idle_backs = {
            let mut spare = SPARE_READBACKS.lock().unwrap_or_else(|e| e.into_inner());
            if low { spare.unused() } else { spare.drain() }
        };
        READBACK_POOL[3].fetch_add(idle_backs.len() as u64, Ordering::Relaxed);
        // Freed outside the lock.
        drop(idle_backs);
    }
    let freed: Vec<(Chunk, u64)> = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if low {
            spare.unused()
        } else {
            spare.bytes = 0;
            spare.untouched = 0;
            std::mem::take(&mut spare.kept)
        }
    };
    let count = freed.len() as u64;
    let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    drop(freed);
}

/// What the host keeps for copies in the card's own memory
/// ([`crate::shadow::cards`]): three lists of ours and the compare.
struct CardWork {
    /// Before a submission's lists: what changed on the copies' CPU side
    /// goes to their card side. Those not in use: a plan takes one and
    /// gives it back when its submission has run (`Host::card_done`), so
    /// that submissions sent ahead ([`late`]) each have their own.
    sync: Vec<Prelude>,
    /// After them, in the same submission: the compare of the declared
    /// ranges with their bytes from before. As `sync`.
    check: Vec<Prelude>,
    /// The same as compute lists, for a submission that ends in compute
    /// lists (`VICTORY_ASYNC_COMPUTE`).
    check_compute: Vec<Prelude>,
    /// After it ran: the pieces that differ come down.
    fetch: Prelude,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// In diagnostics A/B, the second variant has a different root layout.
    alternate: Option<(ID3D12RootSignature, ID3D12PipelineState)>,
    primary_joined: bool,
    /// One dword per piece compared, odd where the piece differs: PC
    /// memory, mapped (buffer, mapping, bytes).
    differs: (ID3D12Resource, usize, u64),
    /// Where the pieces that differ are fetched to: PC memory, mapped.
    fetched: Option<(ID3D12Resource, usize, u64)>,
    /// The dwords of `differs` taken by plans whose results were not read
    /// yet.
    taken: u32,
    /// Plans made and not done with (`Host::card_done`).
    out: u32,
    /// The stretches of `differs` (dwords) of plans not done with, by the
    /// plan's number, the oldest first ([`results_ring`]).
    live: std::collections::BTreeMap<u64, (u32, u32)>,
    /// The last plan's number.
    plans: u64,
}

/// `VICTORY_RESULTS_RING` (off by default, live with `VICTORY_AB`): the
/// compare's results go around the area behind those of the oldest plan
/// still in the air. Without it the area starts again only when no plan is
/// out, which does not happen while the card always has a flight ahead: each
/// time half of it is taken the submitting thread waits until everything
/// has landed (f60tr16: 33 such waits in 190 frames, all in the frames of
/// 24 ms and more, 2.6 ms of each; none in the others).
fn results_ring() -> bool {
    crate::toggled_off!("VICTORY_RESULTS_RING")
}

impl CardWork {
    /// Dwords of the results area.
    fn dwords(&self) -> u32 {
        (self.differs.2 / 4) as u32
    }

    /// Where the oldest results stand if the area was begun again in front
    /// of them: new ones end before that.
    fn wrapped(&self) -> Option<u32> {
        self.live.first_key_value().map(|(_, r)| r.0).filter(|&from| from > self.taken)
    }

    /// Where new results end at most.
    fn limit(&self) -> u32 {
        self.wrapped().map_or(self.dwords(), |from| from - 1)
    }

    /// With [`results_ring`]: begins the area again in front of the oldest
    /// results if there is more room than behind the newest.
    fn turn(&mut self) {
        if results_ring()
            && self.wrapped().is_none()
            && let Some((_, &(from, _))) = self.live.first_key_value()
            && from > 1
            && from - 1 > self.dwords() - self.taken
        {
            self.taken = 0;
        }
    }

    /// The results of plan `n` were read.
    fn read(&mut self, n: u64) {
        self.live.remove(&n);
        self.out = self.out.saturating_sub(1);
        if !relay() || self.out == 0 {
            self.taken = 0;
            self.live.clear();
        } else if results_ring() && self.live.is_empty() {
            self.taken = 0;
        }
    }
    /// The pipeline for the submission's mode, held under CARD_WORK's lock.
    fn pipeline(&self, joined: bool) -> (&ID3D12RootSignature, &ID3D12PipelineState) {
        if joined == self.primary_joined {
            (&self.root, &self.pso)
        } else {
            let alternate = self.alternate.as_ref().expect("A/B requested both card compare pipelines");
            (&alternate.0, &alternate.1)
        }
    }
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used only
// under the submission lock.
unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

/// `VICTORY_CARD_WORK_SIDE` (off by default, live with `VICTORY_AB` in the
/// `ab` build): the relay's landing thread does not wait behind the
/// submitting thread's planning for [`CARD_WORK`]. The planner holds that lock
/// from the start of the compare lists' recording to its end, and the landing
/// thread asked for it twice per flight (p4-1129-1516: `card_done` 938 ms and
/// 376 ms in `relay_card_back`, in 17 s, on the chain between the card
/// finishing and the title being told). With the switch: (1) the results
/// area's address and size are fixed when the work is made, and
/// [`Host::relay_card_back`] reads them from [`CARD_DIFFERS`] without the
/// lock; (2) [`Host::card_done`] tries the lock, and when the planner holds it
/// leaves its lists in [`RETURNED`] (the lists' type is asked before, outside
/// any lock), which the next plan takes in before it uses the pools or
/// `taken` ([`absorb_returned`]). Lock order: `RETURNED` is taken alone, or
/// inside `CARD_WORK` by the planner; nothing takes `CARD_WORK` inside it.
fn card_work_side() -> bool {
    crate::toggled_off!("VICTORY_CARD_WORK_SIDE")
}

/// The compare's results area (mapping address, size in bytes), set once by
/// [`Host::card_ready`] when [`CARD_WORK`] is made; 0 until then. It never
/// changes after, so the relay's reads of it need no lock.
static CARD_DIFFERS: (std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicU64) =
    (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicU64::new(0));

/// Lists of plans done with while the planner held [`CARD_WORK`]: the plans'
/// numbers, and the lists (compare list, compute
/// queue, list), one entry per list of a plan.
static RETURNED: Mutex<(Vec<u64>, Vec<(bool, bool, Prelude)>)> = Mutex::new((Vec::new(), Vec::new()));
/// Nonzero while [`RETURNED`] holds something, so that a plan with nothing
/// returned pays one load.
static RETURNED_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Takes in what [`Host::card_done`] left aside, as it would have done: the
/// lists go back to their pools, and the plans are no longer out. With
/// [`CARD_WORK`]'s lock held, before the pools or `taken` are used.
fn absorb_returned(work: &mut CardWork) {
    if RETURNED_N.load(Ordering::Acquire) == 0 {
        return;
    }
    let (plans, lists) = {
        let mut returned = RETURNED.lock().unwrap_or_else(|e| e.into_inner());
        RETURNED_N.store(0, Ordering::Release);
        (std::mem::take(&mut returned.0), std::mem::take(&mut returned.1))
    };
    return_lists(work, lists);
    for n in plans {
        work.read(n);
    }
}

/// The lists of a plan done with, back to the pools of `work`.
fn return_lists(work: &mut CardWork, lists: impl IntoIterator<Item = (bool, bool, Prelude)>) {
    for (check, compute, list) in lists {
        match (check, compute) {
            (true, false) => work.check.push(list),
            (true, true) => work.check_compute.push(list),
            (false, _) => work.sync.push(list),
        }
    }
}

/// The compare shader's parts, shared by [`CARD_COMPARE`] and [`CARD_COMPARE_RUNS`] so that
/// the hash both make is one text.
macro_rules! card_hash_decls {
    () => {
        r#"ByteAddressBuffer now : register(t0);
// 16 bytes per piece of the copy: the hash of its bytes when they were
// last sent up (or hashed whole, the first time).
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
groupshared uint4 parts[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
"#
    };
}
macro_rules! card_hash_body {
    () => {
        r#"    uint piece = first + id.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
    // Eight loads at once: one after the other, each waits for memory.
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    if (thread != 0u) return;
    h = parts[0];
    [loop]
    for (uint i = 1u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    if (compare != 0u) {
        // The flag, and above it 31 bits of the hash (`torn`).
        uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
        differs.Store(out_at + id.x * 4u, (folded << 1u) | (any(h != hashes.Load4(piece * 16u)) ? 1u : 0u));
        // With the copy-back on its own thread: the next compare of the
        // piece finds what is written from here on.
        if (compare == 2u) hashes.Store4(piece * 16u, h);
    } else {
        hashes.Store4(piece * 16u, h);
    }
}
"#
    };
}

/// The compare of a declared range of a copy in the card's memory with
/// its bytes from before, one group per 64 KiB piece (cut at multiples of
/// 64 KiB of title memory, as `Shadow::card_piece` cuts them): `differs`
/// gets a dword per piece, odd where a byte differs. The offsets are widened
/// to 16 bytes; buffers are multiples of 64 KiB, and a piece flagged for a
/// byte just outside the range costs a fetch that finds nothing.
///
/// A piece's 64 threads walk it side by side, each every 64th 16 bytes, and
/// one of them hashes their 64 hashes: 64 steps after one another. One thread
/// walked the piece before, 4,096 steps; the passes took 24.8 ms of a frame's
/// 82 on the card (capture replay1, 405 of them), most of it waiting for
/// those steps.
pub(crate) const CARD_COMPARE: &str = concat!(
    r#"
#define RS "RootConstants(num32BitConstants=6, b0), SRV(t0), UAV(u0), UAV(u1)"
cbuffer Span : register(b0) {
    uint first;    // the first piece
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint pieces;
    uint out_at;   // the first piece's dword in `differs`, in bytes
    uint compare;  // 0: the hashes are stored; else compared with those stored (2: and then stored)
};
"#,
    card_hash_decls!(),
    "void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {\n",
    card_hash_body!()
);

/// The hash [`CARD_COMPARE`] gives of a piece with its flag.
#[cfg(test)]
pub(crate) fn piece_hash(bytes: &[u8]) -> u32 {
    torn::hash(bytes)
}

/// One pass of [`CARD_COMPARE`] over a span's pieces, into `differs` from
/// dword `at` on (`mode` as the shader's `compare`): a group per piece, in
/// parts a dispatch can hold.
///
/// # Safety
/// The list is open with the compare's root signature, pipeline and buffers
/// set, and the pieces lie in the buffer.
unsafe fn card_pass(list: &ID3D12GraphicsCommandList, span: &crate::shadow::CardSpan, size: u32, at: u32, mode: u32) {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0;
    while done < span.pieces {
        let n = (span.pieces - done).min(MOST);
        let constants = [span.first + done, span.skew, size, n, (at + done) * 4, mode];
        // SAFETY: the caller's.
        unsafe {
            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            list.Dispatch(n, 1, 1);
        }
        done += n;
    }
}

/// Whether the pieces hashed again after ranges were sent up to a copy in
/// the card's memory are hashed in runs of pieces that touch, each piece
/// once (`VICTORY_CARD_REHASH_RUNS=1`; off by default), and not in a pass
/// per range sent up.
///
/// These passes are ours, they run on the card before every submission's
/// lists: a pass takes the time of one piece however few its pieces are.
/// Run 102 sent up 514 ranges a frame: 514 such passes. The same pieces are hashed either way;
/// a piece hashed when it need not be, or not hashed when it should, costs
/// a fetch that finds nothing and loses no shader write.
fn rehash_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_REHASH_RUNS").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line, of our own passes over copies in the
/// card's memory: hash passes after ranges were sent up, the pieces they
/// hashed, and compare passes after the lists.
static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether what shaders wrote to copies in the card's memory is merged
/// into title memory on several threads (`VICTORY_WIDE_MERGE=1`; off by
/// default). The pieces the card's compare found differing come down in
/// one fetch and were then merged one after the other on the thread that
/// settles: about 630 pieces and 40 MB a frame (run 104), each compared
/// with the copy's CPU side byte by byte and put into title memory through
/// the kernel. A piece is its own bytes of its copy and of title memory,
/// so eight threads take an eighth of them each. (Not with [`relay`], whose
/// landings do not come here: `crate::land` has threads of its own.)
fn wide_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WIDE_MERGE").is_some_and(|v| v == "1"))
}

/// One declared range of a copy in the card's memory, in a submission.
struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// As declared (title addresses), for the statistics.
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    /// Its first piece's dword in the compare's results.
    at: u32,
    /// Whether the card compares it; else every piece is fetched.
    compared: bool,
    /// Looked at by `crate::picked`, and not declared: what is found changed
    /// there was written through a view nobody declared. Not landed.
    picked: bool,
}

impl CardPlan {
    /// `crate::picked` is told where what it looked at changed, by the
    /// compare's results.
    fn picked_found(&self, differs: &[u32]) {
        for r in self.ranges.iter().filter(|r| r.picked) {
            let changed = (0..r.span.pieces).find(|p| differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)));
            if let Some(p) = changed {
                crate::picked::found(&r.shadow, r.shadow.card_piece(&r.span, p).0);
            }
        }
    }
}

/// What changed of the CPU sides of copies in the card's memory, and the
/// number of the send it goes up with ([`QUEUE_ORDER`]).
type CardTaken = (u64, Vec<(std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)>);

/// Whether this is the thread that sends submissions ([`send_thread`]).
pub(crate) fn on_send_thread() -> bool {
    send_thread::here()
}

/// Takes them, numbered by `order` (with [`relay`]).
fn card_taken(order: Option<&mut u64>) -> CardTaken {
    let sent_as = order.map_or(0, |order| {
        *order += 1;
        *order
    });
    let gathering = crate::timeline::span("copies in the card's memory: what changed");
    let clock = std::time::Instant::now();
    let dirty = crate::shadow::card_dirty(sent_as);
    lean::card_part(lean::CardPart::Dirty, clock);
    card_part(CardPart::WhatChanged, clock);
    gathering.end();
    (sent_as, dirty)
}

/// A place for the card plan of a flight the send thread prepares the rest of
/// ([`send_thread::card_behind`]).
type CardLate = std::sync::Arc<Mutex<Option<CardPlan>>>;

/// Flights that have run: their plans, where the send thread made them.
fn resolve_cards(items: &mut [Late]) {
    for item in items {
        if let Late::Run(flight) = item
            && let Some(late) = flight.card_late.take()
        {
            flight.card = late.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

/// What a submission does for copies in the card's memory.
struct CardPlan {
    ranges: Vec<CardRange>,
    /// The compare, run after the submission's lists.
    check: Option<ID3D12CommandList>,
    /// The copies whose card side was brought up to date, alive until the
    /// submission has run.
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    /// The lists of ours the plan recorded (whether the compare, the
    /// list), given back by `Host::card_done`.
    lists: Vec<(bool, Prelude)>,
    /// With [`relay`]: the number of the send to copies in the card's memory
    /// that the submission ran behind ([`QUEUE_ORDER`]).
    sent_as: u64,
    /// With [`upcheck`]: the look at what it sent up.
    looks: Option<upcheck::Looks>,
    /// With [`send`]: the memory its sends come from.
    sends: Option<send::Memory>,
    /// With [`upq`]: the copy list and buffer what went up came through.
    up: Option<upq::Slot>,
    /// With `VICTORY_ASYNC_COMPUTE`: the value of its fence between the
    /// queues behind the list that sends; the compute lists wait for it.
    sent_ld: Option<u64>,
    /// With the store marks' check: the marked programs' hashes by the copy (address) whose
    /// ranges they declared.
    programs: Vec<(usize, String)>,
    /// With the store marks' check: the views marked programs store through ([`Deferred::marked_views`]).
    views: Vec<(usize, u64, u64)>,
    /// Its number in [`CardWork::live`].
    results: u64,
}

/// One piece of submission-time work, in recorded order.
enum Step {
    /// A copy into title memory (destination, source, bytes): the title's
    /// buffer copies, which later refreshes must see.
    Copy(usize, usize, usize),
    /// A copy of title memory into the list's own upload memory, and how
    /// the card could bring the bytes instead.
    Fill(usize, usize, usize, Option<card_steps::FillTo>),
    /// Brings a range (address, bytes) of a buffer's host copy up to date:
    /// once per submission, whichever lists ask, until a `Copy` or `Run`
    /// intervenes.
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Work that may write title memory.
    Run(Box<dyn Fn() + Send>),
    /// Work that writes host memory only, and the title memory it reads
    /// (from, to; empty for none).
    Host(Box<dyn Fn() + Send>, (usize, usize)),
    /// Shaders write a range (address, bytes) of a buffer's host copy.
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Brings a texture's staging buffer up to date: once per submission,
    /// whichever lists sample it, until a `Copy` or `Run` intervenes.
    Texture(std::sync::Arc<crate::texture::Staging>),
    /// Reads a CPU-written linear movie plane into a per-list upload buffer.
    Plane((usize, usize), Box<dyn Fn() + Send>),
    /// A title buffer copy that the list does on the card ([`place`]): what
    /// is done on the CPU for it.
    Placed(place::Placed),
    /// The refreshes of every member of the set, as `Step::Refresh(shadow,
    /// at, len)` for each in member order would have been
    /// (`VICTORY_REFRESH_SET`, host/sets.rs).
    RefreshSet(std::sync::Arc<sets::CopySet>),
}

impl Step {
    /// The kind of step, for the census of a submission's steps
    /// ([`lean::census`]).
    fn kind(&self) -> lean::Kind {
        match self {
            Step::Copy(..) => lean::Kind::Copy,
            Step::Fill(..) => lean::Kind::Fill,
            Step::Refresh(..) => lean::Kind::Refresh,
            Step::RefreshSet(_) => lean::Kind::RefreshSet,
            Step::Run(_) => lean::Kind::Run,
            Step::Host(..) => lean::Kind::Host,
            Step::GpuWrite(..) => lean::Kind::GpuWrite,
            Step::Texture(_) => lean::Kind::Texture,
            Step::Plane(..) => lean::Kind::Plane,
            Step::Placed(_) => lean::Kind::Placed,
        }
    }
}

/// A list's steps. Reading is as a `Vec`'s; every way of changing them
/// ([`Steps::push`], [`Steps::last_mut`], [`Steps::splice`]) moves `epoch`, so
/// that what was worked out from them (`summary::Summary`) can tell they
/// changed even when their number did not (a copy that grows in place).
///
/// The invariant the summary relies on: nothing records into a closed list;
/// after the close only [`HostList::take_coming`] adds steps (with
/// `VICTORY_COMING_LATE`), and it goes through here.
#[derive(Default)]
struct Steps {
    steps: Vec<Step>,
    epoch: u64,
}

impl Steps {
    fn push(&mut self, step: Step) {
        self.epoch += 1;
        self.steps.push(step);
    }

    fn last_mut(&mut self) -> Option<&mut Step> {
        self.epoch += 1;
        self.steps.last_mut()
    }

    fn splice(&mut self, at: usize, found: impl IntoIterator<Item = Step>) {
        self.epoch += 1;
        self.steps.splice(at..at, found);
    }
}

impl std::ops::Deref for Steps {
    type Target = Vec<Step>;
    fn deref(&self) -> &Vec<Step> {
        &self.steps
    }
}

impl<'a> IntoIterator for &'a Steps {
    type Item = &'a Step;
    type IntoIter = std::slice::Iter<'a, Step>;
    fn into_iter(self) -> Self::IntoIter {
        self.steps.iter()
    }
}

/// What a list does on the CPU when it is submitted: copies between host
/// memory regions (title buffers, upload buffers and buffer copies), and
/// the upload buffers its GPU commands read, kept until the list is reset.
#[derive(Default)]
struct Deferred {
    /// Destination, source, bytes.
    copies: Steps,
    /// Buffer, its mapping, its size ([`upload_class`]) and whether it is a
    /// shared buffer ([`Host::shared_buffer`]) and not an upload one.
    uploads: Vec<(ID3D12Resource, usize, u64, bool)>,
    /// Standalone upload footprints kept through this list's fence (movie planes).
    plane_uploads: Vec<(Chunk, u64)>,
    /// Title textures whose upload the list's prelude records if the check at
    /// submission finds it due (`crate::texture::prelude_uploads`).
    prelude_uploads: Vec<crate::texture::PreludeUpload>,
    /// With `VICTORY_COPY_SKIP`: the host copies (by address) the list took
    /// to a state something writes in, as it recorded them.
    wrote: std::collections::HashSet<usize>,
    /// With `VICTORY_COPY_SKIP`: the alias copies the prelude records if the
    /// stamps say they are due ([`crate::texture::alias`]).
    aliases: Vec<crate::texture::AliasCopy>,
    /// The bytes of `uploads` (counted in [`ALIVE`] while they are held).
    upload_bytes: u64,
    /// Host objects the list's commands name (pipelines, root signatures,
    /// descriptor heaps): the title may release its objects before it
    /// submits the list.
    kept: Vec<windows::core::IUnknown>,
    /// Records of ours the list's commands name (ray tracing's structures), let go at its reset.
    held: Vec<Box<dyn std::any::Any + Send>>,
    /// What [`HostList::first`] has seen since the reset.
    kept_ids: std::collections::HashSet<usize>,
    /// The pipelines [`HostList::bind_pipeline`] kept, by address.
    bound: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// Buffer ranges refreshed since the last title copy (host copy,
    /// address, bytes): refreshing them again would find the same bytes.
    refreshed: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    /// Ranges declared written by shaders since the list last wrote title
    /// memory (host copy, address, bytes): declaring them again would
    /// change nothing.
    gpu_written: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    /// With the store marks (`crate::marks`): of those, the ranges some draw declared that is not
    /// a marked one, for the life of the list (not cleared with the rest: a title write does not
    /// make a range's next declaration marked).
    unmarked: std::collections::HashMap<(usize, usize, usize), std::sync::Arc<crate::shadow::Shadow>, std::hash::BuildHasherDefault<AddressHash>>,
    /// With the marks' census: of those, why and by which program (hash) each was first declared.
    unmarked_why: std::collections::HashMap<(usize, usize, usize), (&'static str, String), std::hash::BuildHasherDefault<AddressHash>>,
    /// With the marks' check: the copies (by address) and the hashes of the marked programs that
    /// declared ranges of them.
    marked_by: Vec<(usize, String)>,
    /// With the marks' check: the views marked programs store through (copy by address, title
    /// address, bytes), to tell a piece nobody marked that lies in one from one that does not.
    marked_views: Vec<(usize, u64, u64)>,
    /// Scratch memory [`HostList::fill_scratch`] fills since the list last
    /// wrote title memory (source, bytes): its host address.
    filled: std::collections::HashMap<(usize, usize), u64, std::hash::BuildHasherDefault<AddressHash>>,
    /// Title memory the steps recorded so far write, in their order: what a
    /// table made afresh holds of constant buffers is as of its place among
    /// them ([`HostList::written_over`]).
    written: Vec<(usize, usize)>,
    /// With `VICTORY_TABLES_INPLACE` (`host/inplace_notes.rs`): the constant buffers (address,
    /// end) the list's draws read in place, and whether a write recorded after one touched it.
    inplace: Vec<(usize, usize)>,
    inplace_hazard: bool,
    /// Textures whose contents the list brings up to date.
    textures: std::collections::HashSet<usize>,
    /// Bottom-of-pipe writes, done once the list has run: address, what,
    /// bytes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Textures read back (texture to buffer copies), done once the list
    /// has run: the host buffer the list copies the texels into, the title
    /// memory they go to, the bytes of a row, the rows, the title's row
    /// pitch.
    backs: Vec<(ID3D12Resource, usize, [usize; 3])>,
    /// GPU argument snapshots owned by this recording through its last use.
    #[cfg(feature = "diagnostics")]
    indirect_trace: crate::indirect::trace::Recording,
    /// Title textures of the kinds copied back ([`crate::texback`]) that
    /// the list's shaders write, copied when the list closes.
    back_wanted: Vec<crate::texback::Target>,
    /// Those copies, whose texels go to title memory once the list has run.
    texture_backs: Vec<crate::texback::Back>,
    /// `VICTORY_COPYBACK` ([`crate::copyback`]): the host copies the list takes to a write state, by address, and the
    /// buffers its copies go into, held until it is reset.
    card_written: std::collections::HashSet<usize>,
    copy_back: crate::copyback::Held,
    /// Whether the indirect-work budget is zeroed for this recording (a
    /// step on the CPU, or in the list for the card's copy).
    budget_zeroed: bool,
    /// The indirect scratch buffer (`HostList::indirect_args`, by its
    /// interface pointer) that a clamp in this recording left readable as
    /// indirect arguments; 0 if none. It stays readable until the next
    /// clamp into it ([`HostList::indirect_state`]).
    indirect_readable: usize,
    /// What the submitting thread would work out from the steps above for
    /// each submission, made when the list closes (`VICTORY_LIST_SUMMARY`,
    /// [`summary`]). Reset with the rest.
    summary: Option<std::sync::Arc<summary::Summary>>,
    /// Copies at their place in the list, in order (destination from, to,
    /// source), for fills behind them ([`place::forward`]); `usize::MAX` as
    /// the source: something else wrote there since.
    forward: Vec<(usize, usize, usize)>,
    /// With `VICTORY_FILLS_AT_CLOSE`: the fills made when the list closed.
    early: Option<fills_early::Early>,
}

impl Deferred {
    /// Where a fill of `len` bytes at `src` reads them ([`place::forward`]).
    fn forwarded(&self, src: usize, len: usize) -> usize {
        if len == 0 {
            return src;
        }
        match self.forward.iter().rev().find(|f| f.0 < src + len && src < f.1) {
            Some(&(from, to, at)) if at != usize::MAX && from <= src && src + len <= to => {
                place::FORWARDED.fetch_add(1, Ordering::Relaxed);
                at + (src - from)
            }
            _ => src,
        }
    }

    /// The list writes `[from, to)` from here on otherwise than by a copy at
    /// its place: fills behind this read nothing in its stead there.
    fn unforward(&mut self, from: usize, to: usize) {
        if self.forward.is_empty() {
            return;
        }
        let len = |f: &(usize, usize, usize)| f.1 - f.0;
        for f in &mut self.forward {
            if f.2 != usize::MAX && f.2 < to && from < f.2 + len(f) {
                f.2 = usize::MAX;
            }
        }
        if self.forward.iter().any(|f| f.0 < to && from < f.1) {
            self.forward.push((from, to, usize::MAX));
        }
    }
}

// SAFETY: `Deferred` holds free-threaded D3D12 COM objects kept alive until the
// list resets, and is only accessed behind `HostList::deferred`'s `Mutex`.
unsafe impl Send for Deferred {}

impl Deferred {
    /// Holds `buffer` (`size` bytes of upload memory) until the list is
    /// reset.
    fn hold_upload(&mut self, buffer: ID3D12Resource, data: *mut u8, size: u64, shared: bool) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push((buffer, data as usize, size, shared));
    }

    /// The step recorded last writes title memory from `at` to `end`: what
    /// was brought up to date before it is not any more.
    fn title_written(&mut self, at: usize, end: usize) {
        self.written.push((at, end));
        if !self.inplace.is_empty() && self.inplace.iter().any(|&(from, to)| from < end && at < to) {
            self.inplace_hazard = true;
        }
        self.refreshed.clear();
        self.gpu_written.clear();
        self.filled.clear();
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.plane_uploads));
        let held = self.uploads.len() as u64;
        // A card step's fill names its upload buffer (`FillTo::Buffer`), so
        // with the steps still held every buffer counted two references and
        // was freed, not kept: 100 of 20,000 taken from the pool (up1-1128-0440).
        if upload_pool() {
            drop(std::mem::take(&mut self.copies));
        }
        give_uploads(std::mem::take(&mut self.uploads));
        ALIVE[6].fetch_sub(held, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
        // The list has run (or never will): its read-back buffers go to the
        // pool (see `give_read_backs` for which thread, after which fence).
        if readback_pool() {
            let backs = std::mem::take(&mut self.backs).into_iter().map(|(buffer, _, _)| buffer);
            let textures = std::mem::take(&mut self.texture_backs).into_iter().map(crate::texback::Back::into_buffer);
            give_read_backs(backs.chain(textures));
        }
    }
}

/// Whether a queue's submissions go to the card without a wait for each
/// (`VICTORY_LATE_WAIT=1`; off by default, and off in the timing run, which
/// waits for every list on its own).
///
/// Every submission was prepared, sent, waited for and copied back before
/// the next one was looked at, so the card stood idle while we prepared
/// and we stood idle while it ran: in run 86 a frame of 446 ms is 134 ms of
/// preparing, 194 ms of waiting and 78 ms of copying back, one after the
/// other, on the one thread that submits.
///
/// With the switch a queue's submission is sent and joins a line of
/// "flights" ([`Flight`]); the thread goes on to the next one while the
/// card runs. The flights are settled together ([`Host::settle`]: one wait
/// for the card, what their shaders wrote copied back once per byte, then
/// their bottom-of-pipe writes and the fence signals behind them, in
/// order) at the next point where the title, or our own preparing, can
/// observe what they do. Those points, exactly:
///
/// 1. a synchronous submission of ours ([`Host::execute`]): a present, a
///    read-back or map of a texture, a clear or upload run at once;
/// 2. the next submission reads title memory that a flight's shaders may
///    write: a title buffer copy, a fill of upload memory, a texture's
///    memory, any step that runs code of ours on title memory
///    ([`late_blocked`]);
/// 3. the next submission refreshes a range of a host copy that a flight's
///    shaders may write, and the title wrote a page of it since it was last
///    copied ([`stale_under_flights`]): the refresh leaves such a range
///    alone until the flight's writes are back, as it always did within a
///    submission;
/// 4. a queue stands at a wait for a memory value that no flight's
///    bottom-of-pipe write is known to satisfy, at an address a flight may
///    write ([`late_met`]);
/// 5. the title blocks on a fence without an event;
/// 6. the card has run every flight (a thread of ours waits for that:
///    [`late_helper`]), or the flights hold [`late_most`] host lists.
///
/// What the title is told (bottom-of-pipe writes, fence values) is told
/// when the card has really run the work, later than before and never
/// earlier; a fence signalled on a queue while flights are in the air is
/// set behind them. A wait for a memory value that a flight's
/// bottom-of-pipe write satisfies counts as met: the waiting part goes to
/// the card behind that flight, which is the order the wait asks for.
///
/// What it assumes beyond today: memory the title rewrites between two of
/// its submissions, without waiting for the first, may be seen by the
/// first's shaders (as on the console, where the card reads title memory
/// when it runs, not when the list is submitted).
pub(crate) fn late() -> bool {
    late_stage() > 0
}

/// `VICTORY_LATE_WAIT`: 0 (off), 1, or 2 ([`late_exact`]).
fn late_stage() -> u8 {
    static STAGE: OnceLock<u8> = OnceLock::new();
    *STAGE.get_or_init(|| {
        // With timing on and no switch of its own the frame stays the
        // player's: each list's times are read when it lands
        // (`HostList::report_times`). `VICTORY_GPU_TIMING_SYNC=1`: every
        // submission waited for, as timing always did.
        if std::env::var_os("VICTORY_GPU_TIMING").is_some() && crate::switch::on("VICTORY_GPU_TIMING_SYNC") {
            return 0;
        }
        match std::env::var("VICTORY_LATE_WAIT").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            Ok("3") => 3,
            // The relay alone: on top of stage 3.
            Err(_) if crate::shadow::relay() => 3,
            _ => 0,
        }
    })
}

/// Stage 2 of [`late`] (`VICTORY_LATE_WAIT=2`): point 3 of its list is no
/// longer a point. Where the title wrote a page that lies in a range a
/// flight's shaders may write, the bytes the title changed are found (the
/// page as it is now against what the copy held when the flight was
/// prepared) and put into the copy, and only those: what the flight's
/// shaders write beside them stays (`Shadow::merge_under_writes`). The
/// flights are settled for it only where that cannot be done: memory that
/// is not write-watched, or a copy in the card's memory with more changed
/// runs than a submission should send up one by one.
///
/// In run 92 (stage 1) this point settled the flights five times a frame
/// of twelve, each time with the card's work still to wait for: 172 ms a
/// frame of waiting were left of 200.
///
/// What differs from settling first: a byte both the title and a flight's
/// shader wrote is the title's if the shader wrote it first, the shader's
/// if it wrote it afterwards; settled first it was always the shader's.
/// The title writing a byte a shader of its own is writing is a race on
/// the console too.
fn late_exact() -> bool {
    late_stage() > 1
}

/// Stage 3 of [`late`] (`VICTORY_LATE_WAIT=3`: stage 2, and the present is
/// no longer a point where flights are settled). The copy to the back
/// buffer is sent as a flight of its own (`Host::execute_own`, a list of
/// its own for each present in the air) and the swap chain is told to
/// present behind it; the queue's call returns, and the card finishes the
/// frame while the title records the next one. What the title is told
/// about the frame (bottom-of-pipe writes, fences) is told when the card
/// has run it, by the settling thread.
///
/// What is left out with it: the look whether the presented frame is black
/// (diagnostics; it reads the frame back at once). A frame that is saved
/// or listed is presented the old way. Once every second and a half a
/// submission settles the flights all the same, for the sweep that lets
/// idle host objects go (it needs nothing in the air).
pub(crate) fn late_free_present() -> bool {
    late_stage() > 2
}

/// The relay's first stage (`VICTORY_RELAY=1`; off by default; it turns
/// [`late`] on at stage 3 unless `VICTORY_LATE_WAIT` says another stage,
/// and is off with it, in the timing run and with kept snapshots).
///
/// With [`late`] alone every settle does three things on the thread that
/// holds the submission lock: it waits for everything in the air, copies
/// back with the card standing, and only then goes on preparing. The frame
/// stays a relay: the card works about 242 ms of it and one thread
/// prepares, waits and copies back for about 220.
///
/// With the switch a thread of its own ([`relay_worker`]) lands flights as
/// soon as the card has run them, in the order they were sent and without
/// the submission lock: it fetches and merges what their shaders wrote to
/// copies in the card's memory, compares and merges the other copies,
/// frees the flights' ranges, and then does their read-backs, their
/// bottom-of-pipe writes and the fence signals behind them, in the line's
/// order. The submitting thread meanwhile prepares and sends the next
/// submissions. [`Host::settle`] no longer settles anything: it waits until
/// that thread has landed everything in the air, at the same points as
/// before (the list in [`late`]), so whoever can observe title memory, a
/// fence or a present still does so only after the flights before it are
/// merged.
///
/// What makes that safe is in `crate::shadow::relay` (ranges counted per
/// flight; a merge that never stores into memory the card may be writing;
/// sends to card copies numbered) and here: flights land in the order of
/// [`LINE`] by one thread, so a later flight's results never reach title
/// memory before an earlier flight's; the compare on the card stores the
/// hash it made, so each flight's compare flags exactly what changed since
/// the compare before it, however late the pieces are fetched; the fetch
/// goes to the queue under [`QUEUE_ORDER`], which says which sends of
/// title bytes the card had received when it ran.
pub(crate) fn relay() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| late_stage() > 0 && crate::shadow::relay())
}

/// The relay's second stage (`VICTORY_RELAY=2`): a submission that reads
/// title memory a flight's shaders may write (a title buffer copy, a fill
/// of upload memory, a texture) waits only until the flights that declared
/// that memory have landed, not for everything in the air; and at
/// [`late_most`] lists in the air it waits until there are fewer. At `1`
/// both wait for everything.
fn relay_exact() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // Stage 2 unless `VICTORY_RELAY=1` asks for the first one (the default
    // since the walls of the first room were found drawn in every run with
    // this set and in fewer than half without it).
    *ON.get_or_init(|| relay() && std::env::var_os("VICTORY_RELAY").is_none_or(|v| v == "2"))
}

/// Whether a submission sent ahead leaves the heaps' records of its round to
/// the card to wait for (`VICTORY_HEAPS_ON_CARD=1`; off by default): the
/// queue waits on a fence the records thread signals at each round's end
/// (`crate::descriptor::SyncedHeaps::on_card`), and the submitting thread
/// goes on to the next submission. Without it the submitting thread waits
/// for the round before it sends the lists (1.4-2.1 ms a frame at 30 fps,
/// RTX 4070 SUPER, 2026-11-26). `VICTORY_AB` may name it.
fn heaps_on_card() -> bool {
    crate::toggled_off!("VICTORY_HEAPS_ON_CARD")
}

/// Whether the pieces the relay fetches from the card's memory come over the
/// card's copy queue (`VICTORY_RELAY_COPY=1`) and not over the queue that
/// draws.
///
/// On the drawing queue a fetch runs behind whatever was sent meanwhile,
/// and with the relay that is most of a frame: the thread that lands flights
/// stood 48 ms of a 120 ms frame waiting for seven fetches of 94 MB in all,
/// a few milliseconds of copying, and everything that waits for a landing
/// (the title's fences, reads of memory flights may write) waited with it.
///
/// What changes: the fetch runs when its flights are done and beside later
/// submissions, so of the sends of title bytes it is only known to have run
/// behind those its own flights ran behind (`CardPlan::sent_as`). Bytes sent
/// later are left out of the merge (`Shadow::card_merge_relay`): they are
/// the title's, newer than what the flights wrote. A later flight's bytes
/// may be in what is fetched, as before.
fn relay_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RELAY_COPY").is_some_and(|v| v == "1"))
}

/// Told when something joins [`LINE`], for the thread that lands flights
/// ([`relay`]); [`LINE_MOVED`] stays the word for the thread that looks at
/// what queues hold.
static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Told when flights have landed ([`relay`]): who waits for that looks
/// again.
static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

/// With [`relay`], the order of what we put on the queue: the number of
/// sends of changed ranges to copies in the card's memory so far
/// (`Host::card_before`). Held from the taking of the ranges until their
/// list is on the queue, and while a fetch of pieces goes to the queue: a
/// fetch sent with the count at N ran behind sends 1..N and ahead of every
/// later one.
static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

/// Since the last frame-rate line, of the thread that lands flights
/// ([`relay`]): landings, flights landed, microseconds it waited for the
/// card with nothing to land, microseconds it waited for fetches of card
/// copies' pieces, microseconds of landing in all.
static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// `VICTORY_LAND_EARLY` (off by default, live with `VICTORY_AB`, safe to
/// flip at any time): with the relay, a landing tells the waiters for title
/// memory ([`WHY_STALE`], [`WHY_READ`]) as soon as what shaders wrote is in
/// title memory and the copy-back's ranges are done with, not after the
/// landing's read-backs, the release of the lists' tables and the telling of
/// the title (3.9 ms of the relay's 11.4 ms a frame in tl30, about 0.45 ms
/// a landing: "read-backs and lists" in the landing line).
///
/// Why it is right: those waiters ask only whether a declared range of a
/// flight in the air may still be written ([`Shadow::writes_pending_in`],
/// [`Line::written`]); the first is cleared by `copy_back_done` and the
/// second is recomputed here from the flights still in the line, and keeps
/// the landing flights' texture and buffer read-back destinations until
/// their read-backs have run. A waiter that waits for the whole line to be
/// empty, for a count of landings or for lists in the air is not told
/// early: those hold only when the landing is over (`settling` and
/// `landed_total` change at its end, as before), and `Line::landing` (what
/// the landing's card steps wrote) stays until then too.
fn land_early() -> bool {
    crate::toggled_off!("VICTORY_LAND_EARLY")
}

/// Since the last frame-rate line, for [`land_early`]: landings that told
/// their waiters early, waiters they released before the landing was over,
/// microseconds those waiters would have waited more (each one's share of
/// the landing's tail), and the waiters of the landing under way.
static LAND_EARLY: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A landing has told its waiters early and is not over ([`land_early`]).
static LAND_EARLY_OUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`land_early`], on the thread that lands flights: what shaders wrote of
/// `flights` is in title memory and its ranges are done with. `Line::written`
/// is made again without their declared ranges, and the waiters look again.
fn publish_land_early(flights: &[&Flight]) {
    // What their read-backs still write into title memory: no waiter may
    // read it before they have run.
    let mut backs: Vec<(usize, usize)> = Vec::new();
    for flight in flights {
        backs.extend(flight.texture_back_ranges.iter().copied());
        for &i in &flight.order {
            for &(_, at, [row, rows, pitch]) in &flight.lists[i].host().deferred().backs {
                backs.push((at, at + rows.saturating_sub(1) * pitch + row));
            }
        }
    }
    {
        let mut line = line();
        let Line { line: items, written, .. } = &mut *line;
        // (As at the end of the landing, from what is in the line now.)
        let mut ranges = backs;
        for item in items.iter() {
            if let Late::Run(flight) = item {
                ranges.extend(hot::hazards(&flight.back));
                ranges.extend(flight.texture_back_ranges.iter().copied());
            }
        }
        written.clear();
        join_ranges(written, ranges);
        LAND_EARLY_OUT.store(true, Ordering::Relaxed);
    }
    LAND_EARLY[0].fetch_add(1, Ordering::Relaxed);
    LINE_LANDED.notify_all();
}

/// Of the line's things in order (a flight: the value signalled on the
/// host's fence behind it; a write or a signal behind a flight: `None`):
/// how many, from the front, can be landed when the card has reached
/// `completed`: everything ahead of the first flight it has not run. A
/// later flight never lands before an earlier one, and what follows a
/// flight (its bottom-of-pipe writes, signals) never before the flight.
fn landable(line: &[Option<u64>], completed: u64) -> usize {
    line.iter().position(|f| f.is_some_and(|f| f > completed)).unwrap_or(line.len())
}

/// For one plan of copies in the card's memory, with [`relay`]: `flags`
/// holds, for every piece of every range of the plan, the copy, the
/// piece's number in the copy and whether the compare flagged it there (or
/// did not run). The pieces to fetch, under whichever range, in order: all
/// of them flagged under any. Two ranges of a plan may hold parts of the same
/// 64 KiB piece; the compare hashes the whole piece for each and stores
/// the hash, so the second of them may find it stored already and not
/// flag it.
fn flagged_pieces(flags: &[(usize, u32, bool)]) -> Vec<(usize, u32)> {
    let mut pieces: Vec<(usize, u32)> = flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect();
    pieces.sort_unstable();
    pieces.dedup();
    pieces
}

#[cfg(test)]
mod relay_tests;

/// The most host lists in the air before the flights are settled
/// (`VICTORY_LATE_WAIT_LISTS`, 256; `=128` is the value before: with the
/// relay it stopped the submitting thread twice a frame for 92-103 ms in
/// all while the card stood idle 64-113 ms a frame, runs 158, 159 and 162;
/// 32 settled the flights three times a
/// frame in run 92 and 64 still 1.3-1.7 times in run 99, with 12,919 tables
/// asked and none refused; watch "tables asked, N refused"): their dynamic
/// descriptor slots, upload
/// memory and scratch chunks are held until then, and a frame's lists held
/// all at once ran the slots out before (run 45).
fn late_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_LATE_WAIT_LISTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256).max(1)
    })
}

/// Whether a submission with bottom-of-pipe writes may fly
/// (`VICTORY_LATE_WAIT_WRITES=0`: it is settled as soon as it is sent, so
/// the title is told at once, as before; for telling a title that polls
/// such a value from one that does not).
fn late_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LATE_WAIT_WRITES").is_none_or(|v| v != "0"))
}

/// Per host copy, the ranges a submission's shaders may write, as declared
/// (address, end).
type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

/// What [`Host::submit`] hands back for a submission it sent and did not
/// wait for.
struct Sent {
    /// Its number among the submissions started.
    number: u64,
    card: Option<CardPlan>,
    card_late: Option<CardLate>,
    back: Vec<Declared>,
    /// What was taken off it to be done on the card: the list in front of all
    /// its lists, if any, and those in front of parts joined to it
    /// (`VICTORY_JOIN_READS`), in the order they stand in.
    own: Vec<card_steps::Taken>,
    /// Title-memory ranges written when its shader textures are copied back.
    texture_back_ranges: Vec<(usize, usize)>,
    /// Its bottom-of-pipe writes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
}

/// A submission on the card that has not been waited for ([`late`]): its
/// host lists, taken from the title's (which it may reset meanwhile), and
/// what is to be done once it has run.
struct Flight {
    number: u64,
    /// The value signalled on the host's fence behind it.
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    /// Or where it will be ([`resolve_cards`]).
    card_late: Option<CardLate>,
    back: Vec<Declared>,
    /// The lists of ours that ran ahead of them ([`card_steps`]).
    own: Vec<card_steps::Taken>,
    texture_back_ranges: Vec<(usize, usize)>,
}

/// One thing in the line of what waits for the card, in order.
enum Late {
    Run(Box<Flight>),
    /// A bottom-of-pipe write of the flight before it: address, what, bytes.
    Write(usize, crate::queue::Written, usize),
    /// A fence (its address) signalled behind the flights before it.
    Signal(usize, u64),
}

#[derive(Default)]
struct Line {
    line: Vec<Late>,
    /// The title memory the flights' shaders and texture readbacks may write
    /// (address, end), in order and joined.
    written: Vec<(usize, usize)>,
    /// Host lists in the flights.
    lists: usize,
    /// The value signalled on the host's fence behind the last flight.
    target: u64,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    poke: bool,
    /// Host lists of settled flights, reset and given back outside the
    /// submission lock ([`land`]: a settle may run under a caller's own
    /// locks).
    landed: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`relay`]: the unpublished bottom-of-pipe writes taken out of
    /// `line`, for [`late_met`]. Each leaves before its value becomes visible.
    in_hand: std::collections::VecDeque<(usize, crate::queue::Written, usize)>,
    /// With [`card_steps`]: what the flights being landed write.
    landing: Vec<card_steps::Writer>,
    /// With [`relay`]: things (flights, writes, signals) landed so far, and
    /// the number taken out of `line` that are being landed now. Together
    /// with `line.len()` they say how many things were ever put in the line
    /// up to now, so that a settle can wait for exactly those
    /// ([`settle_now`] with [`settle_unlocked`]).
    landed_total: u64,
    landing_n: usize,
}

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into; touched under the lock.
unsafe impl Send for Line {}

static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    lists: 0,
    target: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: std::collections::VecDeque::new(),
    landing: Vec::new(),
    landed_total: 0,
    landing_n: 0,
});
/// Told when a flight joins [`LINE`] or it is poked.
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Wakes [`late_helper`] for a line that moved (a flight or a signal put in).
/// With the relay on, the helper leaves its wait only for a poke (what
/// [`late_helper`] checks first; flights are the relay's then), so a wake
/// without one found it asleep again: the woken thread took a core and the
/// line's lock for nothing. `VICTORY_LATE_QUIET_WAKE=1`
/// (off by default, read once, live with `VICTORY_AB`) leaves those out; the
/// wakes that follow a poke are still sent where it is set.
fn wake_late_helper() {
    if !(relay() && (crate::toggled_off!("VICTORY_LATE_QUIET_WAKE") || late_poke::on())) {
        LINE_MOVED.notify_one();
    }
}

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title may reuse a label as soon as its write wakes it. Retire that
/// prediction first, without holding the line's lock during publication.
fn publish_relay_write(pending: &Mutex<Line>, publish: impl FnOnce()) {
    {
        let mut line = pending.lock().unwrap_or_else(|e| e.into_inner());
        let retired = line.in_hand.pop_front();
        debug_assert!(retired.is_some(), "each relay write has an unpublished prediction");
    }
    publish();
}

/// Who held the submission lock ([`LOCK_HELD`]'s kinds).
const HOLD_SUBMIT: usize = 0;
const HOLD_SYNC: usize = 1;
const HOLD_VALUE: usize = 2;
const HOLD_FENCE: usize = 3;
const HOLD_OTHER: usize = 4;
const HOLD_CARD_DONE: usize = 5;
const HOLD_KINDS: usize = 6;

/// Since the last frame-rate line, per kind of holder of the submission lock
/// (3 places each): times taken, microseconds held, and of those the
/// microseconds the holder stood waiting for landings or the card
/// (`relay_wait`, settles without the relay) with the lock in hand. A holder
/// that waits with it keeps every other submitter, present and fence wait
/// out for as long.
static LOCK_HELD: [std::sync::atomic::AtomicU64; 3 * HOLD_KINDS] = [const { std::sync::atomic::AtomicU64::new(0) }; 3 * HOLD_KINDS];

thread_local! {
    /// Microseconds this thread waited for landings or the card since it
    /// took the submission lock (read when it lets go, [`Held`]).
    static HELD_WAITING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The submission lock, held: counts what it is held for and how long
/// ([`LOCK_HELD`]), two clock reads a hold.
struct Held<'a> {
    guard: std::sync::MutexGuard<'a, u64>,
    kind: usize,
    since: std::time::Instant,
}

impl Host {
    /// Takes the submission lock for `kind` of holder.
    fn hold(&self, kind: usize) -> Held<'_> {
        let guard = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        HELD_WAITING.with(|w| w.set(0));
        Held { guard, kind, since: std::time::Instant::now() }
    }
}

impl std::ops::Deref for Held<'_> {
    type Target = u64;
    fn deref(&self) -> &u64 {
        &self.guard
    }
}

impl std::ops::DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut u64 {
        &mut self.guard
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let us = self.since.elapsed().as_micros() as u64;
        let waited = HELD_WAITING.with(|w| w.replace(0)).min(us);
        let at = 3 * self.kind;
        LOCK_HELD[at].fetch_add(1, Ordering::Relaxed);
        LOCK_HELD[at + 1].fetch_add(us, Ordering::Relaxed);
        LOCK_HELD[at + 2].fetch_add(waited, Ordering::Relaxed);
    }
}

/// [`Held`]'s kind for a settle for reason `why` (one of the `WHY_` places).
fn hold_kind(why: usize) -> usize {
    match why {
        WHY_SYNC => HOLD_SYNC,
        WHY_VALUE => HOLD_VALUE,
        WHY_FENCE => HOLD_FENCE,
        _ => HOLD_OTHER,
    }
}

/// With [`relay`]: whether a settle outside a submission waits for the
/// landings without the submission lock (`VICTORY_SETTLE_UNLOCKED=1`; off by
/// default; `VICTORY_AB` may name it).
///
/// What the lock protects at a settle: that no submission is half prepared
/// (its flight not yet in the line) when the settle looks at the line, so
/// that "everything given to the card before this call" is in it. The wait
/// itself needs no lock: with the relay [`Host::settle`] touches nothing the
/// lock guards (the thread that lands flights does the work and never takes
/// it). Held through the wait, the lock kept the submitting thread out for
/// as long as a present or a fence wait of the title stood for the card and
/// the landings (the submitting thread waited 12.6 ms a frame for it while
/// threads of the title waited 22.9 ms at presents, run fg1-1127-1703).
/// With the switch the lock is taken, the things in the line counted, and it
/// is let go before the wait, which is for those things only.
fn settle_unlocked() -> bool {
    crate::asked_for!("VICTORY_SETTLE_UNLOCKED")
}

/// How many things were ever put in the line, as of now: those landed, those
/// being landed, those in the line ([`Line::landed_total`]).
fn put_in_line(landed_total: u64, landing: usize, in_line: usize) -> u64 {
    landed_total + landing as u64 + in_line as u64
}

/// Why flights were settled ([`LATE_STATS`]' places from 2 on).
const WHY_SYNC: usize = 2;
const WHY_CARD_DONE: usize = 3;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_WRITES: usize = 9;
const WHY_FENCE: usize = 10;

/// Since the last frame-rate line: submissions sent without a wait;
/// settles; settles by reason ([`WHY_SYNC`]..); flights settled;
/// microseconds settles waited for the card; value waits met by a flight's
/// bottom-of-pipe write; fence signals set behind flights.
/// Then: the settles for title memory read, by what read it (a buffer
/// copy, a fill of upload memory, a texture).
static LATE_STATS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// `VICTORY_WAIT_SPLIT=1`: stats only, read once. Splits the waits for
/// landings over title memory read or changed by whether the card had
/// already run every flight when the wait began (what is left is the relay
/// thread landing them) or flights were still on the card (the wait is the
/// card finishing them).
fn wait_split() -> bool {
    crate::asked_for!("VICTORY_WAIT_SPLIT")
}

/// Since the last frame-rate line, for [`wait_split`]: waits begun after the
/// card had run every flight; their microseconds; waits begun with flights
/// still on the card; their microseconds; the sum over waits of the flights
/// in the line when the wait began.
static WAIT_SPLIT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line: the microseconds settles waited for the
/// card, by why they settled (the `WHY_` places).
static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// `ranges` with `more`, in order, joined where they overlap or touch.
fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    if crate::toggled_off!("VICTORY_SUBMIT_SCRATCH") {
        // Joined in place: no second vector for each call (the planning of a
        // submission calls this once for each round, 1 % of the thread).
        let mut at = 0;
        for i in 1..ranges.len() {
            let (from, to) = ranges[i];
            if from <= ranges[at].1 {
                ranges[at].1 = ranges[at].1.max(to);
            } else {
                at += 1;
                ranges[at] = (from, to);
            }
        }
        ranges.truncate(if ranges.is_empty() { 0 } else { at + 1 });
        return;
    }
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

/// Whether anything is in the air.
fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    // (With the relay: also while flights are being landed.)
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

/// With flights in the air ([`late`]): why `runs` cannot be prepared
/// before they are settled, if so. Preparing reads title memory on the
/// CPU (the title's buffer copies, fills of upload memory, textures) and
/// runs steps of ours that may read or write it anywhere; what the
/// flights' shaders write is not there yet.
fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let (written, copies) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), card_steps::copies(&line))
    };
    blocked_by(&written, runs, true).or_else(|| card_steps::copied_read(&copies, runs).then_some(WHY_READ))
}

/// Whether a small fill of upload memory, or copy of a title buffer, goes on without waiting for
/// flights when the title itself wrote the memory since they were given it
/// (`VICTORY_FILL_TITLE=1`; off by default).
///
/// The title's 174 MB heap is declared written as a whole (a root view has
/// no size), and the title keeps a ring of constants in it: one fill of 480
/// bytes a frame, at a new place each time, waited for every flight's
/// copy-back, some 30 ms of a 130 ms frame (run blame1: 38 of the 40 waits
/// named). The title writes those bytes just before the draw that reads
/// them, which takes the block's guard off ([`crate::watch::written_since_taken`]).
///
/// Or no shader's write went into that page in the last 600 frames
/// ([`crate::watch::landed_lately`]): the first alone left two thirds of
/// the wait, for constants at the end of a 64 KiB page that the title wrote
/// before the page was taken.
///
/// What can go wrong: a constant a flight's shader really writes, in a
/// block that the title (or an earlier flight's copy-back) also wrote, or
/// for the first time, is read as it was before that flight.
fn fill_is_titles(src: usize, len: usize) -> bool {
    const SMALL: usize = 64 << 10;
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_FILL_TITLE").is_some_and(|v| v == "1"));
    on && len <= SMALL && (crate::watch::written_since_taken(src, len) || !crate::watch::landed_lately(src, len, 600))
}

/// Diagnostics: the waits for flights, by what waited, why it was not done
/// on the card ([`card_steps`]), its bytes, and the declared write it lies
/// in (start, bytes).
#[cfg(feature = "ab")]
type Blamed = (&'static str, &'static str, usize, usize, usize);
/// How often and how long, and the address the last one read.
#[cfg(feature = "ab")]
static BLAME: Mutex<Option<std::collections::HashMap<Blamed, (u64, u64, usize)>>> = Mutex::new(None);
/// What the wait that comes next is for, and why not on the card.
#[cfg(feature = "ab")]
static BLAMED: Mutex<(Option<(Blamed, usize)>, &'static str)> = Mutex::new((None, ""));

/// Diagnostics: shader writes declared over a megabyte or more: the range
/// (from, to) and what declares it ([`wide_write`]): how often, and its
/// shaders.
#[cfg(feature = "diagnostics")]
static WIDE_WRITES: Mutex<Option<std::collections::HashMap<(usize, usize, usize), (u64, String)>>> = Mutex::new(None);

/// Diagnostics: a draw or dispatch declares that it writes `len` bytes at
/// `address`, through a root view of `pipeline`, a view in a table (0) or a
/// raw address (1).
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_write(address: u64, len: u64, pipeline: usize) {
    if len < 1 << 20 {
        return;
    }
    let mut all = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let e = all
        .get_or_insert_with(Default::default)
        .entry((address as usize, (address + len) as usize, pipeline))
        .or_insert_with(|| {
            let shaders = match pipeline {
                0 => "a view in a table".into(),
                1 => "a raw address".into(),
                p => crate::pipeline::host_pipeline(p as crate::object::This).map_or_else(String::new, |p| {
                    p.stages.iter().map(|s| s.shader.hash.to_string()).collect::<Vec<_>>().join("+")
                }),
            };
            (0, shaders)
        });
    e.0 += 1;
}

#[cfg(feature = "ab")]
fn blame(kind: &'static str, written: &[(usize, usize)], at: usize, len: usize) {
    let i = written.partition_point(|r| r.1 <= at);
    let (from, to) = written.get(i).copied().unwrap_or((0, 0));
    let mut blamed = BLAMED.lock().unwrap_or_else(|e| e.into_inner());
    let why = blamed.1;
    blamed.0 = Some(((kind, why, len, from, to - from), at));
}

/// Why [`card_steps`] left the submission to the wait that comes next.
#[cfg(feature = "ab")]
fn refused(why: &'static str) {
    *BLAMED.lock().unwrap_or_else(|e| e.into_inner()) = (None, why);
}

/// The wait that comes next is for these ranges ([`stale_under_flights`]).
#[cfg(feature = "diagnostics")]
fn blame_stale(stale: &[(std::sync::Arc<crate::shadow::Shadow>, usize, usize)]) {
    if let Some((shadow, from, _)) = stale.first() {
        let (start, len) = shadow.span();
        let key = ("title memory changed under shader writes", crate::shadow::stale_why(), 0, start as usize, len as usize);
        BLAMED.lock().unwrap_or_else(|e| e.into_inner()).0 = Some((key, *from));
    }
}

/// The wait for what [`blame`] last named, or a wait of another reason than
/// title memory read, took `us`.
#[cfg(feature = "ab")]
fn blamed(why: usize, us: u64) {
    let (named, refused) = std::mem::take(&mut *BLAMED.lock().unwrap_or_else(|e| e.into_inner()));
    let (key, at) = match (why, named) {
        (WHY_READ | WHY_STALE, Some(named)) => named,
        (WHY_READ, None) => (("a host copy of what a copy done on the card wrote", refused, 0, 0, 0), 0),
        _ => {
            let kind = match why {
                WHY_SYNC => "a synchronous submission, a present or the sweep",
                WHY_VALUE => "a memory value",
                WHY_STALE => "title memory changed under shader writes",
                WHY_RUN => "a step of ours",
                WHY_MOST => "lists in the air",
                WHY_FENCE => "a blocking fence wait",
                _ => "another reason",
            };
            ((kind, "", 0, 0, 0), 0)
        }
    };
    let mut all = BLAME.lock().unwrap_or_else(|e| e.into_inner());
    let e = all.get_or_insert_with(Default::default).entry(key).or_default();
    *e = (e.0 + 1, e.1 + us, at);
}

/// For the frame-rate line: the five that waited longest.
#[cfg(feature = "ab")]
fn log_blame(frames: f64) {
    let all = BLAME.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    #[cfg(feature = "diagnostics")]
    let wide = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    #[cfg(not(feature = "diagnostics"))]
    let wide: std::collections::HashMap<(usize, usize, usize), (u64, String)> = Default::default();
    let forwarded = place::FORWARDED.swap(0, Ordering::Relaxed);
    if forwarded > 0 {
        tracing::info!(target: "victory_gpu::frames", "fills that read a copy at its place from its source (VICTORY_PLACED_FORWARD): {:.1} a frame", forwarded as f64 / frames);
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable_by_key(|(_, (_, us, _))| std::cmp::Reverse(*us));
    for ((kind, why, len, from, size), (n, us, at)) in all.into_iter().take(if cfg!(feature = "diagnostics") { 5 } else { 12 }) {
        // The passes that declare it written, the ones that do so most.
        let mut passes: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
        for ((a, b, _), (n, shaders)) in &wide {
            if *a < at + len && at < *b {
                *passes.entry(shaders).or_default() += n;
            }
        }
        let mut passes: Vec<(&str, u64)> = passes.into_iter().collect();
        passes.sort_unstable_by_key(|p| std::cmp::Reverse(p.1));
        let passes: Vec<String> =
            passes.into_iter().take(5).map(|(shaders, n)| format!("{shaders} {:.1}x", n as f64 / frames)).collect();
        tracing::info!(target: "victory_gpu::frames",
            "waited for flights, per frame: {:.1} ms in {:.2} waits for {kind} +{len:#x} (last at {at:#x}), in shader writes declared \
             over {from:#x}+{size:#x} (declared per frame over a megabyte or more there, by shader: {}){}{why}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            passes.join(", "),
            match (why.is_empty(), kind) {
                (true, _) => "",
                (_, "title memory changed under shader writes") => "; not put in under them: ",
                _ => "; not done on the card: ",
            },
        );
    }
}

/// Whether flights that write `written` stop a read of `len` bytes at `src`.
fn read_blocked(written: &[(usize, usize)], src: usize, len: usize) -> bool {
    touches(written, src, src + len) && !fill_is_titles(src, len)
}

/// Whether they stop a title buffer copy, and if so whether by its source.
fn copy_blocked(written: &[(usize, usize)], dst: usize, src: usize, len: usize) -> Option<bool> {
    let read = read_blocked(written, src, len);
    (read || touches(written, dst, dst + len)).then_some(read)
}

/// [`late_blocked`] against `written`, the title memory flights' shaders
/// may write (in order, joined); `count` whether the kind of read is
/// counted for the frame line.
fn blocked_by(written: &[(usize, usize)], runs: &[&HostList], count: bool) -> Option<usize> {
    blocked_by_in(written, runs, count, false)
}

/// [`blocked_by`], with `fills_ok` leaving the fills out: what is left stops
/// the lists as it does there, so `None` says that nothing but fills (which
/// the card can do, [`card_steps`]) reads `written`.
fn blocked_by_in(written: &[(usize, usize)], runs: &[&HostList], count: bool, fills_ok: bool) -> Option<usize> {
    let _walk = lean::walking(lean::Walk::BlockedBy);
    if written.is_empty() {
        return None;
    }
    // Destinations of copies at their place, if a step reads them.
    let mut placed: Vec<(usize, usize)> = Vec::new();
    for list in runs {
        // With `VICTORY_LIST_SUMMARY`, the reads the list made when it closed
        // (not for a list with steps at their place or a view's fill, whose
        // answers change with `written` or the submission).
        if let Some(sum) = list.summary()
            && sum.reads_exact
        {
            // `VICTORY_PLAN_ONCE`: a list whose reads all lie clear of what
            // flights write is told with one compare, not a search per read.
            if plan_once::on() && plan_once::apart(written, sum.bounds) {
                if plan_once::check() && reads_stop_in(written, &sum.reads, false, fills_ok).is_some() {
                    plan_once::differs("a list's reads against what flights write");
                }
                continue;
            }
            if let Some(why) = reads_stop_in(written, &sum.reads, count, fills_ok) {
                return Some(why);
            }
            continue;
        }
        if let Some(why) = steps_stop_in(written, &list.deferred().copies, count, &mut placed, fills_ok) {
            return Some(why);
        }
    }
    (!placed.is_empty() && place::read_by(runs, placed)).then_some(WHY_READ)
}

/// [`blocked_by`] for the reads a list's summary holds.
#[cfg(test)]
fn reads_stop(written: &[(usize, usize)], reads: &[summary::Read], count: bool) -> Option<usize> {
    reads_stop_in(written, reads, count, false)
}

fn reads_stop_in(written: &[(usize, usize)], reads: &[summary::Read], count: bool, fills_ok: bool) -> Option<usize> {
    for read in reads {
        let read = match read {
            summary::Read::Copy(dst, src, len) => ReadOf::Copy(*dst, *src, *len),
            summary::Read::Fill(..) if fills_ok => continue,
            summary::Read::Fill(src, len) => ReadOf::Fill(*src, *len),
            summary::Read::Texture(staging) => ReadOf::Texture(staging),
            summary::Read::Plane(at, len) => ReadOf::Plane(*at, *len),
            summary::Read::Run => ReadOf::Run,
            summary::Read::Host(from, to) => {
                // (recorded in every summary, so the switch is looked at here
                // and the summary is right whichever way it is flipped.)
                if !host_read_wait() {
                    continue;
                }
                ReadOf::Host(*from, *to)
            }
        };
        if let Some(why) = read_stops(written, read, count) {
            return Some(why);
        }
    }
    None
}

/// [`blocked_by`] for one list's steps; `placed` gets the destinations of
/// copies at their place that a step reads.
#[cfg(test)]
fn steps_stop(written: &[(usize, usize)], steps: &[Step], count: bool, placed: &mut Vec<(usize, usize)>) -> Option<usize> {
    steps_stop_in(written, steps, count, placed, false)
}

fn steps_stop_in(written: &[(usize, usize)], steps: &[Step], count: bool, placed: &mut Vec<(usize, usize)>, fills_ok: bool) -> Option<usize> {
    {
        for step in steps {
            let read = match step {
                &Step::Copy(dst, src, len) => ReadOf::Copy(dst, src, len),
                &Step::Fill(_, src, len, ref to) => {
                    if fills_ok || card_steps::viewed(to.as_ref()) {
                        continue;
                    }
                    ReadOf::Fill(src, len)
                }
                Step::Texture(staging) => ReadOf::Texture(staging),
                &Step::Plane((at, len), _) => ReadOf::Plane(at, len),
                Step::Run(_) => ReadOf::Run,
                &Step::Host(_, (from, to)) if from < to && host_read_wait() => ReadOf::Host(from, to),
                Step::Placed(p) => {
                    match p.waits(written) {
                        place::Waits::No => {}
                        place::Waits::ForReaders => placed.push((p.dst, p.dst + p.len)),
                        place::Waits::Yes => {
                            if count {
                                LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                                #[cfg(feature = "ab")]
                                blame("a buffer copy at its place", written, p.src, p.len);
                            }
                            return Some(WHY_READ);
                        }
                    }
                    continue;
                }
                Step::Refresh(..) | Step::RefreshSet(_) | Step::GpuWrite(..) | Step::Host(..) => continue,
            };
            if let Some(why) = read_stops(written, read, count) {
                return Some(why);
            }
        }
    }
    None
}

/// A step's read of title memory ([`blocked_by`]), as the step and its
/// summary (`summary::Read`) both give it.
enum ReadOf<'a> {
    Copy(usize, usize, usize),
    Fill(usize, usize),
    Texture(&'a std::sync::Arc<crate::texture::Staging>),
    Plane(usize, usize),
    /// Title memory a step of ours reads on the CPU (`Step::Host`), with
    /// `VICTORY_HOST_READ_WAIT`.
    Host(usize, usize),
    Run,
}

/// Why flights that write `written` stop `read`, if they do.
fn read_stops(written: &[(usize, usize)], read: ReadOf<'_>, count: bool) -> Option<usize> {
    match read {
        ReadOf::Copy(dst, src, len) => {
            let _read = copy_blocked(written, dst, src, len)?;
            if count {
                LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                if _read {
                    blame("a buffer copy's source", written, src, len);
                } else {
                    blame("a buffer copy's destination", written, dst, len);
                }
            }
            Some(WHY_READ)
        }
        ReadOf::Fill(src, len) => {
            if !read_blocked(written, src, len) {
                return None;
            }
            if count {
                LATE_STATS[16].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                blame("a fill of upload memory", written, src, len);
            }
            Some(WHY_READ)
        }
        ReadOf::Texture(staging) => {
            let (at, len) = staging.memory();
            if !touches(written, at, at + len) {
                return None;
            }
            if count {
                LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                blame("a texture", written, at, len);
            }
            Some(WHY_READ)
        }
        ReadOf::Plane(at, len) => {
            if !touches(written, at, at.saturating_add(len)) {
                return None;
            }
            if count {
                LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                blame("a movie plane", written, at, len);
            }
            Some(WHY_READ)
        }
        ReadOf::Host(from, to) => {
            if !touches(written, from, to) {
                return None;
            }
            if count {
                HOST_READ[0].fetch_add(1, Ordering::Relaxed);
                HOST_READ_HIT.with(|h| h.set(true));
                #[cfg(feature = "ab")]
                blame("a host read of title memory", written, from, to - from);
            }
            Some(WHY_READ)
        }
        ReadOf::Run => Some(WHY_RUN),
    }
}

/// Whether a step that reads title memory on the CPU (`Step::Host`, today
/// the rect list expansion of `draw.rs`) waits for the flights whose shaders
/// may write the bytes it reads (`VICTORY_HOST_READ_WAIT=1`; off: such a step
/// is not waited for, as before; live-flippable with `VICTORY_AB` in
/// diagnostics builds; not yet measured in game). Without the wait the step
/// reads what the title or an earlier landing left, and a flight's newer
/// bytes arrive a submission late or never. With it, the submission waits
/// for the flights' copy-back like for a buffer copy's source (`WHY_READ`).
/// Note the sense: on only with exactly `1`, unlike other trees where a
/// switch of this name may default on. With it on, one touched host read also
/// drops the card-step plan of that submission and can refuse joining.
fn host_read_wait() -> bool {
    crate::asked_for!("VICTORY_HOST_READ_WAIT")
}

/// Per frame-rate line: host reads that had to wait for flights, and the
/// microseconds the submitting thread then waited (the whole wait, which may
/// have other reasons beside the host read).
static HOST_READ: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

thread_local! {
    /// Set by [`read_stops`] on the submitting thread when a host read is
    /// what stopped a submission; taken where it then waits.
    static HOST_READ_HIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Since the last frame-rate line, ns of [`stale_under_flights`] looking
/// through the lists' refreshes for copies shaders may be writing.
static UNDER_SCAN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the title's bytes go in under flights' writes on several threads,
/// a copy to a thread (`VICTORY_UNDER_SPREAD=1`; off: one copy after another
/// on the submitting thread, each spreading only its own pages; not yet
/// measured in game, so off unless set, and in-run A/B as
/// `VICTORY_UNDER_SPREAD=1 VICTORY_AB=2,VICTORY_UNDER_SPREAD`). Of some 200
/// calls a frame almost every one had a page or two, too few to spread: the
/// asking, the finding and the compare (3.5 ms a frame) were all on one
/// thread. The copies are others, each with its own locks, and share the
/// budget of changed runs; which of them run out of it first differs, and
/// those are settled for as before.
fn under_spread() -> bool {
    crate::toggled_off!("VICTORY_UNDER_SPREAD")
}

/// With flights in the air, after the submission's write-watch asking:
/// whether `runs` refresh a range of a host copy that a flight's shaders
/// may write and that the title wrote since it was last copied. The
/// refresh leaves ranges shaders are writing alone (`Shadow::update`), so
/// the title's bytes there would reach the card a submission late.
fn stale_under_flights(runs: &[&HostList]) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    use std::sync::Arc;
    let _walk = lean::walking(lean::Walk::StaleUnderFlights);
    // A set that comes again adds nothing to the spans.
    let mut once = sets::Once::default();
    // Per copy, the span of what is refreshed (a flush brings that much
    // up to date at most).
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    // Where each copy is in it, if shaders may be writing it (none begins to
    // while this runs): a frame has 20,000 refreshes of some 4,500 copies.
    let mut places: ByCopy<Option<usize>> = ByCopy::default();
    let scanning = std::time::Instant::now();
    // The copies that may have such a range, if the list of them is used: a
    // refresh of any other is passed by without asking it.
    let listed = crate::shadow::pending_copies();
    let mut take = |shadow: &Arc<crate::shadow::Shadow>, from: usize, to: usize| {
        if let Some(listed) = &listed
            && listed.binary_search(&(Arc::as_ptr(shadow) as usize)).is_err()
        {
            return;
        }
        let place = places.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| {
            shadow.writes_pending().then(|| {
                spans.push((shadow.clone(), from, to));
                spans.len() - 1
            })
        });
        if let Some(i) = *place {
            let s = &mut spans[i];
            (s.1, s.2) = (s.1.min(from), s.2.max(to));
        }
    };
    for list in runs {
        // With `VICTORY_LIST_SUMMARY`: the spans per copy the list made when
        // it closed, which the walk below would make again (the same spans
        // of the same copies in the same order: a span is the union of the
        // refreshes of a copy).
        if let Some(sum) = list.summary() {
            for (shadow, from, to) in &sum.spans {
                take(shadow, *from, *to);
            }
            continue;
        }
        for step in &list.deferred().copies {
            for (shadow, address, len) in sets::refreshes(step, &mut once) {
                take(shadow, address, address + len);
            }
        }
    }
    stale_of(spans, scanning)
}

/// Of `spans` (a copy shaders may be writing, and the span of what a
/// submission refreshes of it), those [`stale_under_flights`] answers.
pub(super) fn stale_of(
    mut spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    scanning: std::time::Instant,
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    if late_exact() {
        // The title's bytes are put in beside the flights' writes; a
        // settle is still due where that could not be done. At most this
        // many changed runs go up to copies in the card's memory, each a
        // copy of its own there. With [`card_steps`] the pages of the
        // title's ring of constants come here too, which were waited for
        // before: hundreds of short runs each, at about 1.5 us a run.
        let runs_left = if card_steps::stage() > 0 { 4096 } else { 512 };
        UNDER_SCAN.fetch_add(scanning.elapsed().as_nanos() as u64, Ordering::Relaxed);
        let left = std::sync::atomic::AtomicI64::new(runs_left);
        if spans.len() > 1 && under_spread() {
            let stale: Vec<std::sync::atomic::AtomicBool> = spans.iter().map(|_| Default::default()).collect();
            group_pass::each_borrowed(group_pass::Site::Stale, spans.len(), &|i| {
                let (shadow, from, to) = &spans[i];
                stale[i].store(shadow.merge_under_writes_with(*from, *to - *from, &left, false), Ordering::Relaxed);
            });
            let mut stale = stale.into_iter();
            spans.retain(|_| stale.next().is_some_and(std::sync::atomic::AtomicBool::into_inner));
            return spans;
        }
        spans.retain(|(shadow, from, to)| shadow.merge_under_writes_with(*from, *to - *from, &left, true));
        return spans;
    }
    spans.retain(|(shadow, from, to)| shadow.stale_under_writes(*from, *to - *from));
    spans
}

/// How many parts of submissions, and lists, the line's thread gives to the
/// host as one (`VICTORY_JOIN_PARTS=<n>`; off by default, 1; `VICTORY_JOIN_LISTS`,
/// 48).
///
/// The idea is fxceless/victory-fork's, commit 39731795 (GPL-3.0-or-later, as
/// this): the title's lists wait for memory values, which cuts a frame into
/// some 29 parts, each prepared on its own: the write watch asked, the heaps'
/// records, the title's bytes under the flights' writes, a list that sends
/// what changed and one that compares. (Run submit-1, the dorm, 12 of 28 parts
/// joined, eight at most: the thread works 51.4 ms a frame instead of 54.8, the
/// frame is 0.6 to 3 ms shorter.) What differs here: the parts are taken
/// off one queue's entries of the line (`crate::queue`), still go to the queue
/// in calls of their own, and everything they refresh is brought up to date in
/// front of the first ([`refresh_front`], without which a later part's title
/// bytes under an earlier part's declared writes would go missing).
pub(crate) fn joins() -> (usize, usize) {
    if ahead_of_writes() { joins_asked() } else { (1, 1) }
}

fn joins_asked() -> (usize, usize) {
    static MOST: OnceLock<(usize, usize)> = OnceLock::new();
    let of = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<usize>().ok());
    let (parts, lists) = *MOST.get_or_init(|| (of("VICTORY_JOIN_PARTS").unwrap_or(1).max(1), of("VICTORY_JOIN_LISTS").unwrap_or(48).max(1)));
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_PARTS") {
        return (if on { 8 } else { 1 }, lists);
    }
    // A/B runs only: `VICTORY_AB` naming `VICTORY_JOIN_MORE` joins up to 32
    // parts and 256 lists while it is on, the variables' counts while off
    // (the line held some 12 submissions when one came, 13 of 28 a frame
    // were joined at 8).
    #[cfg(feature = "ab")]
    if crate::ab::pick("VICTORY_JOIN_MORE") == Some(true) {
        return (parts.max(32), lists.max(256));
    }
    (parts, lists)
}

/// Whether the part `next` can be prepared together with `ahead`, which goes
/// before it and has not been sent: nothing done on the CPU for it reads what
/// those give their shaders, write back or write when they are done, and it
/// changes no title memory that they read ([`Step::Copy`], [`Step::Run`]).
/// If not, why: [`NOT_JOINED_STEPS`] (a step of `next` writes title memory)
/// or [`NOT_JOINED_READS`] (it reads what those before write).
///
/// With `VICTORY_JOIN_READS` ([`card_steps::in_group`]) a part whose only reads
/// of what those before write are fills, and none of those runs a step of
/// ours, is joinable too: [`Host::group_reads`] makes the final decision when
/// the group is prepared, and cuts the group where the card cannot do them.
///
/// Runs on the line's thread (`queue/behind.rs`), not on those that close the
/// lists. With `VICTORY_LIST_SUMMARY=1` it reads what each list's close made
/// ([`summary::Summary`]) and walks no steps, except for lists that have none.
pub(crate) fn joinable<'a>(ahead: impl Iterator<Item = &'a HostList>, next: &[&HostList]) -> Result<(), usize> {
    let _walk = lean::walking(lean::Walk::Joinable);
    if next.iter().any(|l| l.has_coming() || l.copy_or_run()) {
        return Err(NOT_JOINED_STEPS);
    }
    let mut joined = Vec::new();
    // With `VICTORY_JOIN_READS` the lists are kept for a second look below.
    let kept: Vec<&HostList>;
    if card_steps::in_group() {
        kept = ahead.collect();
        match plan_once::on().then(|| plan_once::written_by(&kept)).flatten() {
            Some(done) => joined = done,
            None => join_ranges(&mut joined, kept.iter().copied().flat_map(HostList::written_ranges)),
        }
    } else if summary::list_summary() {
        kept = Vec::new();
        // What each list before writes, from its summary when it has one
        // (`VICTORY_PLAN_ONCE`: the lists joined for the candidate before are
        // kept, as a group only grows).
        let ahead: Vec<&HostList> = ahead.collect();
        match plan_once::on().then(|| plan_once::written_by(&ahead)).flatten() {
            Some(done) => joined = done,
            None => join_ranges(&mut joined, ahead.iter().copied().flat_map(HostList::written_ranges)),
        }
    } else {
        kept = Vec::new();
        // As before the summaries: one walk and one union.
        let ahead: Vec<&HostList> = ahead.collect();
        let mut written: Vec<(usize, usize)> = hot::hazards(&declared_writes(&ahead));
        for list in &ahead {
            let deferred = list.deferred();
            written.extend(deferred.writes.iter().map(|&(at, _, bytes)| (at, at + bytes)));
            written.extend(deferred.backs.iter().map(|&(_, at, [row, rows, pitch])| (at, at + rows.saturating_sub(1) * pitch + row)));
        }
        join_ranges(&mut joined, written);
    }
    if blocked_by(&joined, next, false).is_some() {
        // `VICTORY_JOIN_READS`: a part that only fills read what the parts
        // before it write joins them, if none of those runs a step of ours;
        // the card does its fills in a list of ours in front of it, behind
        // the lists that write the bytes ([`Host::group_reads`], which makes
        // the final decision and cuts the group where it cannot).
        let fills = card_steps::in_group() && blocked_by_in(&joined, next, false, true).is_none() && !kept.iter().any(|l| runs_a_step(l));
        if !fills {
            return Err(NOT_JOINED_READS);
        }
    }
    Ok(())
}

/// Whether `list` has a step of ours that runs (`Step::Run`).
fn runs_a_step(list: &HostList) -> bool {
    match list.summary() {
        Some(s) => s.reads.iter().any(|r| matches!(r, summary::Read::Run)),
        None => list.deferred().copies.iter().any(|s| matches!(s, Step::Run(_))),
    }
}

/// Why [`joinable`] said no.
pub(crate) const NOT_JOINED_STEPS: usize = 0;

/// Whether the wait for the heap pass's refreshes is at the submission and
/// not at the title's close of its list (`VICTORY_COMING_LATE`, off; ported
/// from maren-halv/VIctory-Fast 7da8eb5).
fn coming_late() -> bool {
    crate::toggled_off!("VICTORY_COMING_LATE")
}
pub(crate) const NOT_JOINED_READS: usize = 1;

/// Whether a bottom-of-pipe write of `list` meets `wait`.
pub(crate) fn will_meet(list: &HostList, wait: &crate::list::ValueWait) -> bool {
    let (address, bytes) = wait.place();
    // The last write there says.
    let deferred = list.deferred();
    let last = deferred.writes.iter().rev().find(|(at, _, n)| *at < address + bytes && address < *at + *n);
    matches!(last, Some((at, crate::queue::Written::Value(v), n)) if *at == address && *n >= bytes && wait.holds_for(*v))
}

/// Lists and the order they run in.
type Run<T> = (Vec<T>, Vec<usize>);

/// `order`'s first `cut` places and the rest, each with the lists they name;
/// as it was if a list is named on both sides.
fn split<T>(lists: Vec<T>, order: Vec<usize>, cut: usize) -> Result<[Run<T>; 2], Run<T>> {
    let (first, second) = order.split_at(cut);
    if first.is_empty() || second.is_empty() || first.iter().any(|i| second.contains(i)) {
        return Err((lists, order));
    }
    let behind: Vec<bool> = (0..lists.len()).map(|i| second.contains(&i)).collect();
    let place = |i: usize| behind[..i].iter().filter(|&&b| b == behind[i]).count();
    let orders = [first, second].map(|half| half.iter().map(|&i| place(i)).collect::<Vec<_>>());
    let mut halves: [Vec<T>; 2] = [Vec::new(), Vec::new()];
    for (list, behind) in lists.into_iter().zip(&behind) {
        halves[usize::from(*behind)].push(list);
    }
    let [a, b] = halves;
    let [x, y] = orders;
    Ok([(a, x), (b, y)])
}

/// Diagnostics: how long the title's fence signals take to reach it, from
/// its Signal call to the value set by the thread that lands flights, in
/// three parts: in our line until put behind the flights, in the air until
/// the landing that sets it began, and that landing.
#[cfg(feature = "diagnostics")]
pub(crate) mod signal_age {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;

    type Times = (Instant, Option<Instant>);
    static AT: Mutex<Option<HashMap<(usize, u64), Times>>> = Mutex::new(None);
    static SUM: Mutex<([f64; 4], u64)> = Mutex::new(([0.0; 4], 0));

    pub(crate) fn called(fence: usize, value: u64) {
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let map = at.get_or_insert_with(HashMap::new);
        // Signals set some other way are never taken out.
        if map.len() > 4096 {
            map.clear();
        }
        map.insert((fence, value), (Instant::now(), None));
    }

    pub(crate) fn lined(fence: usize, value: u64) {
        if let Some(e) = AT.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.get_mut(&(fence, value))) {
            e.1 = Some(Instant::now());
        }
    }

    pub(crate) fn set(fence: usize, value: u64, landing: Instant) {
        let Some((called, lined)) = AT.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&(fence, value))) else {
            return;
        };
        let Some(lined) = lined else { return };
        let now = Instant::now();
        let ms = |a: Instant, b: Instant| b.saturating_duration_since(a).as_secs_f64() * 1e3;
        let mut sum = SUM.lock().unwrap_or_else(|e| e.into_inner());
        let parts = [ms(called, now), ms(called, lined), ms(lined, landing), ms(landing, now)];
        for (s, p) in sum.0.iter_mut().zip(parts) {
            *s += p;
        }
        sum.1 += 1;
        if sum.1 == 500 {
            let n = sum.1 as f64;
            tracing::info!(
                "the title's fence signals, from its call to the value set, on average over {}: {:.2} ms; in our line {:.2}, in the air {:.2}, the landing {:.2}",
                sum.1,
                sum.0[0] / n,
                sum.0[1] / n,
                sum.0[2] / n,
                sum.0[3] / n
            );
            *sum = ([0.0; 4], 0);
        }
    }
}

/// `VICTORY_EARLY_SIGNAL` (off by default, live with `VICTORY_AB`): 1, the
/// title's fences are set when the submissions before them are sent, not when
/// they have run and landed; 2, its bottom-of-pipe writes too.
///
/// Why: the title waits for fences before it goes on with a frame, and they
/// were set 30 ms after its Signal call, 26 of them in our line, so title and
/// submitting thread took turns: p95 -5.96 +-1.52 ms (es2, 15 pairs).
///
/// What a fence lets the title do is use the memory behind it again. What the
/// CPU wrote there for the submissions before it was taken by then (they are
/// sent); what the card reads are our copies of it, and their windows are
/// refreshed in place for the frame after. So the card may be one frame behind
/// the line's thread and no more ([`early_bound`]); the title reuses what it
/// gave the frame before the last one.
fn early_signals() -> bool {
    crate::toggled_off!("VICTORY_EARLY_SIGNAL")
}

/// The line's thread has done a present ([`early_signals`]): waits until the
/// card has run what was sent at the present before this one.
pub(crate) fn early_bound() {
    static BEFORE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !early_signals() {
        BEFORE.store(0, Ordering::Relaxed);
        return;
    }
    let now = line().target;
    let before = BEFORE.swap(now, Ordering::Relaxed);
    let Some(host) = host() else { return };
    // SAFETY: our fence; no event: the call returns when it has the value,
    // which the send thread signals by itself.
    unsafe {
        if host.fence.GetCompletedValue() < before {
            let _phase = crate::freeze::enter("waiting for the card: the frame before (VICTORY_EARLY_SIGNAL)");
            let _ = host.fence.SetEventOnCompletion(before, HANDLE::default());
        }
    }
}

fn early_writes() -> bool {
    static TOO: OnceLock<bool> = OnceLock::new();
    early_signals() && *TOO.get_or_init(|| crate::switch::parsed::<u32>("VICTORY_EARLY_SIGNAL").unwrap_or(0) >= 2)
}

fn tell_writes(items: &mut Vec<Late>, writes: Vec<(usize, crate::queue::Written, usize)>) {
    if early_writes() {
        for (at, what, bytes) in writes {
            what.write(at as *mut u8, bytes);
            crate::fresh::own(&[(at, at + bytes)], 0);
        }
        return;
    }
    items.extend(writes.into_iter().map(|(at, what, bytes)| Late::Write(at, what, bytes)));
}

/// A fence signal on a queue ([`late`]): goes behind the flights in the
/// air, if there are any, and is set when they are settled. Whether it
/// did; if not the caller sets the fence now.
pub(crate) fn late_signal(fence: usize, value: u64) -> bool {
    if !late() || early_signals() {
        return false;
    }
    let mut line = line();
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(fence, value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    signal_age::lined(fence, value);
    drop(line);
    // A signal alone (behind a settle under way) has no flight to wake
    // the helper thread for it.
    wake_late_helper();
    RELAY_MOVED.notify_one();
    true
}

/// A queue stands at a wait for `value` of `fence` ([`late`], `VICTORY_LATE_FENCE`): whether a signal of
/// that fence to `value` or more is already in the line behind flights in the air, so the fence will be
/// set when they land. Only signals not yet taken out for landing count: one being landed is met in a
/// moment anyway.
pub(crate) fn late_fence_pending(fence: usize, value: u64) -> bool {
    late() && !early_signals() && line().line.iter().any(|l| matches!(l, Late::Signal(f, v) if *f == fence && *v >= value))
}

/// A queue stands at `wait`, which memory does not meet now ([`late`]):
/// whether it is met once the flights in the air have run. A flight's
/// bottom-of-pipe write of a value that meets it says yes without a wait
/// for the card: the part behind the wait goes to the card behind that
/// flight, which is the order the wait asks for. If the flights may write
/// the value in a way not known here (shaders, a timestamp, another
/// width), they are settled and memory is asked again.
pub(crate) fn late_met(wait: &crate::list::ValueWait) -> bool {
    if let Some(met) = late_met_known(wait) {
        return met;
    }
    settle_now(WHY_VALUE);
    wait.met()
}

/// [`late_met`] without a wait for the card; `None`: it has to be waited for.
pub(crate) fn late_met_known(wait: &crate::list::ValueWait) -> Option<bool> {
    late_met_in(&line(), wait)
}

fn late_met_in(line: &Line, wait: &crate::list::ValueWait) -> Option<bool> {
    let (address, bytes) = wait.place();
    if line.line.is_empty() && line.in_hand.is_empty() {
        return Some(false);
    }
    let mut unsure = touches(&line.written, address, address + bytes);
    // (With the relay: first the writes of flights being landed.)
    let writes = line.in_hand.iter().map(|(at, what, n)| (at, what, n)).chain(line.line.iter().filter_map(|item| match item {
        Late::Write(at, what, n) => Some((at, what, n)),
        _ => None,
    }));
    for (at, what, n) in writes {
        if *at >= address + bytes || address >= *at + *n {
            continue;
        }
        match what {
            crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                if wait.holds_for(*v) {
                    LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                    return Some(true);
                }
            }
            _ => unsure = true,
        }
    }
    if !unsure {
        return Some(false);
    }
    None
}

/// The number of the flight in the air whose bottom-of-pipe write meets
/// `wait` ([`late_met_known`]), for `two_queues`: the part behind the wait
/// goes to the card behind that flight, on the one queue; on a queue of its
/// own it would have to wait for it. `None`: memory meets it now, the
/// flight is being landed (the card has run it), or no flight's write does.
pub(crate) fn late_met_by(wait: &crate::list::ValueWait) -> Option<u64> {
    if !late() || wait.met() {
        return None;
    }
    let (address, bytes) = wait.place();
    let line = line();
    let mut flight = None;
    for item in &line.line {
        match item {
            Late::Run(f) => flight = Some(f.number),
            Late::Write(at, crate::queue::Written::Value(v), n) if *at == address && *n >= bytes && wait.holds_for(*v) => {
                return flight;
            }
            _ => {}
        }
    }
    None
}

/// Tiles were mapped on `queue`: counted for `two_queues` if it is the
/// host's direct queue.
pub(crate) fn tiles_mapped_on(queue: &ID3D12CommandQueue) {
    if two_queues::on() && host().is_some_and(|h| h.queue.as_raw() == queue.as_raw()) {
        two_queues::tiles_mapped();
    }
}

/// Settles the flights in the air, if any ([`Host::settle`]), for reason
/// `why` (one of the `WHY_` places). Not from inside a submission.
pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    let Some(host) = host() else {
        return;
    };
    if relay() && settle_unlocked() {
        let want = {
            let _held = host.hold(hold_kind(why));
            let line = line();
            put_in_line(line.landed_total, line.landing_n, line.line.len())
        };
        // Not the holder of the lock: the clocks of its work and its waits
        // for the card are not ours to stop.
        relay_wait_as(why, false, |line| line.landed_total >= want);
        return;
    }
    let mut submitted = host.hold(hold_kind(why));
    host.settle(&mut submitted, why);
}

/// Number of host GPU flights that have landed so far.
pub(crate) fn finished_flights() -> u64 {
    FINISHED.load(Ordering::Acquire)
}
/// [`settle_now`] at a present, and for a fence the title blocks on.
pub(crate) fn settle_for_present() {
    settle_now(WHY_SYNC);
}
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

/// Resets the host lists of settled flights and keeps them for reuse, as
/// a queue does for the lists it ran (`crate::list::recycle`).
fn land() {
    let landed: Vec<_> = {
        let mut line = line();
        let n = line.landed.len().saturating_sub(bury_lag() as usize);
        line.landed.drain(..n).collect()
    };
    for (lists, order) in landed {
        crate::list::recycle(lists, &order);
    }
}

/// The thread that settles the flights once the card has run them all
/// ([`late`]): without it a bottom-of-pipe write would reach the title only
/// at the next call that settles, and a title thread that polls such a
/// value while the submitting thread waits for that thread would never
/// see it.
fn late_helper() {
    crate::cores::keep_on_fast_cores("victory-late-wait");
    // VICTORY_CORE_SPLIT=2: the last core.
    crate::cores::place_split("victory-late-wait", 2);
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        tracing::warn!(id = "E-GPU-HOST-EVENT-THREAD-SETTLES-SUBMISSIONS", "no event for the thread that settles submissions sent ahead");
        return;
    };
    loop {
        let target = {
            let mut line = line();
            loop {
                if line.poke {
                    line.poke = false;
                    break None;
                }
                // (With the relay the flights are another thread's.)
                if !relay() && !line.line.is_empty() && !line.settling {
                    break Some(line.target);
                }
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(target) = target else {
            let mut helping = crate::timeline::span("helper: landed lists reset and given back");
            land();
            helping.next("helper: looking at what queues hold");
            crate::queue::release_held(false);
            continue;
        };
        // The card first, without the submission lock: the submitting
        // thread prepares and sends meanwhile.
        // SAFETY: our fence and event.
        unsafe {
            if host.fence.SetEventOnCompletion(target, event).is_ok() {
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                let _phase = crate::freeze::enter("waiting for the card: the relay's wait for a submission");
                WaitForSingleObject(event, INFINITE);
            }
        }
        {
            let mut submitted = host.hold(HOLD_CARD_DONE);
            // Something newer went up meanwhile: the card is waited for
            // again, the submitting thread is not held up for it.
            if line().target != target {
                continue;
            }
            host.settle(&mut submitted, WHY_CARD_DONE);
        }
        land();
        crate::queue::release_held(false);
    }
}

/// Starts the threads of [`late`], once: the one that settles flights when
/// the card has run them and looks at what queues hold, and with [`relay`]
/// the one that lands flights.
fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, id = "E-GPU-HOST-THREAD-SETTLE-SUBMISSIONS-SENT", "no thread to settle submissions sent ahead: they are settled by the calls that follow");
        }
        tracing::info!(
            most = late_most(),
            writes = late_writes(),
            "submissions are sent to the card without a wait for each (VICTORY_LATE_WAIT=1)"
        );
        if relay() {
            // Without it nothing would ever land.
            if let Err(e) = std::thread::Builder::new().name("victory-relay".into()).spawn(relay_worker) {
                fail(format_args!("no thread to land submissions sent ahead (VICTORY_RELAY=1): {e}"));
            }
            tracing::info!(
                exact = relay_exact(),
                "what shaders wrote is copied back by a thread of its own, beside the submitting thread (VICTORY_RELAY=1)"
            );
        }
    });
}

/// With [`relay`]: waits until `done` says so of the line, looked at each
/// time flights have landed. Counted as a settle for `why`, and its time
/// as waiting for the card. The caller may hold the submission lock: the
/// thread that lands flights never takes it.
fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) {
    relay_wait_as(why, true, done);
}

/// [`relay_wait`] by a thread that does (`holder`) or does not hold the
/// submission lock: only the holder's work and card-wait clocks
/// ([`WORKING`], [`CARD_CLOCK_US`]) are about that thread.
fn relay_wait_as(why: usize, holder: bool, done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    // only for the two reasons the split is about, and only when asked for:
    // looked at while the line is still held, so the flights counted and the
    // fence read are the ones this wait is about.
    let split = (why == WHY_READ || why == WHY_STALE) && wait_split();
    let (flights, ran) = if split {
        let flights = line.line.iter().filter(|l| matches!(l, Late::Run(_))).count() as u64;
        // SAFETY: a plain query of our own fence.
        let ran = host().is_some_and(|h| unsafe { h.fence.GetCompletedValue() } >= line.target);
        (flights, ran)
    } else {
        (0, false)
    };
    let was_working = holder && working(false);
    let waiting = std::time::Instant::now();
    let _waiting = crate::timeline::span(match why {
        WHY_SYNC => "waiting for landings: everything (a present, the sweep)",
        WHY_VALUE => "waiting for landings: a memory value",
        WHY_STALE => "waiting for landings: title memory changed under shader writes",
        WHY_READ => "waiting for landings: title memory read",
        WHY_MOST => "waiting for landings: lists in the air",
        WHY_FENCE => "waiting for landings: a blocking fence wait",
        _ => "waiting for landings: another reason",
    });
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    // Told by a landing that is not over (`VICTORY_LAND_EARLY`).
    if LAND_EARLY_OUT.load(Ordering::Relaxed) {
        LAND_EARLY[1].fetch_add(1, Ordering::Relaxed);
        LAND_EARLY[3].fetch_add(1, Ordering::Relaxed);
    }
    drop(line);
    if holder {
        stood(waiting);
        working(was_working);
    }
    let us = waiting.elapsed().as_micros() as u64;
    if holder {
        HELD_WAITING.with(|w| w.set(w.get() + us));
    }
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    if split {
        let at = if ran { 0 } else { 2 };
        WAIT_SPLIT[at].fetch_add(1, Ordering::Relaxed);
        WAIT_SPLIT[at + 1].fetch_add(us, Ordering::Relaxed);
        WAIT_SPLIT[4].fetch_add(flights, Ordering::Relaxed);
    }
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
    #[cfg(feature = "ab")]
    {
        blamed(why, us);
        #[cfg(not(feature = "diagnostics"))]
        {
            // (an `ab` build without the diagnostics' lines: every 5 s, per 5 s)
            static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 5 {
                *last = None;
                drop(last);
                log_blame(1.0);
            }
        }
    }
}

/// What the thread that lands flights fetches card copies' pieces with
/// ([`relay`]): a list, a fence and an event of its own (the host's are
/// behind the submission lock), and the memory the pieces come down to.
struct RelayFetch {
    list: Prelude,
    /// With [`relay_copy`]: the card's copy queue, which `list` is for.
    queue: Option<ID3D12CommandQueue>,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The last value signalled on `fence`.
    sent: u64,
    /// Buffer, mapping, bytes.
    buffer: Option<(ID3D12Resource, usize, u64)>,
    /// Pieces caught while a later flight was writing them.
    suspects: torn::Suspects,
    /// What earlier fetches brought of flights not landed yet.
    had: crate::land::Had,
    /// With [`stall::on`]: stamps around the fetch, for `queue` (or the
    /// drawing queue without it). Made the first time the switch is on;
    /// `Some(None)` when the queue has none.
    stall: Option<Option<stall::Stamps>>,
}

/// The relay fetch's fence, and the last value signalled on it, for the
/// freeze catcher (`crate::freeze`), which reads both from a thread of its
/// own: a fence's completed value is read without waiting.
static RELAY_FENCE: OnceLock<FenceRef> = OnceLock::new();
static RELAY_SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A fence that more than one thread may read.
struct FenceRef(ID3D12Fence);
// SAFETY: D3D12 fences are free-threaded; only `GetCompletedValue` is called.
unsafe impl Send for FenceRef {}
// SAFETY: as above.
unsafe impl Sync for FenceRef {}

/// The thread that lands flights ([`relay`]): as soon as the card has run
/// the first flights of the line it takes them, with what follows them,
/// and does what they left to do ([`Host::relay_land`]); else it waits for
/// the card, or for a flight. It takes neither the submission lock nor
/// anything a caller of [`Host::settle`] may hold: resetting the landed
/// lists and looking at what queues hold are left to [`late_helper`].
fn relay_worker() {
    crate::cores::keep_on_fast_cores("victory-relay");
    crate::placement::place_relay("victory-relay");
    // VICTORY_CORE_SPLIT=2: the last core.
    crate::cores::place_split("victory-relay", 2);
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead (VICTORY_RELAY=1)"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let fences: Vec<Option<u64>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some(flight.fence),
                        _ => None,
                    })
                    .collect();
                // SAFETY: a plain query.
                let completed = unsafe { host.fence.GetCompletedValue() };
                let n = landable(&fences, completed);
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fences[0].unwrap_or(0));
                }
                line.settling = true;
                line.landing_n = n;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                if card_steps::stage() > 0 {
                    line.landing = card_steps::writers(&items);
                }
                break Ok(items);
            }
        };
        match next {
            Ok(items) => host.relay_land(items, &mut fetch),
            Err(target) => {
                let waiting = std::time::Instant::now();
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                // SAFETY: the host's fence and this thread's event.
                let waited = unsafe {
                    host.fence.SetEventOnCompletion(target, event).map(|()| {
                        WaitForSingleObject(event, INFINITE);
                    })
                };
                if waited.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// [`relay`]: what shaders wrote to the declared ranges `back` of copies
/// in the PC's memory goes into title memory. As [`hand_back`], each byte
/// once, the pieces that differ found on several threads; but the merge is
/// `Shadow::relay_merge`, which does not write the copy, and the ranges
/// are not done with here (each flight's are, afterwards). In two steps:
/// what is to be looked through and what of it differs ([`RelayBack::look`],
/// which needs nothing that the fetch from the card's memory brings), and
/// the merge.
struct RelayBack {
    work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    found: Option<Vec<Vec<(usize, usize)>>>,
}

fn relay_hand_back(back: &[Declared]) -> RelayBack {
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    RelayBack { work, found: None }
}

impl RelayBack {
    /// Looks the ranges through, once; its time counts as `stat`.
    fn look(&mut self, stat: usize) {
        if self.work.is_empty() || self.found.is_some() {
            return;
        }
        let scanning = std::time::Instant::now();
        // Looked through without a lock: a piece that changes meanwhile (a
        // later flight writing, the title's bytes going in) is found now or
        // by that flight's landing, and the merge looks again under the
        // lock.
        self.found = Some(crate::shadow::find_all(&self.work));
        crate::land::spent(stat, scanning);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    }

    /// What differs goes into title memory.
    fn merge(mut self) {
        use crate::land;
        self.look(land::stat::SCAN);
        let Some(found) = self.found else {
            return;
        };
        let merging = std::time::Instant::now();
        let mut written: Vec<u64> = Vec::new();
        if land::on() {
            // Pieces in the same block of title memory in one job, in order.
            let pieces: Vec<(usize, usize, usize)> =
                found.iter().enumerate().flat_map(|(i, found)| found.iter().map(move |&(at, n)| (i, at, n))).collect();
            let start = |i: usize| self.work[i].0.span().0 as usize;
            let mut order: Vec<usize> = (0..pieces.len()).collect();
            order.sort_by_key(|&p| (start(pieces[p].0) + pieces[p].1) / crate::land::BLOCK);
            let cut: Vec<(usize, usize)> = order.iter().map(|&p| (start(pieces[p].0) + pieces[p].1, pieces[p].2)).collect();
            let jobs = land::jobs(&cut);
            let put: Vec<std::sync::atomic::AtomicU64> = self.work.iter().map(|_| Default::default()).collect();
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                let mut notes = land::Notes::default();
                for &p in &order[jobs[j].clone()] {
                    let (i, at, n) = pieces[p];
                    put[i].fetch_add(self.work[i].0.land_back(at, n, &mut notes), Ordering::Relaxed);
                }
                notes.flush();
                land::spent(land::stat::BACK_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written.extend(put.iter().map(|p| p.load(Ordering::Relaxed)));
        } else {
            let (mut now, mut title) = (Vec::new(), Vec::new());
            for ((shadow, ..), found) in self.work.iter().zip(found) {
                let merge = |(at, n)| shadow.relay_merge(at, n, &mut now, &mut title) as u64;
                written.push(found.into_iter().map(merge).sum());
            }
        }
        land::spent(land::stat::BACK, merging);
        for ((_, from, to), written) in self.work.iter().zip(written) {
            COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written as usize);
            let _ = (from, to);
        }
    }
}

pub(crate) mod aside;
pub(crate) mod awake;
#[cfg(feature = "ab")]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) mod burn;
pub(crate) mod card_steps;
mod gather;
mod beside;
mod group_pass;
mod stale_beside;
mod ask_line;
mod watch_lazy;
mod fills_early;
mod sweep_worker;
#[cfg(feature = "diagnostics")]
pub(crate) mod indirects;
#[cfg(feature = "diagnostics")]
mod indirect_trace;
mod font;
mod fps;
mod lean;
mod menu;
mod panel;
mod paged;
#[cfg(test)]
use paged::called;
use paged::{COMPUTE_PAGED, HOST_PAGED, enqueue_resident, paged_before, resident_async, resident_line};
mod place;
pub(crate) mod prep;
pub(crate) mod allocators;
pub(crate) mod rec;
pub(crate) mod front_ahead;
mod refresh;
mod resident;
pub(crate) use resident::{mapped, mapped_listed, not_resident, not_resident_listed, resident, resident_for_slots_only, resident_listed, waits_off_path};
use resident::{RESIDENT, uav_made_by, wait_resident, waits_line};
#[cfg(feature = "diagnostics")]
use resident::made_by;
mod present;
mod screen;
mod send;

/// With `VICTORY_FIRST_SEND_AHEAD=1`: makes the memory of the first world
/// send while the title loads (see `send::ahead`).
pub(crate) fn send_ahead() {
    send::ahead();
}
mod summary;
mod plan_once;
mod upq;
mod mips_queue;
mod pieces_queue;
pub(crate) use upq::copies_arrive_fenced;
#[cfg(feature = "diagnostics")]
pub(crate) use refresh::refresh_frame;
use refresh::{Batch, ahead_of_writes, refresh_front, wide_fills, wide_textures};
#[cfg(feature = "diagnostics")]
use refresh::{FLUSHES, rstat};
mod placed_wait;
mod send_thread;
pub(crate) mod sets;
pub(crate) mod stall;
pub(crate) use send::{goes_as_words, own as send_own, words_under};
#[cfg(feature = "diagnostics")]
pub(crate) mod spans;
mod torn;
#[cfg(feature = "diagnostics")]
mod traffic;
pub(crate) mod async_compute;
pub(crate) mod two_queues;
pub(crate) mod upcheck;
pub(crate) mod stamps;
#[cfg(feature = "diagnostics")]
mod card_time;
#[cfg(feature = "diagnostics")]
pub(crate) mod card_split;
mod card_join;
mod inplace_notes;
mod late_line;
mod marks_plan;

/// The stats lines of the stack's switches (R2, store marks, async compute), for the release frame-rate line.
/// A diagnostics build writes them from `Meter` instead.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn switch_lines(frames: f64) {
    crate::native_r2::log(frames);
    crate::table_fill::log(frames);
    crate::copyback::log(frames);
    crate::video_planes::log(frames);
    crate::capacities::log();
    crate::title_tables::log(frames);
    if let Some(line) = crate::marks::line(frames) {
        tracing::info!(target: "victory_gpu::frames", "{line}");
    }
    if let Some(line) = crate::marks::census_line(frames) {
        tracing::info!(target: "victory_gpu::frames", "{line}");
    }
    async_compute::line(frames);
    crate::port_cbv::inplace_log(frames);
}
use late_line::late_line;
pub(crate) mod hot;
mod late_poke;
use card_join::{CARD_COMPARE_RUNS, CARD_DISPATCHES, card_passes, pass_join};
use marks_plan::{Unmarked, unmarked_writes};
#[cfg(feature = "diagnostics")]
pub(crate) use stamps::{timeline_ready, timeline_restart, timeline_stamps};

#[cfg(test)]
mod late_tests;

/// Whether a title buffer copy that continues the one recorded before it
/// in its list becomes one step with it (`VICTORY_JOIN_COPIES=1`; off by
/// default).
///
/// Each copy is done at submission through the kernel, which reports a
/// page that is not there instead of faulting (`copy_mapped`), tells the
/// write watch and the guards, and ends the refreshes gathered so far: a
/// call into the kernel for some 480 bytes, 14,042 times a frame in run 86
/// (6.8 MB; "moves 19 ms" with the refreshes' own reads). How many of them
/// continue the one before is counted either way and said on its own line
/// with the frame rate; the switch is worth that many kernel calls.
///
/// Joined, the same bytes move: [`continues`] joins only copies whose
/// ranges, taken together, do not overlap, and nothing is recorded between
/// two steps that follow each other. What differs: a page that is not
/// mapped now fails the joined copy as a whole (it then goes page by page,
/// zeros for what cannot be read, as a single copy does), where before
/// only the copy that held it did.
fn join_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOIN_COPIES").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line: title buffer copies recorded, and those
/// that continue the one before ([`join_copies`]).
static COPIES_JOINED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether the copy `next` (destination, source, bytes) goes on exactly
/// where `last` ended, source and destination both, and the two as one do
/// not overlap (source over destination): then one copy of both moves the
/// bytes the two would move in turn.
fn continues(last: (usize, usize, usize), next: (usize, usize, usize)) -> bool {
    let ((d, s, n), (dst, src, len)) = (last, next);
    let Some(all) = n.checked_add(len) else {
        return false;
    };
    d.checked_add(n) == Some(dst)
        && s.checked_add(n) == Some(src)
        && (d.checked_add(all).is_some_and(|end| end <= s) || s.checked_add(all).is_some_and(|end| end <= d))
}

/// See [`HostList::defer_gpu_write`].
fn declare_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_DECLARE_ONCE").map_or(true, |v| v != "0"))
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    let mut back: Vec<Declared> = Vec::new();
    // Where each copy is in it, and the ranges seen: dispatches declare the
    // same ranges thousands of times a frame.
    let mut places: ByCopy<usize> = ByCopy::default();
    let mut seen = std::collections::HashSet::<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>::default();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                if !seen.insert((key, *address, *len)) {
                    continue;
                }
                let i = *places.entry(key).or_insert_with(|| {
                    back.push((shadow.clone(), Vec::new()));
                    back.len() - 1
                });
                back[i].1.push((*address, *address + *len));
            }
        }
    }
    back
}

/// The walls trace (`VICTORY_WALLS_TRACE=1` or `2`; off by default): log
/// lines that say what the title's CPU was given while it decided whether
/// the camera is in a room. The values of the small read-backs
/// ([`read_backs`]), the frame's main pass by scissor rectangle with its
/// culling dispatches (`draw.rs`, `walls_census`), the shader-written
/// buffers merged into title memory (`shadow.rs`, `walls_merged`), host
/// copies found stale after their refresh (`shadow.rs`; only with
/// `VICTORY_REFRESH_CHECK=1` as well: it costs about 100 ms a frame), and, in the
/// runtime, the read requests that fail (with 2: every request).
pub(crate) fn walls_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WALLS_TRACE").is_some_and(|v| v == "1" || v == "2"))
}

/// After `list` has run: the texels its read-backs copied into host
/// buffers of ours go to the title's memory (`HostList::defer_read_back`).
///
/// A submission that is waited for did this itself. One sent ahead
/// ([`late`]) did not, at any stage: the flights' lists were settled
/// without it, so the title read a buffer nobody wrote, as before read-backs
/// were made (the exposure metering's two small float targets, every frame).
fn read_backs(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    if crate::indirect::trace::enabled() && let Some(host) = host() {
        list.deferred().indirect_trace.land(&host.fence);
    }
    // Textures shaders wrote that the title reads on the CPU
    // ([`crate::texback`]).
    for back in &list.deferred().texture_backs {
        crate::texback::land(back);
    }
    for (buffer, at, [row, rows, pitch]) in &list.deferred().backs {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours, written by the list that has
        // run; the title's destination holds every row (checked when the
        // copy was recorded).
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                let from = data.cast::<u8>().cast_const();
                for line in 0..*rows {
                    std::ptr::copy_nonoverlapping(from.add(line * row.next_multiple_of(256)), (*at as *mut u8).add(line * pitch), *row);
                }
                // The walls trace: what the title is handed (one row of at
                // most 24 values: its 5x1 and 1x1 float targets).
                if walls_trace() && *rows == 1 && *row <= 96 {
                    let mut values = [0f32; 24];
                    std::ptr::copy_nonoverlapping(from, values.as_mut_ptr().cast::<u8>(), *row & !3);
                    tracing::info!(
                        frame = crate::frame::current(),
                        to = format_args!("{:#x}", *at),
                        bytes = *row,
                        values = ?&values[..*row / 4],
                        "walls trace: a read-back lands in title memory"
                    );
                }
                buffer.Unmap(0, None);
            }
        }
    }
}

/// After the card ran what declared `back`: what shaders wrote there goes
/// into title memory, and the ranges are done with.
fn hand_back(back: &[Declared]) {
    if crate::shadow::wide_back() {
        // Every range first (the pieces that differ, found on several
        // threads), then the merges, in order, as below.
        let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
        for (shadow, declared) in back {
            if shadow.carded() {
                continue;
            }
            let mut sorted = declared.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
        }
        #[cfg(feature = "diagnostics")]
        let scanning = std::time::Instant::now();
        let found = crate::shadow::find_all(&work);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
        for ((shadow, from, to), found) in work.iter().zip(found) {
            let written = shadow.copy_back_with(*from, to - from, Some(found));
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written);
        }
        for (shadow, declared) in back {
            shadow.copy_back_done(declared);
        }
        return;
    }
    for (shadow, declared) in back {
        if shadow.carded() {
            // Done before (`Host::card_back`).
            shadow.copy_back_done(declared);
            continue;
        }
        // Each byte compared once: the world declares dozens of views
        // of its 174 MB heap that overlap almost entirely, and comparing
        // every one whole was gigabytes a frame (0.3-0.5 s) for the few
        // MB shaders wrote. Only ranges that overlap or touch are
        // joined: what lies between two was not given to shaders (the
        // snapshot does not hold it).
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        for (from, to) in spans {
            let written = shadow.copy_back(from, to - from);
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
        }
        shadow.copy_back_done(declared);
    }
}

impl Host {
    /// Whether the host runs mesh shaders at shader model 6.6 (translated
    /// mesh shaders need both); logged once.
    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            // SAFETY: each query writes its own structure of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS7,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
                    && self
                        .device
                        .CheckFeatureSupport(
                            D3D12_FEATURE_SHADER_MODEL,
                            (&raw mut model).cast(),
                            size_of_val(&model) as u32,
                        )
                        .is_ok()
            };
            let mesh = ok
                && options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
                && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
            tracing::info!(mesh, "host mesh shader support");
            mesh
        })
    }

    /// Whether the host GPU supports the depth bounds test; logged once.
    pub(crate) fn depth_bounds(&self) -> bool {
        static BOUNDS: OnceLock<bool> = OnceLock::new();
        *BOUNDS.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS2,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.DepthBoundsTestSupported.as_bool();
            tracing::info!(supported, "host depth bounds support");
            supported
        })
    }

    /// A new list, open for recording.
    /// [`Host::new_list`] with its prelude made too: for lists made ahead,
    /// off the submitting thread, which would otherwise make the prelude
    /// when the list is sent.
    pub(crate) fn new_list_ready(&self) -> windows::core::Result<HostList> {
        self.new_list_ready_of(two_queues::Engine::Direct)
    }

    /// [`Host::new_list_ready`] of the type `engine` runs.
    pub(crate) fn new_list_ready_of(&self, engine: two_queues::Engine) -> windows::core::Result<HostList> {
        let list = self.new_list_of(engine)?;
        let pool = prelude_pool_of(engine);
        let spare = lock(pool).len();
        if spare < PRELUDES_KEPT / 4
            && let Some(prelude) = self.make_state_prelude(engine)
        {
            lock(pool).push(prelude);
        }
        Ok(list)
    }

    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        self.new_list_of(two_queues::Engine::Direct)
    }

    /// A new list of the type `engine` runs ([`HostList::engine`]).
    pub(crate) fn new_list_of(&self, engine: two_queues::Engine) -> windows::core::Result<HostList> {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list(engine);
        // A new list is open and empty: its first stamp (`card_time`).
        #[cfg(feature = "diagnostics")]
        if let Ok(list) = &list {
            list.stamp_start(true);
        }
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        // (May shrink while a list is made, on another thread's account:
        // added as it is, the sum is what counts.)
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    /// A list for a prelude of the type `engine` runs.
    fn make_state_prelude(&self, engine: two_queues::Engine) -> Option<StatePrelude> {
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        match allocators::Pooled::new(&self.device, list_type(engine)) {
            Ok(prelude) => Some(std::sync::Arc::new(prelude)),
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-LIST-PRELUDE", "no host list for a prelude");
                None
            }
        }
    }

    /// An allocator and a closed list of its own.
    fn make_prelude(&self) -> Option<Prelude> {
        self.make_prelude_of(two_queues::Engine::Direct)
    }

    /// [`Host::make_prelude`] of the type `engine` runs.
    fn make_prelude_of(&self, engine: two_queues::Engine) -> Option<Prelude> {
        let kind = list_type(engine);
        // SAFETY: plain object creation.
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind)?;
                let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None)?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        match made {
            Ok(prelude) => Some(prelude),
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-LIST-PRELUDE", "no host list for a prelude");
                None
            }
        }
    }

    fn make_list(&self, engine: two_queues::Engine) -> windows::core::Result<HostList> {
        let kind = list_type(engine);
        {
            let pooled = allocators::Pooled::new(&self.device, kind)?;
            let prelude = Mutex::new(if lazy_prelude() { None } else { self.make_state_prelude(engine) });
            #[cfg(feature = "diagnostics")]
            let notes = std::sync::Arc::<Mutex<Vec<Note>>>::default();
            let pipelines = std::sync::Arc::<Mutex<std::collections::BTreeSet<String>>>::default();
            #[cfg(feature = "diagnostics")]
            let indirects = indirects::Shared::default();
            if dred_on() || dred_light() {
                static NUMBER: AtomicU32 = AtomicU32::new(0);
                let number = NUMBER.fetch_add(1, Ordering::Relaxed);
                name(pooled.list(), || format!("victory host list {number}"));
                #[cfg(feature = "diagnostics")]
                {
                    let mut all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                    if number.is_multiple_of(256) {
                        all.retain(|_, l| l.0.strong_count() > 0);
                    }
                    all.insert(
                        number,
                        (
                            std::sync::Arc::downgrade(&notes),
                            std::sync::Arc::downgrade(&pipelines),
                            std::sync::Arc::downgrade(&indirects),
                        ),
                    );
                }
            }
            Ok(HostList {
                engine,
                list: rec::Rec::new(pooled),
                handoff: Mutex::new(None),
                deferred: Default::default(),
                scratch: Default::default(),
                states: Default::default(),
                twins: Default::default(),
                prelude,
                pipelines,
                #[cfg(feature = "diagnostics")]
                indirects,
                budget: Default::default(),
                card_budget: OnceLock::new(),
                indirect_args: Mutex::default(),
                batch_args: Mutex::default(),
                arena_state: Mutex::default(),
                card_fill: Mutex::default(),
                coming: Mutex::default(),
                epoch: std::sync::atomic::AtomicU64::new(next_epoch()),
                bound_seen: [const { std::sync::atomic::AtomicUsize::new(0) }; 8],
                heap_seen: std::sync::atomic::AtomicUsize::new(0),
                use_seen: [const { std::sync::atomic::AtomicUsize::new(0) }; 4],
                twins_writing: std::sync::atomic::AtomicBool::new(false),
                title_calls: std::sync::atomic::AtomicU64::new(0),
                indirect_run: Default::default(),
                holding: std::sync::atomic::AtomicBool::new(false),
                upscale: std::sync::atomic::AtomicU64::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                left_open: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
                _alive: Counted::new(),
                #[cfg(feature = "diagnostics")]
                notes,
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                resolved: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "diagnostics")]
                list_stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                list_stamped: std::sync::atomic::AtomicU8::new(0),
                #[cfg(feature = "diagnostics")]
                marked: std::sync::atomic::AtomicBool::new(false),
            })
        }
    }

    /// The card's clock ([`CARD_CLOCK_US`]), made at the first send.
    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                // SAFETY: a plain fence on our device.
                let fence = unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
                Some(CardClock {
                    fence,
                    state: Mutex::new((0, None)),
                    sent: std::sync::Condvar::new(),
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("victory-card-clock".into()).spawn(move || card_clock_watch(clock)) {
                tracing::warn!(error = %e, id = "E-GPU-HOST-THREAD-CARD-S-CLOCK", "no thread for the card's clock: the frame line's idle times stay 0");
            }
        });
        Some(clock)
    }

    /// Lists of ours just went to the queue: the clock's signal goes
    /// behind them, and an idle stretch of the card, if one was under way,
    /// ends here ([`CARD_CLOCK_US`]).
    fn card_sent(&self) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        // SAFETY: our queue and the clock's fence.
        let _ = unsafe { self.queue.Signal(&clock.fence, state.0) };
        if let Some((since, worked_then)) = state.1.take() {
            CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
            CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
        }
        drop(state);
        clock.sent.notify_one();
    }

    /// Whether the host has what copies in the card's memory need (three
    /// lists and the compare); made at the first ask. A copy goes to the
    /// card's memory only if it has.
    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                CARD_DIFFERS.1.store(work.differs.2, Ordering::Release);
                CARD_DIFFERS.0.store(work.differs.1, Ordering::Release);
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-COPIES-CARD-S", "no host copies in the card's memory: the compare could not be made");
                false
            }
        })
    }

    fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let make_pipeline = |joined: bool| -> windows::core::Result<(ID3D12RootSignature, ID3D12PipelineState)> {
            // (With the store marks, the joined compare also reads and clears them.)
            let marked;
            let source: &str = if joined && crate::marks::loaded() {
                marked = card_join::compare_runs_marked(crate::marks::check());
                &marked
            } else if joined {
                CARD_COMPARE_RUNS
            } else {
                CARD_COMPARE
            };
            let mut code: Option<ID3DBlob> = None;
            // SAFETY: source and names are valid for the call; the out
            // pointer owns the compiled blob until pipeline creation ends.
            unsafe {
                D3DCompile(
                    source.as_ptr().cast(), source.len(), windows::core::s!("card compare"),
                    None, None, windows::core::s!("main"), windows::core::s!("cs_5_1"),
                    0, 0, &mut code, None,
                )?;
            }
            let code = code.ok_or_else(windows::core::Error::empty)?;
            // SAFETY: bytes belong to the compiled blob and remain live
            // until CreateComputePipelineState returns.
            unsafe {
                let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
                let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes)?;
                let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })?;
                #[cfg(feature = "diagnostics")]
                name(&pso, || crate::replay::play::COMPARE.into());
                Ok((root, pso))
            }
        };
        let primary_joined = pass_join();
        let (root, pso) = make_pipeline(primary_joined)?;
        #[cfg(feature = "ab")]
        let alternate = if crate::ab::bit("VICTORY_CARD_PASS_JOIN").is_some() {
            Some(make_pipeline(!primary_joined)?)
        } else {
            None
        };
        #[cfg(not(feature = "ab"))]
        let alternate = None;
        let list = || self.make_prelude().ok_or_else(windows::core::Error::empty);
        // A megabyte of results: 262,144 pieces, 16 GB of declared ranges
        // in one submission.
        const RESULTS: u64 = 1 << 20;
        let (differs, data) = self.shared_buffer(RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                check_compute: Vec::new(),
                fetch: list()?,
                root,
                pso,
                alternate,
                primary_joined,
                differs: (differs, data as usize, RESULTS),
                fetched: None,
                taken: 0,
                out: 0,
                live: Default::default(),
                plans: 0,
        })
    }

    /// Before a submission's lists run, for copies in the card's memory
    /// ([`crate::shadow::cards`]; `taken`: what changed, taken already by the
    /// submitting thread, [`send_thread::card_behind`]): what changed on their CPU side since
    /// the last submission goes to their card side (a list of ours, run
    /// now; the submission's lists follow it on the queue), and the ranges
    /// this submission's shaders may write get a compare to run after its
    /// lists. `None` if there is nothing to do.
    ///
    /// `flown`: the submission is sent ahead with [`relay`]. Its compare
    /// then stores the hashes it makes (see [`flagged_pieces`] and
    /// `relay`).
    /// `picked`: ranges that may be written too, and ranges to look at
    /// (`crate::picked`).
    ///
    /// `compute`: the submission has compute lists (`VICTORY_ASYNC_COMPUTE`),
    /// which wait for the list that sends; `tail`: its last list is one, and
    /// the compare behind it is a compute list too, run on the compute queue.
    // Keep the two submission paths' state and ownership explicit.
    #[allow(clippy::too_many_arguments)]
    fn card_before(
        &self,
        declared: &[Declared],
        unmarked: &Unmarked,
        picked: &crate::picked::Ranges,
        flown: bool,
        compute: bool,
        tail: bool,
        taken: Option<CardTaken>,
        later: &mut send_thread::Later,
    ) -> Option<CardPlan> {
        use std::sync::Arc;
        if !crate::shadow::cards() {
            return None;
        }
        // The ranges this submission's shaders may write, per copy.
        let declared: Vec<Declared> = declared.iter().filter(|(shadow, _)| shadow.carded()).cloned().collect();
        let declared = if crate::picked::lands() { crate::picked::with(declared, &picked.written) } else { declared };
        // (Of a copy with a declared range here, that says it.)
        let looked: Vec<&crate::picked::Range> =
            picked.looked.iter().filter(|l| !declared.iter().any(|(s, _)| Arc::ptr_eq(s, &l.0))).collect();
        // With the relay: the order of the queue is held from here until
        // what is taken is on the queue, and the taking is numbered.
        let (order, (sent_as, mut dirty)) = match taken {
            Some(taken) => (None, taken),
            None => {
                let mut order = relay().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
                let taken = card_taken(order.as_deref_mut());
                (order, taken)
            }
        };
        let clock = std::time::Instant::now();
        if declared.is_empty() && dirty.is_empty() && looked.is_empty() {
            return None;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        absorb_returned(work);
        // The hash and compare within this submission must use the same
        // root layout, even when the diagnostics A/B phase changes at Present.
        let card_joined = pass_join();
        // With the store marks (`crate::marks`): the compare reads what the marks say of the
        // pieces only marked programs declared. Not with a compute queue's compare, nor with
        // `VICTORY_FETCH_CHECK` (which reads the hashes the compare gives of pieces it did not
        // read), nor without the compare's joined shader.
        let marks_at = (card_joined && crate::marks::loaded()).then(|| match crate::marks::address() {
            // SAFETY: a live buffer. (Without the marks' buffer the root view is a dummy.)
            0 => unsafe { work.differs.0.GetGPUVirtualAddress() },
            at => at,
        });
        let marking = card_joined
            && !compute
            && !tail
            && !torn::on()
            // (Lists of the compute queue, or of another queue, run beside the lists this compare
            // follows: their marks could be read and cleared while they are set.)
            && !async_compute::on()
            && !two_queues::on()
            && (crate::marks::using() || crate::marks::check())
            && crate::marks::address() != 0;
        let full_of = if marking { marks_plan::merged(unmarked, picked) } else { ByCopy::default() };
        // With the marks' census: the reasons of the pieces read whole, by copy.
        let census = crate::marks::census();
        let mut whys: ByCopy<marks_plan::Whys> = ByCopy::default();
        // A copy whose shader writes are declared for the first time gets
        // its bytes from before, whole.
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for shadow in declared.iter().map(|d| &d.0).chain(looked.iter().map(|l| &l.0)) {
            if shadow.card_make_before(|size| {
                let bytes = crate::shadow::card_hash_bytes(size);
                // With `VICTORY_UAV_POOL`: a piece of a block (`uav_pool`).
                let before = if uav_pool() { self.hash_buffer(bytes)? } else { self.uav_buffer_queued(bytes)? };
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                Some(before)
            }) {
                whole.push(shadow.clone());
                if !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        card_part(CardPart::BytesFromBefore, clock);
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        let mut looks = None;
        let mut up = None;
        // The value of `ld` behind the list that sends, for compute lists.
        let mut sent_ld: Option<u64> = None;
        // The bytes as they are now, whatever later submissions put there.
        let taking = crate::timeline::span("copies in the card's memory: taken");
        let began = std::time::Instant::now();
        if crate::marks::check() {
            for (shadow, ranges) in &dirty {
                for &(a, b) in ranges {
                    crate::marks::ours(shadow, shadow.card_run(a, b));
                }
            }
        }
        let mut own = if send::own() { send::take(self, &dirty) } else { None };
        lean::card_part(lean::CardPart::Take, began);
        if send_thread::placed_behind() {
            send_thread::took();
        }
        // Its memory, once the sends are the send thread's to record.
        let mut own_memory = None;
        taking.end();
        let clock = std::time::Instant::now();
        if !dirty.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.make_prelude()) else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let _recording = crate::timeline::span("copies in the card's memory: the list");
            let (allocator, list) = &sync;
            // The pieces of a copy that are hashed behind its sends
            // (`joins`: those that touch as one).
            let hash_runs = |shadow: &Arc<crate::shadow::Shadow>, ranges: &[(usize, usize)], joins: bool| {
                let runs: Vec<crate::shadow::CardSpan> = if whole.iter().any(|s| Arc::ptr_eq(s, shadow)) {
                    vec![shadow.card_run(0, usize::MAX)]
                } else {
                    // (In order: the next of the same piece, of the
                    // tens of thousands there are, says nothing.)
                    let mut runs: Vec<crate::shadow::CardSpan> = Vec::new();
                    for run in ranges.iter().map(|&(a, b)| shadow.card_run(a, b)) {
                        match runs.last_mut() {
                            Some(last) if joins && (last.first, last.pieces) == (run.first, run.pieces) => last.to = last.to.max(run.to),
                            _ => runs.push(run),
                        }
                    }
                    runs
                };
                // The same pieces in fewer passes (`rehash_runs`).
                let runs = if joins { crate::shadow::joined_piece_runs(runs) } else { runs };
                CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                // (With the marks' check, the hash each piece has after it was sent up is kept
                // too, for a change someone else made not to be taken for a miss.)
                let base = crate::marks::check().then(|| crate::marks::base_of(shadow)).flatten();
                runs.into_iter()
                    .map(|mut run| {
                        if let Some(base) = base {
                            run.mark = (base + run.first) | crate::marks::WHOLE;
                        }
                        (run, 0)
                    })
                    .collect::<Vec<_>>()
            };
            // `VICTORY_SENDS_BEHIND`: recorded and sent by the send thread.
            let aside = later.is_behind() && send_thread::sends_behind() && !compute && !upcheck::on();
            let taken = if aside { own.take() } else { None };
            let recorded = if let Some(own) = taken {
                let recording = std::time::Instant::now();
                if upq::on() {
                    let (memory, used) = own.source();
                    // SAFETY: as the sends below: live buffers, held until the
                    // submission has run.
                    up = unsafe { upq::send(self, &[(memory, 0, memory, used)], |_, _, _| {}) };
                }
                let (sends, memory) = own.apart(up.as_ref().and_then(upq::Slot::bounce).cloned());
                own_memory = Some(memory);
                // (View, hashes, size, spans.)
                type Pass = (u64, u64, u32, Vec<(crate::shadow::CardSpan, u32)>);
                let mut passes: Vec<Pass> = Vec::new();
                for (shadow, ranges) in &dirty {
                    let Some((_, before, _)) = shadow.card_sides() else {
                        continue;
                    };
                    let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                    crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                    crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                    if let Some(before) = before {
                        let runs = hash_runs(shadow, ranges, true);
                        if !runs.is_empty() {
                            // SAFETY: live buffers.
                            let (view, hashes) = unsafe { (shadow.buffer.GetGPUVirtualAddress(), before.GetGPUVirtualAddress()) };
                            passes.push((view, hashes, shadow.card_hash_size() as u32, runs));
                        }
                    }
                }
                let shadows: Vec<Arc<crate::shadow::Shadow>> = dirty.iter().map(|(shadow, _)| shadow.clone()).collect();
                let (root, pso) = work.pipeline(card_joined);
                let (root, pso) = (root.clone(), pso.clone());
                // SAFETY: a live buffer.
                let results = unsafe { work.differs.0.GetGPUVirtualAddress() };
                let wait = up.as_ref().map(upq::Slot::consumer);
                let (allocator, list) = (allocator.clone(), list.clone());
                later.push(move |host| {
                    // SAFETY: the list's last run finished (it came back to
                    // its pool after that); the copies, the memory they come
                    // from and the hashes are held until the submission this
                    // is ahead of has landed.
                    let sent = unsafe {
                        (|| -> windows::core::Result<()> {
                            allocator.Reset()?;
                            list.Reset(&allocator, None)?;
                            let mut probe = stamps::probe(&list);
                            sends.record(host, &list, &shadows, &mut probe);
                            list.SetComputeRootSignature(&root);
                            list.SetPipelineState(&pso);
                            list.SetComputeRootUnorderedAccessView(3, results);
                            if let Some(marks) = marks_at {
                                list.SetComputeRootUnorderedAccessView(4, marks);
                            }
                            for (view, hashes, size, runs) in &passes {
                                list.SetComputeRootShaderResourceView(1, *view);
                                list.SetComputeRootUnorderedAccessView(2, *hashes);
                                card_passes(&list, runs, *size, 0, card_joined);
                            }
                            stamps::mark(&mut probe, &list, crate::flight::P_SEND_HASHES);
                            stamps::finish(probe, &list);
                            list.Close()?;
                            if let Some((fence, value)) = &wait {
                                upq::wait_before(&host.queue, fence, *value);
                            }
                            paged_before(&host.queue, &HOST_PAGED);
                            stamps::sends(&host.queue, &[Some(list.cast()?)]);
                            Ok(())
                        })()
                    };
                    if let Err(e) = sent {
                        fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
                    }
                });
                lean::card_part(lean::CardPart::RecordSync, recording);
                Ok(())
            } else {
            // SAFETY: the list's last run finished (it ran ahead of a
            // submission that was waited for, and came back after that);
            // live buffers, and the ranges lie in them.
            unsafe {
                (|| -> windows::core::Result<()> {
                    let recording = std::time::Instant::now();
                    let clock = std::time::Instant::now();
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    let clock = card_part(CardPart::SendReset, clock);
                    if upcheck::on() {
                        looks = upcheck::record(self, list, &dirty);
                    }
                    // Every copy first, then one barrier call, then every
                    // pass: a wait between each copy and its pass had the
                    // card do them one after the other.
                    let mut sent = Vec::new();
                    let mut transitioned = Vec::new();
                    let mut probe = stamps::probe(list);
                    if let Some(own) = &own {
                        // With `upq`: the submission's own memory (the PC's)
                        // comes whole into a buffer of ours in the card's on
                        // the copy queue; the sends come from there.
                        if looks.is_none() && upq::on() {
                            let (memory, used) = own.source();
                            up = upq::send(self, &[(memory, 0, memory, used)], |_, _, _| {});
                        }
                        let from = up.as_ref().and_then(upq::Slot::bounce);
                        own.record(self, list, &dirty, |shadow| looks.as_ref().is_some_and(|l| l.hold(shadow)), from, &mut probe);
                    }
                    let clock = card_part(CardPart::SendSends, clock);
                    // With `upq`: the PC's bytes come into a buffer of ours
                    // on the copy queue, and this list copies them from
                    // there (the card's memory), after a wait for that.
                    if own.is_none() && looks.is_none() && upq::on() {
                        let sides: Vec<_> = dirty.iter().map(|(shadow, _)| shadow.card_sides()).collect();
                        let mut ranges: Vec<upq::Range<'_>> = Vec::new();
                        for ((shadow, rs), side) in dirty.iter().zip(&sides) {
                            if let Some((Some(staging), _, _)) = side {
                                ranges.extend(rs.iter().map(|&(a, b)| (&shadow.buffer, a as u64, *staging, (b - a) as u64)));
                            }
                        }
                        up = upq::send(self, &ranges, |i, bounce, at| {
                            let (card, offset, _, bytes) = ranges[i];
                            list.CopyBufferRegion(card, offset, bounce, at, bytes);
                        });
                    }
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        if own.is_none() && up.is_none()
                            && let Some(staging) = staging
                        {
                            for &(a, b) in ranges {
                                list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                            }
                        }
                        let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                        crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                        crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                        if own.is_none() && before.is_some() && !ranges.is_empty() {
                            let raw = shadow.buffer.as_raw();
                            if !transitioned.contains(&raw) {
                                transitioned.push(raw);
                                sent.push(transition(
                                    &shadow.buffer,
                                    D3D12_RESOURCE_STATE_COPY_DEST,
                                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                                ));
                            }
                        }
                    }
                    if !sent.is_empty() {
                        list.ResourceBarrier(&sent);
                    }
                    let clock = card_part(CardPart::SendStates, clock);
                    let (root, pso) = work.pipeline(card_joined);
                    list.SetComputeRootSignature(root);
                    list.SetPipelineState(pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    if let Some(marks) = marks_at {
                        list.SetComputeRootUnorderedAccessView(4, marks);
                    }
                    #[cfg(feature = "diagnostics")]
                    let hashing = card_split::begin(list, card_split::PassSite::Hash, true);
                    for (shadow, ranges) in &dirty {
                        let (Some((_, Some(before), _)), size) = (shadow.card_sides(), shadow.card_hash_size()) else {
                            continue;
                        };
                        // No twin (it cost the card the copy's size again,
                        // 399 MB in run 75): `before` holds a 128-bit hash
                        // of each 64 KiB piece. The pieces just sent up are
                        // hashed again, all of them the first time; the
                        // compare after the lists hashes the declared
                        // pieces and flags those whose hash is another.
                        list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        let runs = hash_runs(shadow, ranges, rehash_runs() || own.is_some());
                        card_passes(list, &runs, size as u32, 0, card_joined);
                    }
                    stamps::mark(&mut probe, list, crate::flight::P_SEND_HASHES);
                    stamps::finish(probe, list);
                    #[cfg(feature = "diagnostics")]
                    card_split::end(list, hashing);
                    let clock = card_part(CardPart::SendHashes, clock);
                    list.Close()?;
                    lean::card_part(lean::CardPart::RecordSync, recording);
                    // The previous submission's lists may still be on the way
                    // to the queue on the send thread (`VICTORY_SEND_THREAD`),
                    // and this list must come after them, as it always did:
                    // its bytes are newer than what they were prepared from.
                    // Nothing else puts lists on the host queue between
                    // submissions (the synchronous paths settle first, the
                    // relay's fetch runs after its flight's fence completed).
                    // This waits for the send thread only, and that thread
                    // never takes `QUEUE_ORDER`, so holding it here cannot
                    // deadlock.
                    send_thread::wait_idle();
                    if let Some(slot) = &up {
                        slot.before_consumer(&self.queue);
                    }
                    // With `VICTORY_ASYNC_COMPUTE`: it renews the hashes the
                    // compare of an earlier submission, on the compute queue,
                    // reads and writes, so it comes behind that one.
                    async_compute::before_sends(self, &dirty, &whole);
                    let executing = std::time::Instant::now();
                    // A hash buffer made just now (`VICTORY_RESIDENT_ASYNC`):
                    // the queue waits for its residency first.
                    paged_before(&self.queue, &HOST_PAGED);
                    stamps::sends(&self.queue, &[Some(list.cast()?)]);
                    if compute {
                        sent_ld = async_compute::signal_after(self);
                    }
                    lean::card_part(lean::CardPart::ExecuteSync, executing);
                    card_part(CardPart::SendClose, clock);
                    Ok(())
                })()
            }
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            used.push((false, sync));
        }
        drop(order);
        let clock = card_part(CardPart::ListThatSends, clock);
        if hot::rare() {
            for (shadow, ranges) in &dirty {
                for &(a, b) in ranges {
                    let run = shadow.card_run(a, b);
                    hot::sent(shadow, run.first, run.pieces);
                }
            }
        }
        let mut plan = CardPlan {
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).collect(),
            lists: used,
            sent_as,
            looks,
            sends: own.map(send::Own::memory).or(own_memory),
            up,
            sent_ld,
            programs: if crate::marks::check() { unmarked.by.clone() } else { Vec::new() },
            views: if crate::marks::check() { unmarked.views.clone() } else { Vec::new() },
            results: 0,
        };
        work.plans += 1;
        plan.results = work.plans;
        work.turn();
        let begun = work.taken;
        let limit = work.limit();
        // Each byte once, as the copy-back joins the declared ranges. The
        // results go behind those of plans still in the air.
        let mut at = work.taken;
        for (shadow, ranges) in &declared {
            let mut sorted = ranges.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            // Pieces more than one range of the copy lies in (see `crate::marks::split`).
            let shared = if marking && twin { marks_plan::shared(shadow, &spans) } else { Vec::new() };
            for (from, to) in spans {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                hot::declared(shadow, span.pieces);
                let start = shadow.span().0 as usize;
                let mut take = |span: crate::shadow::CardSpan| {
                    let compared = twin && at.saturating_add(span.pieces) <= limit;
                    #[cfg(feature = "diagnostics")]
                    crate::origin::compared(compared, start + span.from as usize, span.pieces as usize);
                    plan.ranges.push(CardRange {
                        shadow: shadow.clone(),
                        declared: (start + span.from as usize, start + span.to as usize),
                        span,
                        at,
                        compared,
                        picked: false,
                    });
                    if compared {
                        at += span.pieces;
                    }
                };
                // The pieces only marked programs declared are compared by their marks.
                if marking && twin {
                    let full = full_of.get(&(std::sync::Arc::as_ptr(shadow) as usize)).map_or(&[][..], |v| &v[..]);
                    if let Some(parts) = crate::marks::split(shadow, &span, full, &shared) {
                        if census {
                            let whys = whys.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert_with(|| marks_plan::Whys::new(shadow, unmarked, picked));
                            marks_plan::census(shadow, &span, whys, &shared);
                        }
                        for part in parts {
                            take(part);
                        }
                        continue;
                    }
                    if census {
                        crate::marks::count_whole("the copy has no place in the marks' space", "", shadow.id(), u64::from(span.pieces));
                    }
                } else if census && twin && crate::marks::loaded() {
                    crate::marks::count_whole(
                        "the submission does not read marks (a compute list, the tail, torn, async compute or two queues, or the use switched off)",
                        "",
                        shadow.id(),
                        u64::from(span.pieces),
                    );
                }
                let Some(runs) = hot::due(shadow, span.first, span.pieces).filter(|_| twin) else {
                    take(span);
                    continue;
                };
                for (first, n) in runs {
                    let (lo, _) = shadow.card_piece(&span, first - span.first);
                    let (_, hi) = shadow.card_piece(&span, first + n - 1 - span.first);
                    if let Some(part) = shadow.card_span(start + lo, start + hi) {
                        take(part);
                    }
                }
            }
        }
        for (shadow, from, len) in looked {
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(span) = shadow.card_span(*from, from + len)
                && twin
                && at.saturating_add(span.pieces) <= limit
            {
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (*from, from + len),
                    span,
                    at,
                    compared: true,
                    picked: true,
                });
                at += span.pieces;
            }
        }
        work.taken = at;
        if at > begun {
            work.live.insert(plan.results, (begun, at));
        }
        if plan.ranges.iter().any(|r| r.compared) {
            let comparing = std::time::Instant::now();
            // (Run behind the lists, so on their queue: a compute list for a
            // submission that ends in compute lists.)
            let (pool, engine) = if tail {
                (&mut work.check_compute, two_queues::Engine::Compute)
            } else {
                (&mut work.check, two_queues::Engine::Direct)
            };
            let Some(check) = pool.pop().or_else(|| self.make_prelude_of(engine)) else {
                fail(format_args!("no host list for the compare of host copies in the card's memory"));
            };
            let (allocator, list) = &check;
            // SAFETY: the list's last run finished (its submission was
            // waited for, and it came back after that); live buffers; the
            // compare's own root signature.
            let recorded = if later.is_behind() && !tail {
                // `VICTORY_RECORD_BEHIND`: what the passes name (view
                // addresses, hashes' addresses, spans, modes) is gathered
                // here, from the copies; the send thread records them and
                // closes the list. The copies stay in the plan until it has
                // landed, so the addresses stay valid.
                let mode_of = |r: &CardRange| if flown && !r.picked { 2 } else { 1 };
                // (View, hashes, size, mode, spans with their results.)
                type Pass = (u64, u64, u32, u32, Vec<(crate::shadow::CardSpan, u32)>);
                let mut passes: Vec<Pass> = Vec::new();
                let aimed = |r: &CardRange| -> Option<(u64, u64, u32)> {
                    let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                        return None;
                    };
                    // SAFETY: live buffers.
                    unsafe { Some((r.shadow.buffer.GetGPUVirtualAddress(), before.GetGPUVirtualAddress(), size as u32)) }
                };
                if card_joined {
                    let mut groups: Vec<(&CardRange, u32, Vec<(crate::shadow::CardSpan, u32)>)> = Vec::new();
                    for r in plan.ranges.iter().filter(|r| r.compared) {
                        let mode = mode_of(r);
                        match groups.iter_mut().find(|(first, m, _)| Arc::ptr_eq(&first.shadow, &r.shadow) && *m == mode) {
                            Some((_, _, spans)) => spans.push((r.span, r.at)),
                            None => groups.push((r, mode, vec![(r.span, r.at)])),
                        }
                    }
                    for (r, mode, spans) in groups {
                        let Some((view, hashes, size)) = aimed(r) else { continue };
                        CARD_PASSES[2].fetch_add(spans.len() as u64, Ordering::Relaxed);
                        passes.push((view, hashes, size, mode, spans));
                    }
                } else {
                    for r in plan.ranges.iter().filter(|r| r.compared) {
                        let Some((view, hashes, size)) = aimed(r) else { continue };
                        CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        passes.push((view, hashes, size, mode_of(r), vec![(r.span, r.at)]));
                    }
                }
                let (root, pso) = work.pipeline(card_joined);
                let (root, pso) = (root.clone(), pso.clone());
                // SAFETY: a live buffer.
                let results = unsafe { work.differs.0.GetGPUVirtualAddress() };
                let (allocator, list) = (allocator.clone(), list.clone());
                let sent = list.cast::<ID3D12CommandList>();
                later.push(move |_| {
                    // SAFETY: the list's last run finished (it came back to
                    // its pool after that); the buffers are the plan's.
                    let recorded = unsafe {
                        allocator.Reset().and_then(|()| {
                            list.Reset(&allocator, None)?;
                            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                        pResource: std::mem::ManuallyDrop::new(None),
                                    }),
                                },
                            }]);
                            list.SetComputeRootSignature(&root);
                            list.SetPipelineState(&pso);
                            list.SetComputeRootUnorderedAccessView(3, results);
                            if let Some(marks) = marks_at {
                                list.SetComputeRootUnorderedAccessView(4, marks);
                            }
                            for (view, hashes, size, mode, spans) in &passes {
                                list.SetComputeRootShaderResourceView(1, *view);
                                list.SetComputeRootUnorderedAccessView(2, *hashes);
                                card_passes(&list, spans, *size, *mode, card_joined);
                            }
                            // (The marks the passes cleared are done with before a later list's
                            // programs mark again.)
                            if marks_at.is_some() {
                                marks_plan::barrier(&list);
                            }
                            list.Close()
                        })
                    };
                    if let Err(e) = recorded {
                        fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})"));
                    }
                });
                sent
            } else {
                unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    // What the submission's shaders wrote, first.
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                pResource: std::mem::ManuallyDrop::new(None),
                            }),
                        },
                    }]);
                    let (root, pso) = work.pipeline(card_joined);
                    list.SetComputeRootSignature(root);
                    list.SetPipelineState(pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    if let Some(marks) = marks_at {
                        list.SetComputeRootUnorderedAccessView(4, marks);
                    }
                    #[cfg(feature = "diagnostics")]
                    let comparing_on = card_split::begin(list, card_split::PassSite::Compare, !tail);
                    // (What is only looked at keeps its hashes: what
                    // changed there is the next declared range's to land.)
                    let mode_of = |r: &CardRange| if flown && !r.picked { 2 } else { 1 };
                    if card_joined {
                        // The ranges of one copy and one mode together, in
                        // the order each first appears (the results are
                        // told apart by their dwords, not by the order).
                        let mut groups: Vec<(&CardRange, u32, Vec<(crate::shadow::CardSpan, u32)>)> = Vec::new();
                        for r in plan.ranges.iter().filter(|r| r.compared) {
                            let mode = mode_of(r);
                            match groups.iter_mut().find(|(first, m, _)| Arc::ptr_eq(&first.shadow, &r.shadow) && *m == mode) {
                                Some((_, _, spans)) => spans.push((r.span, r.at)),
                                None => groups.push((r, mode, vec![(r.span, r.at)])),
                            }
                        }
                        for (r, mode, spans) in &groups {
                            let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                                continue;
                            };
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                            card_passes(list, spans, size as u32, *mode, card_joined);
                            CARD_PASSES[2].fetch_add(spans.len() as u64, Ordering::Relaxed);
                        }
                    } else {
                        for r in plan.ranges.iter().filter(|r| r.compared) {
                            let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                                continue;
                            };
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                            card_passes(list, &[(r.span, r.at)], size as u32, mode_of(r), card_joined);
                            CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    #[cfg(feature = "diagnostics")]
                    card_split::end(list, comparing_on);
                    if marks_at.is_some() {
                        marks_plan::barrier(list);
                    }
                    list.Close()?;
                    list.cast()
                })()
                }
            };
            lean::card_part(lean::CardPart::RecordCompare, comparing);
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})")),
            }
            plan.lists.push((true, check));
        }
        work.out += 1;
        card_part(CardPart::Compare, clock);
        Some(plan)
    }

    /// With [`relay`]: whether the compare's result area is half taken by
    /// plans in the air. It starts from the beginning only when no plan is
    /// out, so the caller lets the flights land first.
    fn card_results_low(&self) -> bool {
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| {
                if !results_ring() {
                    return work.wrapped().is_some() || u64::from(work.taken) * 8 > work.differs.2;
                }
                // Room for a submission's results at one of the two places.
                let behind = work.limit() - work.taken;
                let front = match work.wrapped() {
                    None => work.live.first_key_value().map_or(0, |(_, r)| r.0.saturating_sub(1)),
                    Some(_) => 0,
                };
                behind.max(front) < work.dwords() / 8
            })
    }

    /// The plan's submission has run and its results were read
    /// ([`Host::card_back`]): its lists are free for the next plan. Called
    /// when nothing of ours is on the card, so the compare's results start
    /// from the beginning again.
    fn card_done(&self, plan: CardPlan) {
        if let Some(looks) = plan.looks {
            looks.read();
        }
        if let Some(memory) = plan.sends {
            send::give_back(memory);
        }
        if let Some(slot) = plan.up {
            upq::give_back(slot);
        }
        if card_work_side() {
            // The type is asked outside any lock (`VICTORY_CARD_WORK_SIDE`).
            let lists: Vec<(bool, bool, Prelude)> = plan
                .lists
                .into_iter()
                // SAFETY: a plain query of a list's type.
                .map(|(check, list)| (check, unsafe { list.1.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE, list))
                .collect();
            let mut work = match CARD_WORK.try_lock() {
                Ok(work) => work,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    // The planner is at it: it takes these in when it is done.
                    let mut returned = RETURNED.lock().unwrap_or_else(|e| e.into_inner());
                    returned.0.push(plan.results);
                    returned.1.extend(lists);
                    RETURNED_N.fetch_add(1, Ordering::Release);
                    return;
                }
            };
            let Some(work) = work.as_mut() else {
                return;
            };
            absorb_returned(work);
            return_lists(work, lists);
            work.read(plan.results);
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            // SAFETY: a plain query of a list's type.
            let compute = unsafe { list.1.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE;
            match (check, compute) {
                (true, false) => work.check.push(list),
                (true, true) => work.check_compute.push(list),
                (false, _) => work.sync.push(list),
            }
        }
        // With the relay other plans may be on the card, their results not
        // read yet: the area starts again only when none is out, or goes
        // around behind them ([`results_ring`]).
        work.read(plan.results);
    }

    /// The relay's own list, fence, event for [`Host::relay_card_back`].
    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        // SAFETY: plain object creation.
        let copying = relay_copy().then(|| unsafe {
            (|| -> windows::core::Result<(Prelude, ID3D12CommandQueue)> {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                let list: ID3D12GraphicsCommandList =
                    self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                list.Close()?;
                let queue: ID3D12CommandQueue = self.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COPY,
                    Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                    ..Default::default()
                })?;
                Ok(((allocator, list), queue))
            })()
        });
        let (list, queue) = match copying {
            Some(Ok((list, queue))) => (list, Some(queue)),
            Some(Err(e)) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-COPY-QUEUE-WHAT-SHADERS", "no copy queue: what shaders wrote to the card's memory is fetched on the drawing queue");
                (self.make_prelude()?, None)
            }
            None => (self.make_prelude()?, None),
        };
        // SAFETY: plain objects of our own.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            // For the freeze catcher's look at the queues (`Host::queue_fences`).
            let _ = RELAY_FENCE.set(FenceRef(fence.clone()));
            Some(RelayFetch {
                list,
                queue,
                fence,
                event,
                sent: 0,
                buffer: None,
                suspects: torn::Suspects::default(),
                had: crate::land::Had::default(),
                stall: None,
            })
        }
    }

    /// [`relay`], on the thread that lands flights: for the plans of the
    /// flights being landed (the card has run them), the pieces their
    /// compares flagged are fetched, once each, with a list and a wait of
    /// this thread's own, and what shaders wrote in them goes into title
    /// memory (`Shadow::card_merge_relay`). As [`Host::card_back`], but:
    /// no submission lock; a piece flagged under one range of a plan is
    /// fetched under all ([`flagged_pieces`]); the fetch runs behind
    /// whatever was sent meanwhile, so it may bring a later flight's
    /// bytes, which that flight's landing then finds merged already; and
    /// nothing is sent back up. `plans` come with the value signalled behind
    /// their flight. `meanwhile` is called while the fetch is on its way, if
    /// there is one.
    fn relay_card_back(&self, plans: &[(&CardPlan, u64)], fetch: &mut Option<RelayFetch>, meanwhile: &mut dyn FnMut()) {
        use crate::land;
        let gathering = std::time::Instant::now();
        let fixed = (CARD_DIFFERS.0.load(Ordering::Acquire), CARD_DIFFERS.1.load(Ordering::Acquire));
        let differs = if card_work_side() && fixed.0 != 0 {
            // Fixed when the work was made: no lock (`VICTORY_CARD_WORK_SIDE`).
            Some((fixed.0, (fixed.1 / 4) as usize))
        } else {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref().map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let (Some(fetch), Some(first)) = (fetch.as_mut(), plans.iter().map(|p| p.1).min()) {
            fetch.had.landing(first);
        }
        // SAFETY: the mapping of the results. The compares of these plans
        // have run, and their dwords are given to no other plan before these
        // are done with (`card_done`).
        let differs = differs.map(|(differs, dwords)| unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) });
        if let Some(differs) = differs {
            // Pieces caught while a later flight was at them (`torn`).
            let suspects = fetch.as_ref().map(|f| &f.suspects);
            let mut seen = std::collections::HashSet::new();
            for &(plan, behind) in plans {
                plan.picked_found(differs);
                plan.marks_found(differs);
                let flags: Vec<(usize, u32, bool)> = plan
                    .ranges
                    .iter()
                    .filter(|r| !r.picked)
                    .flat_map(|r| {
                        (0..r.span.pieces).map(move |p| {
                            let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| torn::flagged(d));
                            let wanted = suspects.map_or(flagged, |s| s.wanted((r.shadow.id(), r.span.first + p), flagged));
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, wanted)
                        })
                    })
                    .collect();
                let fetched = flagged_pieces(&flags);
                for r in plan.ranges.iter().filter(|r| !r.picked) {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    if upcheck::on() {
                        upcheck::declared(r.shadow.id(), r.span.from as usize, r.span.to as usize);
                    }
                    for p in 0..r.span.pieces {
                        if fetched.binary_search(&(copy, r.span.first + p)).is_err() {
                            continue;
                        }
                        hot::changed(&r.shadow, r.span.first + p);
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && !seen.contains(&(copy, lo, hi)) {
                            let key = (r.shadow.id(), r.shadow.span().0 as usize + lo, hi - lo);
                            if fetch.as_ref().is_some_and(|f| f.had.holds(behind, key)) {
                                land::count(land::stat::HAD, 1);
                                land::count(land::stat::HAD_BYTES, (hi - lo) as u64);
                                if land::skip_on() {
                                    continue;
                                }
                            }
                            if upcheck::on() {
                                upcheck::fetched(r.shadow.id(), lo);
                            }
                            seen.insert((copy, lo, hi));
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        // What the CPU has not touched may stay on the card (`crate::lazy`).
        if crate::lazy::on() {
            crate::lazy::fetching(&mut pieces, |p| (p.0.clone(), p.1, p.2));
            total = 0;
            for piece in &mut pieces {
                piece.3 = total;
                total += (piece.2 - piece.1) as u64;
            }
        }
        if land::on() {
            // In the order they are landed, each byte of a copy once.
            let keys: Vec<land::Piece> =
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo)).collect();
            total = 0;
            pieces = land::ordered(&keys)
                .into_iter()
                .map(|(i, title, len)| {
                    let shadow = &pieces[i].0;
                    let lo = title - shadow.span().0 as usize;
                    let at = total;
                    total += len as u64;
                    (shadow.clone(), lo, lo + len, at)
                })
                .collect();
        }
        land::spent(land::stat::GATHER, gathering);
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        // On the copy queue a later flight may be at a piece while it is
        // fetched: the pieces come down whole, to be hashed.
        let check = (torn::on() && fetch.as_ref().is_some_and(|f| f.queue.is_some()))
            .then(|| torn::Check::new(plans.iter().map(|p| p.0), differs.unwrap_or_default(), &mut pieces));
        if let Some(check) = &check {
            total = check.total;
        }
        #[cfg(feature = "diagnostics")]
        for (shadow, lo, hi, _) in &pieces {
            traffic::moved(traffic::FETCHED, shadow.span(), std::iter::once((*lo, *hi)));
        }
        // The sends these flights ran behind, all a fetch on the copy queue
        // is known to have run behind.
        let behind = plans.iter().map(|p| p.0.sent_as).max().unwrap_or(0);
        if pieces.is_empty() {
            // Nothing to fetch: every send so far is older than the next
            // fetch, if that goes to the queue the sends went to.
            let after = match fetch.as_ref().is_some_and(|f| f.queue.is_some()) {
                true => behind,
                false => *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            };
            crate::shadow::relay_fetched(after);
            return;
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory (VICTORY_RELAY=1)"));
        };
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self.shared_buffer(size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes, VICTORY_RELAY=1)"));
        };
        f.sent += 1;
        RELAY_SENT.store(f.sent, Ordering::Release);
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let copy_queue = f.queue.clone();
        // With `VICTORY_CARD_STALL_TIME`: stamps at the fetch's first and
        // last copy, to tell a queue the card did not start from a slow copy
        // (`stall`). Off, the list is the one it was.
        let stamps = match stall::on() {
            true => f
                .stall
                .get_or_insert_with(|| match &copy_queue {
                    Some(queue) => stall::Stamps::make(&self.device, queue, D3D12_COMMAND_LIST_TYPE_COPY, 1),
                    None => stall::Stamps::make(&self.device, &self.queue, D3D12_COMMAND_LIST_TYPE_DIRECT, 1),
                })
                .clone(),
            false => None,
        };
        // With the stamps: when the list went to the queue, and when the
        // thread's own work beside the wait (`meanwhile`) was done.
        let submitted = std::cell::Cell::new(0u64);
        let free = std::cell::Cell::new(0u64);
        let waiting = std::time::Instant::now();
        // The flights the fetch runs behind: those in the line by now have
        // been given to the queue. On the copy queue, those landed here.
        // A flight enters the line when it is handed to the send thread, not
        // when that has put it on the queue, so on the host queue the target
        // is read first and the thread waited for after: every flight at or
        // below it was handed over before, and is on the queue by then. Read
        // the other way round, the fetch could claim to have run behind a
        // flight it overtook (and a landing would skip what that writes).
        let ahead = match copy_queue {
            Some(_) => 0,
            None => {
                let target = line().target;
                send_thread::wait_idle();
                target
            }
        };
        // SAFETY: the list's last run was waited for by this thread; live
        // buffers (the copies are held by the plans); the fence and the
        // event are this thread's.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                if let Some(stamps) = &stamps {
                    stamps.begin(&list, 0);
                }
                for (shadow, lo, hi, at) in check.as_ref().map_or(&pieces, |c| &c.copies) {
                    list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64);
                }
                if let Some(stamps) = &stamps {
                    stamps.end(&list, 0);
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                let _fetching = crate::timeline::span("landing: fetching pieces");
                if let Some(queue) = &copy_queue {
                    if stamps.is_some() {
                        submitted.set(stall::now());
                    }
                    {
                        let _call = crate::freeze::call("ExecuteCommandLists (the relay's fetch, copy queue)", 0);
                        queue.ExecuteCommandLists(&lists);
                        queue.Signal(&fence, sent)?;
                    }
                    meanwhile();
                    if stamps.is_some() {
                        free.set(stall::now());
                    }
                    fence.SetEventOnCompletion(sent, event)?;
                    #[cfg(feature = "diagnostics")]
                    let _card = crate::timeline::card_wait(None);
                    let _phase = crate::freeze::enter("waiting for the card: a landing's fetch (copy queue)");
                    WaitForSingleObject(event, INFINITE);
                    return Ok(behind);
                }
                // In the order of the queue: the sends of title bytes so
                // far are ahead of this fetch, every later one behind it.
                // With `VICTORY_ASYNC_COMPUTE`: a flight up to `ahead` may still
                // run on the compute queue; the fetch waits for it.
                async_compute::before_fetch(self, ahead);
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                if stamps.is_some() {
                    submitted.set(stall::now());
                }
                {
                    let _call = crate::freeze::call("ExecuteCommandLists (the relay's fetch)", 0);
                    stamps::fetch(&self.queue, &lists);
                }
                let after = *order;
                drop(order);
                self.card_sent();
                {
                    let _call = crate::freeze::call("Signal (the relay's fetch)", 0);
                    self.queue.Signal(&fence, sent)?;
                }
                meanwhile();
                if stamps.is_some() {
                    free.set(stall::now());
                }
                fence.SetEventOnCompletion(sent, event)?;
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(None);
                let _phase = crate::freeze::enter("waiting for the card: a landing's fetch");
                WaitForSingleObject(event, INFINITE);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e}, VICTORY_RELAY=1)")),
        };
        if let Some(stamps) = &stamps {
            // From the sending to the wake. What the thread did beside the
            // wait (`meanwhile`, with `land::on` a look through copies) after
            // the copy was done is its own part, not a late wake-up.
            stall::waited(stall::FETCH, submitted.get(), free.get(), stall::now(), stamps.ran(0));
        }
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        let merging = std::time::Instant::now();
        let _merging = crate::timeline::span("landing: merging fetched pieces");
        let mut written = 0;
        if land::on() {
            let titles: Vec<(usize, usize)> =
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.span().0 as usize + lo, hi - lo)).collect();
            let jobs = land::jobs(&titles);
            let put = std::sync::atomic::AtomicU64::new(0);
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                if let Some(check) = &check {
                    for i in jobs[j].clone() {
                        // SAFETY: as below.
                        unsafe { check.look(i, data) };
                    }
                }
                let mut notes = land::Notes::default();
                for run in pieces[jobs[j].clone()].chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
                    let addressed: Vec<(usize, usize, usize)> =
                        run.iter().map(|(_, lo, hi, at)| (*lo, *hi, data + *at as usize)).collect();
                    // SAFETY: the mapping of the fetched bytes, `total` of
                    // them; the copy into it has run, and the next waits
                    // for this call.
                    put.fetch_add(unsafe { run[0].0.land_card(&addressed, after, &mut notes) }, Ordering::Relaxed);
                }
                notes.flush();
                land::spent(land::stat::CARD_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written = put.into_inner();
        } else {
            let mut title = Vec::new();
            for (i, (shadow, lo, hi, at)) in pieces.iter().enumerate() {
                if let Some(check) = &check {
                    // SAFETY: as below.
                    unsafe { check.look(i, data) };
                }
                // SAFETY: the mapping of the fetched bytes, `total` of them;
                // the copy into it has run.
                let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
                let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
                shadow.walls_merged(gpu.len(), merged);
                written += merged as u64;
            }
        }
        land::spent(land::stat::CARD, merging);
        COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
        if let Some(f) = fetch.as_mut() {
            if let Some(check) = &check {
                check.done(&mut f.suspects);
            }
            f.had.fetched(
                ahead,
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo)),
            );
        }
        // Sends up to `after` are of no use to any later merge.
        crate::shadow::relay_fetched(after);
    }

    /// [`relay`], on the thread that lands flights: `items` are the first
    /// things of the line, flights the card has run and what follows them.
    /// What their shaders wrote goes into title memory (copies in the
    /// card's memory first, then the others, each byte once whichever
    /// flights declared it); then every flight's ranges are done with;
    /// then, in the line's order, each flight's read-backs, its
    /// bottom-of-pipe writes and the fence signals behind it. Title memory
    /// is complete before the title is told anything.
    fn relay_land(&self, mut items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        resolve_cards(&mut items);
        #[cfg(feature = "ab")]
        crate::burn::spin(crate::toggled_off!("VICTORY_BURN_LAND"), 1);
        let landing = std::time::Instant::now();
        let mut early_at: Option<std::time::Instant> = None;
        let mut stage = crate::timeline::span("landing: what is to be looked through");
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight.as_ref()),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead (VICTORY_RELAY={}) of {} lists{}{}",
                        flights.len(),
                        if relay_exact() { 2 } else { 1 },
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                let plans: Vec<(&CardPlan, u64)> = flights.iter().filter_map(|f| Some((f.card.as_ref()?, f.fence))).collect();
                // (Each byte once: the ranges are joined.)
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in flight.back.iter().filter(|(shadow, _)| !shadow.carded()) {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => all.extend_from_slice(ranges),
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                let mut hand_back = relay_hand_back(&back);
                stage.next("landing: copies in the card's memory");
                self.relay_card_back(&plans, fetch, &mut || {
                    if crate::land::on() {
                        let _looking = crate::timeline::span("landing: looking through copies, beside the fetch");
                        hand_back.look(crate::land::stat::SCAN_BESIDE);
                    }
                });
                stage.next("landing: copies in the PC's memory");
                hand_back.merge();
                stage.next("landing: ranges done with");
                let finishing = std::time::Instant::now();
                // Only now, and flight by flight: a range another flight
                // in the air declared too stays closed to refreshes.
                for flight in &flights {
                    hot::landed(&flight.back);
                    for (shadow, ranges) in &flight.back {
                        shadow.copy_back_done(ranges);
                    }
                }
                crate::land::spent(crate::land::stat::DONE, finishing);
                if land_early() {
                    publish_land_early(&flights);
                    early_at = Some(std::time::Instant::now());
                }
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        // In the order given: what tells the title the card is done.
        stage.next("landing: read-backs, telling the title");
        let mut last = 0;
        let mut landed = Vec::new();
        let mut telling = std::time::Instant::now();
        for item in items {
            telling = match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    // Named apart, so that a freeze says which of them stood
                    // (the freeze catcher names the innermost phase).
                    stage.next("landing: read-backs, texture and buffer copies into title memory");
                    for &i in &flight.order {
                        read_backs(flight.lists[i].host());
                    }
                    if crate::fresh::armed() {
                        let mut read: Vec<(usize, usize)> = flight.texture_back_ranges.clone();
                        for &i in &flight.order {
                            let d = flight.lists[i].host().deferred();
                            read.extend(d.backs.iter().map(|&(_, at, [row, rows, pitch])| (at, at + rows.saturating_sub(1) * pitch + row)));
                        }
                        crate::fresh::own(&read, 0);
                    }
                    stage.next("landing: read-backs, the card plan's work lock");
                    if let Some(card) = flight.card {
                        self.card_done(card);
                    }
                    stage.next("landing: read-backs, the lists' own pools");
                    for own in flight.own {
                        own.landed();
                    }
                    stage.next("landing: read-backs, releasing the lists' tables");
                    for detached in &mut flight.lists {
                        detached.release_tables();
                    }
                    stage.next("landing: read-backs, telling the title");
                    landed.push((flight.lists, flight.order));
                    crate::land::spent(crate::land::stat::READ_BACKS, telling)
                }
                Late::Write(at, what, bytes) => {
                    stage.next("landing: telling the title, a bottom-of-pipe write");
                    publish_relay_write(&LINE, || {
                        what.write(at as *mut u8, bytes);
                        crate::fresh::own(&[(at, at + bytes)], 0);
                    });
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
                Late::Signal(fence, value) => {
                    stage.next("landing: telling the title, a fence signal");
                    crate::fence::set(fence as crate::object::This, value);
                    #[cfg(feature = "diagnostics")]
                    signal_age::set(fence, value, landing);
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
            };
        }
        // Texels held back while a mapping changed (`VICTORY_REMAP_LAND_LATER`):
        // one load when there are none.
        crate::texback::land_pending();
        if last > 0 {
            FINISHED.fetch_max(last, Ordering::AcqRel);
            bury(last);
        }
        stage.next("landing: the rest");
        self.log_messages();
        crate::land::spent(crate::land::stat::REST, telling);
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                landing,
                landed_total,
                landing_n,
                ..
            } = &mut *line;
            *landed_total += *landing_n as u64;
            *landing_n = 0;
            if let Some(at) = early_at {
                LAND_EARLY_OUT.store(false, Ordering::Relaxed);
                let waiters = LAND_EARLY[3].swap(0, Ordering::Relaxed);
                LAND_EARLY[2].fetch_add(waiters * at.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            kept.extend(landed);
            in_hand.clear();
            landing.clear();
            // What is still in the air, from the flights that are.
            written.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    ranges.extend(hot::hazards(&flight.back));
                    ranges.extend(flight.texture_back_ranges.iter().copied());
                }
            }
            join_ranges(written, ranges);
            *settling = false;
            // The landed lists are reset, and what queues hold looked at,
            // by the helper thread (they take locks a waiter may hold).
            *poke = true;
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
    }

    /// After a submission ran, for copies in the card's memory: the pieces
    /// of the declared ranges that the compare found differing (all of a
    /// range it did not compare) are fetched, with one more wait for the
    /// card, and what shaders wrote in them goes into title memory.
    /// `submitted` is the last value signalled on the fence. `seen` holds
    /// the pieces fetched already since the card was last waited for
    /// (several submissions settled together name the same ones).
    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut u64,
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        // SAFETY: the mapping of the results, which the compare (it has
        // run) wrote.
        let differs = unsafe { std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize) };
        // The pieces to fetch: the range, the offsets in its copy, and
        // where the bytes come down.
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        plan.picked_found(differs);
        plan.marks_found(differs);
        for (i, r) in plan.ranges.iter().enumerate().filter(|(_, r)| !r.picked) {
            for p in 0..r.span.pieces {
                if r.compared && !torn::flagged(differs[(r.at + p) as usize]) {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    r.shadow.census_fetched(lo, hi);
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        // What the CPU has not touched may stay on the card (`crate::lazy`).
        if crate::lazy::on() {
            crate::lazy::fetching(&mut pieces, |p| (plan.ranges[p.0].shadow.clone(), p.1, p.2));
            total = 0;
            for piece in &mut pieces {
                piece.3 = total;
                total += (piece.2 - piece.1) as u64;
            }
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched = self.shared_buffer(size).map(|(buffer, data)| (buffer, data as usize, size));
            }
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            // SAFETY: the list's last run was waited for; live buffers; the
            // fence and event are ours, under the submission lock.
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64);
                    }
                    list.Close()?;
                    stamps::fetch(&self.queue, &[Some(list.cast()?)]);
                    self.card_sent();
                    *submitted += 1;
                    self.queue.Signal(&self.fence, *submitted)?;
                    LAST_SIGNALLED.fetch_max(*submitted, Ordering::Release);
                    self.fence.SetEventOnCompletion(*submitted, self.event)?;
                    let was_working = working(false);
                    let _phase = crate::freeze::enter("waiting for the card: what shaders wrote, fetched");
                    WaitForSingleObject(self.event, INFINITE);
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            if wide_merge() && pieces.len() >= 8 {
                // The pieces are apart from one another (each its own bytes
                // of its copy and of title memory): several at a time.
                let fetched = *data;
                let counts: std::sync::Arc<Vec<std::sync::atomic::AtomicUsize>> =
                    std::sync::Arc::new((0..plan.ranges.len()).map(|_| std::sync::atomic::AtomicUsize::new(0)).collect());
                let each = pieces.len().div_ceil(8);
                let jobs: Vec<Box<dyn FnOnce() + Send>> = pieces
                    .chunks(each)
                    .map(|chunk| {
                        let chunk: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, usize, u64)> =
                            chunk.iter().map(|&(i, lo, hi, at)| (plan.ranges[i].shadow.clone(), i, lo, hi, at)).collect();
                        let counts = counts.clone();
                        Box::new(move || {
                            let mut title = Vec::new();
                            for (shadow, i, lo, hi, at) in chunk {
                                // SAFETY: the mapping of the fetched bytes;
                                // the copy into it has run, and the caller
                                // waits for this job.
                                let gpu = unsafe { std::slice::from_raw_parts((fetched + at as usize) as *const u8, hi - lo) };
                                let merged = shadow.card_merge(lo, gpu, &mut title);
                                shadow.walls_merged(gpu.len(), merged);
                                counts[i].fetch_add(merged, Ordering::Relaxed);
                            }
                        }) as Box<dyn FnOnce() + Send>
                    })
                    .collect();
                crate::shadow::wide_run(jobs);
                for (written, count) in written.iter_mut().zip(counts.iter()) {
                    *written += count.load(Ordering::Relaxed);
                }
            } else {
                let mut title = Vec::new();
                for &(i, lo, hi, at) in &pieces {
                    // SAFETY: the mapping of the fetched bytes, `total` of
                    // them; the copy into it has run.
                    let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                    let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                    plan.ranges[i].shadow.walls_merged(gpu.len(), merged);
                    written[i] += merged;
                }
            }
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

    /// Runs closed lists and waits for them, and with [`late`] for
    /// everything sent to the card before them, which is settled first.
    pub(crate) fn execute(&self, runs: &[&HostList]) {
        // Behind what the title's queues were given before it.
        crate::queue::before_sync();
        let _ = self.submit(runs, &[], false);
    }

    /// Runs a closed internal upload-only host list synchronously without
    /// draining title queues (`queue::before_sync`), so it is deadlock-safe
    /// when invoked from `VICTORY_THIN=1` worker threads. Settles in-flight
    /// GPU work and waits for the upload list's fence before returning.
    pub(crate) fn execute_sync_internal(&self, list: &HostList) {
        let _ = self.submit(&[list], &[], false);
    }

    /// A queue's submission with [`late`]: the host lists `lists`, taken
    /// from the title's, go to the card in `order` and are not waited for.
    /// They join the line of flights and are settled, with the others in
    /// the air, at the next point where what they do can be observed
    /// ([`late`] lists those points); their host lists are reset and kept
    /// for reuse then, as a queue does for the lists it ran.
    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>) {
        self.execute_parts(lists, order, &[]);
    }

    /// [`Host::execute_late`] of parts of submissions in one: another begins
    /// at each place of `order` in `parts` ([`joins`]).
    pub(crate) fn execute_parts(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        late_threads();
        if let Some(cut) = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            card_steps::cut_for(&runs)
        } {
            match split(lists, order, cut) {
                Ok([(lists, order), (more, behind)]) => {
                    let first: Vec<usize> = parts.iter().copied().filter(|&p| p < cut).collect();
                    let second: Vec<usize> = parts.iter().filter(|&&p| p > cut).map(|p| p - cut).collect();
                    self.execute_parts(lists, order, &first);
                    self.execute_parts(more, behind, &second);
                }
                Err((lists, order)) => self.send_late(lists, order, parts),
            }
            return;
        }
        self.send_late(lists, order, parts);
    }

    fn send_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        let mut cut = None;
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit_cut(&runs, parts, true, &mut cut, false)
        };
        if let Some(cut) = cut {
            // A part whose fills the card cannot do, behind the parts before
            // it (`VICTORY_JOIN_READS`): they go first, it begins the next.
            // (It begins a part, so no list is named on both sides.)
            match split(lists, order, cut) {
                Ok([(lists, order), (more, behind)]) => {
                    let first: Vec<usize> = parts.iter().copied().filter(|&p| p < cut).collect();
                    let second: Vec<usize> = parts.iter().filter(|&&p| p > cut).map(|p| p - cut).collect();
                    self.execute_parts(lists, order, &first);
                    self.execute_parts(more, behind, &second);
                }
                Err(_) => fail(format_args!("a group of submissions could not be cut where a part reads what the parts before it write")),
            }
            return;
        }
        let Some((mut submitted, sent)) = sent else {
            // (Not reached: a submission sent ahead always comes back.)
            crate::list::recycle(lists, &order);
            return;
        };
        let after = std::time::Instant::now();
        let told = !sent.writes.is_empty();
        let sizes = crate::memory::asked_sizes(order.iter().map(|&i| lists[i].host()));
        let most = {
            let mut line = line();
            let Line { line: items, written, lists: flying, target, .. } = &mut *line;
            join_ranges(
                written,
                hot::hazards(&sent.back).into_iter().chain(sent.texture_back_ranges.iter().copied()),
            );
            *flying += order.len();
            *target = *submitted;
            items.push(Late::Run(Box::new(Flight {
                number: sent.number,
                fence: *target,
                lists,
                order,
                card: sent.card,
                card_late: sent.card_late,
                back: sent.back,
                own: sent.own,
                texture_back_ranges: sent.texture_back_ranges,
            })));
            tell_writes(items, sent.writes);
            *flying >= late_most()
        };
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        if told && !late_writes() {
            self.settle(&mut submitted, WHY_WRITES);
        } else if sizes {
            self.settle(&mut submitted, WHY_READ);
        } else if most && relay_exact() {
            // Until there are fewer, not until there are none.
            relay_wait(WHY_MOST, |line| line.lists < late_most());
        } else if most {
            self.settle(&mut submitted, WHY_MOST);
        } else {
            wake_late_helper();
        }
        drop(submitted);
        // The landed lists are reset by the helper thread ([`late_helper`]):
        // here it held up the next submission while the card stood idle
        // (some 3 ms a frame of the card's idle time, run tl-main).
        late_poke::after_send();
        AFTER_SEND.fetch_add(after.elapsed().as_nanos() as u64, Ordering::Relaxed);
        prep::commit(after.elapsed());
    }

    /// Sends `list`, a closed list of ours (the present's copy), as a
    /// flight ([`late_free_present`]): not waited for, settled with the
    /// others. The caller keeps the list and does not reset it before the
    /// submission whose number comes back has finished ([`FINISHED`]); 0 if
    /// it ran and was waited for after all.
    fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) = self.submit(&[list], &[], true) else {
            return 0;
        };
        let number = sent.number;
        let after = std::time::Instant::now();
        {
            let mut line = line();
            let Line { line: items, written, lists: flying, target, .. } = &mut *line;
            join_ranges(
                written,
                hot::hazards(&sent.back).into_iter().chain(sent.texture_back_ranges.iter().copied()),
            );
            *flying += 1;
            *target = *submitted;
            items.push(Late::Run(Box::new(Flight {
                number,
                fence: *target,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                card_late: sent.card_late,
                back: sent.back,
                own: sent.own,
                texture_back_ranges: sent.texture_back_ranges,
            })));
            tell_writes(items, sent.writes);
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        wake_late_helper();
        RELAY_MOVED.notify_one();
        drop(submitted);
        prep::commit(after.elapsed());
        number
    }

    /// Waits for the card to run every flight in the air ([`late`]) and
    /// does what they left to do, as [`Host::execute`] does for one
    /// submission after its wait: the pieces their shaders wrote in copies
    /// in the card's memory are fetched and merged (each once), the ranges
    /// they declared in the other copies are compared and copied back
    /// (each byte once, whichever flights declared it), and then, in the
    /// order they were given: their bottom-of-pipe writes and the fence
    /// signals behind them. `submitted` is the submission lock's value;
    /// `why` one of the `WHY_` places. Nothing happens if nothing flies.
    ///
    /// Everything in the air is settled, never the first flights alone:
    /// the merge writes the copies' CPU side, which a flight still on the
    /// card may be writing too.
    fn settle(&self, submitted: &mut u64, why: usize) {
        if !late() {
            return;
        }
        if relay() {
            // Nothing is settled here: the thread that lands flights does
            // it, in order, and this waits until nothing is in the air and
            // nothing is being landed. Every point that settled before
            // comes here, so each still sees title memory, fences and
            // bottom-of-pipe values as after a settle.
            relay_wait(why, |line| line.line.is_empty() && !line.settling);
            return;
        }
        let was_working = working(true);
        let _settling = crate::timeline::span("settling flights");
        let mut counted = false;
        loop {
            let items = {
                let mut line = line();
                if line.line.is_empty() {
                    line.settling = false;
                    break;
                }
                line.settling = true;
                line.written.clear();
                line.lists = 0;
                std::mem::take(&mut line.line)
            };
            let flights = items.iter().filter(|i| matches!(i, Late::Run(_))).count();
            if !counted {
                counted = true;
                LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
                LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
            }
            LATE_STATS[11].fetch_add(flights as u64, Ordering::Relaxed);
            if flights > 0 {
                submitting(2, flights);
                let waiting = std::time::Instant::now();
                // SAFETY: the fence and event are ours, under the
                // submission lock; `submitted` is the last value signalled.
                unsafe {
                    match self.fence.SetEventOnCompletion(*submitted, self.event) {
                        Ok(()) => {
                            working(false);
                            #[cfg(feature = "diagnostics")]
                            let _card = crate::timeline::card_wait(Some(*submitted));
                            let _phase = crate::freeze::enter("waiting for the card: flights sent ahead, settled");
                            WaitForSingleObject(self.event, INFINITE);
                            stood(waiting);
                            working(true);
                        }
                        // Going on would reuse and free what the card may still be reading.
                        Err(e) => {
                            tracing::error!(error = %e, id = "E-GPU-HOST-SUBMISSIONS-SENT-AHEAD-WAITED", "submissions sent ahead not waited for");
                            fail(format_args!("submissions sent ahead could not be waited for: {e}"));
                        }
                    }
                }
                let gpu = waiting.elapsed();
                HELD_WAITING.with(|w| w.set(w.get() + gpu.as_micros() as u64));
                LATE_STATS[12].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                LATE_WAITED[why.min(10)].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                crate::copystat::card_waited(gpu.as_micros() as u64, || {
                    format!("{flights} submissions sent ahead, settled together")
                });
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = items
                        .iter()
                        .filter_map(|i| match i {
                            Late::Run(f) => Some(f),
                            _ => None,
                        })
                        .flat_map(|f| f.order.iter().map(|&i| f.lists[i].host()))
                        .collect();
                    fail(format_args!(
                        "host GPU device removed after {flights} submissions sent ahead (VICTORY_LATE_WAIT=1) of {} lists{}{}",
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                submitting(3, flights);
                let copying = std::time::Instant::now();
                let mut seen = std::collections::HashSet::new();
                let mut back: Vec<Declared> = Vec::new();
                for item in &items {
                    let Late::Run(flight) = item else {
                        continue;
                    };
                    if let Some(card) = &flight.card {
                        self.card_back(card, submitted, &mut seen);
                    }
                    for (shadow, ranges) in &flight.back {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                hand_back(&back);
                COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            // In the order given: what tells the title the card is done.
            let mut last = 0;
            let mut landed = Vec::new();
            for item in items {
                match item {
                    Late::Run(mut flight) => {
                        last = flight.number;
                        for &i in &flight.order {
                            read_backs(flight.lists[i].host());
                        }
                        if let Some(card) = flight.card {
                            self.card_done(card);
                        }
                        for detached in &mut flight.lists {
                            detached.release_tables();
                        }
                        landed.push((flight.lists, flight.order));
                    }
                    Late::Write(at, what, bytes) => what.write(at as *mut u8, bytes),
                    Late::Signal(fence, value) => crate::fence::set(fence as crate::object::This, value),
                }
            }
            if last > 0 {
                FINISHED.fetch_max(last, Ordering::AcqRel);
                bury(last);
            }
            line().landed.extend(landed);
        }
        if counted {
            self.log_messages();
            submitting(0, 0);
            // What was settled may be what a queue stands at, and the
            // caller may not be one that looks (a read-back, a present).
            if why != WHY_CARD_DONE {
                line().poke = true;
                LINE_MOVED.notify_one();
            }
        }
        working(was_working);
    }

    /// For a submission of `runs` that refreshes the ranges `stale` of host
    /// copies, which flights may be writing and the title wrote too
    /// ([`stale_under_flights`]): the flights land first. `ranges` are
    /// those of the submission's one asking, which is made again.
    ///
    /// With [`card_steps`] only the flights that declared them: a range of
    /// a copy nobody declared any more is refreshed like any other. What
    /// they landed is title memory written, so everything is asked and
    /// looked at again; what is left after three times waits as before.
    fn settle_stale(
        &self,
        submitted: &mut u64,
        runs: &[&HostList],
        mut stale: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
        ranges: &[(usize, usize)],
    ) {
        // What the flights landed is asked about anew, not read from an older asking.
        ask_line::end();
        if relay_exact() && card_steps::stage() > 0 {
            for _ in 0..3 {
                #[cfg(feature = "diagnostics")]
                blame_stale(&stale);
                relay_wait(WHY_STALE, |_| stale.iter().all(|(shadow, from, to)| !shadow.writes_pending_in(*from, *to)));
                crate::watch::ask_once(ranges);
                stale = stale_under_flights(runs);
                if stale.is_empty() {
                    return;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        blame_stale(&stale);
        self.settle(submitted, WHY_STALE);
        crate::watch::ask_once(ranges);
    }

    /// [`Host::execute`], or with `late` the first half of
    /// [`Host::execute_late`]: the lists are prepared and sent, and what is
    /// to be done once they have run comes back with the submission lock
    /// still held.
    ///
    /// `parts`: the lists of `runs` at which another part begins
    /// ([`joins`]): those go to the queue in calls of their own, one after the
    /// other, as they would have.
    fn submit<'a>(&'a self, runs: &[&HostList], parts: &[usize], late: bool) -> Option<(Held<'a>, Sent)> {
        self.submit_cut(runs, parts, late, &mut None, true)
    }

    /// [`Host::submit`] of a group of parts that may have to be cut
    /// (`VICTORY_JOIN_READS`): then nothing is done, `cut` is where among
    /// `runs` it is to be, and the caller prepares what is in front of it and
    /// what is behind it as submissions of their own.
    fn submit_cut<'a>(&'a self, runs: &[&HostList], parts: &[usize], late: bool, cut: &mut Option<usize>, ours: bool) -> Option<(Held<'a>, Sent)> {
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        #[cfg(feature = "ab")]
        crate::burn::spin(late && crate::toggled_off!("VICTORY_BURN_SUBMIT"), 1);
        // (The priority its helpers are raised to: `VICTORY_HELPER_PRIORITY`.)
        crate::cores::note_submitter();
        // One submission at a time from preparation to copy-back: snapshots
        // and the ranges shaders write are per host copy, not per submission.
        let mut stage = crate::timeline::span("submit: the submission lock");
        let mut submitted = self.hold(HOLD_SUBMIT);
        // `VICTORY_JOIN_READS`: parts that read, with fills, what the parts
        // before them write have the card do the fills in front of them; a
        // part that cannot is where the group is cut. Before anything of the
        // submission is done, so that a cut leaves nothing to undo.
        let mut in_group = Vec::new();
        if late && !parts.is_empty() && card_steps::group_checked() {
            match self.group_reads(runs, parts) {
                Ok(found) => in_group = found,
                Err(at) => {
                    *cut = Some(at);
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::submission_ends(0);
                    return None;
                }
            }
        }
        // `VICTORY_PREP_MODEL` / `VICTORY_PREP_WORKERS` (`prep`): the group's
        // sections timed and judged for admission beside the group before
        // it; its tickets in the chains of sections. Neither, as default.
        // Both are taken only now, with the submission lock held: submit is
        // called from several threads (title threads, the lane, the present
        // thread), and a ticket taken before the lock would be numbered in the
        // order calls began, not the order the lock is won: a later number
        // that won the lock would wait at a gate for an earlier one that waits
        // for the lock. Numbered under the lock, ticket order is lock order,
        // and the model's "group before" is the real one.
        // Recording left to the send thread (`VICTORY_RECORD_BEHIND`): work
        // queued here goes in front of this submission's lists in its job.
        let mut later = send_thread::Later::new(late && send_thread::behind());
        let mut model = if late { prep::Timer::begin(runs) } else { None };
        let mut tickets = if late { prep::group() } else { None };
        let beside = late && tickets.is_some();
        // The heap pass's refreshes still to come, put among the steps now
        // when the title's close left them (`VICTORY_COMING_LATE`). (After
        // the model's verdict, which asks `has_coming`.)
        for run in runs {
            run.take_coming();
        }
        // What the copy sets of these lists are, before the card steps' list
        // is put in front (`VICTORY_REFRESH_SET`).
        sets::begin(runs, parts);
        // Upscalings these lists recorded, in submission order: the next
        // present tags the latest (frame generation).
        for run in runs {
            let id = run.take_upscale();
            if id != 0 {
                crate::streamline::submitted(id);
            }
        }
        let hudless_submissions = |fence| {
            for (order, run) in runs.iter().enumerate() {
                let id = run.take_hudless();
                if id != 0 {
                    crate::streamline::hudless_submitted(id, fence, order);
                }
            }
        };
        let was_working = working(true);
        submitting(1, runs.len());
        // The round of the heaps' records asked for when the title submitted
        // these lists, if that is known (`crate::port_journal`, 0: not).
        let heaps_mark = if late { crate::port_journal::needed() } else { 0 };
        // Else with [`heap_sync_first`]: the heaps' records begun now, beside
        // the planning of steps done on the card and the look at flights.
        let first_heaps = (late && heaps_mark == 0 && heap_sync_first()).then(crate::descriptor::begin_sync_heaps);
        let ahead = Split::begin();
        SPLIT[11].fetch_add(called.elapsed().as_nanos() as u64, Ordering::Relaxed);
        stage.next("submit: steps given to the card");
        card_steps::views(runs);
        // Flights in the air ([`late`]): a submission that is waited for
        // settles them first, one sent ahead only if preparing it reads
        // what they write.
        // Or the reads are done on the card, behind the flights.
        // What the parts that have the card do their fills (`in_group`) leave to
        // flights is looked at with the others; their lists are not.
        let front: Vec<&HostList>;
        let flights: &[&HostList] = if in_group.is_empty() {
            runs
        } else {
            front = runs
                .iter()
                .enumerate()
                .filter(|&(i, _)| !in_group.iter().any(|g| g.contains(i)))
                .map(|(_, l)| *l)
                .collect();
            &front
        };
        let (own, group) = if late {
            let _turn = prep::enter(&mut tickets, prep::Section::Plan);
            let own = self.card_steps(flights, &mut later);
            let group = if in_group.is_empty() { Vec::new() } else { self.group_steps(runs, &in_group, &mut later) };
            (own, group)
        } else {
            (None, Vec::new())
        };
        let has_own = own.is_some() || !group.is_empty();
        ahead.part(12);
        stage.next("submit: waiting for flights it reads from");
        let mut waited_for_flights = false;
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if own.is_none()
            && let Some(why) = late_blocked(flights)
        {
            waited_for_flights = true;
            let host_wait = HOST_READ_HIT.with(|h| h.take()).then(std::time::Instant::now);
            if relay_exact() && why == WHY_READ {
                // Only until the flights that may write what is read have
                // landed: their copy-back's end, not the card's other work.
                relay_wait(why, |line| {
                    blocked_by(&line.written, flights, false).is_none() && !card_steps::copied_read(&card_steps::copies(line), flights)
                });
            } else {
                self.settle(&mut submitted, why);
            }
            if let Some(since) = host_wait {
                HOST_READ[1].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
        ahead.part(13);
        // Descriptors the title copied into placed heaps directly, before
        // command lists that index those slots are submitted.
        // Renderer port #7 (from renderer patch #4): the round asked for when
        // the title submitted it, if that is known (`crate::port_journal`).
        // (Begun first with [`heap_sync_first`]: again after a wait for
        // flights, whose landings wrote title memory, as the round began
        // there saw them; the first is not waited for.)
        let heaps_on = crate::port_journal::on();
        let heaps_synced = match first_heaps {
            Some(first) if !waited_for_flights => {
                HEAP_SYNC_FIRST[0].fetch_add(1, Ordering::Relaxed);
                first
            }
            first => {
                if let Some(first) = first {
                    HEAP_SYNC_FIRST[1].fetch_add(1, Ordering::Relaxed);
                    std::mem::forget(first);
                }
                match crate::port_journal::needed() {
                    0 => crate::descriptor::begin_sync_heaps(),
                    mark => crate::descriptor::begin_sync_heaps_after(mark),
                }
            }
        };
        // That list runs first, and is one of the submission's from here on.
        // (The lists of parts that have the card do their fills go in front of
        // the part, as the first of its call.)
        let with: Vec<&HostList>;
        let (runs, parts): (&[&HostList], Vec<usize>) = if !has_own {
            (runs, parts.to_vec())
        } else {
            let mut all: Vec<&HostList> = Vec::with_capacity(runs.len() + 1 + group.len());
            let mut at = Vec::with_capacity(parts.len());
            all.extend(own.iter().map(card_steps::Taken::list));
            let mut first = 0;
            for (n, end) in parts.iter().copied().chain([runs.len()]).enumerate() {
                if n > 0 {
                    at.push(all.len());
                }
                if let Some((_, taken)) = group.iter().find(|(f, _)| *f == first) {
                    all.push(taken.list());
                }
                all.extend_from_slice(&runs[first..end]);
                first = end;
            }
            with = all;
            (&with[..], at)
        };
        let taken_by_own = |list: &HostList, i: usize| own.iter().chain(group.iter().map(|(_, t)| t)).any(|t| t.takes(list, i));
        // The plan for two queues: the textures' states before the preludes
        // move them.
        let probe = two_queues::on().then(|| two_queues::probe(runs));
        stage.next("submit: the sweep");
        let behind = late && flying();
        // Before this submission counts as started: what the sweep lets go
        // of is named by no list, and nothing runs now (behind flights the
        // sweep waits for a submission that finds none in the air: there is
        // one at every present).
        /// `VICTORY_SWEEP_NO_SETTLE=1` (off by default, read once): when
        /// `VICTORY_SWEEP_WORKER=1` can post the once-a-second sweep to
        /// `victory-sweep` (and `relocate_line == 0`, `!upcheck::on()`), do not
        /// drain every flight in the air (`self.settle(..., WHY_SYNC)`) every
        /// 1.5 s just to call `sweep_worker::post()`.
        fn sweep_no_settle() -> bool {
            static ON: OnceLock<bool> = OnceLock::new();
            *ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP_NO_SETTLE").is_some_and(|v| v == "1"))
        }
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let off_line = sweep_worker::can_post()
            && !upcheck::on()
            && !crate::toggled_off!("VICTORY_SWEEP_SPREAD")
            && crate::inplace::probe_level() == 0
            && sweep_no_settle();
        if !behind || off_line {
            if !behind && upcheck::on() {
                upcheck::at_rest(self);
            }
            if !sweep(behind && off_line) {
                // The worker was unavailable while there were flights in the
                // air. Settle before touching idle resources on this thread.
                self.settle(&mut submitted, WHY_SYNC);
                let _ = sweep(false);
            }
            SWEPT.store(now_ms(), Ordering::Relaxed);
        } else if late_free_present() && now_ms() > SWEPT.load(Ordering::Relaxed) + 1500 {
            // With the present sent ahead nothing else brings a moment
            // with nothing in the air: one is made for the sweep.
            self.settle(&mut submitted, WHY_SYNC);
            if upcheck::on() {
                upcheck::at_rest(self);
            }
            let _ = sweep(false);
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
        let behind = late && flying();
        stage.next("submit: gathering what to ask about");
        let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        let gather_probe = crate::flight::gather_probe_on();
        let gather_started = if gather_probe { crate::flight::span_begin() } else { 0 };
        crate::flight::gather_clock_anchor(gather_probe);
        // The ranges shaders write are counted for it (with the relay).
        crate::flight::gather_phase(gather_probe, this_submission, "gather: shadow preparing", || {
            crate::shadow::preparing(this_submission);
        });
        // `VICTORY_PIECES`: the mappings and the pieces' bytes ahead of everything of this submission.
        let pieces_at = crate::flight::gather_phase(gather_probe, this_submission, "gather: pieces send", || {
            pieces_queue::send(self, this_submission)
        });
        // `VICTORY_STREAM_PAGER`: the mip handles' copies, first among this submission's lists.
        let mips_list = crate::flight::gather_phase(gather_probe, this_submission, "gather: mips send", || {
            mips_queue::send(self, this_submission)
        });
        // With more than one worker (`prep`): this preparing's number and
        // snapshots are its own, and its asking of the write watch stands
        // beside the others'. Still one thread at a time here (the
        // dispatcher is not written), so the answers are the serial run's.
        let _prep = crate::flight::gather_phase(gather_probe, this_submission, "gather: prep guard", || {
            beside.then(|| crate::shadow::Prep::new(this_submission).enter())
        });
        let _asking = crate::flight::gather_phase(gather_probe, this_submission, "gather: watch guard", || {
            beside.then(crate::watch::alongside)
        });
        let started = std::time::Instant::now();
        ahead.part(14);
        prep::cut(&mut model, prep::SEC_HEAD);
        #[cfg(feature = "diagnostics")]
        let lock = (started - called).as_micros() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        // Where each run's lists start in `lists`.
        let mut firsts = Vec::with_capacity(runs.len());
        let mut batch = crate::flight::gather_phase(gather_probe, this_submission, "gather: batch reuse", Batch::reused);
        let split = Split::begin();
        // The time a settle of flights takes inside this preparing: the
        // wait for the card and the copy-back have their own places on the
        // frame line (run 92 showed them twice, "preparing" 250 ms for 135).
        let mut settled = std::time::Duration::ZERO;
        // T-C of `prep`: held from the stale pass to its end.
        let mut stale_turn = None;
        // The stale pass out on its own thread (`VICTORY_STALE_BESIDE`).
        let mut beside = None;
        // One write-watch asking for everything the submission refreshes
        // (`VICTORY_ASK_ONCE`): per copy, the span of its refreshed ranges.
        let ask_once = crate::watch::once();
        // Without ask-once, there is no copy-range planning in this phase.
        // Close the opt-in gather span before the unrelated stale-flight test.
        if !ask_once {
            crate::flight::span_end_with_arg("gather: total", gather_started, this_submission);
        }
        if ask_once {
            crate::flight::gather_phase(gather_probe, this_submission, "gather: copy spans", || batch.copy_spans(runs));
            // `VICTORY_MARKS`: the pass's stamp, before anything is asked.
            if crate::fresh::on() && late && relay() {
                crate::flight::gather_phase(gather_probe, this_submission, "gather: fresh marks", || {
                    batch.marks = (crate::fresh::mark(), crate::fresh::stamp());
                    crate::fresh::pass(batch.marks.0, batch.marks.1);
                });
            }
            crate::flight::gather_phase(gather_probe, this_submission, "gather: plan front", || batch.plan_front(runs, &parts));
            crate::flight::gather_phase(gather_probe, this_submission, "gather: gather ranges", || batch.gather_ranges());
            SPLIT[8].fetch_add(split.so_far(), Ordering::Relaxed);
            crate::flight::span_end_with_arg("gather: total", gather_started, this_submission);
            stage.next("submit: asking the write watch");
            // `VICTORY_ASK_LINE`: answered by an asking made for this and the lists behind it
            // in the line, if every list of this was in the line when it began (host/ask_line.rs).
            if tickets.is_none() && ask_line::on() {
                ask_line::ask(runs, &batch.ranges);
            } else {
                crate::watch::ask_once(&batch.ranges);
            }
            split.part(0);
            prep::cut(&mut model, prep::SEC_ASK);
            stale_turn = prep::enter(&mut tickets, prep::Section::Stale);
            stage.next("submit: title bytes under flights' writes");
            placed_wait::wait_for(&batch.spans);
            // Behind flights: the title wrote memory that a flight's shaders
            // may write too, and this submission refreshes it. The flights
            // are settled, and the asking made again: the copy-back wrote
            // title memory, which other copies of it must see.
            if upcheck::on() {
                upcheck::order(runs);
                if behind {
                    upcheck::reads(runs);
                }
            }
            let stale = if !behind {
                Vec::new()
            } else if crate::toggled_off!("VICTORY_STALE_FROM_SPANS") {
                if stale_beside::possible(refresh_front(), tickets.is_none()) {
                    // `VICTORY_STALE_BESIDE`: the pass runs on a thread of its own
                    // while the lane refreshes; joined below, before the steps.
                    match stale_beside::start(batch.stale_candidates()) {
                        Ok(started) => {
                            beside = Some(started);
                            Vec::new()
                        }
                        Err(candidates) => stale_of(candidates, std::time::Instant::now()),
                    }
                } else {
                    batch.stale_from_spans()
                }
            } else {
                stale_under_flights(runs)
            };
            if !stale.is_empty() {
                let settling = std::time::Instant::now();
                crate::fresh::void(batch.marks.1);
                batch.marks = (0, 0);
                self.settle_stale(&mut submitted, runs, stale, &batch.ranges);
                settled += settling.elapsed();
            }
        } else if behind && {
            stale_turn = prep::enter(&mut tickets, prep::Section::Stale);
            send_thread::wait_placed();
            !stale_under_flights(runs).is_empty()
        } {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_STALE);
            settled += settling.elapsed();
        }
        drop(stale_turn);
        split.part(1);
        prep::cut(&mut model, prep::SEC_STALE);
        // What flights in the air may write.
        let mut air = line().written.clone();
        stage.next("submit: refreshes ahead of writes");
        if refresh_front() {
            batch.refresh_front(runs, &parts);
        } else if ahead_of_writes() {
            batch.refresh_ahead(runs, taken_by_own);
        }
        if let Some(started) = beside.take() {
            // The pass's answer, before the steps declare new ranges. What it
            // found stale is settled as before, and its spans, which the
            // refreshes left out as pending, are brought up to date after the
            // settle, with the ranges that were pending when it began and are
            // not now (stale_beside.rs says why this is the same).
            stage.next("submit: waiting for the title bytes under flights' writes");
            let (stale, gone) = started.join();
            let mut again = gone;
            if !stale.is_empty() {
                let settling = std::time::Instant::now();
                again.extend(stale.iter().map(|(shadow, from, to)| (shadow.clone(), *from, *to)));
                crate::fresh::void(batch.marks.1);
                batch.marks = (0, 0);
                self.settle_stale(&mut submitted, runs, stale, &batch.ranges);
                settled += settling.elapsed();
            }
            for (shadow, from, to) in again {
                shadow.update(from, to - from);
            }
            air = line().written.clone();
        }
        prep::cut(&mut model, prep::SEC_REFRESH);
        stage.next("submit: the lists' steps");
        // T-B of `prep`: the steps declare the ranges shaders write
        // (`Shadow::writing`), in group order; held to the end of the
        // picked declares below.
        let declare_turn = prep::enter(&mut tickets, prep::Section::Declare);
        // With `VICTORY_ASYNC_COMPUTE`: the moves of textures out of states a
        // compute queue cannot leave, of the compute lists, which run first on
        // the direct queue ([`HostList::prelude`]).
        let mut handoffs: Vec<Option<ID3D12CommandList>> = Vec::new();
        for list in runs {
            // (A list none of the taken steps is in has none taken: the lookup
            // per copy and fill is left out for it.)
            let some_taken = own.iter().chain(group.iter().map(|(_, t)| t)).any(|t| t.has_list(list));
            list.run_deferred(&mut batch, &air, |i| some_taken && taken_by_own(list, i));
            firsts.push(lists.len());
            // (None unless `VICTORY_PRELUDE_UPLOADS=1`.)
            let uploads = list.prelude_uploads(&mut batch);
            let (handoff, prelude) = list.prelude(&uploads, &mut later);
            handoffs.extend(handoff.map(Some));
            if let Some(prelude) = prelude {
                lists.push(Some(prelude));
            }
            // The copies of the card's own memory (`HostList::card_fill`) go in front of the list that reads them.
            if let Some(copies) = list.card_copies() {
                lists.push(Some(copies));
            }
            lists.push(list.list.cast().ok());
        }
        if let Some(mips) = mips_list {
            handoffs.insert(0, Some(mips));
        }
        if !handoffs.is_empty() {
            let n = handoffs.len();
            lists.splice(0..0, handoffs);
            firsts.iter_mut().for_each(|first| *first += n);
        }
        stage.next("submit: the last refreshes");
        if group_pass::on() {
            // The fills go in the one pass of the last refreshes.
            batch.flush_with_fills(lean::Cause::End);
        } else {
            batch.fill_unhanded();
            batch.flush(lean::Cause::End);
        }
        // `VICTORY_FILLS_BESIDE`, `VICTORY_WRITES_BESIDE`: what the threads
        // were handed is done before the lists are sent (nothing in the air
        // with both off).
        batch.wait_beside();
        // What by-address memory stored into its arenas and directory at
        // this submission's steps, after the refresh in front of them, goes
        // into the CPU side now, before the sends take it from there
        // (`VICTORY_MEMORY_LAND_SENT=1`; empty without it). Bytes go title
        // memory -> arena -> CPU side -> send memory -> card: no hop is
        // added, the next submission's refresh of these pages moves here.
        // Without refreshes in front the flush above did it already.
        let landed = crate::memory::landed();
        if refresh_front() {
            for (shadow, from, to) in landed {
                if crate::watch::light() && lean::polled(lean::Poll::Landed, &shadow, from, to - from) {
                    continue;
                }
                let started = std::time::Instant::now();
                let copied = shadow.update(from, to - from);
                PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
                crate::memory::landed_read(copied);
            }
        }
        crate::watch::ask_once_end();
        split.part(2);
        prep::cut(&mut model, prep::SEC_STEPS);
        stage.next("submit: snapshots");
        // The snapshots of the ranges shaders may write, if they were left
        // for now (`crate::shadow::wide_back`): the refreshes are done, the
        // lists have not gone to the card.
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::shadow::take_snapshots();
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        }
        split.part(3);
        stage.next("submit: copies in the card's memory");
        // Copies in the card's memory: what changed on their CPU side goes
        // up ahead of the lists, and a compare of what the shaders may
        // write follows them in the same submission.
        let flown = late && relay();
        if flown && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
        }
        // What shaders may write through views they pick: last, so that no
        // refresh of this submission leaves it alone.
        let clock = std::time::Instant::now();
        let picked = crate::picked::declare(runs);
        for (shadow, at, len) in &picked.written {
            shadow.writing(*at, *len);
        }
        let declared = declared_writes(runs);
        let unmarked = unmarked_writes(runs);
        card_part(CardPart::DeclaredAndPicked, clock);
        drop(declare_turn);
        prep::cut(&mut model, prep::SEC_DECLARE);
        // T-D of `prep`: from the sync list to the send. (The flight goes in
        // the line in `send_late` after this returns: before a group is
        // prepared beside another that must come under this ticket too.)
        let send_turn = prep::enter(&mut tickets, prep::Section::Send);
        // With `VICTORY_ASYNC_COMPUTE`: what the compute queue was given may use
        // the old mappings; and the compute lists wait for the new ones.
        let any_compute = runs.iter().any(|r| r.engine == two_queues::Engine::Compute);
        let tail_compute = runs.last().is_some_and(|r| r.engine == two_queues::Engine::Compute);
        let mut tiles_ld = None;
        crate::sparse::send(self);
        if crate::memory::tile_maps_pending() {
            async_compute::before_tiles(self);
            crate::memory::flush_tile_maps(&self.queue);
            // Signalled for a submission without a compute part too: a
            // compute submission after it waits for the mappings once
            // ([`async_compute::note_tiles`]); `before_tiles` made the jobs
            // of earlier submissions go first, so the value follows theirs.
            if any_compute || async_compute::tracking() {
                tiles_ld = async_compute::signal_after(self);
                if let Some(v) = tiles_ld {
                    async_compute::note_tiles(v);
                }
            }
        }
        // With `VICTORY_CARD_BEHIND` the send thread does it ([`send_thread::Tail`]).
        let behind_it = flown
            && later.is_behind()
            && send_thread::card_behind()
            && (batch.placed.is_empty() || send_thread::placed_behind())
            && !any_compute
            && probe.is_none()
            && model.is_none()
            && !upcheck::on()
            && crate::shadow::cards();
        let mut tail = None;
        let mut card_late: Option<CardLate> = None;
        let card = if behind_it {
            let mut order = relay().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
            let taken = card_taken(order.as_deref_mut());
            drop(order);
            let (declared, written, looked, unmarked) = (declared.clone(), picked.written.clone(), picked.looked.clone(), unmarked.clone());
            let late_card: CardLate = Default::default();
            card_late = Some(late_card.clone());
            // What a tail takes of the CPU sides must be the bytes from before
            // the copies in the lists; of a copy no tail takes anything of, the
            // reference has its bytes now.
            let mut takes = Vec::new();
            join_ranges(
                &mut takes,
                taken.1.iter().flat_map(|(shadow, ranges)| {
                    let start = shadow.span().0 as usize;
                    ranges.iter().map(move |&(from, to)| (start + from, start + to))
                }),
            );
            send_thread::tail_takes(takes);
            let (late, now): (Vec<_>, Vec<_>) =
                std::mem::take(&mut batch.placed).into_iter().partition(|p| send_thread::takes_pending(p.1, p.1 + p.2.len()));
            for (shadow, at, bytes) in &now {
                shadow.placed_copy(*at, bytes);
            }
            let placed = (!late.is_empty()).then(|| send_thread::PlacedBehind::new(late));
            let what = send_thread::Tail::new(move |host| {
                let picked = crate::picked::Ranges { written, looked };
                let mut later = send_thread::Later::new(true);
                send_thread::put_when_taken(placed);
                let card = host.card_before(&declared, &unmarked, &picked, flown, false, false, Some(taken), &mut later)?;
                later.run(host);
                let check = card.check.clone();
                *late_card.lock().unwrap_or_else(|e| e.into_inner()) = Some(card);
                check
            });
            tail = Some((what, lists.len()));
            None
        } else {
            send_thread::wait_taken_at(2);
            self.card_before(&declared, &unmarked, &picked, flown, any_compute, tail_compute, None, &mut later)
        };
        if let Some(probe) = &probe {
            let finished = FINISHED.load(Ordering::Acquire);
            two_queues::place(probe, this_submission, card.is_some(), has_own, runs.len(), finished);
        }
        let clock = std::time::Instant::now();
        // The sends are taken: from here on the references hold what the
        // copies in the lists put.
        for (shadow, at, bytes) in batch.placed.drain(..) {
            shadow.placed_copy(at, &bytes);
        }
        card_part(CardPart::PlacedCopies, clock);
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        split.part(4);
        stage.next("submit: waiting for the heaps' records");
        let heaps_began = std::time::Instant::now();
        let heaps_round = if late && heaps_on_card() {
            heaps_synced.on_card(&self.device)
        } else {
            drop(heaps_synced);
            None
        };
        crate::port_journal::heaps_waited(heaps_began.elapsed().as_nanos() as u64, heaps_on);
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        split.part(15);
        let prepared = std::time::Instant::now();
        stage.next("submit: sending");
        // When it runs on the card (flight recorder, timeline).
        let stamp = lists.iter().any(Option::is_some).then(|| stamps::take(stamps::kind(ours))).flatten();
        if let Some((ahead, behind)) = stamp.and_then(stamps::lists) {
            if let Some(ahead) = ahead {
                lists.insert(0, Some(ahead));
                firsts.iter_mut().for_each(|first| *first += 1);
                tail.iter_mut().for_each(|t| t.1 += 1);
            }
            lists.push(Some(behind));
        }
        #[cfg(feature = "diagnostics")]
        let sending = crate::timeline::ticks();
        #[cfg(not(feature = "diagnostics"))]
        let sending = crate::flight::now();
        if late {
            *submitted += 1;
            hudless_submissions(*submitted);
            #[cfg(feature = "diagnostics")]
            if let Some([front, behind]) = self.span_lists() {
                lists.insert(0, Some(front));
                lists.push(Some(behind));
                firsts.iter_mut().for_each(|first| *first += 1);
                tail.iter_mut().for_each(|t| t.1 += 1);
            }
            let cuts: Vec<usize> = parts.iter().filter_map(|&n| firsts.get(n).copied()).collect();
            // The heaps' records not made yet: the card waits for them
            // ([`heaps_on_card`]); if it cannot be told to, this thread does.
            if let Some((fence, round)) = heaps_round
                && later.is_behind()
            {
                // `VICTORY_RECORD_BEHIND`: the wait is put on the queue by
                // the send thread, in this job, behind the work queued
                // before it and ahead of the lists: after the lists of earlier
                // jobs, as `wait_idle` made it here.
                let fence = fence.clone();
                later.push(move |host| {
                    // SAFETY: our queue; the fence is the records thread's.
                    if let Err(e) = unsafe { queue_wait(&host.queue, WaitSite::Heaps, &fence, round) } {
                        tracing::warn!(error = %e, id = "E-GPU-HOST-CARD-TOLD-WAIT-HEAPS", "the card was not told to wait for the heaps' records: waited for here");
                        crate::descriptor::wait_round(round);
                    }
                });
            } else if let Some((fence, round)) = heaps_round {
                // (After the lists an earlier job still has to send.)
                send_thread::wait_idle();
                // SAFETY: our queue; the fence is the records thread's.
                if let Err(e) = unsafe { queue_wait(&self.queue, WaitSite::Heaps, fence, round) } {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-CARD-TOLD-WAIT-HEAPS", "the card was not told to wait for the heaps' records: waited for here");
                    crate::descriptor::wait_round(round);
                }
            }
            // The lists go to the queue, and the fence is signalled behind
            // them, in `Job::run` (the same calls in the same order as they
            // were made here). With `VICTORY_SEND_THREAD=1` the send thread
            // does it while this one goes on to the flight's bookkeeping. The
            // flight still goes into the line from `send_late` and
            // `execute_own` after this returns, with the submission lock
            // held, so it is in the line before the next submission looks;
            // its fence value is not completed until the send thread has
            // signalled it, and every wait goes by completion.
            let fence = *submitted;
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                for list in runs {
                    list.deferred().indirect_trace.submitted(fence, &self.fence);
                }
            }
            // With `VICTORY_ASYNC_COMPUTE`: the calls to the two queues, and
            // the waits between them; none for a submission that goes as before.
            let calls = [
                runs.iter().filter(|r| r.engine == two_queues::Engine::Compute).map(|r| r.title_calls()).sum::<u64>(),
                runs.iter().map(|r| r.title_calls()).sum::<u64>(),
            ];
            let flown = match &probe {
                Some(probe) if async_compute::tracking() && !lists.is_empty() => async_compute::flight(async_compute::Sending {
                    number: this_submission,
                    fence,
                    lists: &lists,
                    cuts: &cuts,
                    probe,
                    steps: has_own,
                    card: card.is_some(),
                    sent_ld: card.as_ref().and_then(|c| c.sent_ld).max(tiles_ld),
                    heaps: heaps_round.map(|(fence, round)| (fence.clone(), round)),
                    finished: FINISHED.load(Ordering::Acquire),
                    calls,
                    spans: async_compute::plan_spans(card.iter().flat_map(|c| c.ranges.iter().map(|r| (&r.shadow, r.span.first, r.span.pieces)))),
                }),
                _ => None,
            };
            let mut job = send_thread::Job::new(lists, cuts, fence, card.as_ref().map_or(0, |c| c.sent_as)).with_before(later.take()).with_tail(tail).with_pieces(pieces_at);
            if let Some(flown) = flown {
                job = job.with_ops(flown.ops);
            }
            let job = job.timed(sending, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
            let signalled = if send_thread::on() {
                match send_thread::hand_over(job) {
                    Ok(()) => Ok(()),
                    // The thread is gone: sent here, as without it.
                    Err(mut job) => job.run(self),
                }
            } else {
                let mut job = job;
                job.run(self)
            };
            stage.next("submit: noting what is in the air");
            if let Err(e) = signalled {
                fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
            }
            split.part(5);
            drop(send_turn);
            if let Some(model) = model.take() {
                model.finish();
            }
            let back = crate::picked::with(declared, &picked.written);
            let mut texture_back_ranges = Vec::new();
            for list in runs {
                texture_back_ranges.extend(list.deferred().texture_backs.iter().map(crate::texback::Back::range));
            }
            let writes = runs.iter().flat_map(|l| l.deferred().writes.clone()).collect();
            SUBMISSION_US[0].fetch_add((prepared - started).saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock);
            let sent = Sent {
                number: this_submission,
                card,
                card_late,
                back,
                own: own.into_iter().chain(group.into_iter().map(|(_, t)| t)).collect(),
                texture_back_ranges,
                writes,
            };
            batch.give_back();
            working(was_working);
            return Some((submitted, sent));
        }
        // Diagnostics: each list on its own, timed (`VICTORY_GPU_TIMING`).
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timing_full() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        submitting(2, runs.len());
        for (i, group) in groups.iter().enumerate() {
            *submitted += 1;
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                for list in if timing_full() { &runs[i..=i] } else { runs } {
                    list.deferred().indirect_trace.submitted(*submitted, &self.fence);
                }
            }
            let started = std::time::Instant::now();
            // SAFETY: closed lists; the fence and event are ours.
            unsafe {
                {
                    let _phase = crate::freeze::enter("ExecuteCommandLists (the host queue)");
                    // New buffers of the lists, enqueued to be made resident
                    // (`VICTORY_RESIDENT_ASYNC`): the queue waits for them first.
                    paged_before(&self.queue, &HOST_PAGED);
                    pieces_queue::behind(&self.queue, pieces_at);
                    // A list runs only on a queue of its type: a compute list
                    // here removes the device (`async_compute::on` keeps the
                    // title's compute lists off this path).
                    debug_assert!(
                        group.iter().flatten().all(|l| l.GetType() != D3D12_COMMAND_LIST_TYPE_COMPUTE),
                        "a compute list reached the direct host queue"
                    );
                    self.queue.ExecuteCommandLists(group);
                }
                self.card_sent();
                LAST_SIGNALLED.fetch_max(*submitted, Ordering::Release);
                let waited = self
                    .queue
                    .Signal(&self.fence, *submitted)
                    .and_then(|()| self.fence.SetEventOnCompletion(*submitted, self.event));
                crate::timeline::sent(sending, *submitted, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
                match waited {
                    Ok(()) => {
                        working(false);
                        #[cfg(feature = "diagnostics")]
                        let _card = crate::timeline::card_wait(Some(*submitted));
                        let _phase = crate::freeze::enter("waiting for the card: a submission");
                        WaitForSingleObject(self.event, INFINITE);
                        stood(started);
                        working(true);
                    }
                    // As above: not waited for is not finished.
                    Err(e) => {
                        tracing::error!(error = %e, id = "E-GPU-HOST-HOST-SUBMISSION-WAITED", "host submission not waited for");
                        fail(format_args!("a host submission could not be waited for: {e}"));
                    }
                }
            }
            // With timing on each group is one of `runs` (and the compare
            // of copies in the card's memory, with the last): every
            // command's time on the card goes to the sums by pipeline.
            #[cfg(feature = "diagnostics")]
            if timing() {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                // Lite does not split the submission: its lists ran as one
                // group, and each one's times are read now.
                let ran = if timing_full() { &runs[i..=i] } else { runs };
                for list in ran {
                    for (ms, op) in list.slowest(frequency, usize::MAX) {
                        crate::copystat::command_took(&op, ms);
                    }
                }
            }
            // The lists' own times (`card_time`), read where they landed:
            // the group was waited for above, without the late wait.
            #[cfg(feature = "diagnostics")]
            {
                let ran = if timing_full() { &runs[i..=i] } else { runs };
                for list in ran {
                    list.report_list_time();
                }
            }
            // A submission of one list was never named here (`groups.len()
            // > 1` was the test): the two 50 ms lists of the gameplay
            // frame, each a submission of its own, printed nothing.
            #[cfg(feature = "diagnostics")]
            if timing_full() && started.elapsed() > std::time::Duration::from_millis(50) {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::warn!(ms = started.elapsed().as_millis(), commands, id = "E-GPU-HOST-SLOW-HOST-LIST", "slow host list");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::warn!(id = "E-GPU-HOST-SLOW-LIST-COMMAND-MS", "slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        hudless_submissions(*submitted);
        let _ = &firsts;
        FINISHED.fetch_max(this_submission, Ordering::AcqRel);
        bury(this_submission);
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        // The host resets a device whose submission runs for about 2 s.
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let ms = gpu.as_millis();
            let list_count = runs.len();
            trail(|| {
                let sample: Vec<&str> = pipelines.iter().take(8).map(String::as_str).collect();
                format!("slow host submission: {ms} ms over {list_count} lists, pipelines={sample:?}")
            });
            tracing::warn!(ms, lists = list_count, ?pipelines, id = "E-GPU-HOST-SLOW-HOST-SUBMISSION", "slow host submission");
        }
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        stage.next("submit: copying back");
        // What shaders wrote goes back before the bottom-of-pipe writes,
        // which tell the title the GPU is done; each range once per
        // submission, however many dispatches declared it (the world's
        // passes declare the same big ranges dozens of times).
        let copying = std::time::Instant::now();
        // For copies in the card's memory the compare has run there: the
        // pieces that differ are fetched and merged.
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = crate::picked::with(declared, &picked.written);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        // Nothing of this submission goes back to the title: no range of
        // shader writes, no value written when it is done. The wait for
        // such a one is only for order and for what the card still holds.
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            // Read backs first: a value written at the bottom of the pipe
            // may be what tells the title that they are there.
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock);
        // With the relay: nothing is in the air now, so no fetch still to
        // be merged is older than the sends to card copies so far, and
        // their notes can go.
        if relay() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        batch.give_back();
        working(was_working);
        None
    }

    /// With `VICTORY_D3D12_DRED`: the faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (or, in
    /// lists that never started, the pipelines they bind).
    fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            return String::new();
        };
        let mut text = String::new();
        // What the runtime says the removal was (hung, faulted, page fault), when it knows: the
        // device's own reason is the same HRESULT whichever it was.
        if let Ok(two) = self.device.cast::<ID3D12DeviceRemovedExtendedData2>() {
            // SAFETY: a plain query.
            let state = unsafe { two.GetDeviceState() };
            text.push_str(&format!("; device state {}", match state.0 {
                1 => "hung",
                2 => "fault",
                3 => "page fault",
                _ => "unknown",
            }));
        }
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
                #[cfg(feature = "diagnostics")]
                text.push_str(&crate::book::at_loss(va));
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            if !(dred_on() || dred_light()) {
                return text;
            }
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.raw()) == list);
                    let named = [
                        (!p.pCommandListDebugNameW.is_null()).then(|| p.pCommandListDebugNameW.to_string().unwrap_or_default()),
                        (!p.pCommandListDebugNameA.is_null()).then(|| {
                            std::ffi::CStr::from_ptr(p.pCommandListDebugNameA.cast()).to_string_lossy().into_owned()
                        }),
                    ]
                    .into_iter()
                    .flatten()
                    .next()
                    .unwrap_or_default();
                    text.push_str(&format!(" of \"{named}\""));
                    // Not one of the caller's: by the name.
                    #[cfg(feature = "diagnostics")]
                    let by_name = list_number(&named).and_then(|n| {
                        let all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                        all.get(&n).map(|(notes, pipelines, _)| (notes.upgrade(), pipelines.upgrade()))
                    });
                    #[cfg(feature = "diagnostics")]
                    let indirects = run.map(|r| r.indirects.clone()).or_else(|| {
                        let n = list_number(&named)?;
                        LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner()).get(&n)?.2.upgrade()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    #[allow(clippy::type_complexity)]
                    let by_name: Option<(Option<()>, Option<std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>>)> = None;
                    #[cfg(feature = "diagnostics")]
                    let noted = run.map(|r| r.notes.clone()).or_else(|| by_name.as_ref().and_then(|b| b.0.clone()));
                    let bound = run.map(|r| r.pipelines.clone()).or_else(|| by_name.as_ref().and_then(|b| b.1.clone()));
                    // The k-th marker command is the k-th note.
                    #[cfg(feature = "diagnostics")]
                    let markers: Vec<(u32, String)> = noted.map_or_else(Vec::new, |notes| {
                        let notes = notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    let markers: Vec<(u32, String)> = Vec::new();
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = fault_va;
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    }
                    #[cfg(feature = "diagnostics")]
                    if let Some(indirects) = indirects {
                        text.push_str(&indirects_around(history, done as usize, &indirects));
                    }
                    // (Without markers a list that stopped midway says what
                    // it may have been at only by what it binds.)
                    if (done == 0 || markers.is_empty())
                        && let Some(bound) = bound
                    {
                        let pipelines = bound.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    /// Moves the debug layer's messages into our log; returns the first
    /// error among them.
    pub(crate) fn log_messages(&self) -> Option<String> {
        let Some(queue) = &self.messages else {
            return None;
        };
        let mut first_error = None;
        // SAFETY: each message is read into a buffer of the size the queue
        // reports, then the queue is emptied.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(message_id = m.ID.0, severity = m.Severity.0, id = "E-GPU-HOST-D3D12", "D3D12: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    /// A host render target view of `resource`, valid until it is recorded.
    pub(crate) fn rtv(
        &self,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next_rtv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        if let (Some(r), Some(d)) = (resource, desc) {
            // SAFETY: a live resource.
            let own = unsafe { r.GetDesc() }.Format.0 as u32;
            crate::resource::note_cast("render target", own, d.Format.0 as u32);
        }
        // SAFETY: a slot of our heap and a live resource, or none with a
        // description (a typed null view).
        unsafe {
            let mut handle = self.rtvs.GetCPUDescriptorHandleForHeapStart();
            handle.ptr += (slot * self.rtv_size) as usize;
            self.device
                .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// A host depth view of `resource`, valid until it is recorded.
    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next_dsv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        // SAFETY: a slot of our heap and a live resource.
        unsafe {
            let mut handle = self.dsvs.GetCPUDescriptorHandleForHeapStart();
            handle.ptr += (slot * self.dsv_size) as usize;
            self.device
                .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// 1-descriptor shader-visible CBV/SRV/UAV fallback heap for directly-indexed root signatures.
    pub(crate) fn fallback_view_heap(&self) -> Option<&ID3D12DescriptorHeap> {
        self.fallback_view
            .get_or_init(|| {
                // SAFETY: plain 1-descriptor shader-visible heap + null SRV initialization.
                unsafe {
                    let heap: ID3D12DescriptorHeap = self
                        .device
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .ok()?;
                    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV::default(),
                        },
                    };
                    self.device.CreateShaderResourceView(
                        None,
                        Some(&desc),
                        heap.GetCPUDescriptorHandleForHeapStart(),
                    );
                    Some(heap)
                }
            })
            .as_ref()
    }

    /// 1-descriptor shader-visible Sampler fallback heap for directly-indexed root signatures.
    pub(crate) fn fallback_sampler_heap(&self) -> Option<&ID3D12DescriptorHeap> {
        self.fallback_sampler
            .get_or_init(|| {
                // SAFETY: plain 1-descriptor shader-visible sampler heap initialization.
                unsafe {
                    let heap: ID3D12DescriptorHeap = self
                        .device
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .ok()?;
                    let desc = D3D12_SAMPLER_DESC {
                        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    };
                    self.device
                        .CreateSampler(&desc, heap.GetCPUDescriptorHandleForHeapStart());
                    Some(heap)
                }
            })
            .as_ref()
    }
}

impl HostList {
    /// The timestamp heap and its read-back buffer (diagnostics, timing on).
    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                // SAFETY: plain object creation.
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                Some((heap?, back?))
            })
            .as_ref()
    }

    /// Adds the times of this list's commands to the sums by pipeline
    /// (diagnostics, timing on, after the list ran): for lists that ran in
    /// flights, which nothing waited for one by one.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn report_times(&self) {
        if !timing() {
            return;
        }
        let Some(host) = host() else { return };
        // SAFETY: a plain query.
        let frequency = unsafe { host.queue.GetTimestampFrequency() }.unwrap_or(1);
        for (ms, op) in self.slowest(frequency, usize::MAX) {
            crate::copystat::command_took(&op, ms);
        }
    }

    /// The noted commands that took longest on the GPU, longest first, as
    /// (milliseconds, text) (diagnostics, timing on, after the list ran).
    #[cfg(feature = "diagnostics")]
    fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        // A list not resolved in its last recording (timing switched on or
        // off while it was recorded) has no stamps of its own.
        if !self.resolved.load(Ordering::Acquire) {
            return Vec::new();
        }
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        // SAFETY: a read-back buffer the finished list resolved into.
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                (ticks as f64 * 1e3 / frequency.max(1) as f64, notes[i].0.chars().take(300).collect())
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    pub(crate) fn close(&self) {
        self.close_bookkeeping();
        if let Err(e) = self.list.close() {
            fail(format_args!(
                "a host command list did not close ({e}): a command recorded into it was invalid"
            ));
        }
    }

    /// [`HostList::close`] up to the D3D12 close: what the list's steps
    /// summarize to and the like, which the submission reads next. The list
    /// itself is closed by the caller (`VICTORY_RECORD_BEHIND`: by the send
    /// thread, after the commands it still has to record).
    pub(crate) fn close_bookkeeping(&self) {
        let _closing = crate::timeline::span("closing a host list");
        self.left_open[0].store(0, Ordering::Release);
        self.flush_indirect();
        self.twins_to_depth();
        self.textures_back();
        self.own_back();
        if crate::copyback::armed() {
            let wrote = std::mem::take(&mut self.deferred().card_written);
            crate::copyback::at_close(self, wrote);
        }
        let scratch = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((scratch, _)) = scratch {
            self.indirect_common(&scratch);
        }
        self.batches_common();
        self.arena_common();
        self.card_fill_common();
        self.card_budget_out();
        if !coming_late() {
            self.take_coming();
        }
        // The steps are final unless refreshes are still to come: what the
        // submissions would walk them for is made here, off their thread.
        self.summarize();
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
            self.resolved.store(true, Ordering::Release);
        }
        #[cfg(feature = "diagnostics")]
        self.close_mesh_stats();
        #[cfg(feature = "diagnostics")]
        self.stamp_end();
    }

    /// `work` finds, on a thread of ours, refreshes that belong at this
    /// place among the list's steps; they are there when the list is closed.
    pub(crate) fn refreshes_coming(&self, work: impl FnOnce() -> Vec<aside::Refresh> + Send + 'static) {
        self.take_coming();
        let at = self.deferred().copies.len();
        let coming = aside::begin(work);
        *self.coming.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, coming));
    }

    /// Whether the heap pass's refreshes are still to come for this list.
    fn has_coming(&self) -> bool {
        self.coming.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// The refreshes that were still to come are put among the steps.
    fn take_coming(&self) {
        let Some((at, coming)) = self.coming.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let found = coming.wait();
        let mut deferred = self.deferred();
        let at = at.min(deferred.copies.len());
        deferred
            .copies
            .splice(at, found.into_iter().map(|(shadow, from, to)| Step::Refresh(shadow, from as usize, (to - from) as usize)));
    }

    /// A new host list for one of the title's lists (`crate::list::detach`),
    /// open and empty as it was made or reset: left so, for the title's next
    /// call on its list, a reset, which then has nothing to undo
    /// ([`fresh_open`]); or closed now, as before.
    ///
    /// Each of the title's lists got a new host list at every submission,
    /// closed at once on the submitting thread (an empty list's close, some
    /// 5 us in the driver, 200 a frame) and reset again by the title's reset
    /// (allocator and list) after the reset that made it ready for reuse.
    pub(crate) fn leave_open(&self) {
        if !fresh_open() {
            self.close();
            return;
        }
        // (The marks first: a reset that sees the list left open sees them.)
        self.left_open[1].store(self.epoch() + 1, Ordering::Relaxed);
        self.left_open[0].store(self.title_calls() + 1, Ordering::Release);
        FRESH_OPEN[0].fetch_add(1, Ordering::Relaxed);
    }

    /// A host list taken from one of the title's lists to run
    /// (`crate::list::detach`): closed first if it was left open
    /// ([`HostList::leave_open`]), as it is when the title submits its list
    /// again without a reset.
    pub(crate) fn close_if_left_open(&self) {
        if self.left_open[0].load(Ordering::Acquire) != 0 {
            FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
            self.close();
        }
    }

    /// Whether the list is as [`HostList::leave_open`] left it: nothing was
    /// recorded into it since, as far as its title calls and its epoch say.
    /// It is no longer marked so; one left open that something was recorded
    /// into is closed here, for the reset that follows.
    fn still_left_open(&self) -> bool {
        let calls = self.left_open[0].swap(0, Ordering::AcqRel);
        let epoch = self.left_open[1].swap(0, Ordering::Relaxed);
        if calls == 0 {
            return false;
        }
        if calls == self.title_calls() + 1 && epoch == self.epoch() + 1 {
            return true;
        }
        FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
        // (Closed by the reset that follows, `rec::Rec::recycle`.)
        false
    }

    /// Only after the list's last submission finished (every one is waited
    /// for).
    pub(crate) fn reset(&self) {
        // Before the epoch moves on below.
        let left_open = self.still_left_open();
        self.changed_something();
        self.holding.store(false, Ordering::Relaxed);
        *self.indirect_run.lock().unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _resetting = crate::timeline::span("resetting a host list");
        self._alive.used();
        self.upscale.store(0, Ordering::Relaxed);
        crate::streamline::hudless_discarded(self.take_hudless());
        *self.coming.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.deferred() = Deferred::default();
        self.budget.reset();
        for seen in &self.bound_seen {
            seen.store(0, Ordering::Relaxed);
        }
        self.heap_seen.store(0, Ordering::Relaxed);
        for seen in &self.use_seen {
            seen.store(0, Ordering::Relaxed);
        }
        self.states.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.arena_state.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.card_fill.lock().unwrap_or_else(|e| e.into_inner()).reset(self.engine);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        #[cfg(feature = "diagnostics")]
        self.indirects.lock().unwrap_or_else(|e| e.into_inner()).clear();
        #[cfg(feature = "diagnostics")]
        {
            self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.resolved.store(false, Ordering::Release);
        }
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            (scratch.current, scratch.used) = (0, 0);
            // Every submission of the list has run: nothing reads its
            // scratch memory any more, and the next list to ask takes it.
            if scratch_pool() {
                give_chunks(std::mem::take(&mut scratch.chunks));
            }
        }
        // Its prelude has run too: another list's next submission takes it.
        if prelude_pool()
            && let Some(prelude) = lock(&self.prelude).take()
        {
            prelude.recycle();
            let mut spare = lock(prelude_pool_of(self.engine));
            if spare.len() < PRELUDES_KEPT {
                spare.push(prelude);
            }
        }
        // (The handoff is a direct list whatever the list is.)
        if let Some(handoff) = lock(&self.handoff).take()
            && prelude_pool()
        {
            handoff.recycle();
            let mut spare = lock(&PRELUDES);
            if spare.len() < PRELUDES_KEPT {
                spare.push(handoff);
            }
        }
        // Empty since it was made or last reset: nothing was recorded
        // (`HostList::leave_open`).
        if left_open {
            FRESH_OPEN[1].fetch_add(1, Ordering::Relaxed);
        } else {
            // (The list is not executing.)
            self.list.recycle();
        }
        // Open and empty either way: its first stamp, or the one it has.
        #[cfg(feature = "diagnostics")]
        self.stamp_start(!left_open);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
    }

    /// Something changed in this list that bringing a draw's textures and
    /// buffers up to date depends on: a texture's state, a twin, what was
    /// refreshed.
    pub(crate) fn changed_something(&self) {
        self.epoch.store(next_epoch(), Ordering::Relaxed);
    }

    /// See [`HostList::changed_something`].
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// A title call that may record into the list (all but indirect
    /// executions and calls that only change what the next draw or dispatch
    /// binds, `crate::list`): the indirect execution held back, if one is,
    /// is recorded first ([`crate::indirect::merge`]).
    pub(crate) fn title_call(&self) {
        self.title_calls.fetch_add(1, Ordering::Relaxed);
        self.flush_indirect();
    }

    /// The title calls recorded into the list so far.
    pub(crate) fn title_calls(&self) -> u64 {
        self.title_calls.load(Ordering::Relaxed)
    }

    /// Records the indirect execution held back, if one is: before
    /// anything else is recorded into the list.
    pub(crate) fn flush_indirect(&self) {
        if self.holding.load(Ordering::Relaxed) {
            self.record_held(&mut self.indirect_run());
        }
    }

    /// As [`HostList::flush_indirect`], with the list's run in hand.
    pub(crate) fn record_held(
        &self,
        run: &mut Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>,
    ) {
        if let Some((run, held)) = run.as_mut()
            && let Some(held) = held.take()
        {
            self.holding.store(false, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                let traces = std::mem::take(&mut self.deferred().indirect_trace.held);
                for trace in traces {
                    trace.record_held(self, &held.buffer, run);
                }
            }
            #[cfg(feature = "diagnostics")]
            let stats = crate::indirect::stats::begin_held(self, held.stats.as_ref(), run.records);
            held.record(&self.list, run);
            #[cfg(feature = "diagnostics")]
            self.end_mesh_stats(stats);
        }
    }

    /// The list's run of indirect executions ([`crate::indirect::merge`]).
    pub(crate) fn indirect_run(
        &self,
    ) -> crate::light::LightGuard<'_, Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>> {
        self.indirect_run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list's run holds its execution back from here on.
    pub(crate) fn hold_indirect(&self) {
        self.holding.store(true, Ordering::Relaxed);
    }

    /// Whether any deferred steps or texture state transitions have been
    /// recorded into this list since creation or its last [`HostList::reset`].
    pub(crate) fn has_recorded_work(&self) -> bool {
        !self.deferred().copies.is_empty()
            || !self.states.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// `wanted` (a host state) as this list may take it: as it is for a direct
    /// list; for a compute list only its compute bits, the pixel shader read
    /// as the non-pixel one ([`async_compute::for_compute`]).
    fn for_engine(&self, wanted: u32) -> u32 {
        match self.engine {
            two_queues::Engine::Direct => wanted,
            two_queues::Engine::Compute => async_compute::for_compute(wanted),
        }
    }

    /// Moves a title texture's host copy to `wanted` (a host state) in this
    /// list: the host texture, the state it leaves and the one it takes (a
    /// compute list cannot take a pixel shader's), if that is a change.
    /// The list's first use of a texture records nothing: its prelude brings
    /// the texture there at submission.
    pub(crate) fn transition(
        &self,
        resource: crate::object::This,
        wanted: u32,
    ) -> Option<(&'static ID3D12Resource, u32, u32)> {
        let copy = crate::resource::host_copy(resource)?;
        // SAFETY: as in `crate::resource::host_resource`; the list's states
        // hold the copy from here on.
        let texture: &'static ID3D12Resource = unsafe { &*std::ptr::from_ref(&copy.texture) };
        let wanted = at_rest(&copy, self.for_engine(legal_for(copy.flags(), wanted)));
        let key = std::sync::Arc::as_ptr(&copy) as usize;
        let moved = {
            let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
            match states.entry(key) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert((wanted, wanted, copy));
                    self.changed_something();
                    None
                }
                std::collections::hash_map::Entry::Occupied(mut o) => {
                    let before = std::mem::replace(&mut o.get_mut().1, wanted);
                    if before != wanted {
                        self.changed_something();
                    }
                    (before != wanted).then_some((texture, before, wanted))
                }
            }
        };
        // Noted after the states' lock is let go: `has_recorded_work` takes
        // the two the other way round.
        if crate::copyskip::skip_on() && crate::copyskip::writes(wanted) {
            self.deferred().wrote.insert(key);
        }
        if crate::copyback::armed() && crate::copyskip::writes(wanted) {
            self.deferred().card_written.insert(key);
        }
        moved
    }

    /// Whether this list took host copy `copy` to a state something writes
    /// in, so far (`VICTORY_COPY_SKIP`).
    pub(crate) fn wrote_in_list(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> bool {
        self.deferred().wrote.contains(&(std::sync::Arc::as_ptr(copy) as usize))
    }

    /// The prelude records `copy` if the stamps say it is due
    /// ([`crate::texture::alias`]).
    pub(crate) fn defer_alias(&self, copy: crate::texture::AliasCopy) {
        self.deferred().aliases.push(copy);
        self.changed_something();
    }

    /// Moves host texture `copy` to `wanted` (a host state) in this list,
    /// as [`HostList::transition`] does a title resource's host copy, and
    /// records the barrier: for textures that are not a title resource's
    /// host copy (colour twins) and for the copies between the two.
    fn settle(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let wanted = at_rest(copy, self.for_engine(legal_for(copy.flags(), wanted)));
        self.changed_something();
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let before = match states.entry(std::sync::Arc::as_ptr(copy) as usize) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((wanted, wanted, copy.clone()));
                None
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let before = std::mem::replace(&mut o.get_mut().1, wanted);
                (before != wanted).then_some(before)
            }
        };
        drop(states);
        // A colour twin or a depth texture moved to a write state here is
        // written as much as one moved by `transition`.
        if crate::copyskip::skip_on() && crate::copyskip::writes(wanted) {
            self.deferred().wrote.insert(std::sync::Arc::as_ptr(copy) as usize);
        }
        if crate::copyback::armed() && crate::copyskip::writes(wanted) {
            self.deferred().card_written.insert(std::sync::Arc::as_ptr(copy) as usize);
        }
        if let Some(before) = before {
            let barrier = transition(
                &copy.texture,
                D3D12_RESOURCE_STATES(before as i32),
                D3D12_RESOURCE_STATES(wanted as i32),
            );
            // SAFETY: an open list and a live texture.
            unsafe { self.list.ResourceBarrier(&[barrier]) };
        }
    }

    /// A use of title texture `resource` about to be recorded, if it is a
    /// depth texture with a colour twin (false if it is not): of the twin
    /// (`colour`: unordered access) or of the depth texture (depth target,
    /// clear, shader read, copy, resolve), writing it or only reading. The
    /// side used is first brought up to date: by a copy recorded here if
    /// this list wrote the other side since, by the list's prelude if the
    /// list uses the side as it finds it. The twin is left in the
    /// unordered access state; the caller moves the depth texture to the
    /// state its use needs, as for any texture. A twin still ahead when the
    /// list closes is copied then (`twins_to_depth`).
    /// shortcut: every depth target bound for a draw counts as written
    /// (also when the draw only tests), and every unordered access view a
    /// shader names as written; views a shader picks from the heap by a
    /// computed index are not seen here at all.
    pub(crate) fn twin_use(
        &self,
        resource: crate::object::This,
        colour: bool,
        write: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        // Asked for every texture a draw reads: most have no twin.
        let Some(twin) = crate::resource::twin(resource) else {
            return false;
        };
        let Some(depth) = crate::resource::host_copy(resource) else {
            return false;
        };
        let side = usize::from(colour);
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let u = twins
            .entry(std::sync::Arc::as_ptr(&twin) as usize)
            .or_insert_with(|| TwinUse {
                depth: depth.clone(),
                twin: twin.clone(),
                needs: [false; 2],
                behind: [None; 2],
                writing: false,
                late: false,
            });
        let was = (u.needs, u.behind, u.writing);
        let copy = match u.behind[side] {
            Some(behind) => behind,
            None => {
                u.needs[side] = true;
                false
            }
        };
        u.behind[side] = Some(false);
        match (write, colour) {
            // Shaders write the twin when the draw or dispatch runs: what
            // the same one reads of the depth texture is prepared before
            // (`twins_written`).
            (true, true) => {
                u.writing = true;
                self.twins_writing.store(true, Ordering::Relaxed);
            }
            (true, false) => u.behind[1] = Some(true),
            (false, _) => {}
        }
        if was != (u.needs, u.behind, u.writing) || copy || colour {
            self.changed_something();
        }
        // shortcut: the depth plane's twin is not drawn into the plane
        // here: the pass sets a pipeline and a target of ours, which a list
        // still recording the title's commands cannot take. This use sees
        // the plane as it was; the pass runs when the list closes
        // (`twins_to_depth`). Counted.
        if copy && !colour && twin.plane.is_some() {
            u.late = true;
            crate::resource::PLANES[2].fetch_add(1, Ordering::Relaxed);
        }
        drop(twins);
        if copy {
            self.twin_copy(&depth, &twin, colour);
        } else if colour {
            self.settle(&twin.colour, UNORDERED_ACCESS);
        }
        // The depth plane's twin is written through unordered access too.
        if colour && let Some(plane) = &twin.plane {
            self.settle(plane, UNORDERED_ACCESS);
        }
        true
    }

    /// Records the pass that draws the twin of the depth plane of `depth`
    /// into the plane, if `twin` has one, with the moves to the states the
    /// pass needs; the twin is left in the unordered access state. Only
    /// for a list that records nothing of the title's afterwards
    /// (`record_plane_pass`).
    fn pass_plane(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &crate::resource::Twin,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const DEPTH_WRITE: u32 = 0x10;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        let Some(plane) = &twin.plane else { return };
        if self.engine == two_queues::Engine::Compute {
            // A draw cannot be recorded in a compute list.
            async_compute::unsupported("a depth texture's plane twin is drawn in a compute list");
            return;
        }
        self.settle(depth, DEPTH_WRITE);
        self.settle(plane, PIXEL_SHADER_RESOURCE);
        record_plane_pass(&self.list, &depth.texture, &plane.texture);
        self.settle(plane, UNORDERED_ACCESS);
    }

    /// Records the copy of a depth texture into its colour twin (`colour`)
    /// or of the twin into the depth texture, with the moves to the copy
    /// states. The twin is left in the unordered access state.
    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &crate::resource::Twin,
        colour: bool,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let (from, to) = if colour {
            (depth, &twin.colour)
        } else {
            (&twin.colour, depth)
        };
        self.settle(from, COPY_SOURCE);
        self.settle(to, COPY_DEST);
        record_twin_copy(&self.list, &depth.texture, twin, colour);
        self.settle(&twin.colour, UNORDERED_ACCESS);
    }

    /// Before the list closes: the depth textures whose twins it wrote last
    /// are given what was written, and left readable by shaders. Shaders
    /// that pick a view from the heap by a computed index are not seen by
    /// `twin_use` and read the depth texture in lists that never name it
    /// (in a captured frame of the title no table names a shadow
    /// map for reading but the pass that fills the next one).
    fn twins_to_depth(&self) {
        const SHADER_RESOURCE: u32 = 0x40 | 0x80;
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let written: Vec<_> = twins
            .values_mut()
            .filter(|u| u.behind[0] == Some(true) || u.late)
            .map(|u| {
                // Not copied again if the list copied since the last write
                // and only the depth plane's pass is left.
                let copy = u.behind[0] == Some(true);
                u.behind[0] = Some(false);
                u.late = false;
                (u.depth.clone(), u.twin.clone(), copy)
            })
            .collect();
        drop(twins);
        for (depth, twin, copy) in &written {
            if *copy {
                self.twin_copy(depth, twin, false);
            }
            // Nothing of the title's is recorded after this: the pass may
            // leave its own pipeline and target set.
            self.pass_plane(depth, twin);
            self.settle(depth, SHADER_RESOURCE);
        }
    }

    /// A draw or dispatch being prepared writes title texture `resource`
    /// through unordered access: if it is of a kind copied back
    /// ([`crate::texback`]), the list copies it when it closes.
    pub(crate) fn texture_written(&self, resource: crate::object::This) {
        if !crate::texback::wanted(resource) {
            return;
        }
        let mut deferred = self.deferred();
        if !deferred.back_wanted.iter().any(|target| target.owner() == resource as usize)
            && let Some(target) = crate::texback::Target::new(resource)
        {
            deferred.back_wanted.push(target);
        }
    }

    /// Copies subresource `subresource` of `copy` into `buffer` at `footprint`, at this place of the list
    /// ([`crate::copyback`]).
    pub(crate) fn copy_into_buffer(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        subresource: u32,
        buffer: &ID3D12Resource,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ) {
        const COPY_SOURCE: u32 = 0x800;
        self.settle(copy, COPY_SOURCE);
        crate::copyback::record(&self.list, &copy.texture, subresource, buffer, footprint);
    }

    pub(crate) fn hold_copy_back(&self, kept: std::sync::Arc<crate::copyback::Kept>) {
        self.deferred().copy_back.kept.push(kept);
    }

    pub(crate) fn hold_item(&self, item: std::sync::Arc<dyn std::any::Any + Send + Sync>) {
        self.deferred().copy_back.item(item);
    }

    /// Before the list closes: the textures its shaders wrote that are copied
    /// back go into read-back buffers ([`crate::texback::record`]).
    fn textures_back(&self) {
        const COPY_SOURCE: u32 = 0x800;
        let wanted = std::mem::take(&mut self.deferred().back_wanted);
        for target in wanted {
            self.settle(&target.copy, COPY_SOURCE);
            if let Some(back) = crate::texback::record(&self.list, target) {
                self.deferred().texture_backs.push(back);
            }
        }
    }

    /// The textures that rest in a state of their own between lists (the
    /// object at a loaded mip handle: `crate::resource` `HostTexture::rest`)
    /// go back to it at the end of the list: the next list, and the drain of
    /// the handles (`mips_queue`), find them there.
    fn own_back(&self) {
        let mut barriers = Vec::new();
        {
            let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
            for (_, last, copy) in states.values_mut() {
                if let Some(rest) = copy.rest
                    && *last != rest
                {
                    barriers.push(transition(
                        &copy.texture,
                        D3D12_RESOURCE_STATES(*last as i32),
                        D3D12_RESOURCE_STATES(rest as i32),
                    ));
                    *last = rest;
                }
            }
        }
        if !barriers.is_empty() {
            self.changed_something();
            // SAFETY: an open list and live textures.
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
    }

    /// The draw or dispatch just prepared is recorded: the twins it writes
    /// now hold what their depth textures lack.
    pub(crate) fn twins_written(&self) {
        // `VICTORY_TWINS_WRITTEN_FLAG` (on unless `0`, live; was off): most
        // draws write no twin, and the lock and the walk of the map found
        // nothing to do (0.6 % of the recording threads, f-prof-1129-1107;
        // the in-run A/B read -0.04 ms, flat, but the list threads' CPU is
        // what the machine is short of). The mark is set before the draw's
        // `twins_written` on this thread, so a clear flag here is exact;
        // set after, the next call takes it.
        let flag = crate::toggled!("VICTORY_TWINS_WRITTEN_FLAG");
        if flag && !self.twins_writing.swap(false, Ordering::Relaxed) {
            return;
        }
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        for u in twins.values_mut().filter(|u| u.writing) {
            u.writing = false;
            u.behind[0] = Some(true);
            self.changed_something();
        }
    }

    /// At submission: the list that moves each texture this list uses from
    /// its real state to the one the list starts with; the textures' real
    /// states become those the list ends with. For depth textures with a
    /// colour twin it first copies the side the list uses as it finds it
    /// from the other, if a list submitted earlier left it behind. Title
    /// textures whose upload is decided at submission (`uploads`,
    /// `crate::texture::prelude_uploads`) are copied into their host copies
    /// here, right before the list runs (Belobug/VIctory-Belobug-AMD
    /// 5d6bd84).
    ///
    /// For a compute list (`VICTORY_ASYNC_COMPUTE`) the moves a compute queue
    /// may not make (out of or into a drawing state) of the textures the list
    /// names are recorded in another list, a direct one, which comes back
    /// first and runs ahead of the list on the direct queue; the prelude
    /// proper is a compute list. The moves of one texture stay in their
    /// order: a texture the list names is in a drawing state only if no
    /// earlier list of the submission named it (the lists of a compute queue
    /// leave every texture in a compute state). The copies (twins, uploads)
    /// are not split that way: a texture in a drawing state that a copy
    /// moves to a copy state and back is moved, copied and moved back by one
    /// direct list in place of the compute prelude, so that the copy runs
    /// with the texture in the copy state and behind the lists before it.
    ///
    /// With `later` behind (`VICTORY_RECORD_BEHIND`) and no uploads the
    /// recording itself (the allocator's reset, the moves, the twin and alias
    /// copies, the close) is the send thread's, at the start of the job that
    /// sends this list; every decision above it and the states' swap are made
    /// here, and the textures the commands name are held by the work (or by
    /// the list's states, which stay until the list is reset after landing).
    fn prelude(
        &self,
        uploads: &[(crate::texture::PreludeUpload, bool)],
        later: &mut send_thread::Later,
    ) -> (Option<ID3D12CommandList>, Option<ID3D12CommandList>) {
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let host_state = |state: u32| D3D12_RESOURCE_STATES(state as i32);
        let compute = self.engine == two_queues::Engine::Compute;
        // The move, and whether a compute queue may make it.
        let moved = |texture: &ID3D12Resource, from: u32, to: u32| {
            (
                transition(texture, host_state(from), host_state(to)),
                async_compute::compute_legal(from) && async_compute::compute_legal(to),
            )
        };
        // Before the states' lock: `has_recorded_work` takes the two the
        // other way round.
        let (wrote, aliases) = if crate::copyskip::skip_on() {
            let deferred = self.deferred();
            (deferred.wrote.clone(), deferred.aliases.clone())
        } else {
            Default::default()
        };
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        // The copies (depth texture, twin, whether into the twin); the
        // sides are then as this list leaves them.
        let mut syncs = Vec::new();
        let twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        for u in twins.values() {
            let real = u.twin.behind.load(Ordering::Relaxed);
            let mut behind = [real & 1 != 0, real & 2 != 0];
            for side in [0, 1] {
                if u.needs[side] && behind[side] {
                    syncs.push((u.depth.clone(), u.twin.clone(), side == 1));
                    behind = [false; 2];
                }
            }
            let left = [0, 1].map(|side| u.behind[side].unwrap_or(behind[side]));
            let left = u32::from(left[0]) | (u32::from(left[1]) << 1);
            u.twin.behind.store(left, Ordering::Relaxed);
        }
        drop(twins);
        // The alias copies (`VICTORY_COPY_SKIP`): due unless neither
        // texture was written since the last copy into the view, as the
        // lists before this one in submission order left the stamps. What
        // this prelude itself writes first (the twin copies into a depth
        // texture or a colour twin, the uploads) counts for this list's
        // reads, which come after it; what the list's own commands write,
        // and a texture at rest in a write state (a shader may have written
        // it through a view no list saw), count for the lists after it.
        let mut due_aliases = Vec::new();
        if crate::copyskip::skip_on() {
            for (depth, twin, colour) in &syncs {
                if *colour { &twin.colour } else { depth }.mark_written();
            }
            for (upload, _) in uploads {
                upload.copy.mark_written();
            }
            for alias in aliases {
                if alias.due() {
                    crate::copyskip::alias_recorded();
                    due_aliases.push(alias);
                } else {
                    crate::copyskip::alias_skipped();
                }
            }
            for key in &wrote {
                if let Some((_, _, copy)) = states.get(key) {
                    copy.mark_written();
                }
            }
            // The state read here is the one the previous list left, as the
            // swap below has not run yet.
            for (_, _, copy) in states.values() {
                if crate::copyskip::writes(copy.state.load(Ordering::Relaxed)) {
                    copy.mark_written();
                }
            }
        }
        // A copy runs with its textures in the copy states: each moves
        // there from its real state, and from there to the state the list
        // starts with (back to its real state if the list does not use it).
        let mut to_copy = Vec::new();
        let mut barriers = Vec::new();
        let mut copying = std::collections::HashMap::new();
        let pairs = syncs
            .iter()
            .map(|(depth, twin, colour)| if *colour { (depth, &twin.colour) } else { (&twin.colour, depth) });
        for (from, to) in pairs {
            for (texture, state) in [(from, COPY_SOURCE), (to, COPY_DEST)] {
                let key = std::sync::Arc::as_ptr(texture) as usize;
                let real = texture.state.load(Ordering::Relaxed);
                copying.insert(key, state);
                if real != state {
                    to_copy.push(moved(&texture.texture, real, state));
                    if !states.contains_key(&key) {
                        barriers.push(moved(&texture.texture, state, real));
                    }
                }
            }
        }
        // The uploads decided at submission: each host copy to the copy
        // destination state, and from there to the state the list starts
        // with (back to its real state if the list does not use it).
        let mut aliasing = Vec::new();
        for (upload, first_upload) in uploads {
            let copy = &upload.copy;
            let key = std::sync::Arc::as_ptr(copy) as usize;
            // A texture cut from a block may lie where another did: what the
            // card holds of that one is done with before the first upload
            // into this one.
            if crate::pool::on() && *first_upload {
                aliasing.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: std::mem::ManuallyDrop::new(None),
                            // SAFETY: a borrowed pointer the barrier never releases.
                            pResourceAfter: unsafe { std::mem::transmute_copy(&copy.texture) },
                        }),
                    },
                });
            }
            let real = copying.get(&key).copied().unwrap_or_else(|| copy.state.load(Ordering::Relaxed));
            if real != COPY_DEST {
                to_copy.push(moved(&copy.texture, real, COPY_DEST));
                if !states.contains_key(&key) {
                    barriers.push(moved(&copy.texture, COPY_DEST, real));
                }
            }
            copying.insert(key, COPY_DEST);
        }
        // The alias copies come after the uploads in the recording (the
        // old path recorded them in the list, after the prelude's
        // uploads), each with its source and view in the copy states. A
        // texture already in the other copy state (an upload went into the
        // source, a view is the source of another alias) is moved for this
        // copy alone and back, so that every texture is moved once in the
        // first group of moves and none twice in one call.
        let mut alias_copies = Vec::new();
        for alias in due_aliases {
            let (mut before, mut after) = (Vec::new(), Vec::new());
            for (texture, state) in [(&alias.from, COPY_SOURCE), (&alias.to, COPY_DEST)] {
                let key = std::sync::Arc::as_ptr(texture) as usize;
                match copying.get(&key).copied() {
                    None => {
                        let real = texture.state.load(Ordering::Relaxed);
                        copying.insert(key, state);
                        if real != state {
                            to_copy.push(moved(&texture.texture, real, state));
                            if !states.contains_key(&key) {
                                barriers.push(moved(&texture.texture, state, real));
                            }
                        }
                    }
                    Some(now) if now == state => {}
                    Some(now) => {
                        before.push(transition(&texture.texture, host_state(now), host_state(state)));
                        after.push(transition(&texture.texture, host_state(state), host_state(now)));
                    }
                }
            }
            alias_copies.push((alias, before, after));
        }
        barriers.extend(states.iter().filter_map(|(key, (first, last, copy))| {
            let real = copy.state.swap(*last, Ordering::Relaxed);
            let real = copying.get(key).copied().unwrap_or(real);
            (real != *first).then(|| moved(&copy.texture, real, *first))
        }));
        // Not held while recording: a copy that stalls in the driver, and
        // the line `VICTORY_STALL_LOG` writes about it, are no reason to
        // keep the list's states from the threads that ask.
        drop(states);
        if barriers.is_empty() && syncs.is_empty() && alias_copies.is_empty() && uploads.is_empty() {
            return (None, None);
        }
        // The moves of a compute list a compute queue cannot make, apart. A
        // texture's move into the copy state and the move back out of it are
        // one unit: both are legal for a compute queue or neither is (they
        // share the real state, and the copy states are compute states), and
        // the copy between them has to run with the texture in the copy
        // state. Split into the handoff, which runs at the front of the
        // submission, and the compute prelude, which runs behind the lists
        // before it, the pair would put the texture back in its drawing
        // state before the copy. So when any move into a copy state is
        // illegal for compute, the whole prelude (the moves, the twin copies,
        // the uploads, the moves back) is a direct list in the place of the
        // compute prelude, in order, and the compute list waits for it
        // behind the usual signal between two segments.
        let direct_prelude = compute && to_copy.iter().any(|m| !m.1);
        let (to_copy, handoff_copy): (Vec<_>, Vec<_>) = if direct_prelude {
            (to_copy, Vec::new())
        } else {
            to_copy.into_iter().partition(|m| !compute || m.1)
        };
        let (barriers, handoff_barriers): (Vec<_>, Vec<_>) = if direct_prelude {
            (barriers, Vec::new())
        } else {
            barriers.into_iter().partition(|m| !compute || m.1)
        };
        let (to_copy, barriers): (Vec<_>, Vec<_>) =
            (to_copy.into_iter().map(|m| m.0).collect(), barriers.into_iter().map(|m| m.0).collect());
        let handoff: Vec<D3D12_RESOURCE_BARRIER> =
            handoff_copy.into_iter().chain(handoff_barriers).map(|m| m.0).collect();
        // (The twin copies and the uploads may need none of the moves above.)
        let handed = if handoff.is_empty() {
            None
        } else {
            let mut held = lock(&self.handoff);
            if held.is_none() {
                *held = lock(&PRELUDES).pop().or_else(|| host().and_then(|h| h.make_state_prelude(two_queues::Engine::Direct)));
            }
            let Some(prelude) = held.as_ref() else {
                fail(format_args!("no host list for a handoff to the compute queue"));
            };
            // The handoff is not executing (every submission is waited for).
            prelude.recycle();
            // SAFETY: an open list of ours; the textures are live.
            unsafe { prelude.begin().ResourceBarrier(&handoff) };
            let recorded = prelude.close();
            if let Err(e) = recorded {
                fail(format_args!("a host handoff did not record ({e})"));
            }
            async_compute::HANDOFFS.fetch_add(1, Ordering::Relaxed);
            prelude.list().cast().ok()
        };
        if to_copy.is_empty()
            && barriers.is_empty()
            && aliasing.is_empty()
            && syncs.is_empty()
            && alias_copies.is_empty()
            && uploads.is_empty()
        {
            return (handed, None);
        }
        // (A direct prelude of a compute list lives in the handoff's slot,
        // which is a direct list whatever the list is and is given back with
        // it.)
        if direct_prelude {
            async_compute::HANDOFFS.fetch_add(1, Ordering::Relaxed);
        }
        let mut held = lock(if direct_prelude { &self.handoff } else { &self.prelude });
        if held.is_none() {
            *held = if direct_prelude {
                lock(&PRELUDES).pop().or_else(|| host().and_then(|h| h.make_state_prelude(two_queues::Engine::Direct)))
            } else {
                let pool = prelude_pool_of(self.engine);
                lock(pool).pop().or_else(|| host().and_then(|h| h.make_state_prelude(self.engine)))
            };
        }
        let Some(prelude) = held.as_ref() else {
            fail(format_args!("no host list for a state prelude"));
        };
        if later.is_behind() && uploads.is_empty() {
            let prelude = prelude.clone();
            let sent = prelude.list().cast().ok();
            // Not held while the send thread records (it is held by this
            // list's slot until the list is reset, after it landed).
            drop(held);
            later.push(move |_| {
                // SAFETY: the prelude is not executing (this list's slot
                // holds it until the list is reset after its submission
                // finished); the textures are live (held by the work or by
                // the list's states).
                prelude.recycle();
                let list = prelude.begin();
                unsafe {
                        if !aliasing.is_empty() {
                            list.ResourceBarrier(&aliasing);
                        }
                        if !to_copy.is_empty() {
                            list.ResourceBarrier(&to_copy);
                        }
                        for (depth, twin, colour) in &syncs {
                            record_twin_copy(list, &depth.texture, twin, *colour);
                        }
                        for (alias, before, after) in &alias_copies {
                            if !before.is_empty() {
                                list.ResourceBarrier(before);
                            }
                            alias.record(list);
                            if !after.is_empty() {
                                list.ResourceBarrier(after);
                            }
                        }
                        if !barriers.is_empty() {
                            list.ResourceBarrier(&barriers);
                        }
                }
                let recorded = prelude.close();
                if let Err(e) = recorded {
                    fail(format_args!("a host state prelude did not record ({e})"));
                }
            });
            return (handed, sent);
        }
        // SAFETY: the prelude is not executing (every submission is waited
        // for); the textures are live.
        prelude.recycle();
        let list = prelude.begin();
        unsafe {
                // Its first stamp (`card_time`).
                #[cfg(feature = "diagnostics")]
                self.stamp_prelude(list, false, direct_prelude || !compute);
                if !aliasing.is_empty() {
                    list.ResourceBarrier(&aliasing);
                }
                if !to_copy.is_empty() {
                    list.ResourceBarrier(&to_copy);
                }
                for (depth, twin, colour) in &syncs {
                    record_twin_copy(list, &depth.texture, twin, *colour);
                }
                for (upload, _) in uploads {
                    upload.record(list);
                }
                for (alias, before, after) in &alias_copies {
                    if !before.is_empty() {
                        list.ResourceBarrier(before);
                    }
                    alias.record(list);
                    if !after.is_empty() {
                        list.ResourceBarrier(after);
                    }
                }
                if !barriers.is_empty() {
                    list.ResourceBarrier(&barriers);
                }
                #[cfg(feature = "diagnostics")]
                self.stamp_prelude(list, true, direct_prelude || !compute);
        }
        let recorded = prelude.close();
        if let Err(e) = recorded {
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        (handed, prelude.list().cast().ok())
    }

    /// Notes what the command about to be recorded does, as a marker
    /// command whose text the list keeps (diagnostics, with device-removed
    /// data on): the report pairs the breadcrumbs' marker commands with the
    /// texts in order and names the commands a fault stopped among.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    /// As [`HostList::note_op`], for a copy that reads the host GPU range
    /// `(address, bytes)`: the report places the faulting address in it.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        if marks() {
            // SAFETY: an open list; the text is copied when recorded, and the event ends at the
            // next command's or where the list closes ([`HostList::stamp_end`]).
            unsafe {
                if self.marked.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    self.list.EndEvent();
                }
                let text: Vec<u16> = what().encode_utf16().take(120).chain([0]).collect();
                self.list.BeginEvent(0, Some(text.as_ptr().cast()), 2 * text.len() as u32);
            }
            return;
        }
        // Timing names the commands it times, without the device-removed
        // data's cost from the start.
        if !dred_on() && !timing() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                // SAFETY: an open list and our query heap.
                unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
            const UNICODE: u32 = 0;
            // SAFETY: an open list; the marker is copied when recorded.
            unsafe {
                self.list.SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
            };
            self.notes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((what, range));
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    /// Whether nothing recorded since the list was opened does any work:
    /// no draw or dispatch (the first keeps its pipeline), no copy, clear,
    /// upload or resolve (they defer a step or move a texture's state), no
    /// bottom-of-pipe write. State set on the list does not count.
    pub(crate) fn untouched(&self) -> bool {
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.texture_backs.is_empty())
            {
                return false;
            }
        }
        self.states.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            && self.twins.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Notes an indirect execution, while device-removed data is kept
    /// ([`indirects`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn ran_indirect(&self, pipeline: usize, name: &str, kind: u32, count: u32, user: &[u32]) {
        if dred_on() || dred_light() {
            self.indirects.lock().unwrap_or_else(|e| e.into_inner()).note(pipeline, name, kind, count, user);
        }
    }

    /// Unique pipeline names recorded on this list (total count and up to `limit`).
    pub(crate) fn pipelines_summary(&self, limit: usize) -> (usize, Vec<String>) {
        let pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        (pipelines.len(), pipelines.iter().take(limit).cloned().collect())
    }

    /// Notes a pipeline the list binds.
    pub(crate) fn used_pipeline(&self, name: &str) {
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if !pipelines.contains(name) {
            pipelines.insert(name.to_owned());
        }
    }

    /// The list binds a pipeline: it and its root signature are kept until
    /// the list is reset, and its name noted, the first time only (a kept
    /// pipeline's address names no other).
    pub(crate) fn bind_pipeline(&self, name: &str, pso: &ID3D12PipelineState, root: &ID3D12RootSignature) {
        // `VICTORY_BIND_PIPELINE_MEMO` (off, live): a pipeline this list
        // bound before is found in a table of eight words, without the
        // deferred lock (1.0 % of the recording threads, f-prof-1129-1107).
        let key = pso.as_raw() as usize;
        let memo = crate::toggled_off!("VICTORY_BIND_PIPELINE_MEMO");
        let seen = &self.bound_seen[(key >> 4) & 7];
        if memo && seen.load(Ordering::Relaxed) == key {
            return;
        }
        {
            let mut deferred = self.deferred();
            if !deferred.bound.insert(key) {
                // (In the set, so the table may say so.)
                seen.store(key, Ordering::Relaxed);
                return;
            }
            seen.store(key, Ordering::Relaxed);
            deferred.kept.push(pso.clone().into());
            deferred.kept.push(root.clone().into());
        }
        self.used_pipeline(name);
    }

    fn deferred_mutex(&self) -> &crate::light::Light<Deferred> {
        &self.deferred
    }

    fn deferred(&self) -> crate::light::LightGuard<'_, Deferred> {
        self.deferred.guard()
    }

    /// Copies `len` bytes from `src` to `dst` when the list is submitted.
    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize) {
        // (A copy to a piece is made on the card, [`HostList::pieces_copy`]; a source there is read from its system copy.)
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
        let mut deferred = self.deferred();
        COPIES_JOINED[0].fetch_add(1, Ordering::Relaxed);
        deferred.record_copy(dst as usize, src as usize, len, join_copies());
        self.changed_something();
    }

    /// Copies `len` bytes of title memory at `src` into the list's upload
    /// memory at `dst` when the list is submitted.
    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize) {
        let mut deferred = self.deferred();
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as usize;
        let src = deferred.forwarded(src, len);
        deferred.copies.push(Step::Fill(dst as usize, src, len, None));
    }

    /// As [`HostList::defer_fill`], for upload memory that only `slot` (a
    /// title heap's address, and the slot) shows.
    pub(crate) fn defer_constants(&self, dst: *mut u8, src: *const u8, len: usize, slot: (usize, u32)) {
        let mut deferred = self.deferred();
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Constants) as usize;
        let src = deferred.forwarded(src, len);
        deferred
            .copies
            .push(Step::Fill(dst as usize, src, len, Some(card_steps::FillTo::Slot(slot.0, slot.1))));
    }

    /// As [`HostList::defer_constants`] for a constant buffer whose `slot`
    /// shows its bytes in `shadow`, a host copy in the card's memory
    /// ([`crate::port_cbv::card_on`]): filled into `scratch` (its memory at
    /// `dst`, its address on the card, the bytes) only where the submission
    /// is in the way ([`card_steps::views`]).
    pub(crate) fn defer_constants_viewed(
        &self,
        dst: *mut u8,
        src: *const u8,
        slot: (usize, u32),
        shadow: std::sync::Arc<crate::shadow::Shadow>,
        scratch: (ID3D12Resource, u64, u32),
    ) {
        let len = scratch.2 as usize;
        let mut deferred = self.deferred();
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Constants) as *const u8;
        let at = deferred.forwarded(src as usize, len);
        // (A forwarded one is always filled: the host copy it would show
        // holds another's bytes.)
        let view = std::sync::Arc::new(card_steps::Viewed::new(slot, shadow, scratch, at == src as usize));
        deferred.copies.push(Step::Fill(dst as usize, at, len, Some(card_steps::FillTo::View(view))));
    }

    /// As [`HostList::defer_fill`], for the beginning of a buffer
    /// [`HostList::upload`] made.
    pub(crate) fn defer_fill_buffer(&self, buffer: &ID3D12Resource, dst: *mut u8, src: *const u8, len: usize) {
        let to = (card_steps::stage() > 1).then(|| card_steps::FillTo::Buffer(buffer.clone()));
        let mut deferred = self.deferred();
        let src = deferred.forwarded(src as usize, len);
        deferred.copies.push(Step::Fill(dst as usize, src, len, to));
    }

    /// Brings `[address, address + len)` of a buffer's host copy up to date
    /// when the list is submitted (once per range until a title copy
    /// intervenes), keeping the copy alive until the list is reset.
    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.refreshed.insert(key) {
            deferred
                .copies
                .push(Step::Refresh(shadow.clone(), address, len));
        }
    }

    /// Brings every member of `set` up to date when the list is submitted
    /// ([`Step::RefreshSet`], `VICTORY_REFRESH_SET`). Not noted in
    /// `Deferred::refreshed`: the set is pushed once per list and count of
    /// copies, and a plain refresh of one of its ranges that someone else
    /// pushes only repeats what the set does, which a refresh tolerates.
    pub(crate) fn defer_refresh_set(&self, set: &std::sync::Arc<sets::CopySet>) {
        if set.members().is_empty() {
            return;
        }
        self.deferred().copies.push(Step::RefreshSet(set.clone()));
    }

    /// With the store marks' check: a covered draw stores through these views.
    pub(crate) fn note_marked_views(&self, views: &[crate::marks::Bound]) {
        let mut deferred = self.deferred();
        for v in views {
            let view = (v.shadow, v.address, v.len);
            if !deferred.marked_views.contains(&view) {
                deferred.marked_views.push(view);
            }
        }
    }

    /// Shaders of the list write `[address, address + len)` of a buffer's
    /// host copy: copied back into title memory once the list has run.
    /// Declared once until the list next writes title memory (but with
    /// `VICTORY_DECLARE_ONCE=0`): the dispatches of a frame declared the
    /// same ranges thousands of times, each a step of its own.
    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        // The store marks: a range only a marked draw declared is one whose compare may leave
        // out the pieces nothing marked; any other declaration of it says the compare is whole.
        marks_plan::declared(&mut deferred, shadow, key);
        if deferred.gpu_written.insert(key) || !declare_once() {
            deferred.copies.push(Step::GpuWrite(shadow.clone(), address, len));
        }
        // (A shader may write over what a copy at its place put there.)
        if deferred.forward.iter().any(|f| f.0 < address + len && address < f.1) {
            deferred.forward.push((address, address + len, usize::MAX));
        }
    }

    /// A read back: once the list has run, `rows` rows of `row` bytes go
    /// from `buffer` (rows 256-byte pitched, see `PlacedFootprint::host_rows`)
    /// to title memory at `dst`, pitched `pitch`. The buffer lives until
    /// the list is reset.
    pub(crate) fn defer_read_back(&self, buffer: ID3D12Resource, dst: *mut u8, [row, rows, pitch]: [usize; 3]) {
        self.deferred().backs.push((buffer, dst as usize, [row, rows, pitch]));
    }

    /// Stores `what` (`bytes` of it) at `dst` once the list has run.
    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        // At a piece's address (`crate::pieces`): not memory; refused (counted).
        if crate::pieces::holds(dst as u64, bytes as u64) {
            crate::pieces::refused(crate::pieces::Refused::ListWrite, dst as u64, bytes as u64);
            return;
        }
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    /// A mapped upload buffer of `size` bytes, alive until the list is
    /// reset.
    ///
    /// shortcut: one buffer per copy; pool them once uploads are frequent.
    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        // With [`card_steps`] the card may be the one that fills it: the
        // buffer is then a shared one (write-back, shader-writable).
        let shared = card_steps::stage() > 1;
        if upload_pool()
            && let Some(class) = upload_class(size)
        {
            // A buffer of the class and kind a list gave back, else a new one.
            let kept = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner()).take(shared, class);
            let at = usize::from(shared) * 2 + usize::from(kept.is_some());
            UPLOAD_POOL[at].fetch_add(1, Ordering::Relaxed);
            let n: u64 = UPLOAD_POOL.iter().map(|c| c.load(Ordering::Relaxed)).sum();
            if n.is_multiple_of(20_000) {
                let c = |i: usize| UPLOAD_POOL[i].load(Ordering::Relaxed);
                tracing::info!(
                    "list uploads (VICTORY_UPLOAD_POOL=1), since the start: plain {} from the pool (MakeResident avoided), {} made; shared {} from the pool, {} made",
                    c(1),
                    c(0),
                    c(3),
                    c(2)
                );
            }
            let (buffer, data) = match kept {
                Some((buffer, data)) => (buffer, data as *mut u8),
                None => {
                    let made = if shared { host.shared_buffer_listed(class)? } else { host.upload_buffer_listed(class)? };
                    name(&made.0, || format!("list upload {class:#x}"));
                    made
                }
            };
            self.deferred().hold_upload(buffer.clone(), data, class, shared);
            return Some((buffer, data));
        }
        let (buffer, data) = if shared { host.shared_buffer_listed(size)? } else { host.upload_buffer_listed(size)? };
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), data, size, shared);
        Some((buffer, data))
    }

    /// `len` bytes of upload memory (256-byte aligned) until the list is
    /// reset: the host GPU address and the CPU pointer.
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        let (buffer, at, data, _) = self.scratch_at(len)?;
        // SAFETY: a live buffer.
        Some((unsafe { buffer.GetGPUVirtualAddress() } + at, data))
    }

    /// [`HostList::scratch`] and the buffer it lies in, for a descriptor
    /// slot to hold: the slot outlives the list's use of it.
    pub(crate) fn scratch_held(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let (buffer, at, data, base) = self.scratch_at(len)?;
        Some((buffer, base + at, data))
    }

    /// [`HostList::scratch_held`] with the buffer's own GPU address too (so
    /// `gpu - base` is the offset in it), from what the chunk kept, with no
    /// call on the buffer (`VICTORY_DESCRIPTOR_FAST`).
    pub(crate) fn scratch_held_based(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8, u64)> {
        let (buffer, at, data, base) = self.scratch_at(len)?;
        Some((buffer, base + at, data, base))
    }

    /// [`HostList::scratch_held_based`] without a clone of the buffer for each
    /// call (`VICTORY_CBV_FAST`): the caller's `cache` holds the buffer of
    /// the last chunk given, and is filled again (one clone) only when the
    /// chunk is another. Returns the bytes' GPU address, the CPU pointer and
    /// the buffer's GPU address; the buffer is `cache`'s.
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn scratch_cached(
        &self,
        len: u64,
        cache: &mut Option<(ID3D12Resource, u64)>,
    ) -> Option<(u64, *mut u8, u64)> {
        let (buffer, at, data, base) = self.scratch_at_with(len, cache.as_ref().map(|c| c.1))?;
        if let Some(buffer) = buffer {
            *cache = Some((buffer, base));
        }
        Some((base + at, data, base))
    }

    #[cfg_attr(feature = "diagnostics", track_caller)]
    fn scratch_at(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8, u64)> {
        let (buffer, at, data, base) = self.scratch_at_with(len, None)?;
        Some((buffer?, at, data, base))
    }

    /// [`HostList::scratch`]: the buffer (`None` if it is the one of `known`,
    /// a GPU address the caller holds the buffer of), the offset in it, the
    /// CPU pointer and the buffer's GPU address.
    #[cfg_attr(feature = "diagnostics", track_caller)]
    fn scratch_at_with(&self, len: u64, known: Option<u64>) -> Option<(Option<ID3D12Resource>, u64, *mut u8, u64)> {
        let host = host()?;
        let mut s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let len = len.max(1).next_multiple_of(256);
        if len > SCRATCH_CHUNK {
            let (buffer, data) = host.upload_buffer(len)?;
            name(&buffer, || format!("list scratch {len:#x}"));
            self.deferred().hold_upload(buffer.clone(), data, len, false);
            // SAFETY: a live buffer.
            let base = unsafe { buffer.GetGPUVirtualAddress() };
            #[cfg(feature = "diagnostics")]
            crate::census::scratch(std::panic::Location::caller(), len, false);
            return Some((Some(buffer), 0, data, base));
        }
        // The chunk in use while `len` fits in what is left of it, else the
        // next one (a list's first chunk may be a small one).
        while s.current < s.chunks.len() && s.used + len > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
        }
        if s.current == s.chunks.len() {
            let size = if scratch_pool() && s.chunks.is_empty() && len <= SCRATCH_FIRST {
                SCRATCH_FIRST
            } else {
                SCRATCH_CHUNK
            };
            let chunk = take_chunk(host, size)?;
            s.chunks.push((chunk, size));
            s.used = 0;
        }
        let (data, base) = (s.chunks[s.current].0.data, s.chunks[s.current].0.gpu);
        let buffer = (known != Some(base)).then(|| s.chunks[s.current].0.buffer.clone());
        let at = s.used;
        s.used += len;
        #[cfg(feature = "diagnostics")]
        crate::census::scratch(std::panic::Location::caller(), len, s.chunks[s.current].0._card.is_some());
        Some((buffer, at, (data + at as usize) as *mut u8, base))
    }

    /// The bytes of scratch chunks the list holds now (after a reset:
    /// none while lists share their chunks).
    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    /// The host address of the list's indirect-work budget, zeroed at each
    /// submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<u64> {
        let (buffer, data) = self
            .budget
            .get_or_make(|| {
                let (b, d) = host()?.shared_buffer_listed(256)?;
                Some((b, d as usize))
            })?;
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; the records refused, the
            // largest cost; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            let notes = Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                let (refused, biggest) = (words.add(3).read_volatile(), words.add(4).read_volatile());
                BUDGET_NOTES[0].fetch_add(u64::from(refused), Ordering::Relaxed);
                BUDGET_NOTES[1].fetch_max(u64::from(biggest), Ordering::Relaxed);
                crate::indirect::take_census(words);
            });
            deferred.copies.push(Step::Host(notes, (0, 0)));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer.
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    /// The budget's words in the card's own memory ([`card_budget`]), if
    /// the list can zero them itself (`WriteBufferImmediate`).
    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        if !card_budget() {
            return None;
        }
        self.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let buffer = host()?.uav_buffer_queued(256)?;
        name(&buffer, || "indirect budget".to_owned());
        Some(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list.cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = crate::indirect::zero_words(at);
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common.
    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(Some(card)), Some((mapped, _))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            self.list.CopyBufferRegion(mapped, 4, card, 4, crate::indirect::noted_bytes());
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    /// A device-local unordered-access buffer of at least `size` bytes for
    /// clamped indirect arguments, reused across executions and resets of the
    /// list. Smaller buffers replaced mid-list stay alive until
    /// [`HostList::reset`].
    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        let buffer = host()?.uav_buffer_queued(alloc)?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, _)) = old {
            // It ends the list common, as every scratch buffer does.
            self.indirect_common(&old_buf);
            self.keep(&old_buf);
        }
        Some(buffer)
    }

    /// Where the next batch of clamped records goes: a device-local buffer
    /// the list keeps from recording to recording, the batch's place in it
    /// and the state the buffer is in. Every batch of a recording has a place
    /// of its own: the executions before it may still read theirs.
    pub(crate) fn batch_place(&self) -> Option<(ID3D12Resource, u32, D3D12_RESOURCE_STATES)> {
        use crate::indirect::batch::{JOBS, SLOT};
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let (buffer, i) = ((args.1 / BATCHES) as usize, args.1 % BATCHES);
        if buffer == args.0.len() {
            let size = u64::from(BATCHES * JOBS * SLOT);
            let h = host()?;
            let made = if uav_pool() { h.hash_buffer(size)? } else { h.uav_buffer_queued(size)? };
            name(&made, || format!("indirect batches {size:#x}"));
            args.0.push(made);
        }
        args.1 += 1;
        // (Its first batch finds it as the recording before left it:
        // `batches_common`.)
        let state = if i == 0 { D3D12_RESOURCE_STATE_COMMON } else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT };
        Some((args.0[buffer].clone(), i * JOBS * SLOT, state))
    }

    /// Before the list closes: the scratch buffers of the batched clamps go
    /// back to the common state, where the next recording expects them.
    fn batches_common(&self) {
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let used = std::mem::take(&mut args.1).div_ceil(BATCHES) as usize;
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = args.0[..used]
            .iter()
            .map(|b| transition(b, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON))
            .collect();
        if !barriers.is_empty() {
            // SAFETY: an open list and live buffers this recording left in
            // `INDIRECT_ARGUMENT`.
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
    }

    /// Transitions the unified BVH arena buffer between `UNORDERED_ACCESS`
    /// (builder writes) and `NON_PIXEL_SHADER_RESOURCE` (`SLOT_ARENA` root SRV
    /// reads) inside this list, starting from implicit promotion out of `COMMON`.
    pub(crate) fn arena_use(&self, resource: &ID3D12Resource, wanted: D3D12_RESOURCE_STATES) {
        let mut guard = self.arena_state.lock().unwrap_or_else(|e| e.into_inner());
        let before = match &mut *guard {
            Some((res, state)) if res.as_raw() == resource.as_raw() => {
                if *state == wanted {
                    return;
                }
                let prev = *state;
                *state = wanted;
                Some(prev)
            }
            slot => {
                let prev = slot.replace((resource.clone(), wanted));
                if let Some((old_res, old_state)) = prev {
                    let b = transition(&old_res, old_state, D3D12_RESOURCE_STATE_COMMON);
                    // SAFETY: an open list and live arena buffer.
                    unsafe { self.list.ResourceBarrier(&[b]) };
                }
                None
            }
        };
        drop(guard);
        if let Some(prev) = before {
            let b = transition(resource, prev, wanted);
            // SAFETY: an open list and live arena buffer transitioning between UAV and SRV.
            unsafe { self.list.ResourceBarrier(&[b]) };
        }
    }

    /// Returns the unified BVH arena buffer to `COMMON` before closing the list
    /// so later lists in the same `ExecuteCommandLists` batch (`VICTORY_JOIN_PARTS`)
    /// see coherent UAV writes through `SLOT_ARENA` SRV reads.
    fn arena_common(&self) {
        let Some((res, state)) = self.arena_state.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let b = transition(&res, state, D3D12_RESOURCE_STATE_COMMON);
        // SAFETY: an open list and live arena buffer leaving UAV/SRV state back to COMMON.
        unsafe { self.list.ResourceBarrier(&[b]) };
    }

    /// Moves `scratch` back to the common state if a clamp left it readable
    /// as indirect arguments ([`HostList::indirect_readable`]): where the
    /// list's first clamp expects it. Done before the list closes and before
    /// a bigger scratch buffer replaces it: one barrier per list (where
    /// there was one per indirect execution), and the list ends as it
    /// begins however it is submitted.
    fn indirect_common(&self, scratch: &ID3D12Resource) {
        {
            let mut deferred = self.deferred();
            if deferred.indirect_readable != scratch.as_raw() as usize {
                return;
            }
            deferred.indirect_readable = 0;
        }
        let barrier = transition(
            scratch,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COMMON,
        );
        // SAFETY: an open list and a live buffer this recording left in
        // `INDIRECT_ARGUMENT`.
        unsafe { self.list.ResourceBarrier(&[barrier]) };
    }

    /// The state the list's indirect scratch buffer `scratch` is in at this
    /// point of the recording: indirect arguments if a clamp in this
    /// recording left it so ([`HostList::indirect_readable`]), otherwise
    /// common: the state a buffer is made in, and the one a recording
    /// leaves it in when it closes or replaces it ([`HostList::indirect_common`]).
    pub(crate) fn indirect_state(&self, scratch: &ID3D12Resource) -> D3D12_RESOURCE_STATES {
        if self.deferred().indirect_readable == scratch.as_raw() as usize {
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
        } else {
            D3D12_RESOURCE_STATE_COMMON
        }
    }

    /// A clamp recorded in this list left `scratch` readable as indirect
    /// arguments. It stays so for every execution that reads it, until the
    /// next clamp moves it back to unordered access.
    pub(crate) fn indirect_readable(&self, scratch: &ID3D12Resource) {
        self.deferred().indirect_readable = scratch.as_raw() as usize;
    }

    /// Keeps `object` alive until the list is reset.
    pub(crate) fn keep(&self, object: &impl Interface) {
        if let Ok(object) = object.cast::<windows::core::IUnknown>() {
            self.deferred().kept.push(object);
        }
    }

    /// Keeps `thing` until the list is reset (after it has run, or without running).
    pub(crate) fn hold(&self, thing: Box<dyn std::any::Any + Send>) {
        self.deferred().held.push(thing);
    }

    /// Whether this is the list's first sight of `id` since its reset.
    pub(crate) fn first(&self, id: usize) -> bool {
        self.deferred().kept_ids.insert(id)
    }

    /// Whether this is the first time since the reset that the list asks
    /// about `key` (a texture to bring up to date).
    ///
    /// `VICTORY_LT_FIRST_USE_MEMO=1` (off by default; live with `VICTORY_AB`):
    /// a key found taken is remembered in `use_seen` (4 places by the key's
    /// low bits) and answered without the list's lock the next time. The set
    /// only grows between resets (`reset` replaces it whole and clears the
    /// places after), and a place is written only once its key is in the set,
    /// so a hit says what the set would. Key 0 is never remembered.
    pub(crate) fn first_use(&self, key: usize) -> bool {
        if key == 0 || !crate::asked_for!("VICTORY_LT_FIRST_USE_MEMO") {
            return self.deferred().textures.insert(key);
        }
        let place = &self.use_seen[(key >> 4 ^ key) & 3];
        if place.load(Ordering::Relaxed) == key {
            return false;
        }
        let first = self.deferred().textures.insert(key);
        place.store(key, Ordering::Relaxed);
        first
    }

    /// [`HostList::first_use`] for the key one list asks about at every draw
    /// (the heap's table of strides): with `VICTORY_HEAP_BUFFERS_MEMO` (off,
    /// live) the last key found taken is remembered without the lock. The
    /// word is written only after the key is in the set and cleared with it.
    pub(crate) fn first_use_heap(&self, key: usize) -> bool {
        if !crate::toggled_off!("VICTORY_HEAP_BUFFERS_MEMO") {
            return self.first_use(key);
        }
        if self.heap_seen.load(Ordering::Relaxed) == key {
            return false;
        }
        let first = self.first_use(key);
        self.heap_seen.store(key, Ordering::Relaxed);
        first
    }

    /// Whether `key` was asked about ([`HostList::first_use`]) since the
    /// reset.
    pub(crate) fn used(&self, key: usize) -> bool {
        self.deferred().textures.contains(&key)
    }

    /// The list recorded upscaling `id` (`crate::streamline`).
    pub(crate) fn mark_upscale(&self, id: u64) {
        self.upscale.store(id, Ordering::Relaxed);
    }

    /// The upscaling the list recorded, taken (0 for none).
    pub(crate) fn take_upscale(&self) -> u64 {
        self.upscale.swap(0, Ordering::Relaxed)
    }

    /// The list recorded copy `id` of the colour without the interface
    /// (`crate::streamline`, frame generation).
    pub(crate) fn mark_hudless(&self, id: u64) {
        self.hudless.store(id, Ordering::Relaxed);
    }

    /// The copy the list recorded (0 for none).
    pub(crate) fn hudless(&self) -> u64 {
        self.hudless.load(Ordering::Relaxed)
    }

    /// As [`HostList::hudless`], taken.
    pub(crate) fn take_hudless(&self) -> u64 {
        self.hudless.swap(0, Ordering::Relaxed)
    }

    /// Runs `work` when the list is submitted, in order with its copies.
    /// `work` may write `len` bytes of title memory at `to` (refreshes after
    /// it copy again).
    pub(crate) fn defer(&self, to: usize, len: usize, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.title_written(to, to.saturating_add(len));
        drop(deferred);
        self.changed_something();
    }

    /// How many writes of title memory the list's steps make so far.
    pub(crate) fn writes_recorded(&self) -> usize {
        self.deferred().written.len()
    }

    /// Whether a write of the list's steps after its first `since` touches
    /// one of `ranges` (address, bytes).
    pub(crate) fn written_over(&self, since: usize, mut ranges: impl Iterator<Item = (usize, usize)>) -> bool {
        let deferred = self.deferred();
        let new = deferred.written.get(since..).unwrap_or_default();
        !new.is_empty() && ranges.any(|(at, len)| new.iter().any(|&(from, to)| from < at + len && at < to))
    }

    /// As [`HostList::defer`], for work that writes only host memory.
    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work), (0, 0)));
    }

    /// As [`HostList::defer_host`], for work that reads `len` bytes of title
    /// memory at `from`.
    pub(crate) fn defer_host_read(&self, from: usize, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work), (from, from + len)));
    }

    /// Brings a texture's staging buffer up to date when the list is
    /// submitted, keeping it alive until the list is reset.
    pub(crate) fn defer_texture(&self, staging: std::sync::Arc<crate::texture::Staging>) {
        self.deferred().copies.push(Step::Texture(staging));
    }

    /// [`HostList::defer_texture`] of a texture whose upload the list's
    /// prelude records if the check finds it due
    /// (`crate::texture::prelude_uploads`; [`HostList::prelude_uploads`]).
    pub(crate) fn defer_prelude_upload(&self, upload: crate::texture::PreludeUpload) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Texture(upload.staging()));
        deferred.prelude_uploads.push(upload);
    }

    /// At submission, after the list's steps: the textures whose upload its
    /// prelude records, each with whether it is the first upload into its
    /// host copy. Their staging buffers are refreshed first (those the
    /// submission's steps left pending). Ported from
    /// Belobug/VIctory-Belobug-AMD 5d6bd84.
    fn prelude_uploads(&self, batch: &mut Batch) -> Vec<(crate::texture::PreludeUpload, bool)> {
        let waiting = self.deferred().prelude_uploads.clone();
        if waiting.is_empty() {
            return Vec::new();
        }
        batch.refresh_textures();
        waiting
            .into_iter()
            .filter_map(|upload| upload.finish_refresh().map(|first| (upload, first)))
            .collect()
    }

    /// A copy source owned exclusively by this list until reset after its
    /// last execution. A different list can prepare its movie plane concurrently.
    pub(crate) fn plane_upload(
        &self,
        size: u64,
        read: (usize, usize),
        fill: impl Fn(usize) + Send + 'static,
    ) -> Option<ID3D12Resource> {
        let chunk = take_chunk(host()?, size)?;
        let source = chunk.buffer.clone();
        let destination = chunk.data;
        let mut deferred = self.deferred();
        deferred.plane_uploads.push((chunk, size));
        deferred.copies.push(Step::Plane(read, Box::new(move || fill(destination))));
        Some(source)
    }

    /// Runs the list's submission-time steps; refreshes go into `batch`
    /// (the title's big buffers, a 174 MB one among them, are read by most
    /// lists of a submission, through many ranges). Copies and fills that
    /// `taken` names (by their place) are left out: they are done on the
    /// card ([`card_steps`]).
    fn run_deferred(&self, batch: &mut Batch, air: &[(usize, usize)], taken: impl Fn(usize) -> bool) {
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        // Includes the steps' own work.
        let _walk = lean::walking(lean::Walk::RunDeferred);
        // How many steps of each kind the list has, counted once at the end.
        let mut kinds = [0u64; lean::KINDS];
        // With `VICTORY_LIST_SUMMARY` the close counted them. (Taken before
        // the walk below, which holds the list's lock.)
        let counted = self.summary().map(|s| s.kinds);
        // `VICTORY_FILLS_AT_CLOSE`: the fills made at the close that the journal says stand.
        let early = if fills_early::on() { self.fills_standing() } else { Vec::new() };
        // The time and the bytes of the copies and fills, some 13,000 a
        // frame between 20,000 refreshes: summed here and added once.
        let (mut us, mut bytes) = (std::time::Duration::ZERO, 0u64);
        #[cfg(feature = "diagnostics")]
        let (mut copies, mut refreshes, mut refreshed) = (0u64, 0u64, 0u64);
        // `VICTORY_FILLS_BESIDE` (see `beside::fills_on`): read once a list.
        let beside = beside::fills_on() && wide_fills();
        for (i, step) in self.deferred().copies.iter().enumerate() {
            if counted.is_none() {
                kinds[step.kind() as usize] += 1;
            }
            if matches!(step, Step::Copy(..) | Step::Fill(..)) && taken(i) {
                continue;
            }
            let (started, copied) = match step {
                &Step::Copy(dst, src, len) => {
                    send_thread::wait_taken_of(dst, dst + len);
                    let started = std::time::Instant::now();
                    #[cfg(feature = "diagnostics")]
                    {
                        copies += 1;
                    }
                    if beside {
                        batch.fill_before((dst, len), (src, len));
                    } else {
                        batch.fill();
                    }
                    // The pages the copy will write: what a refresh kept
                    // ahead of it keeps if they are not among them.
                    let over = lean::title_write_range().then(|| crate::watch::written_ranges(dst, len));
                    batch.title_written(lean::Cause::Copy, over.as_deref());
                    crate::port::copied(dst, src, len);
                    // Renderer port #7: into a heap's records, the rounds
                    // asked earlier did not see it.
                    if crate::descriptor::in_shader_heap(dst, len) {
                        crate::port_journal::prep_wrote();
                    }
                    copy_mapped(dst as *mut u8, src as *const u8, len, true);
                    // With the submission's one asking: the journal learns it.
                    crate::watch::wrote(dst, len);
                    batch.kept_checked();
                    // What the card holds there may be another value although
                    // ours did not change.
                    if send::own() {
                        crate::shadow::send_copied(dst, len);
                    }
                    (started, len)
                }
                &Step::Fill(dst, src, len, ref to) => {
                    if let Some(card_steps::FillTo::View(v)) = to {
                        if v.viewed() {
                            continue;
                        }
                        // Filled after all: the slot shows the fill's memory.
                        let (buffer, gpu, size) = &v.scratch;
                        crate::descriptor::constant_slot(v.slot.0, v.slot.1, buffer, *gpu, *size);
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        copies += 1;
                        crate::origin::filled(src, len);
                    }
                    if matches!(to, Some(card_steps::FillTo::Slot(..))) && crate::draw::native_census::on() {
                        crate::draw::native_census::again(2, src as u64, len as u32);
                    }
                    crate::port::filled(src, len);
                    if !early.is_empty() && early.binary_search(&i).is_ok() {
                        bytes += len as u64;
                        continue;
                    }
                    if wide_fills() {
                        batch.note_fill(dst, src, len);
                        bytes += len as u64;
                        if beside {
                            batch.hand_fills();
                        }
                        continue;
                    }
                    let started = std::time::Instant::now();
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                    (started, len)
                }
                Step::Placed(p) => {
                    send_thread::wait_taken_of(p.dst, p.dst + p.len);
                    let started = std::time::Instant::now();
                    if crate::descriptor::in_shader_heap(p.dst, p.len) {
                        crate::port_journal::prep_wrote();
                    }
                    // `VICTORY_PLACED_NO_BAR_READ=1` (off by default, live with `VICTORY_AB`): a placed copy
                    // whose source lies in `native_r2`'s card memory (`p.from.is_none()`) already ran on the
                    // card and declared `p.dst` as GPU-written (`place.rs:550`). Skip reading `p.src` back
                    // over the BAR on the submitting thread (`native_r2::stream_read`, ~5.9% of submit).
                    let skip_bar = p.on_card_source()
                        && crate::toggled_off!("VICTORY_PLACED_NO_BAR_READ");
                    let free = !skip_bar && !touches(air, p.src, p.src + p.len) && !touches(air, p.dst, p.dst + p.len);
                    if beside {
                        batch.fill_before((p.dst, p.len), (p.src, p.len));
                    } else {
                        batch.fill();
                    }
                    // (The copies the threads refresh are theirs until here.)
                    batch.wait_writes();
                    if free {
                        let over = lean::title_write_range().then(|| crate::watch::written_ranges(p.dst, p.len));
                        batch.title_written(lean::Cause::Placed, over.as_deref());
                    }
                    if let Some(bytes) = p.prepare(free) {
                        batch.placed.push((p.shadow.clone(), p.dst, bytes));
                    }
                    if free {
                        batch.kept_checked();
                    }
                    (started, p.len)
                }
                Step::Refresh(shadow, address, len) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        refreshes += 1;
                        refreshed += *len as u64;
                    }
                    batch.add(shadow, *address, *len);
                    continue;
                }
                Step::RefreshSet(set) => {
                    batch.add_set(set);
                    continue;
                }
                Step::Run(work) | Step::Host(work, _) => {
                    batch.fill();
                    batch.wait_writes();
                    #[cfg(feature = "diagnostics")]
                    let started = std::time::Instant::now();
                    if matches!(step, Step::Run(_)) {
                        send_thread::wait_taken();
                        batch.title_written(lean::Cause::Run, None);
                        // (It may write anywhere, a heap's records too.)
                        crate::port_journal::prep_wrote();
                    }
                    let _step = crate::timeline::span("a step of ours");
                    // (Counted for the lists' steps line: the part of them
                    // that is neither refreshes nor copies, which was one
                    // number with the walk over the steps.)
                    let ours = lean::counting().then(std::time::Instant::now);
                    work();
                    if let Some(ours) = ours {
                        lean::ours(ours.elapsed());
                    }
                    // It wrote title memory, where is not known here: the
                    // submission's one asking ends, later refreshes ask anew.
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                        ask_line::end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, started.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    // The shaders start from the title's data: this copy's
                    // pending refresh first. The other copies' wait for
                    // the next flush of all (flushing all of them at every
                    // range a dispatch writes made thousands of write-watch
                    // askings a frame).
                    batch.flush_one(shadow);
                    // With [`lean::declare_across`]: a range an earlier list
                    // of this submission declared to the copy is not
                    // declared again, unless title memory was written since.
                    let repeat = lean::declare_across() && !batch.declared.first(std::sync::Arc::as_ptr(shadow) as usize, *address, *len);
                    if lean::declare_across() {
                        lean::declared(repeat);
                    }
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    if !repeat {
                        shadow.writing(*address, *len);
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::Texture(staging) => {
                    if batch.texture_due(staging) {
                        batch.due.push(staging.clone());
                        if !wide_textures() {
                            batch.refresh_textures();
                        }
                    }
                    continue;
                }
                Step::Plane((_, len), fill) => {
                    let started = std::time::Instant::now();
                    fill();
                    PREPARING[2].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                    PREPARING[3].fetch_add(*len as u64, Ordering::Relaxed);
                    continue;
                }
            };
            us += started.elapsed();
            bytes += copied as u64;
        }
        lean::census(counted.as_ref().unwrap_or(&kinds));
        PREPARING[0].fetch_add(us.as_micros() as u64, Ordering::Relaxed);
        PREPARING[1].fetch_add(bytes, Ordering::Relaxed);
        SPLIT[7].fetch_add(us.as_nanos() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            add(C::Copies, copies);
            add(C::CopyBytes, bytes);
            add(C::Refreshes, refreshes);
            add(C::RefreshBytes, refreshed);
        }
    }
}

/// The numbers of [`HostList::epoch`].
fn next_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A table by a copy's address.
pub(crate) type ByCopy<T> = std::collections::HashMap<usize, T, std::hash::BuildHasherDefault<AddressHash>>;

/// A hash for addresses of ours: the bits that tell them apart, spread. The
/// tables it serves are asked 40,000 times a frame, and hold no one's keys
/// but our own.
#[derive(Default)]
pub(crate) struct AddressHash(u64);

impl std::hash::Hasher for AddressHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        // `VICTORY_LT_FAST_HASH=1` (off by default, read once at load, not live:
        // a table filled under one hash cannot be asked under another): bytes
        // go in 8 at a time. The arrays of three dwords that name a view record
        // (`ListViews::made`, asked about 40,000 times a frame by six threads)
        // hashed as 12 calls of `write_usize`, one for each byte: 3 % of the
        // list threads' CPU in p5-1129-1709. The order of a table's iteration
        // changes with the hash; nothing here depends on it.
        static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FAST.get_or_init(|| std::env::var_os("VICTORY_LT_FAST_HASH").is_some_and(|v| v == "1")) {
            let mut chunks = bytes.chunks_exact(8);
            for c in &mut chunks {
                self.write_usize(u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]) as usize);
            }
            let rest = chunks.remainder();
            if !rest.is_empty() {
                let mut last = [0u8; 8];
                last[..rest.len()].copy_from_slice(rest);
                self.write_usize(u64::from_le_bytes(last) as usize);
            }
            return;
        }
        for &b in bytes {
            self.write_usize(usize::from(b));
        }
    }
    fn write_usize(&mut self, n: usize) {
        let h = (self.0.rotate_left(5) ^ n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 32);
    }
    fn write_u64(&mut self, n: u64) {
        self.write_usize(n as usize);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_usize(n as usize);
    }
}

/// Since the last frame-rate line, nanoseconds of the submitting thread's
/// preparing: the write-watch asking for a submission; the title's bytes put
/// in under flights' writes; the lists' steps, the refreshes among them; the
/// snapshots; what goes to copies in the card's memory; the lists sent; and
/// of the steps: the refreshes, and the copies and fills (those with the
/// refreshes a copy of title memory flushes). Of the asking, which ranges it
/// is of. Of the refreshes, those before ranges are given to shaders, one
/// copy at a time: nanoseconds, and how many. Ahead of all that: the wait for
/// the submission lock, the steps done on the card planned ([`card_steps`]),
/// the flights waited for, the heaps' records and what is swept; and, at the
/// end, the wait for the heaps' records. In every build: some forty clock
/// reads a submission, for the frame line's split of the submitting thread
/// ([`submit_split_line`]).
static SPLIT: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

/// Named timing buckets for card-side copy and step breakdown diagnostics.
#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum CardPart {
    DeclaredAndPicked = 0,
    WhatChanged = 1,
    BytesFromBefore = 2,
    LayingOutSends = 3,
    Pairs = 4,
    RunsCopied = 5,
    ListThatSends = 6,
    Compare = 7,
    PlacedCopies = 8,
    StepsInAir = 9,
    StepsCollect = 10,
    StepsPlan = 11,
    StepsHolders = 12,
    StepsSlots = 13,
    SendReset = 14,
    SendSends = 15,
    SendStates = 16,
    SendHashes = 17,
    SendClose = 18,
    StepsListTake = 19,
    StepsListRefreshes = 20,
    StepsListCopies = 21,
    StepsListClose = 22,
}

const CARD_PARTS_COUNT: usize = 23;

static CARD_PARTS: [std::sync::atomic::AtomicU64; CARD_PARTS_COUNT] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CARD_PARTS_COUNT];

/// Adds the time since `since` to `part`; returns `now`.
pub(crate) fn card_part(part: CardPart, since: std::time::Instant) -> std::time::Instant {
    let now = std::time::Instant::now();
    CARD_PARTS[part as usize].fetch_add((now - since).as_nanos() as u64, Ordering::Relaxed);
    now
}

#[cfg(feature = "diagnostics")]
fn card_parts_line(frames: f64) {
    let ms = |part: CardPart| CARD_PARTS[part as usize].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
    let take = ms(CardPart::StepsListTake);
    let refreshes = ms(CardPart::StepsListRefreshes);
    let copies = ms(CardPart::StepsListCopies);
    let close = ms(CardPart::StepsListClose);
    tracing::info!(
        "of copies in the card's memory, ms a frame: {:.2} the declared and picked ranges, {:.2} what changed, {:.2} bytes \
         from before, {:.2} laying out the sends, {:.2} the pairs, {:.2} the runs copied, {:.2} the list that sends, {:.2} the \
         compare, {:.2} the copies at their place (of the list: {:.2} resetting it, {:.2} the sends, {:.2} the copies' states, {:.2} \
         the hash passes, {:.2} closing and sending it); of steps on the card: {:.2} what is in the air, {:.2} the steps, {:.2} the \
         plan, {:.2} what holds their bytes, {:.2} the list ({:.2} taking it, {:.2} the refreshes, {:.2} the copies, {:.2} closing it), \
         {:.2} the slots",
        ms(CardPart::DeclaredAndPicked),
        ms(CardPart::WhatChanged),
        ms(CardPart::BytesFromBefore),
        ms(CardPart::LayingOutSends),
        ms(CardPart::Pairs),
        ms(CardPart::RunsCopied),
        ms(CardPart::ListThatSends),
        ms(CardPart::Compare),
        ms(CardPart::PlacedCopies),
        ms(CardPart::SendReset),
        ms(CardPart::SendSends),
        ms(CardPart::SendStates),
        ms(CardPart::SendHashes),
        ms(CardPart::SendClose),
        ms(CardPart::StepsInAir),
        ms(CardPart::StepsCollect),
        ms(CardPart::StepsPlan),
        ms(CardPart::StepsHolders),
        take + refreshes + copies + close,
        take,
        refreshes,
        copies,
        close,
        ms(CardPart::StepsSlots),
    );
}

/// Since the last frame-rate line, nanoseconds of the submitting thread
/// around its submissions ([`Host::send_late`]): after one is sent, its
/// flight noted in the line, what settled meanwhile and the landed lists
/// reset and given back.
static AFTER_SEND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a submission sent ahead begins the round of the heaps' records
/// (`crate::descriptor::begin_sync_heaps`) as soon as it holds the
/// submission lock, before the steps done on the card are planned and
/// flights are looked at (`VICTORY_HEAP_SYNC_FIRST=1`; off by default: after
/// them, as before).
///
/// The submitting thread waited for those rounds at the end of its
/// preparing, 2.7-5.8 ms a frame in the release run 233354 ("ms waited for"
/// on the heaps' records line, 5% of its samples in profile-y-prof60), while
/// the planning ahead of the round's start took 2-4 ms a frame. What
/// changes: the round reads the heaps' pages earlier, by that planning's
/// time. A record the title writes for this submission after submitting it
/// (which the console's card could miss as well) is left to the next round;
/// a submission that waited for flights to land begins another round after
/// the wait, as the round began there saw what they landed.
fn heap_sync_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_SYNC_FIRST"))
}

/// Since the last frame line, with [`heap_sync_first`]: submissions whose
/// round of the heaps' records was begun first, and those that began
/// another after a wait for flights.
static HEAP_SYNC_FIRST: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Counts into [`SPLIT`].
struct Split(std::cell::Cell<std::time::Instant>);

impl Split {
    fn begin() -> Split {
        Split(std::cell::Cell::new(std::time::Instant::now()))
    }

    /// Nanoseconds since the last part.
    fn so_far(&self) -> u64 {
        self.0.get().elapsed().as_nanos() as u64
    }

    /// What came since the last part was part `i`.
    fn part(&self, i: usize) {
        let now = std::time::Instant::now();
        SPLIT[i].fetch_add((now - self.0.replace(now)).as_nanos() as u64, Ordering::Relaxed);
    }
}

/// The split of the preparing, per frame, for the frame-rate line.
#[cfg(feature = "diagnostics")]
fn split_line(frames: f64) {
    let ms: Vec<f64> = SPLIT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    let f = FLUSHES.take_per_frame(frames);
    let e: Vec<f64> = crate::watch::early_asks().iter().map(|&n| n as f64 / frames).collect();
    let a: Vec<f64> = crate::watch::asks().iter().map(|&n| n as f64 / frames).collect();
    let h: Vec<f64> = crate::draw::HEAP_SPLIT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    let s: Vec<f64> = crate::shadow::send_stats().iter().map(|&n| n as f64 / frames).collect();
    crate::slowmake::line(frames);
    tracing::info!(
        "preparing per frame, the submitting thread: {:.1} ms asking the write watch ({:.1} of them finding what to ask), {:.1} putting the title's bytes under flights' \
         writes, {:.1} in the lists' steps (refreshes {:.1} in {:.0} flushes of {:.0}, {:.0} of them known to copy nothing, {:.0} on \
         several threads, {:.1} one at a time in {:.0} before shader writes; copies and fills {:.1}, the refreshes before copies among them), {:.1} snapshots, {:.1} for copies in the \
         card's memory, {:.1} sending the lists (VICTORY_LIGHT_REFRESH is {}); ahead of these {:.1} waiting for the submission lock, {:.1} \
         planning steps done on the card, {:.1} waiting for flights, {:.1} the heaps' records and what is swept; at the end {:.1} waiting \
         for the heaps' records; asked early by a thread of its own {:.0} pieces of 2 MiB, {:.1} ms (VICTORY_ASK_EARLY)",
        ms[0],
        ms[8],
        ms[1],
        ms[2],
        ms[6],
        f[0],
        f[1],
        f[2],
        f[3],
        ms[9],
        ms[10] * 1e6,
        ms[7],
        ms[3],
        ms[4],
        ms[5],
        if crate::watch::light() { "on" } else { "off" },
        ms[11],
        ms[12],
        ms[13],
        ms[14],
        ms[15],
        e[0],
        e[1] / 1e3,
    );
    tracing::info!(
        "asking about title memory per frame, all threads: {:.0} kernel askings over {:.0} MB ({:.1} ms, {:.0} pages of 4 KiB found \
         written, {:.0} askings refused); {:.0} questions about holes; view ranges: {:.0} answered by their \
         bits, {:.0} by the guards whole, {:.0} block by block; {:.0} blocks made read-only, {:.0} opened by ourselves; {:.1} ms \
         waiting for the guards, {:.1} ms changing protections in {:.0} calls ({:.0} blocks opened by the calls that open: VICTORY_OPEN_RUNS joins runs); pages taken for the card: {:.1} MB compared, {:.1} MB of them \
         as they were, {:.1} MB to go up in {:.0} runs (VICTORY_SEND_CHANGED)",
        a[0],
        a[1] / 1024.0,
        a[11] / 1e6,
        a[12],
        a[10],
        a[9],
        a[2],
        a[3],
        a[4],
        a[5],
        a[6],
        a[7] / 1e6,
        a[8] / 1e6,
        a[13],
        a[14],
        s[0] / 1048576.0,
        s[1] / 1048576.0,
        s[2] / 1048576.0,
        s[3],
    );
    let inc = crate::draw::HEAP_INC.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "the pass over the heap's views per frame: {:.1} ms looking at slots, {:.1} their copies' spans and refreshes, {:.1} textures; the \
         first two beside the recording (VICTORY_HEAP_PASS_ASIDE), {:.1} ms waited for at the lists' close{}",
        h[0],
        h[1],
        h[2],
        aside::WAITED.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames,
        if inc[3] > 0.0 {
            format!(
                "; VICTORY_HEAP_INCREMENTAL: {:.0} slots looked at in full, {:.0} skipped by their marks ({:.1} of them looked at in full \
                 after all), {:.2} passes of which {:.2} gave the last pass's refreshes again, {:.1} ms in the passes",
                inc[0],
                inc[1],
                inc[2],
                inc[3],
                inc[4],
                inc[5] / 1e6,
            )
        } else {
            String::new()
        },
    );
    crate::watch::union_line(frames);
    crate::shadow::upd_line(frames);
    crate::cores::burn_line(frames);
    burn::line(frames);
    crate::declare::line(frames);
    crate::watch::writes_line(frames);
}

/// The lines of the features that came with the merge of the fork, per
/// frame, for the frame-rate line (every build; each says nothing unless its
/// switch is on or counts something).
fn submit_split_line(frames: f64) {
    lean::line(frames);
    crate::shadow::refresh_split_line(frames);
    lean::walks_line(frames);
    sets::line(frames);
    ask_line::line(frames);
    watch_lazy::line(frames);
    fills_early::line(frames);
    send_thread::line(frames);
    crate::shadow::wide_line(frames);
    beside::line(frames);
    let [first, again] = [0, 1].map(|i| HEAP_SYNC_FIRST[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if first + again > 0.0 {
        tracing::info!(
            "the heaps' records begun as a submission took the lock, per frame (VICTORY_HEAP_SYNC_FIRST=1): {first:.1}, and \
             {again:.1} begun again after a wait for flights"
        );
    }
}

/// Copies title memory at submission. The ranges were checked against their
/// resources when recorded, but the title may since have unmapped pages of
/// them (tiled memory, page mappings), which read as zeros here; a title
/// destination (`title_dst`) that is not all mapped is left alone.
///
/// The source is read through the kernel (`ReadProcessMemory`), which
/// reports an unmapped page instead of faulting. Asking `VirtualQuery` first
/// cost about 2 ms per copy in the title's big pools (it walks the page
/// tables to the region's end), which made copies run at 100-200 MB/s.
#[track_caller]
pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    #[cfg(feature = "diagnostics")]
    match crate::copystat::mode() {
        1 => {
            // SAFETY: timing only: the caller vouches for the source.
            unsafe { std::ptr::copy(src, dst, len) };
            return;
        }
        2 => return,
        _ => {}
    }
    if len == 0 {
        return;
    }
    // A piece's address is not memory (`crate::pieces`): a title destination there is refused, a source is its
    // system copy.
    if title_dst && crate::pieces::holds(dst as u64, len as u64) {
        crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
        return;
    }
    let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
    // A title destination that is not all mapped is left alone. Asking
    // Windows first (`VirtualQuery`) walks the page tables to the end of
    // the destination's region: in the title's big blocks that is
    // milliseconds a copy, and it was a seventh of the submitting thread's
    // time in gameplay (run 60: 71 of 500 looks). The kernel's copy below
    // says the same when it fails, so the question is only asked then.
    // `VICTORY_COPY_ASK=1` asks first, as before.
    static ASK: OnceLock<bool> = OnceLock::new();
    let ask_first = title_dst
        && *ASK.get_or_init(|| std::env::var_os("VICTORY_COPY_ASK").is_some_and(|v| v == "1"));
    if ask_first && !crate::texture::committed(dst, len) {
        return;
    }
    if title_dst {
        // The kernel writes the destination: it must not be guarded, and it
        // must be a mapping of the host's.
        crate::watch::materialize(dst as usize, len);
        crate::watch::writing(dst as usize, len);
    }
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    let since = crate::watch::changes();
    // (A title destination that is away only while the runtime changes a
    // mapping beside it is written when that is done.)
    let whole = read(src, dst, len) || title_dst && crate::watch::again_after_change(since, || read(src, dst, len));
    #[cfg(feature = "diagnostics")]
    {
        crate::copystat::moved(src as usize, len, moved);
        crate::origin::read(src as usize, len, moved.elapsed().as_nanos() as u64, std::panic::Location::caller());
    }
    crate::native_r2::read(src as usize, len);
    if whole {
        return;
    }
    // The copy failed: a source page is not there, or the destination is
    // not all mapped. Then the destination stays as it is (the kernel may
    // have written its first pages).
    if title_dst && !ask_first && !crate::texture::committed(dst, len) {
        crate::watch::lost("a copy of the title's", dst as usize, len);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        // `VICTORY_SPARSE_PIECES=1` (off by default, flips live under
        // `VICTORY_AB`): skip the holes by reading 64 KiB pieces, and 4 KiB
        // ones inside a piece that fails, as `read_pieces` does, and not by
        // asking `VirtualQuery` per run (12-16 ms in four long frames of
        // stutter60e, in the title's big blocks). Soft views are read from
        // their pages by `read` itself. Stats: copystat "sparse reads" and
        // "fallbacks".
        if crate::asked_for!("VICTORY_SPARSE_PIECES") {
            read_pieces_bounded(src, dst, len);
        } else {
            read_sparse(src, dst, len);
        }
    } else {
        read_pieces(src, dst, len);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::SparseUs, sparse.elapsed().as_micros() as u64);
}

/// After a failed bulk read into host memory, skip contiguous holes. Never
/// cache the query across copies: the title may remap the same address.
fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        // A view in the runtime's books alone (`VICTORY_SOFT_VIEWS`) is a
        // placeholder to the host, which would have it read as zeros: its
        // bytes come from the pages, and the host is asked only about what
        // lies before the next such view.
        let mut plain = remaining;
        if let Some(soft) = crate::watch::soft() {
            let (from_pages, n) = (soft.read)(at as usize, to, remaining);
            if from_pages && n != 0 {
                offset += n;
                continue;
            }
            if n != 0 {
                plain = n;
            }
        }
        // SAFETY: the query inspects an address and fills a local structure.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize).saturating_add(info.RegionSize)
            .saturating_sub(at as usize).min(plain);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining);
            break;
        }
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            // SAFETY: this path is only used with a writable host destination.
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            // A mapping may change between query and read.
            read_pieces(at, to, n);
        }
        offset += n;
    }
}

/// [`read_pieces`] with its cost bounded in a big hole: a piece that is
/// wholly unreadable costs 17 failed reads (one of 64 KiB, sixteen of 4 KiB),
/// so after two such pieces in a row the rest goes to [`read_sparse`], which
/// skips a hole with one `VirtualQuery`. A hole of a few pages never gets that
/// far, and stays on the piece path. Counts of `Unmapped` are per 4 KiB page
/// here and per region in `read_sparse`, so the two are not comparable there.
fn read_pieces_bounded(src: *const u8, dst: *mut u8, len: usize) {
    let (mut dead_run, mut handed_over) = (0u32, false);
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        if handed_over {
            return;
        }
        let to = dst.wrapping_add(at - src as usize);
        if read(at as *const u8, to, n) {
            dead_run = 0;
            return;
        }
        let mut readable = false;
        for_pieces(at, n, 4 << 10, |at, n| {
            let to = dst.wrapping_add(at - src as usize);
            if read(at as *const u8, to, n) {
                readable = true;
            } else {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                zero(to, n);
            }
        });
        dead_run = if readable { 0 } else { dead_run + 1 };
        if dead_run >= 2 {
            let done = at + n - src as usize;
            if done < len {
                handed_over = true;
                read_sparse(src.wrapping_add(done), dst.wrapping_add(done), len - done);
            }
        }
    });
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize) {
    // Something is unmapped: page by page (64 KiB, then 4 KiB in a piece
    // that fails), zeros for what cannot be read.
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read(at as *const u8, to, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read(at as *const u8, to, n) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    zero(to, n);
                }
            });
        }
    });
}

/// Zeros at `to`, in one 4 KiB page or two. It may be title memory (the
/// destination of a title's copy), which can go between the question whether
/// it is there and this.
fn zero(to: *mut u8, n: usize) {
    static ZEROS: [u8; 4096] = [0; 4096];
    if n <= ZEROS.len() && crate::safecopy::on() {
        // SAFETY: a destination that is not there fails the copy.
        if !unsafe { crate::safecopy::copy(to, ZEROS.as_ptr(), n) } {
            crate::watch::lost("zeros", to as usize, n);
        }
        return;
    }
    // SAFETY: inside the destination, which is mapped.
    unsafe { to.write_bytes(0, n) };
}

/// Reads title memory at `src` into `dst`; false if a page of it is not
/// readable.
#[track_caller]
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    read_into_at(src, dst, std::panic::Location::caller())
}

/// [`read_into`] for the call site `site` (what `read_there` passes on: the census names its caller).
fn read_into_at(src: *const u8, dst: &mut [u8], site: &'static std::panic::Location<'static>) -> bool {
    let src = crate::pieces::readable(src as u64, dst.len() as u64, crate::pieces::Reader::Fill) as *const u8;
    crate::native_r2::read(src as usize, dst.len());
    #[cfg(feature = "diagnostics")]
    let began = crate::origin::classes().then(std::time::Instant::now);
    let whole = read(src, dst.as_mut_ptr(), dst.len());
    #[cfg(feature = "diagnostics")]
    if let Some(began) = began {
        crate::origin::read(src as usize, dst.len(), began.elapsed().as_nanos() as u64, site);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = site;
    whole
}

/// Reads what is there of the `dst.len()` bytes of title memory at `src`,
/// zeros for the rest; returns how many bytes were there. Safe while the
/// runtime remaps title memory (the kernel, or a copy that takes the fault,
/// reads). What the runtime's record says is mapped is read in one go each,
/// and by pieces where that fails; memory it has no record of by pieces.
#[track_caller]
pub(crate) fn read_there(src: *const u8, dst: &mut [u8]) -> usize {
    let site = std::panic::Location::caller();
    if !dst.is_empty() && crate::texture::fast_same() && read_into_at(src, dst, site) {
        return dst.len();
    }
    dst.fill(0);
    let (start, len) = (src as usize, dst.len());
    let mut got = 0;
    let mut runs = crate::inplace::shown_runs(start, len);
    if runs.is_empty() {
        runs.push((start, len));
    }
    for (at, n) in runs {
        let piece = &mut dst[at - start..at - start + n];
        if read_into_at(at as *const u8, piece, site) {
            got += n;
            continue;
        }
        // (What failed may have written its first pages.)
        piece.fill(0);
        for_pieces(at, n, 64 << 10, |from, n| {
            let piece = &mut dst[from - start..from - start + n];
            if read_into_at(from as *const u8, piece, site) {
                got += n;
                return;
            }
            piece.fill(0);
            for_pieces(from, n, 4 << 10, |from, n| {
                let piece = &mut dst[from - start..from - start + n];
                if read_into_at(from as *const u8, piece, site) {
                    got += n;
                } else {
                    piece.fill(0);
                }
            });
        });
    }
    got
}

/// Copies `len` bytes from `src` to `dst` unless a source page is not
/// readable.
fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    // Views the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`) are
    // read from their pages, and stay as they are: no view of the host's is
    // made for our reading. What lies between them is read as before.
    if let Some(soft) = crate::watch::soft() {
        let mut done = 0;
        while done < len {
            let (at, to) = (src.wrapping_add(done), dst.wrapping_add(done));
            let (mut from_pages, mut n) = (soft.read)(at as usize, to, len - done);
            if !from_pages && n != 0 && !read_plain(at, to, n) {
                // (Mapped so between the question and the read: once more.)
                (from_pages, n) = (soft.read)(at as usize, to, len - done);
                if !from_pages {
                    return false;
                }
            }
            if n == 0 {
                return false;
            }
            done += n;
        }
        return true;
    }
    // (The kernel's read does not fault into the handler that makes lazily
    // mapped title memory real.)
    crate::watch::materialize(src as usize, len);
    read_plain(src, dst, len)
}

/// [`read`] of memory the host has mapped, or has not.
fn read_plain(src: *const u8, dst: *mut u8, len: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // The card's own mapped memory (`VICTORY_NATIVE_R2`): streaming loads, 60 times a scalar read.
    if crate::native_r2::stream_read(dst, src, len) {
        return true;
    }
    if crate::safecopy::on() {
        // SAFETY: the destination is mapped writable memory of `len` bytes;
        // a source page that is not there fails the copy.
        return unsafe { crate::safecopy::copy(dst, src, len) };
    }
    let mut done = 0;
    // SAFETY: the destination is mapped writable memory of `len` bytes; the
    // kernel checks the source.
    unsafe { ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) != 0 }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The kernel's write into a process's memory, `(process, address,
    /// bytes, length, written out)`: an NTSTATUS, negative when a page of
    /// the range is not there or not writable. It changes no protection.
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// Whether title memory is written with the kernel's own call
/// (`NtWriteVirtualMemory`) and not `WriteProcessMemory`, which first asks
/// what the pages are (as `VirtualQuery` does: about 2 ms a call in the
/// title's big pools, see [`copy_mapped`]): putting back what shaders wrote
/// cost 1.2-1.9 s a frame for 430-800 pieces, 2 ms each whatever their size
/// (run 24). On by default; `VICTORY_DIRECT_WRITES=0` writes as before.
fn direct_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DIRECT_WRITES").is_none_or(|v| v != "0"))
}

/// Copies host memory into title memory after a submission (what shaders
/// wrote), leaving pages that are not mapped alone.
pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    crate::watch::materialize(dst as usize, len);
    let direct = direct_writes();
    let since = crate::watch::changes();
    let write = |at: usize, n: usize| {
        let from = src.wrapping_add(at - dst as usize);
        if crate::safecopy::on() {
            // SAFETY: the source is ours; a destination page that is not
            // there, or not writable, fails the copy.
            return unsafe { crate::safecopy::copy(at as *mut u8, from, n) };
        }
        let mut done = 0;
        if direct {
            // SAFETY: as below; the kernel checks the destination and
            // writes nothing it cannot (the caller opened its guards:
            // `crate::watch::writing`).
            return unsafe {
                NtWriteVirtualMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) >= 0
            };
        }
        // SAFETY: the source is our mapped host copy; the kernel checks the
        // destination.
        unsafe { WriteProcessMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) != 0 }
    };
    if len == 0 || write(dst as usize, len) {
        return;
    }
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if write(at, n) {
                    return;
                }
                // The kernel's write (`VICTORY_SAFE_COPY=0`) fails where a
                // refresh guarded the block again since the caller opened
                // it; and any where the runtime was changing a mapping.
                crate::watch::writing(at, n);
                if !write(at, n) && !crate::watch::again_after_change(since, || write(at, n)) {
                    crate::watch::lost("a host copy's bytes", at, n);
                }
            });
        }
    });
}

/// Calls `f` with the pieces of `[start, start + len)` cut at multiples of
/// `step`.
fn for_pieces(start: usize, len: usize, step: usize, mut f: impl FnMut(usize, usize)) {
    let end = start + len;
    let mut at = start;
    while at < end {
        let next = ((at / step + 1) * step).min(end);
        f(at, next - at);
        at = next;
    }
}

impl Host {
    /// Copies subresources of `texture` (in a state a copy reads, with no
    /// move) into a read-back buffer at their footprints (`parts`, offsets
    /// from the buffer's start; `total` its bytes), on our queue behind
    /// everything given to it so far, with a list, a fence and an event of
    /// its own (one such read at a time), and waits for it: the buffer's
    /// bytes. Our fences and submission numbers are not touched; the card's
    /// clock hears of the list as of any of ours. For
    /// `crate::mips::level_image`, on the thread that asks (a title thread
    /// that reads texels on the CPU; the wait is one small copy).
    pub(crate) fn read_now(
        &self,
        texture: &ID3D12Resource,
        parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
        total: u64,
    ) -> Option<Vec<u8>> {
        struct Own {
            list: Prelude,
            fence: ID3D12Fence,
            event: HANDLE,
            sent: u64,
        }
        // SAFETY: D3D12 objects and an event handle, used under the lock.
        unsafe impl Send for Own {}
        static OWN: Mutex<Option<Own>> = Mutex::new(None);
        let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            let list = self.make_prelude_of(two_queues::Engine::Direct)?;
            // SAFETY: plain objects of our own.
            *own = unsafe {
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Own { list, fence, event, sent: 0 })
            };
        }
        let o = own.as_mut()?;
        let buffer = self.read_back_buffer(total)?;
        o.sent += 1;
        let ((allocator, list), fence, event, sent) = (&o.list, &o.fence, o.event, o.sent);
        // SAFETY: the list's last run was waited for under this lock; a live
        // texture and buffer, footprints inside the buffer, subresources of
        // the texture; the fence and the event are ours.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for (sub, footprint) in parts {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                list.Close()?;
                {
                    // In the order of the queue, as the relay's fetch.
                    let _order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    let _call = crate::freeze::call("ExecuteCommandLists (a mip level read back)", 0);
                    self.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
                }
                self.card_sent();
                self.queue.Signal(fence, sent)?;
                fence.SetEventOnCompletion(sent, event)?;
                let _phase = crate::freeze::enter("waiting for the card: a mip level read back");
                WaitForSingleObject(event, INFINITE);
                Ok(())
            })()
        };
        if let Err(e) = ran {
            tracing::warn!(error = %e, id = "E-GPU-MIPS-READ-NOW", "mips: a level could not be read back from the card");
            return None;
        }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: total as usize };
        let written = D3D12_RANGE::default();
        // SAFETY: a read-back buffer of `total` bytes the card has written
        // and finished with; mapped for reading, copied, unmapped with
        // nothing written.
        unsafe {
            buffer.Map(0, Some(&raw const read), Some(&mut data)).ok()?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), total as usize).to_vec();
            buffer.Unmap(0, Some(&raw const written));
            Some(bytes)
        }
    }

    /// The queue everything of ours runs on, for a call that must go to it
    /// in order with the lists (`crate::tiles`: a texture's levels are
    /// given memory ahead of the list that uploads them).
    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// A buffer in the upload heap, mapped for writing.
    /// A buffer of `size` bytes the card writes and we read (a read back),
    /// in the state copies into it need.
    #[track_caller]
    pub(crate) fn read_back_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: plain creation of a read-back buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        // Timed in diagnostics builds only, so that both sides of a
        // `VICTORY_READBACK_POOL` A/B show what the creations cost.
        #[cfg(feature = "diagnostics")]
        {
            READBACK_MADE[0].fetch_add(1, Ordering::Relaxed);
            READBACK_MADE[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-READ-BACK-BUFFER", "no read-back buffer");
                None
            }
        }
    }

    /// A read-back buffer for a copy of `size` bytes: with
    /// [`readback_pool`], one of its [`upload_class`] kept from a list that
    /// was reset, or a new one made in the class; otherwise (or past the
    /// largest class) a new one of `size`, as [`Host::read_back_buffer`].
    /// The pool's lock is taken and let go here, never with a list's
    /// `deferred()` held: the only order is `deferred()` then the pool
    /// (in [`Deferred`]'s drop). Any thread.
    #[track_caller]
    pub(crate) fn read_back_kept(&self, size: u64) -> Option<ID3D12Resource> {
        if !readback_pool() {
            return self.read_back_buffer(size);
        }
        let Some(class) = upload_class(size) else {
            return self.read_back_buffer(size);
        };
        let kept = SPARE_READBACKS.lock().unwrap_or_else(|e| e.into_inner()).take(false, class);
        if let Some(buffer) = kept {
            READBACK_POOL[1].fetch_add(1, Ordering::Relaxed);
            return Some(buffer);
        }
        READBACK_POOL[0].fetch_add(1, Ordering::Relaxed);
        self.read_back_buffer(class)
    }

    #[track_caller]
    pub(crate) fn upload_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.upload_buffer_with(size, false)
    }

    /// [`Host::upload_buffer`] for a buffer that only lists sent after it was
    /// made reach, by an address in the list or a copy in it (never a
    /// descriptor slot): no wait with `VICTORY_WAIT_RESIDENT=2`.
    #[track_caller]
    pub(crate) fn upload_buffer_listed(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.upload_buffer_with(size, true)
    }

    #[track_caller]
    fn upload_buffer_with(&self, size: u64, listed: bool) -> Option<(ID3D12Resource, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of an upload buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    if listed { not_resident_listed() } else { not_resident() },
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    if listed { resident_listed(&self.device, b) } else { resident(&self.device, b) }?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        if made.is_ok() {
            crate::memcensus::mapped_in("upload", std::panic::Location::caller(), data.cast(), size);
        }
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "an upload buffer".into());
            crate::copystat::mapped_in("upload", std::panic::Location::caller(), data.cast(), size);
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-UPLOAD-BUFFER", "no upload buffer");
                None
            }
        }
    }
}

/// The swap chain formats a presented texture can be copied into: its own
/// family's.
pub(crate) fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

const BUFFERS: u32 = 2;

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    copy: HostList,
    /// With presents sent ahead ([`late_free_present`]): a list for each
    /// present in the air, and the submission it last flew as (it is used
    /// again once that one has finished).
    ahead: Vec<(HostList, u64)>,
    hwnd: HWND,
    meter: Meter,
    composer: Option<crate::compose::Composer>,
    /// The numbers panel (F3), in every build.
    panel: panel::Panel,
    /// The F1 settings menu.
    menu: menu::Menu,
}

/// The frame rate, shown in the window's caption every second and logged
/// every few seconds.
/// The frame rate the meter last counted, in tenths of a frame a second (0: none yet): for the
/// line at the top of the picture (`menu.rs`).
pub(crate) static METER_FPS_TENTHS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct Meter {
    since: std::time::Instant,
    frames: u32,
    #[cfg(feature = "diagnostics")]
    copy_stats_frames: u64,
    drawn: u64,
    /// Draws counted at the frame before, for the per-frame count the warm
    /// pass reads (`VICTORY_HEAP_PASS_WARM`).
    drawn_before: u64,
    logged: std::time::Instant,
    /// The caption the window had, once read.
    caption: Option<Vec<u16>>,
}

impl Meter {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Meter {
            since: now,
            frames: 0,
            #[cfg(feature = "diagnostics")]
            copy_stats_frames: 0,
            drawn: crate::draw::drawn(),
            drawn_before: crate::draw::drawn(),
            logged: now,
            caption: None,
        }
    }

    /// Whether the next frame counted makes the frame-rate line.
    fn line_due(&self) -> bool {
        self.since.elapsed() >= std::time::Duration::from_secs(1)
    }

    /// Counts a presented frame.
    fn frame(&mut self, hwnd: HWND) {
        crate::freeze::presented();
        crate::flight::presented();
        crate::pipeline::failures::presented();
        #[cfg(feature = "diagnostics")]
        tracing::debug!(target: "victory_gpu::frame", token = crate::frame::current(), "present");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        crate::frames::presented();
        self.frames += 1;
        #[cfg(feature = "diagnostics")]
        {
            self.copy_stats_frames += 1;
        }
        if crate::draw::warm_on() {
            // (Switch first: with it off nothing here runs.)
            let now = crate::draw::drawn();
            crate::draw::warm_tick(now - self.drawn_before);
            self.drawn_before = now;
        }
        let elapsed = self.since.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        METER_FPS_TENTHS.store((fps * 10.0).round() as u32, Ordering::Relaxed);
        // the lines under the frame rate (directstorage rate and queue,
        // textures due, uploads in flight) are taken in this same window, so
        // the overlay's text changes at most once a second and its box is not
        // repainted every frame (`crate::loading`).
        crate::loading::sample(elapsed.as_secs_f64());
        crate::draw::warm_log();
        let draws = (drawn - self.drawn) as f64 / frames;
        (self.since, self.frames, self.drawn) = (std::time::Instant::now(), 0, drawn);
        // Of a frame, ms preparing submissions and ms waiting for the GPU.
        let [cpu, gpu] = [0, 1].map(|i| {
            SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
        });
        let [copy_ms, copy_mb, texture_ms, texture_mb] = [0, 1, 2, 3].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            PREPARING[i].swap(0, Ordering::Relaxed) as f64 / scale / frames
        });
        let [back_ms, back_mb] = [0, 1].map(|i| {
            COPY_BACK[i].swap(0, Ordering::Relaxed) as f64 / [1e3, 1e6][i] / frames
        });
        let dropped = crate::draw::take_dropped() as f64 / frames;
        let indirect = crate::list::take_indirect() as f64 / frames;
        let left_out = crate::pipeline::take_left_out() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let refused = BUDGET_NOTES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        let biggest = BUDGET_NOTES[1].swap(0, Ordering::Relaxed);
        tracing::info!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame; {refused:.2} indirect records a frame ran empty for want of their list's budget (2^27), the largest cost of one {biggest} (0: under 2^22)"
        );
        crate::indirect::census_line(frames, refused);
        crate::indirect::merge::line(frames);
        crate::draw::dedupe_line(frames);
        crate::shadow::exact_line(frames);
        crate::descriptor::sync_line(frames);
        late_line(frames);
        // Beside the relay's line: where its fetches and the card-awake
        // waits went, with `VICTORY_CARD_STALL_TIME` (nothing without it).
        stall::report(frames);
        #[cfg(feature = "diagnostics")]
        crate::bvh::report(frames);
        crate::queue::behind_line(frames);
        crate::streamline::line(frames);
        card_clock_line(frames, ms);
        upq::line(frames);
        rec::line(frames);
        two_queues::line(frames);
        async_compute::line(frames);
        #[cfg(feature = "diagnostics")]
        spans::line(frames);
        crate::shadow::back_line(frames);
        submit_split_line(frames);
        fresh_open_line(frames);
        read_back_line(frames);
        uav_line(frames);
        resident_line(frames);
        waits_line(frames);
        summary::line(frames);
        front_ahead::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::fresh::line();
        prep::line(frames);
        crate::port_journal::line(frames);
        #[cfg(feature = "diagnostics")]
        split_line(frames);
        #[cfg(feature = "diagnostics")]
        rstat::line(frames);
        #[cfg(feature = "diagnostics")]
        card_parts_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            let wc_left = crate::shadow::WC_LEFT.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            let [wc_back_ranges, wc_back_bytes] =
                crate::shadow::WC_RANGE_BACK.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
            if wc_back_ranges > 0.0 {
                tracing::info!(
                    "short gpu-written ranges in write-combined copies sent back per frame: {wc_back_ranges:.1} ranges, {:.3} MB declared (VICTORY_WC_NO_BACK_RANGE_KB)",
                    wc_back_bytes / 1e6
                );
            }
            let [hash_dispatches, compare_dispatches] = [0, 1].map(|i| CARD_DISPATCHES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if let Some(line) = crate::marks::line(frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::marks::census_line(frames) {
                tracing::info!("{line}");
            }
            if passes + compares + wc_left > 0.0 {
                tracing::info!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up (VICTORY_CARD_REHASH_RUNS=1 joins them: now {}), {compares:.0} compare passes; sent as \
                     {hash_dispatches:.0} hash and {compare_dispatches:.0} compare dispatches (VICTORY_CARD_PASS_JOIN=1 joins the runs of a copy: now {}); \
                     {wc_left:.1} MB declared written in write-combined memory left on the card (VICTORY_WC_NO_BACK)",
                    if rehash_runs() { "on" } else { "off" },
                    if pass_join() { "on" } else { "off" }
                );
            }
        }
        {
            let [own, asking, still, all] =
                [0, 1, 2, 3].map(|i| crate::texture::REFRESH_WAITS[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
            if all >= 1.0 {
                tracing::info!(
                    "texture refreshes per frame, all threads: {all:.1} ms, of them {own:.1} ms waiting for a texture another thread \
                     is refreshing, {asking:.1} ms asking the write watch and the guards, {still:.1} ms waiting for title memory to \
                     hold still (the runtime remapping it); the rest is reading, hashing and detiling"
                );
            }
            crate::texture::look_once_line(frames);
            crate::texture::ahead::read_ahead_line(frames);
            let [through, left, filled, short] =
                [0, 1, 2, 3].map(|i| crate::texture::UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if through + left + filled > 0.0 {
                tracing::info!(
                    "texture refreshes that did not wait for title memory to hold still, per frame (VICTORY_TEXTURE_NO_WAIT=1): \
                     {through:.1} read through the kernel, {left:.1} left for the next refresh (a page was not there), \
                     {filled:.1} first fillings from the pages there (VICTORY_TEXTURE_FILL=0: left empty), {short:.1} of them \
                     with less than was mapped (looked at again)"
                );
            }
            let [read, waited] =
                [0, 1].map(|i| crate::texture::EXACT_UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if read + waited > 0.0 {
                tracing::info!(
                    "exact texture refreshes (uploads before a bake) that found title memory being remapped, per frame: \
                     {read:.1} read whole through the kernel without waiting, {waited:.1} waited (a page was not there) \
                     (VICTORY_EXACT_NO_WAIT=0: all wait)"
                );
            }
        }
        {
            let [copies, joined] = [0, 1].map(|i| COPIES_JOINED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if copies > 0.0 {
                tracing::info!(
                    "title buffer copies recorded per frame: {copies:.0}, of them {joined:.0} continue the one before \
                     (VICTORY_JOIN_COPIES=1 makes those one copy with it: now {})",
                    if join_copies() { "on" } else { "off" }
                );
            }
        }
        // Passes over the heap's buffer views for shaders that pick them by index.
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        // Copies between depth textures and their colour twins, each way.
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Depth planes drawn from their twins.
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        // Copies in the card's memory (`crate::shadow::cards`).
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        // Over the same frames as the counts above.
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            self.logged = std::time::Instant::now();
            tracing::info!(
                "placed texture views: {} writes of another view of the texture a slot showed (it kept the old view until the new was made)",
                crate::descriptor::host::KEPT_VIEWS.load(Ordering::Relaxed)
            );
            crate::tiles::status();
            {
                let [queued, due, away, partly, oldest, again] =
                    [0, 1, 2, 3, 4, 5].map(|i| crate::draw::HEAP_TEXTURES_QUEUE[i].load(Ordering::Relaxed));
                let [same, parts, tails] =
                    [0, 1, 2].map(|i| crate::draw::HEAP_TEXTURES_PARTLY[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures picked by index, the queue: {queued} slots, {due} of them due (the oldest not uploaded yet written \
                     {oldest} frames ago), {away} waiting for their memory, {partly} uploaded in part, {again} uploaded whole and \
                     waiting to be looked at again; since the start: {} slots found uploaded already by \
                     the draws that read them through tables, {} writes of tables' slots (due some frames later), {} slots taken out \
                     as read through a table, {parts} uploads of textures not all mapped ({tails} of them without their first page), \
                     {same} looks that found no more mapped; {} slots made stale by a newer view of other memory there, \
                     {} ranges of memory mapped, unmapped or written under texture views ({} dropped), {} slots made due by them, \
                     {} made slots found unmapped and made null",
                    crate::draw::HEAP_TEXTURES_TABLED.load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[0].load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[0].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[2].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[3].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[4].load(Ordering::Relaxed)
                );
                // What the queue's room test (`crate::resource::room`) weighs.
                if let Some([budget, used, blocks, buffers, targets, line]) =
                    crate::resource::room_terms(host().and_then(|h| h.video_memory()))
                {
                    let weighed = used.saturating_sub(blocks) + buffers + targets;
                    tracing::info!(
                        "the texture queue's room: {used} MB in use - {blocks} MB free in texture blocks + {buffers} MB kept for \
                         card copies of title buffers + {targets} MB kept for render targets = {weighed} MB against a line of \
                         {line} MB ({:.1} % of a budget of {budget} MB): {}",
                        line as f64 * 100.0 / budget.max(1) as f64,
                        if weighed < line { "room" } else { "no room, new textures wait" }
                    );
                }
                let [looks, mapped, same, staged, all, made, views] =
                    [0, 1, 2, 3, 4, 5, 6].map(|i| crate::draw::HEAP_TEXTURE_NANOS[i].swap(0, Ordering::Relaxed) / 1_000_000);
                let rest = all.saturating_sub(looks + mapped + same + staged + made + views);
                let parts = crate::draw::HEAP_TEXTURE_REST.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let waits = crate::descriptor::LOCK_WAITS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let passes = crate::draw::HEAP_TEXTURE_PASSES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let slots = crate::draw::HEAP_TEXTURE_SLOTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if all > 0 {
                    tracing::info!(
                        "the pass over textures picked by index, in the last 5 seconds: {all} ms in all, of them {looks} ms looking \
                         again at slots uploaded whole, {mapped} ms asking what of a texture's memory is mapped, {same} ms asking \
                         whether a host copy holds what memory holds, {made} ms making host copies (creation and residency), \
                         {views} ms making the slots' views, {staged} ms staging uploads, {} ms the rest; uploaded since the start: \
                         {} textures, {} MB",
                        all.saturating_sub(looks + mapped + same + staged + made + views),
                        crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                        crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20
                    );
                }
                let first = crate::draw::HEAP_TEXTURE_FIRST.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if first[0] > 0 {
                    tracing::info!(
                        "textures picked by index, first uploads before looks again (VICTORY_TEXTURE_FIRST_UPLOAD) in the last \
                         5 seconds: {} passes so ordered, {} looks again left for later by a pass that stopped, {} passes whose \
                         byte budget the commit limit cut, the oldest slot waiting for its first upload {} frames at a pass's start",
                        first[0],
                        first[1],
                        first[2],
                        first[3]
                    );
                }
                crate::texture::staging_zeros_line();
                let rtv_copies = crate::descriptor::RTV_MULTI_COPIES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if rtv_copies[0] > 0 {
                    tracing::info!(
                        "render target view copies of more than one descriptor in the last 5 seconds: {} copies moving {}                          descriptors (stride {})",
                        rtv_copies[0],
                        rtv_copies[1],
                        crate::descriptor::rtv_stride()
                    );
                }
                let served = crate::descriptor::host::SERVED.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if served[0] + served[3] > 0 {
                    tracing::info!(
                        "textures picked by index served for the first time in the last 5 seconds: {} at their first look, \
                         {:.1} frames after they were due ({} at most: the pass's own lateness), {} after their memory was \
                         found not there, {:.1} frames after their write ({} at most)",
                        served[0],
                        served[1] as f64 / served[0].max(1) as f64,
                        served[2],
                        served[3],
                        served[4] as f64 / served[3].max(1) as f64,
                        served[5]
                    );
                }
                if all > 0 || parts[7] > 0 {
                    let [queue, records, prints, ahead, shown, whole, checks, before] = parts;
                    let [n_frame, n_early, n_bake, t_frame, t_early, t_bake, at_time, at_bytes] = passes;
                    tracing::info!(
                        "the pass over textures picked by index, its rest in the last 5 seconds: {queue} ms telling the queue \
                         what came of each slot, {records} ms reading the slots' records, {prints} ms fingerprints after uploads \
                         and looks that found the host copy the same, {ahead} ms handing first uploads to the copy queue ahead, \
                         {shown} ms slots shown after their upload, flipped or made at once, {whole} ms asking whether a staged \
                         texture's memory is all there, {checks} ms other checks, {} ms not told apart; waited for locks: the \
                         queue's {} ms by the pass ({} ms by other threads), the views' {} ms by the pass ({} ms by other threads); \
                         {before} ms before the passes' loops (not in the line above); passes: {n_frame} the frame's ({} ms), \
                         {n_early} early ({} ms), {n_bake} before bakes ({} ms), {at_time} stopped at their time, {at_bytes} at their \
                         bytes; slots taken {}: {} looked at again and unchanged, {} memory not there, {} no more of it there, \
                         {} nothing to bring up to date, {} held back for room, {} the same as their host copy, {} uploaded \
                         ahead, {} uploaded in the pass's list, {} read through tables",
                        rest.saturating_sub(queue + records + prints + ahead + shown + whole + checks),
                        waits[0],
                        waits[1],
                        waits[2],
                        waits[3],
                        t_frame / 1_000_000,
                        t_early / 1_000_000,
                        t_bake / 1_000_000,
                        slots[0],
                        slots[1],
                        slots[2],
                        slots[3],
                        slots[4],
                        slots[5],
                        slots[6],
                        slots[7],
                        slots[8],
                        slots[9],
                    );
                }
                let shown = crate::draw::HEAP_TEXTURE_SHOWN.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let nothing = crate::draw::HEAP_TEXTURE_NOTHING.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let ahead_of = crate::draw::HEAP_TEXTURE_BEFORE.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                if all > 0 || parts[7] > 0 {
                    let [made_ns, after_ns, flipped_ns, made, after, flipped] = shown;
                    let [due_by_memory, remade, due_list] = ahead_of;
                    tracing::info!(
                        "the pass over textures picked by index, its parts in the last 5 seconds: slots shown: {} ms made at \
                         once ({made}), {} ms shown after their upload ({after}), {} ms flipped ({flipped}); nothing to bring \
                         up to date: {} views of textures the host writes, {} without a texture, {} the host's own texture, {} of \
                         them made at once; before the loops: {due_by_memory} ms making slots due, {remade} ms views made again \
                         and slots flipped, {due_list} ms taking the slots due, {} ms the rest",
                        made_ns / 1_000_000,
                        after_ns / 1_000_000,
                        flipped_ns / 1_000_000,
                        nothing[0],
                        nothing[1],
                        nothing[2],
                        nothing[3],
                        parts[7].saturating_sub(due_by_memory + remade + due_list),
                    );
                }
                if crate::descriptor::host::show_new_later() {
                    tracing::info!(
                        "slots of textures made while lists sent before them ran, shown once those had run \
                         (VICTORY_SHOW_NEW_LATER=1), since the start: {}",
                        crate::descriptor::host::NEW_LATER.load(Ordering::Relaxed)
                    );
                }
                // The queue's lock by place (`crate::descriptor::queue_site`).
                let lock = crate::descriptor::QUEUE_LOCK.each_ref().map(|row| row.each_ref().map(|n| n.swap(0, Ordering::Relaxed)));
                let [taken, waited, held, skipped] = lock;
                if taken.iter().sum::<u64>() + skipped.iter().sum::<u64>() > 0 {
                    let ms = |ns: u64| ns / 1_000_000;
                    tracing::info!(
                        "the texture queue's lock in the last 5 seconds: taken {} times ({} by the pass asking of or telling of a \
                         slot, {} taking the slots due, {} making slots due, {} noting a slot's record, {} by table reads, {} for \
                         stale views, {} else); waited for {} ms ({}, {}, {}, {}, {}, {}, {} ms by the same places); held {} ms \
                         taking the slots due, {} ms making slots due, {} ms for stale views; not taken {} times, as nothing would \
                         have changed ({} noting a slot's record, {} by table reads, {} for stale views); since the start, {} slots \
                         taken out by a table read after the first of their frame (VICTORY_TABLED_REREAD=1), {} records of textures \
                         the host writes left out of the queue (VICTORY_QUEUE_HOST_TEXTURES=0); with VICTORY_QUEUE_DEFER=1, since the \
                         start, {} writes of slot records left in a list instead of waiting for the lock, {} of them applied in {} \
                         takings of the list by the threads that held it",
                        taken.iter().sum::<u64>(),
                        taken[0],
                        taken[1],
                        taken[2],
                        taken[3],
                        taken[4],
                        taken[5],
                        taken[6],
                        ms(waited.iter().sum::<u64>()),
                        ms(waited[0]),
                        ms(waited[1]),
                        ms(waited[2]),
                        ms(waited[3]),
                        ms(waited[4]),
                        ms(waited[5]),
                        ms(waited[6]),
                        ms(held[1]),
                        ms(held[2]),
                        ms(held[5]),
                        skipped.iter().sum::<u64>(),
                        skipped[3],
                        skipped[4],
                        skipped[5],
                        crate::descriptor::host::TABLED_WRITES[2].load(Ordering::Relaxed),
                        crate::descriptor::host::HOST_TEXTURES_LEFT_OUT.load(Ordering::Relaxed),
                        crate::descriptor::host::DEFERRED[0].load(Ordering::Relaxed),
                        crate::descriptor::host::DEFERRED[1].load(Ordering::Relaxed),
                        crate::descriptor::host::DEFERRED[2].load(Ordering::Relaxed),
                    );
                }
            }
            if crate::resource::held_only() {
                let [copies, bytes, grown, whole] = [0, 1, 2, 3].map(|i| crate::resource::HELD[i].load(Ordering::Relaxed));
                let [flipped, missed] = [0, 1].map(|i| crate::descriptor::host::FLIPPED[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures from the first level viewed (VICTORY_HELD_LEVELS=0: whole), since the start: {copies} host copies of the \
                     levels viewed alone ({} MB on the card, {} MB of title memory whole), {grown} replaced by one with more levels, \
                     {flipped} slots made from their new view after its upload had run ({missed} written again first); {} uploads left \
                     out as the host copy held those bytes (VICTORY_TEXTURE_SAME=0: made); {} MB of texture blocks free; \
                     {} looks for textures to let go, {:.2} ms each, the longest {:.1}",
                    bytes >> 20,
                    whole >> 20,
                    crate::draw::HEAP_TEXTURES_SAME.load(Ordering::Relaxed),
                    crate::pool::texture_room() >> 20,
                    crate::resource::SWEPT_US[0].load(Ordering::Relaxed),
                    crate::resource::SWEPT_US[1].load(Ordering::Relaxed) as f64
                        / 1e3
                        / crate::resource::SWEPT_US[0].load(Ordering::Relaxed).max(1) as f64,
                    crate::resource::SWEPT_US[2].load(Ordering::Relaxed) as f64 / 1e3
                );
            }
            {
                let mode = crate::watch::page_writes();
                let [writes, bytes, guarded, plain] = [0, 1, 2, 3].map(|i| crate::watch::WRITTEN[i].load(Ordering::Relaxed));
                let [kept, dropped, slots, uploaded] =
                    [0, 1, 2, 3].map(|i| crate::descriptor::host::PAGE_WRITES[i].load(Ordering::Relaxed));
                tracing::info!(
                    "writes behind the guards, since the start: {writes} DirectStorage writes into physical pages at addresses the                      title had mapped ({} MB); {guarded} guarded 64 KiB blocks of host copies lay under them ({}); {plain} reads to                      plain addresses finished ({}); {kept} ranges under texture views kept for the texture pass ({dropped} dropped);                      {slots} slots of placed textures held their bytes, {uploaded} of them uploaded before the write ({})                      (VICTORY_PAGE_WRITES: unset or guards opens the guarded blocks, 0 counts only, 1, slots, all)",
                    bytes >> 20,
                    if mode & 1 != 0 { "opened, taken again" } else { "left as they were" },
                    if mode & 4 != 0 { "told as well" } else { "counted only" },
                    if mode & 2 != 0 { "made due again" } else { "left as they were" }
                );
            }
            {
                use crate::texture::TOLD_LOOKS;
                let [prints, same, changed, hashed] = [0, 1, 2, 3].map(|i| TOLD_LOOKS[i].load(Ordering::Relaxed));
                tracing::info!(
                    "who told of writes under placed texture views, since the start (calls and MB): {}; VICTORY_TEX_TOLD looks at textures through the write watch: {prints} prints, {same} looks found nothing written, {changed} found a write, {hashed} left to the hash",
                    crate::watch::tell_line()
                );
            }
            #[cfg(feature = "diagnostics")]
            tracing::info!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            if crate::shadow::cards() {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::info!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms); title buffer copies done on the CPU \
                     looked for among them {:.1} times ({:.2} ms), {:.1} copies found (VICTORY_SEND_COPIED_FIND)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3,
                    per_frame(10),
                    per_frame(11) / 1e6,
                    per_frame(12)
                );
            }
            if let Some(line) = crate::shadow::hot_line(frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::copyskip::stats_line(frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::finals::stats_line(frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::resource::console_formats_line() {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::pipeline::patch_line() {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::pipeline::replace_line() {
                tracing::info!("{line}");
            }
            #[cfg(feature = "diagnostics")]
            tracing::info!("{}", crate::prompts::stats_line(frames));
            let [raw_srv, raw_uav] = crate::descriptor::host::raw_view_counts();
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} preparing: copies {copy_ms:.1} ms \
                 {copy_mb:.1} MB, textures {texture_ms:.1} ms {texture_mb:.1} MB; {gpu:.1} on the \
                 GPU; {back_ms:.1} copying back {back_mb:.1} MB), {draws:.0} draws/frame, \
                 dropped {dropped:.0} without a host pipeline ({making} being made) and \
                 {indirect:.0} indirect ({left_out:.0} of all these left out on purpose: \
                 ray-tracing passes without the structure builder); heap buffers {picked:.1} passes {picked_ms:.1} ms;                  texture slots written so far: {placed} placed, {objects} of objects; \
                 textures picked by index: {picked_textures} uploaded so far ({picked_mb} MB), \
                 {picked_waiting} waiting, {picked_away} passed over unmapped; depth textures with                  unordered access: {du0} made, bound as depth {du1}x, cleared as depth {du2}x,                  unordered views refused {du3}x; buffer views left null as the host would refuse them: {refused}; \
                 raw view clamp (past end, shortened, sub-dword, unaligned) since start: SRV {raw_srv:?}, UAV {raw_uav:?}",
                picked_textures = crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                picked_mb = crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20,
                picked_waiting = crate::draw::HEAP_TEXTURES_WAITING.load(Ordering::Relaxed),
                picked_away = crate::draw::HEAP_TEXTURES_AWAY.load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
                refused = format!(
                    "{} ({} copies made of views off their buffer's elements); depth twins: {} alive, {} depth textures left without one; twin copies per frame: {twin_to_depth:.1} into depth textures, {twin_to_colour:.1} into twins; depth planes: {planes:.1} drawn from their twins per frame, {} times not given back to a twin, {} times used before the pass",
                    crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
                    crate::shadow::OWN_MADE.load(Ordering::Relaxed),
                    crate::resource::TWINS[0].load(Ordering::Relaxed),
                    crate::resource::TWINS[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[2].load(Ordering::Relaxed)
                ),
                making = crate::pipeline::making(),
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed)
            );
            #[cfg(feature = "diagnostics")]
            {
                let put = [0, 1, 2, 3].map(|i| crate::shadow::PUT[i].swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::info!(
                    "what shaders wrote put into title memory per frame (VICTORY_EXACT_BACK): {:.0} pieces in {:.0} writes, {:.1} MB; {:.0} pieces joined over gaps",
                    put[0],
                    put[1],
                    put[2] / 1e6,
                    put[3]
                );
                crate::lazy::line(frames);
                traffic::line(self.copy_stats_frames as f64);
                card_time::line(self.copy_stats_frames as f64);
                crate::copystat::log(std::mem::take(&mut self.copy_stats_frames) as f64);
                tracing::info!("{}", crate::pipeline::queue_line());
                for (why, n) in drops.iter().take(40) {
                    tracing::info!(
                        id = "E-GPU-HOST-DROPPED-FRAME-WITHOUT-HOST",
                        "dropped {:.1}/frame without a host pipeline: {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        if self.caption.is_none() {
            // The text of `VICTORY_CAPTION` (the app sets it), or the window's own, read without a message.
            if let Some(text) = std::env::var("VICTORY_CAPTION").ok().filter(|t| !t.is_empty()) {
                self.caption = Some(text.encode_utf16().collect());
            }
        }
        if self.caption.is_none() {
            let mut buffer = vec![0u16; 512];
            // SAFETY: a window handle and a buffer of that length.
            let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
            buffer.truncate(n.max(0) as usize);
            self.caption = Some(buffer);
        }
        let Some(caption) = &self.caption else { return };
        // With frame generation showing more frames than are rendered, both rates.
        let text = match crate::streamline::shown_per_frame() {
            1 => format!(" | {fps:.0} FPS | {ms:.1} ms{}", crate::fg::caption()),
            per => format!(" | {fps:.0} FPS | frame generation {:.0} FPS | {ms:.1} ms", fps * f64::from(per)),
        };
        let mut text: Vec<u16> = caption.iter().copied().chain(text.encode_utf16()).collect();
        text.push(0);
        // Setting the text waits for the window's thread (a title thread,
        // which may not pump for a while), so a thread of ours does it and
        // presenting never waits; it takes the newest text when free.
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("victory-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            // SAFETY: a window handle and a NUL-terminated text.
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

/// A visible top-level window of this process: the one the title made, if
/// it made one.
pub(super) fn title_window() -> Option<HWND> {
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window handle from the enumeration; `found` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && IsWindowVisible(hwnd).as_bool()
                // (the black window behind a full screen picture is one: `lifecycle::backdrop`)
                && windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) as u32
                    & windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW.0
                    == 0
            {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only writes `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// `state` without the bits the host texture's flags forbid: the console
/// lets the title name states its own resources allow (unordered access on
/// a depth target, whose host copy cannot have both).
pub(crate) fn legal_state(texture: &ID3D12Resource, state: u32) -> u32 {
    // SAFETY: a plain query.
    legal_for(unsafe { texture.GetDesc() }.Flags.0 as u32, state)
}

/// [`legal_state`] for a texture with resource flags `flags`.
/// `wanted`, or the state `copy` rests in where that holds it (a texture
/// that rests in read states of its own, `HostTexture::rest`: a read it
/// covers moves nothing).
fn at_rest(copy: &crate::resource::HostTexture, wanted: u32) -> u32 {
    match copy.rest {
        Some(rest) if wanted & !rest == 0 => rest,
        _ => wanted,
    }
}

pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {
    // (flag, set or clear forbids, state bits): render target, unordered
    // access, depth, denied shader resource.
    const FORBIDDEN: [(u32, bool, u32); 4] = [
        (0x1, false, 0x4),
        (0x4, false, 0x8),
        (0x2, false, 0x10 | 0x20),
        (0x8, true, 0x40 | 0x80),
    ];
    FORBIDDEN
        .iter()
        .filter(|&&(flag, deny, _)| (flags & flag != 0) == deny)
        .fold(state, |s, &(_, _, bits)| s & !bits)
}

/// A queue's fence as the freeze catcher reads it ([`Host::queue_fences`]).
#[derive(Clone, Copy)]
pub(crate) struct QueueFence {
    /// The last value given out (`None`: not read, a submission holds it).
    pub numbered: Option<u64>,
    /// The last value a signal was handed to the queue for.
    pub handed: u64,
    /// The value the fence has reached.
    pub done: u64,
}

/// The budget of the card's own memory the layer goes by: the system's, or
/// less with `VICTORY_CARD_BUDGET_MB` (a card of 8 GB gets some 7,300 MB),
/// so that a run here does what it would on a card with less memory.
fn card_memory_budget(system: u64) -> u64 {
    static MOST: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        let mb = std::env::var("VICTORY_CARD_BUDGET_MB").ok()?.trim().parse::<u64>().ok()?;
        tracing::info!(mb, "the card's memory budget is held to VICTORY_CARD_BUDGET_MB");
        Some(mb << 20)
    });
    most.map_or(system, |most| system.min(most))
}

impl Host {
    /// The card's memory as the system accounts it to this process, in
    /// bytes: the budget and the use of the card's own memory, then of the
    /// PC's memory shared with the card (where the system moves what does
    /// not fit on the card).
    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        // The card's budget moved by 256 MB or more since the last look:
        // said at once, with what was in use at the last look, so the log
        // has the moment. (It fell from 11,242 MB to some 10,300 MB with
        // the first world frame in runs 179 to 185, and the memory line,
        // seconds later, was the first to show it. We reserve nothing
        // and make the swap chain once, at the start.)
        static LAST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
        let now = [own.Budget, own.CurrentUsage, shared.CurrentUsage];
        let last = [0, 1, 2].map(|i| LAST[i].swap(now[i], Ordering::Relaxed));
        if last[0] != 0 && last[0].abs_diff(own.Budget) >= (256u64 << 20) {
            tracing::info!(
                "the system changed the budget of the card's memory from {} MB to {} MB (frame {}); at the last look {} MB of the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            self.log_video_memory("right after that change");
        }
        Some([card_memory_budget(own.Budget), own.CurrentUsage, shared.Budget, shared.CurrentUsage])
    }

    /// Both of the system's memory groups for this process, in bytes: for
    /// the card's own memory and then for the PC's memory shared with the
    /// card, the budget, the use, what could still be reserved and what
    /// is reserved (the layer reserves none).
    pub(crate) fn video_memory_groups(&self) -> Option<[[u64; 4]; 2]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        let all = |m: &DXGI_QUERY_VIDEO_MEMORY_INFO| {
            [m.Budget, m.CurrentUsage, m.AvailableForReservation, m.CurrentReservation]
        };
        Some([all(&own), all(&shared)])
    }

    /// Logs [`Self::video_memory_groups`], with `when` it is said.
    pub(crate) fn log_video_memory(&self, when: &str) {
        let Some([own, shared]) = self.video_memory_groups() else {
            return;
        };
        tracing::info!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be reserved, {} MB reserved (the layer reserves none)",
            when,
            own[0] >> 20,
            own[1] >> 20,
            own[2] >> 20,
            own[3] >> 20,
            shared[0] >> 20,
            shared[1] >> 20,
            shared[2] >> 20,
            shared[3] >> 20
        );
    }

    /// What the card's queues owe, for the freeze catcher, read from a
    /// thread of its own and never waiting: for the drawing queue and then
    /// for the relay's fetch fence, the value the fence is to reach, and the
    /// value it has reached. The drawing queue's first is the larger of the
    /// last one a send thread's signal returned for and the last noted at a
    /// submission that signals itself; the submission counter is not read
    /// while a submission holds it (`None`).
    pub(crate) fn queue_fences(&self) -> [QueueFence; 2] {
        let handed = send_thread::signalled_on_queue().max(LAST_SIGNALLED.load(Ordering::Acquire));
        let numbered = self.submitted.try_lock().ok().map(|n| *n);
        // SAFETY: plain reads of fences of ours.
        let direct = unsafe { self.fence.GetCompletedValue() };
        let fetch = RELAY_FENCE
            .get()
            // SAFETY: as above.
            .map(|f| (RELAY_SENT.load(Ordering::Acquire), unsafe { f.0.GetCompletedValue() }));
        [
            QueueFence { numbered, handed, done: direct },
            QueueFence { numbered: fetch.map(|f| f.0), handed: fetch.map_or(0, |f| f.0), done: fetch.map_or(0, |f| f.1) },
        ]
    }

    /// A buffer in system memory that the CPU maps (write-back, so reading
    /// it is fast too) and shaders read and write: for host copies of title
    /// memory that shaders write, which upload memory cannot be. Starts in
    /// the common state (buffers move out of it implicitly).
    #[track_caller]
    pub(crate) fn shared_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.shared_buffer_with(size, false)
    }

    /// [`Host::shared_buffer`] for a buffer that only lists sent after it was
    /// made reach, by an address in the list (never a descriptor slot): no
    /// wait with `VICTORY_WAIT_RESIDENT=2`.
    #[track_caller]
    pub(crate) fn shared_buffer_listed(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.shared_buffer_with(size, true)
    }

    #[track_caller]
    fn shared_buffer_with(&self, size: u64, listed: bool) -> Option<(ID3D12Resource, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    if listed { not_resident_listed() } else { not_resident() },
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    if listed {
                        resident_listed(&self.device, b)?;
                        mapped_listed(&self.device)?;
                    } else {
                        resident(&self.device, b)?;
                        mapped(&self.device)?;
                    }
                    b.Map(0, None, Some(&mut data))
                })
        };
        if made.is_ok() {
            crate::memcensus::mapped_in("shared", std::panic::Location::caller(), data.cast(), size);
        }
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "a shared buffer".into());
            crate::copystat::mapped_in("shared", std::panic::Location::caller(), data.cast(), size);
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-SHARED-BUFFER", "no shared buffer");
                None
            }
        }
    }

    /// Whether buffers can lie in the card's memory and be mapped by the CPU
    /// (`D3D12_HEAP_TYPE_GPU_UPLOAD`: a resizable BAR, and a system and driver
    /// that offer it); logged once.
    pub(crate) fn mapped_card_memory(&self) -> bool {
        static THERE: OnceLock<bool> = OnceLock::new();
        *THERE.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS16,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.GPUUploadHeapSupported.as_bool();
            tracing::info!(supported, "card memory the CPU maps");
            supported
        })
    }

    /// Card memory mapped by the CPU, read by shaders and writable with
    /// `written`. CPU reads cross the bus a few bytes at a time; only write.
    #[track_caller]
    pub(crate) fn mapped_card_buffer(&self, size: u64, written: bool) -> Option<(ID3D12Resource, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        if !self.mapped_card_memory() {
            return None;
        }
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if written {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    resident(&self.device, b)?;
                    mapped(&self.device)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        if made.is_ok() {
            crate::memcensus::mapped_in("card, mapped", std::panic::Location::caller(), data.cast(), size);
        }
        #[cfg(feature = "diagnostics")]
        if made.is_ok() {
            crate::copystat::mapped_in("card, mapped", std::panic::Location::caller(), data.cast(), size);
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-BUFFER-CARD-MEMORY-CPU", "no buffer in card memory the CPU maps");
                None
            }
        }
    }

    /// [`Host::mapped_card_buffer`] for a window of title memory, cut from a
    /// block (64 MiB, or `VICTORY_BAR_BLOCK_MB`; `VICTORY_BAR_POOL=1`, [`crate::pool::bar_buffer`]);
    /// `None` when the pool is off or has no piece, and the caller makes its
    /// own.
    #[track_caller]
    pub(crate) fn mapped_card_piece(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if !self.mapped_card_memory() {
            return None;
        }
        let made = crate::pool::bar_buffer(&self.device, size)?;
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        crate::memcensus::mapped_in("card, mapped (block)", std::panic::Location::caller(), made.1.cast(), size);
        #[cfg(feature = "diagnostics")]
        {
            crate::copystat::mapped_in("card, mapped (block)", std::panic::Location::caller(), made.1.cast(), size);
            crate::book::made(&made.0, || "a window in a block of card memory the CPU maps".into());
        }
        Some(made)
    }

    /// A device-local buffer shaders may write (unordered access) and indirect
    /// execution may read, starting in the common state.
    #[track_caller]
    pub(crate) fn uav_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        self.uav_buffer_made(size, false, false)
    }

    /// [`Host::uav_buffer`] for a buffer that only lists recorded after it
    /// was made reach, by its address or in copies, and only on a queue that
    /// calls [`paged_before`]: never in a descriptor slot, a raw arena or
    /// memory the CPU maps. With [`resident_async`] its residency is enqueued
    /// ([`enqueue_resident`]) and nothing is waited for here; with
    /// `VICTORY_WAIT_RESIDENT=2` it is made with no wait at all
    /// ([`not_resident_listed`]); else it is [`Host::uav_buffer`].
    #[track_caller]
    pub(crate) fn uav_buffer_queued(&self, size: u64) -> Option<ID3D12Resource> {
        if resident_async() {
            return self.uav_buffer_made(size, true, false);
        }
        if resident_for_slots_only() {
            return self.uav_buffer_made(size, false, true);
        }
        self.uav_buffer(size)
    }

    /// The buffer of [`Host::uav_buffer`]; `queued`: made resident by
    /// [`enqueue_resident`] in place of [`resident`] and [`mapped`];
    /// `listed`: no wait (`VICTORY_WAIT_RESIDENT=2`, memory only lists sent
    /// after it reach).
    #[track_caller]
    fn uav_buffer_made(&self, size: u64, queued: bool, listed: bool) -> Option<ID3D12Resource> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        uav_made_by(std::panic::Location::caller(), size);
        UAV_POOL[0].fetch_add(1, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a device-local buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                if listed { not_resident_listed() } else { not_resident() },
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        #[cfg(feature = "diagnostics")]
        if let Some(b) = &buffer {
            crate::book::made(b, || "an unordered access buffer".into());
        }
        let made = if queued {
            made.and_then(|()| buffer.as_ref().map_or(Ok(()), |b| enqueue_resident(&self.device, b)))
        } else if listed {
            made.and_then(|()| buffer.as_ref().map_or(Ok(()), |b| resident_listed(&self.device, b))).and_then(|()| mapped_listed(&self.device))
        } else {
            made.and_then(|()| buffer.as_ref().map_or(Ok(()), |b| resident(&self.device, b))).and_then(|()| mapped(&self.device))
        };
        match made {
            Ok(()) => buffer,
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-UNORDERED-ACCESS-BUFFER", "no unordered-access buffer");
                None
            }
        }
    }

    /// [`Host::shared_buffer`] for a copy of title memory (`crate::shadow`):
    /// a piece of a block where it can be ([`crate::pool::copy_buffer`]).
    #[track_caller]
    pub(crate) fn copy_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let Some((buffer, data)) = crate::pool::copy_buffer(&self.device, size) else {
            return self.shared_buffer(size);
        };
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "a shared buffer in a block".into());
        Some((buffer, data))
    }

    /// [`Host::uav_buffer`] for a copy's card side (`crate::shadow`): a piece
    /// of a block where it can be ([`crate::pool::card_buffer`]); true: its
    /// memory was used before and is not zeros.
    #[track_caller]
    pub(crate) fn card_buffer(&self, size: u64) -> Option<(ID3D12Resource, bool)> {
        let Some((buffer, again)) = crate::pool::card_buffer(&self.device, size) else {
            return self.uav_buffer(size).map(|b| (b, false));
        };
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "an unordered access buffer in a block".into());
        Some((buffer, again))
    }

    /// The hash buffer of a copy in the card's memory with [`uav_pool`] on:
    /// a piece of a block where it can be, with whatever bytes it held
    /// before (the caller hashes every piece into it before it is read),
    /// else a committed buffer ([`Host::uav_buffer`]). victory-submit, in
    /// the card plan.
    #[track_caller]
    fn hash_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        let Some((buffer, _)) = crate::pool::card_buffer(&self.device, size) else {
            UAV_POOL[2].fetch_add(1, Ordering::Relaxed);
            return self.uav_buffer(size);
        };
        UAV_POOL[1].fetch_add(1, Ordering::Relaxed);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "hashes of a copy's pieces in a block".into());
        Some(buffer)
    }
}

/// For adapters without device-removed data (the software one): the pipelines
/// bound in the failed submission's lists, plus the last commands noted in
/// diagnostics builds (`VICTORY_D3D12_DRED`).
fn last_notes(runs: &[&HostList]) -> String {
    let mut text = String::new();
    let mut pipes = std::collections::BTreeSet::new();
    for r in runs {
        let guard = r.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        for p in guard.iter() {
            if !pipes.contains(p) {
                pipes.insert(p.clone());
            }
        }
    }
    if !pipes.is_empty() {
        let shown: Vec<&str> = pipes.iter().take(16).map(String::as_str).collect();
        text.push_str(&format!(
            "; pipelines in failed lists ({} unique of {} lists): {}",
            pipes.len(),
            runs.len(),
            shown.join(", ")
        ));
    }
    #[cfg(feature = "diagnostics")]
    {
        for (i, r) in runs.iter().enumerate() {
            let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
            for (n, _) in notes.iter().rev().take(6).rev() {
                text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
            }
        }
    }
    text
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads (diagnostics).
#[cfg(feature = "diagnostics")]
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`: diagnostics builds with
/// device-removed data on).
/// For a list that stopped at command `done`: what the indirect executions
/// there ran, from the one before it to the next barrier (four at most), and
/// what the heap slots their user data names hold now.
#[cfg(feature = "diagnostics")]
fn indirects_around(history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize, all: &indirects::Shared) -> String {
    let indirect = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT;
    let all = all.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    let mut shown = 0;
    let mesh = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_DISPATCHMESH;
    for (at, op) in history.iter().enumerate().skip(done.saturating_sub(1)) {
        if shown == 4 || (at > done && *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER) {
            break;
        }
        if !indirect(op) && !mesh(op) {
            continue;
        }
        shown += 1;
        let direct = mesh(op);
        let nth = if direct { indirects::before(history, at, mesh) } else { indirects::before(history, at, indirect) };
        let Some((what, words)) = all.nth(nth, direct) else {
            continue;
        };
        text.push_str(&format!("; command {at} ran {what}"));
        for (word, slot, what) in crate::descriptor::host::describe_slots(words) {
            text.push_str(&format!(", word {word} slot {slot}: {what}"));
        }
    }
    text
}

fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th (run 41).
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// A window of the given client size, owned by its own message thread.
fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("victory-window".into())
        .spawn(move || {
            let made = make_window(width, height);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the default handling for our window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("VIctory");
    // SAFETY: registers our class once and creates a window of it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("VIctory"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn pump() {
    let mut message = MSG::default();
    // SAFETY: the standard message loop of this thread's window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod trail {
    /// The trail keeps the newest things, and the report made when the
    /// host device is removed says them and the pipeline library's state
    /// (no card is asked for any of it).
    #[test]
    fn the_removal_report_says_the_newest_things_done() {
        for n in 0..super::TRAIL_MOST + 5 {
            super::trail(|| format!("thing {n} done"));
        }
        let text = super::removal_context();
        assert!(text.contains("the submitting thread was"));
        assert!(text.contains("pipeline library: no call running"));
        assert!(text.contains(&format!("thing {} done", super::TRAIL_MOST + 4)));
        assert!(!text.contains("thing 4 done"), "the oldest entries are dropped");
    }
}

#[cfg(test)]
mod spare {
    use super::Spare;

    /// Kept things come back by size, the last given first, and nothing is
    /// kept past the limit.
    #[test]
    fn kept_things_come_back_by_size_within_the_limit() {
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.give(1, 4, 10), None);
        assert_eq!(spare.give(2, 1, 10), None);
        assert_eq!(spare.give(3, 4, 10), None);
        assert_eq!(spare.bytes, 9);
        // Past the limit: handed back, nothing changes.
        assert_eq!(spare.give(4, 4, 10), Some(4));
        assert_eq!(spare.bytes, 9);
        assert_eq!(spare.take(2), None, "no thing of that size");
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.take(4), Some(1));
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.take(1), Some(2));
        assert_eq!(spare.bytes, 0);
        assert!(spare.kept.is_empty());
    }
}

#[cfg(test)]
mod refresh_tests;

#[cfg(test)]
mod batch;  // Batch::texture_due lives here; `mod tests` is already taken at the top of this file


#[cfg(test)]
mod sparse_tests;

mod deferred_copy;
