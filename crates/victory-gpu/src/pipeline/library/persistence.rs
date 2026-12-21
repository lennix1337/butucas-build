//! Single-flight persistence for the segmented D3D12 pipeline library.
//! The writer owns at most one bounded serialization at a time, and a
//! failed sealed segment is retried before any later segment is rotated.
//! Nothing in this module owns the PSO returned to the renderer.

use super::*;
use std::sync::Condvar;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

// Hard bound on our one serialization buffer. A segment that has grown
// beyond it cannot shrink: leave its old disk file untouched and refuse new
// optional cache stores for this run, rather than allocate without a bound
// or skip a file number. Runtime PSOs remain usable.
const MAX_SNAPSHOT: usize = 256 << 20;
const MAX_DEFERRED: usize = 1024;

struct State {
    busy: bool,
    waiters: usize,
    last: Option<Instant>,
}

struct Flight {
    state: Mutex<State>,
    done: Condvar,
}

impl Flight {
    const fn new() -> Self {
        Self { state: Mutex::new(State { busy: false, waiters: 0, last: None }), done: Condvar::new() }
    }

    // The PSO worker never waits for a writer, even for its state lock.
    fn try_start(&self, interval: Duration) -> Option<Owner<'_>> {
        let mut state = self.state.try_lock().ok()?;
        if state.busy || state.waiters != 0 || state.last.is_some_and(|t| t.elapsed() < interval) {
            return None;
        }
        state.busy = true;
        state.last = Some(Instant::now());
        Some(Owner(self))
    }

    // Forced saves (exit and the preload tool) drain the old writer first.
    // Give these waiters priority over periodic requests.
    fn wait(&self) -> Owner<'_> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiters += 1;
        while state.busy {
            state = self.done.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.waiters -= 1;
        state.busy = true;
        state.last = Some(Instant::now());
        Owner(self)
    }
}

struct Owner<'a>(&'a Flight);

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.busy = false;
        self.0.done.notify_all();
    }
}

static FLIGHT: Flight = Flight::new();
static FORCED: AtomicUsize = AtomicUsize::new(0);
static OMITTED: AtomicU64 = AtomicU64::new(0);

pub(super) fn force_active() -> bool {
    FORCED.load(Ordering::Acquire) != 0
}

struct Forced;

