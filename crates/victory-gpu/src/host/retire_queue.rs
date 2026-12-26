//! Retirement of host objects: the queue of objects the card may still use,
//! the sweep that frees them once a submission has finished, and the
//! batched retirement a list collects while it records.
//! Runs on the list threads (retire), the send thread, `victory-bury` and
//! the sweep worker.
//! Guards rule 2 for host objects: nothing is freed while a flight may read it.
//! Neighbours: `retirement` (the queue type), `sweep_worker`, `flight_trail`.

use super::*;

pub(super) static RETIRED: LazyLock<Mutex<retirement::Queue<Retired>>> = LazyLock::new(|| {
    Mutex::new(retirement::Queue::new(std::env::var_os("VICTORY_RETIRE_FENCE_KEYED").is_some_and(|v| v == "1")))
});
/// Submissions started and finished (waited for).
pub(super) static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A retired object, dropped on whatever thread finishes the submission.
#[allow(dead_code)]
pub(super) enum Retired {
    Any(Box<dyn std::any::Any>),
    /// What a descriptor slot showed: 20,000 a frame, without a box each.
    Resource(ID3D12Resource),
}
// SAFETY: what is retired is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, dropped once.
unsafe impl Send for Retired {}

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
pub(super) fn sweep(require_post: bool) -> bool {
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
pub(super) fn sweep_part(step: u32) {
    // (Its parts are spans of the timeline: one sweep a second took 24 ms of
    // the submitting thread in run a5b-ab2.)
    match step {
        1 => {
            let _part = crate::timeline::span("sweep: the book checked");
            #[cfg(feature = "diagnostics")]
            crate::book::check();
            let _part = crate::timeline::span("sweep: residency and idle lists");
            crate::residency::refresh();
            fetch_cache::trim_card();
            let pressured = crate::residency::pressured();
            if pressured {
                trim_spare_chunks();
                crate::list::trim_idle();
            } else if crate::residency::limited_host_ram() {
                crate::list::trim_idle();
            }
            if !pressured {
                trim_spare_calm();
            }
            allocators::trim_idle(pressured);
            ram_audit::sample();
            owners::periodic();
            crate::resource::alias_census();
        }
        2 => {
            let _part = crate::timeline::span("sweep: the pools' room");
            let memory = host().and_then(|h| h.video_memory());
            let pressure = idle_scratch::pressure(memory, crate::residency::pressured());
            crate::list::trim_idle_indirect(pressure);
            place::trim_card_spare(pressure);
            card_steps::trim_idle(pressure);
            trim_card_spare_chunks(memory);
            crate::streamline::xess_trim_idle(pressure);
            crate::pool::room(memory);
            crate::mips::compact_sparse();
            crate::rt::trim_live_tables();
            crate::rt::trim_spares(pressure);
            crate::resource::free_ended(usize::MAX);
            retirement::report();
            resource_keep::report();
            #[cfg(feature = "diagnostics")]
            deferred_reuse::report();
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
        .push(started, Retired::Any(Box::new(object)), false);
}

/// An execution receipt already carries its exact submission number and
/// independent physical fence. Never invoke its destructor inline under a
/// submission/send lock, even with BURY_LAG=0.
pub(crate) fn retire_completed<T: 'static>(number: u64, object: T) {
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push(number, Retired::Any(Box::new(object)), false);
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
    RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push(started, Retired::Resource(object), true);
}

/// What a thread has let go through [`retire_resource_batched`] and not yet
/// handed to [`RETIRED`], each with the submission number it waits for. Handed
/// over when the thread's batch ends (a new submission number, or
/// [`RETIRE_BATCH_MOST`] entries) and when the thread exits: nobody else
/// holds them, and the card may still read a resource in it.
pub(super) struct RetirePending(pub(super) Vec<(u64, Retired)>);

impl RetirePending {
    /// Hands what is pending to the shared queue under one lock.
    pub(super) fn give_over(&mut self) {
        if self.0.is_empty() {
            return;
        }
        RETIRED.lock().unwrap_or_else(|e| e.into_inner()).extend_resources(self.0.drain(..));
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
pub(super) const RETIRE_BATCH_MOST: usize = 256;

thread_local! {
    /// This thread's pending retirements ([`RetirePending`]).
    pub(super) static RETIRE_PENDING: std::cell::RefCell<RetirePending> = const { std::cell::RefCell::new(RetirePending(Vec::new())) };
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
/// nothing is dropped before that boundary; the FIFO can delay eligible
/// resources until earlier entries finish. Runs on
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
        RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push(started, Retired::Resource(object), true);
    }
}

/// How many submissions later than it could (the last one that may use it
/// has finished) an object let go is dropped, and a host list that has run
/// is reset, about two frames: the device losses of the night of 2026-11-25
/// were page faults in memory nothing of ours named any more, at no command
/// in particular. Objects let go while nothing runs wait as well: lists
/// recorded and not yet sent may name them. `VICTORY_BURY_LAG=0`: not.
pub(super) fn bury_lag() -> u64 {
    static LAG: OnceLock<u64> = OnceLock::new();
    *LAG.get_or_init(|| {
        let default = if crate::residency::limited_host_ram() { 16 } else { 64 };
        std::env::var("VICTORY_BURY_LAG").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    })
}

/// Drops objects eligible at the unchanged burial boundary.
pub(super) fn bury(finished: u64) {
    let finished = finished.saturating_sub(bury_lag());
    let done = RETIRED.lock().unwrap_or_else(|e| e.into_inner()).take(finished);
    if done.is_empty() {
        return;
    }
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
pub(super) static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