impl Forced {
    fn new() -> Self {
        FORCED.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Forced {
    fn drop(&mut self) {
        FORCED.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn defer(name: HSTRING, pso: &ID3D12PipelineState) {
    // Recheck under the queue lock: a forced save drains the queue after
    // raising FORCED. An already-running direct store is covered by saving.
    if let Ok(mut pending) = LATER.try_lock()
        && !force_active() && pending.len() < MAX_DEFERRED
    {
        pending.push(Later(name, pso.clone()));
        return;
    }
    OMITTED.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn save(dir: &'static std::path::Path, library: &'static Library, now: bool) {
    if now {
        let _ = save_verified(dir, library);
    } else if !force_active()
        && let Some(owner) = FLIGHT.try_start(save_every())
    {
        // The owner moves with the closure (also released if spawn fails).
        if std::thread::Builder::new().name("victory-library-save".into()).spawn(move || {
            let _owner = owner;
            // SAFETY: priority of this thread alone.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            // The bounded hint file needs no driver snapshot. Keep learning
            // available even when the large serialization is disallowed.
            critical_waits::flush(dir);
            // A periodic save is optional: do not allocate a large CPU
            // snapshot while the existing host commit guard reports pressure.
            if !crate::residency::critical_commit()
                && !save_once(dir, library, true)
                && !force_active()
            {
                std::thread::sleep(Duration::from_millis(250));
                if !force_active() && !crate::residency::critical_commit() {
                    save_once(dir, library, true);
                }
            }
        }).is_err() {
            tracing::warn!(id = "E-GPU-PIPELINE-LIBRARY-HOST-PIPELINE-LIBRARY-SAVED-2", "host pipeline writer could not start");
        }
    }
}

pub(super) fn save_verified(dir: &'static std::path::Path, library: &'static Library) -> bool {
    // Stop admitting new optional stores while the exit/preload drain
    // runs. Calls still return their newly compiled runtime PSO.
    let _forced = Forced::new();
    let _owner = FLIGHT.wait();
    critical_waits::flush(dir);
    // One retry for a transient serialization or I/O error at exit;
    // persistent errors are logged, not an infinite exit wait.
    (save_once(dir, library, false) || save_once(dir, library, false))
        && !library.persist_oversized.load(Ordering::Acquire)
        && library.added.load(Ordering::Relaxed) == 0
        && library.sealed.lock().unwrap_or_else(|e| e.into_inner()).is_none()
        && LATER.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// An offline segment is measured after each admitted store, with no other
/// store admitted until its checkpoint completes. A single opaque driver
/// entry can still exceed the hard cap; never allocate that snapshot or
/// certify its name. The half-cap rotation leaves room for ordinary growth.
fn offline_admit(
    store: impl FnOnce() -> bool,
    size: impl FnOnce() -> usize,
    checkpoint: impl FnOnce() -> bool,
) -> bool {
    if !store() { return false; }
    match size() {
        0 => false,
        n if n > MAX_SNAPSHOT => false,
        n if n >= SEGMENT => checkpoint(),
        _ => true,
    }
}

pub(super) fn store_offline(
    dir: &'static std::path::Path,
    library: &'static Library,
    label: &str,
    name: PCWSTR,
    pso: &ID3D12PipelineState,
) -> bool {
    let _admission = library.offline_store.lock().unwrap_or_else(|e| e.into_inner());
    if force_active() || library.persist_paused.load(Ordering::Acquire) { return false; }
    let number = library.number.load(Ordering::Relaxed);
    let mut stored = false;
    let mut measured = 0;
    // The checkpoint must run after releasing both D3D12/store gates: the
    // forced writer takes the exclusive side itself. Other offline stores
    // still wait at the admission gate throughout serialization and I/O.
    let ok = offline_admit(
        || {
            let _all = one_call();
            let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
            let _call = call("store", label);
            stored = library.store(name, pso);
            stored
        },
        || {
            let _all = one_call();
            let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
            let Some(&open) = library.segments.read().unwrap_or_else(|e| e.into_inner()).last() else { return 0 };
            // SAFETY: live segment, no concurrent store in offline mode.
            measured = unsafe { open.library.GetSerializedSize() };
            measured
        },
        || {
            save_verified(dir, library)
                && library.number.load(Ordering::Relaxed) != number
        },
    );
    if stored && !ok {
        // A failed rotation (including creation of the next segment), an
        // unavailable size, or a failed durable write cannot admit more
        // entries. Keep the files already persisted; final save may retry.
        library.persist_paused.store(true, Ordering::Release);
        if measured > MAX_SNAPSHOT {
            library.persist_oversized.store(true, Ordering::Release);
        }
        tracing::warn!(number, measured, "offline pipeline checkpoint incomplete; further stores paused");
    } else if stored && measured >= SEGMENT {
        tracing::info!(number, measured, "offline pipeline segment checkpointed");
    }
    ok
}

struct Snapshot {
    number: u64,
    added: u64,
    sealed: bool,
    bytes: Vec<u8>,
}

fn serialize(library: &Library, segment: &Segment) -> Option<Vec<u8>> {
    // SAFETY: the caller holds the store exclusion gate; the segment is live.
    let size = unsafe { segment.library.GetSerializedSize() };
    if size > MAX_SNAPSHOT {
        library.persist_oversized.store(true, Ordering::Release);
        library.persist_paused.store(true, Ordering::Release);
        tracing::warn!(size, cap = MAX_SNAPSHOT, "host pipeline snapshot exceeds hard cache-only budget; old disk cache preserved, new stores refused");
        return None;
    }
    if size == 0 {
        tracing::warn!("host pipeline snapshot size unavailable");
        return None;
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        tracing::warn!(size, "host pipeline snapshot allocation failed");
        return None;
    }
    bytes.resize(size, 0);
    let _call = call("serialise", "the open or sealed file's library");
    // SAFETY: a buffer of the exact queried size; stores are excluded.
    if let Err(e) = unsafe { segment.library.Serialize(&mut bytes) } {
        tracing::warn!(error = %e, id = "E-GPU-PIPELINE-LIBRARY-HOST-PIPELINE-LIBRARY-SERIALISED", "host pipeline library not serialised");
        return None;
    }
    Some(bytes)
}

fn capture(library: &Library) -> Result<Option<Snapshot>, ()> {
    let _all = one_call();
    let _alone = library.saving.write().unwrap_or_else(|e| e.into_inner());
    let mut sealed = library.sealed.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((number, segment)) = *sealed {
        let bytes = serialize(library, segment).ok_or(())?;
        return Ok(Some(Snapshot { number, added: 0, sealed: true, bytes }));
    }
    let added = library.added.load(Ordering::Relaxed);
    if added == 0 {
        return Ok(None);
    }
    let open = *library.segments.read().unwrap_or_else(|e| e.into_inner()).last().ok_or(())?;
    let bytes = serialize(library, open).ok_or(())?;
    let number = library.number.load(Ordering::Relaxed);
    // Retain the segment reference, not its serialized buffer, if its write
    // fails. There is no second rotation until this slot has been persisted.
    let rotated = bytes.len() >= SEGMENT
        && number != u64::MAX
        && if let Ok(next) = segment(&library.device, Blob::None) {
            *sealed = Some((number, open));
            std::sync::Arc::make_mut(&mut *library.segments.write().unwrap_or_else(|e| e.into_inner()))
                .push(Box::leak(Box::new(next)));
            library.number.store(number + 1, Ordering::Relaxed);
            library.added.store(0, Ordering::Relaxed);
            true
        } else {
            false
        };
    Ok(Some(Snapshot { number, added, sealed: rotated, bytes }))
}

// A failed write leaves its dirty ownership exactly where capture put it.
// A successful open snapshot acknowledges only the stores it contained;
// concurrent additions during I/O are still dirty. Sealed snapshots clear
// only their own retry slot. The flight excludes all other captures.
fn publish<T>(
    snapshot: &Snapshot,
    added: &AtomicU64,
    sealed: &Mutex<Option<(u64, T)>>,
    write: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    write()?;
    if snapshot.sealed {
        let mut slot = sealed.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(slot.as_ref().is_some_and(|(n, _)| *n == snapshot.number));
        *slot = None;
    } else {
        added.fetch_sub(snapshot.added, Ordering::Relaxed);
    }
    Ok(())
}

fn file_hash(file: &std::path::Path) -> Option<String> {
    let mut hash = blake3::Hasher::new();
    hash.update_reader(std::fs::File::open(file).ok()?).ok()?;
    Some(hash.finalize().to_hex().to_string())
}

/// The receipts of a preload (`stored-*.segments`, apps/victory `warm.rs`) name each file by its hash. A run goes on
/// storing into the last file while that is small, and the changed hash voided the whole receipt: the next start loaded
/// all 11,800 pipelines again to certify them, 85 to 240 s, for one pipeline more. What is written here is the library
/// loaded from that very file (or written by this process, which holds the writer's lease) with pipelines added, none
/// taken away: every name the receipt certifies is still in it, so the receipt is given the new hash. Only where it
/// held the old one. Cut short between the two writes, the receipt is void, as before.
fn renew_receipts(dir: &std::path::Path, number: u64, before: &str, after: &str) {
    let (old, new) = (format!("{number} {before}"), format!("{number} {after}"));
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if !entry.file_name().to_str().is_some_and(|n| n.starts_with("stored-") && n.ends_with(".segments")) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        if !text.lines().skip(1).any(|l| l == old) {
            continue;
        }
        let mut renewed: String = text.lines().map(|l| if l == old { new.as_str() } else { l }).collect::<Vec<_>>().join("\n");
        renewed.push('\n');
        if let Err(e) = write_atomically(&path, renewed.as_bytes(), false) {
            tracing::warn!(error = %e, id = "E-GPU-PIPELINE-LIBRARY-RECEIPT", "pipeline library receipt not renewed: the next preload certifies it anew");
        }
    }
}

fn save_once(dir: &std::path::Path, library: &Library, slowly: bool) -> bool {
    let result = save_inner(dir, library, slowly);
    library.persist_paused.store(!result || library.persist_oversized.load(Ordering::Acquire), Ordering::Release);
    if !result {
        tracing::warn!(id = "E-GPU-PIPELINE-LIBRARY-HOST-PIPELINE-LIBRARY-SAVED-2", "host pipeline persistence will retry; cache-only stores paused");
    }
    result
}

fn save_inner(dir: &std::path::Path, library: &Library, slowly: bool) -> bool {
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!(error = %e, "host pipeline directory unavailable");
        return false;
    }
    // Pending cache-only references are drained before the snapshot, even
    // when admissions are paused. Only the persistence owner drains them.
    if !library.persist_oversized.load(Ordering::Acquire) {
        store_pending(library);
    }
    let mut saved_bytes = 0;
    let mut binary_ok = true;
    // First retry a previously sealed segment, then capture the open one.
    // No more than two serializations; each snapshot is dropped before the next.
    for _ in 0..2 {
        if library.persist_oversized.load(Ordering::Acquire) {
            break;
        }
        let snapshot = match capture(library) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => break,
            Err(()) => {
                binary_ok = library.persist_oversized.load(Ordering::Acquire);
                break;
            }
        };
        let was_retry = snapshot.sealed && snapshot.added == 0;
        if let Err(e) = publish(&snapshot, &library.added, &library.sealed, || {
            let file = file_of(dir, snapshot.number);
            let before = file_hash(&file);
            write_atomically(&file, &snapshot.bytes, slowly)?;
            if let Some(before) = before {
                renew_receipts(dir, snapshot.number, &before, &blake3::hash(&snapshot.bytes).to_hex());
            }
            Ok(())
        }) {
            tracing::warn!(error = %e, number = snapshot.number, "host pipeline snapshot write failed");
            binary_ok = false;
            break;
        }
        SAVED.store(snapshot.bytes.len() as u64, Ordering::Relaxed);
        saved_bytes += snapshot.bytes.len();
        if !was_retry {
            break;
        }
    }
    // The serialization can have deferred more PSOs. A forced save has
    // closed admissions and drained them before capture, so none can arrive
    // now; periodic saves keep the new stores dirty for their next pass.
    if library.persist_oversized.load(Ordering::Acquire) {
        // Only cache-only holds. The actual runtime PSOs are owned elsewhere.
        let pending = std::mem::take(&mut *LATER.lock().unwrap_or_else(|e| e.into_inner()));
        drop(pending);
    } else if binary_ok {
        store_pending(library);
    } else {
        library.persist_paused.store(true, Ordering::Release);
    }
    if (USED_CHANGED.swap(false, Ordering::AcqRel) || saved_bytes != 0)
        && write_out(dir, saved_bytes).is_err()
    {
        USED_CHANGED.store(true, Ordering::Release);
        return false;
    }
    let omitted = OMITTED.swap(0, Ordering::Relaxed);
    if omitted != 0 {
        tracing::info!(omitted, "host pipeline cache-only deferred stores omitted");
    }
    binary_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn offline_admission_checkpoints_the_observed_preload_size_in_segments() {
        use std::cell::Cell;
        let open = Cell::new(0usize);
        let snapshots = Cell::new(0usize);
        let total = Cell::new(0usize);
        // The failing live preload grew to 674 MB over ~19k stores. Model
        // ordinary variable-sized entries, including a large tail, without
        // allocating any of those bytes.
        for i in 0..19_039 {
            let growth = if i % 97 == 0 { 1 << 20 } else { 25_000 };
            assert!(offline_admit(
                || {
                    assert!(open.get() < SEGMENT);
                    open.set(open.get() + growth);
                    total.set(total.get() + growth);
                    true
                },
                || open.get(),
                || {
                    assert!((SEGMENT..=MAX_SNAPSHOT).contains(&open.get()));
                    snapshots.set(snapshots.get() + 1);
                    open.set(0);
                    true
                },
            ));
        }
        assert!(total.get() > MAX_SNAPSHOT);
        assert!(snapshots.get() >= 4);
        assert!(open.get() < SEGMENT);
    }

    #[test]
    fn offline_admission_requires_checkpoint_and_does_not_certify_unknown_size() {
        assert!(!offline_admit(|| false, || panic!("failed store"), || panic!("failed store")));
        assert!(!offline_admit(|| true, || 0, || panic!("unknown size")));
        assert!(offline_admit(|| true, || SEGMENT - 1, || panic!("below threshold")));
        assert!(!offline_admit(|| true, || SEGMENT, || false));
        assert!(offline_admit(|| true, || SEGMENT, || true));
        assert!(!offline_admit(|| true, || MAX_SNAPSHOT + 1, || panic!("oversized snapshot")));
    }

    #[test]
    fn failed_open_write_preserves_dirty_and_concurrent_stores() {
        let added = AtomicU64::new(5);
        let sealed = Mutex::new(None::<(u64, ())>);
        let snapshot = Snapshot { number: 0, added: 3, sealed: false, bytes: vec![] };
        assert!(publish(&snapshot, &added, &sealed, || Err(std::io::Error::other("failed"))).is_err());
        assert_eq!(added.load(Ordering::Relaxed), 5);
        publish(&snapshot, &added, &sealed, || Ok(())).unwrap();
        assert_eq!(added.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn failed_sealed_write_keeps_retry_slot_and_open_dirty() {
        let added = AtomicU64::new(7);
        let sealed = Mutex::new(Some((2, "segment")));
        let snapshot = Snapshot { number: 2, added: 0, sealed: true, bytes: vec![] };
        assert!(publish(&snapshot, &added, &sealed, || Err(std::io::Error::other("failed"))).is_err());
        assert_eq!(*sealed.lock().unwrap(), Some((2, "segment")));
        publish(&snapshot, &added, &sealed, || Ok(())).unwrap();
        assert!(sealed.lock().unwrap().is_none());
        assert_eq!(added.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn forced_save_waits_for_old_writer_and_periodic_requests_do_not_queue() {
        let flight = Arc::new(Flight::new());
        let generation = Arc::new(AtomicU64::new(0));
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("snapshot.bin");
        let ready = Arc::new(Barrier::new(2));
        let finish = Arc::new(Barrier::new(2));
        let background = {
            let (flight, generation, ready, finish) = (flight.clone(), generation.clone(), ready.clone(), finish.clone());
            let target = target.clone();
            std::thread::spawn(move || {
                let _owner = flight.try_start(Duration::ZERO).unwrap();
                ready.wait();
                finish.wait();
                write_atomically(&target, b"old", false).unwrap();
                generation.store(1, Ordering::Release);
            })
        };
        ready.wait();
        assert!(flight.try_start(Duration::ZERO).is_none());
        let forced = {
            let (flight, generation) = (flight.clone(), generation.clone());
            let target = target.clone();
            std::thread::spawn(move || {
                let _owner = flight.wait();
                assert_eq!(generation.load(Ordering::Acquire), 1);
                write_atomically(&target, b"new", false).unwrap();
                generation.store(2, Ordering::Release);
            })
        };
        finish.wait();
        background.join().unwrap();
        forced.join().unwrap();
        assert_eq!(generation.load(Ordering::Acquire), 2);
        assert_eq!(std::fs::read(target).unwrap(), b"new");
        assert!(flight.try_start(Duration::ZERO).is_some());
    }
}
