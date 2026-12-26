//! Opt-in title-side buffer lifecycle observations. This never changes memory
//! ownership, protection, refresh, or landing. A matching creation is only a
//! candidate: flags and a successful lock do not prove exclusivity, aliases,
//! complete reader coverage, or that the CPU did not write through the pointer.
//! The private title facts name the four entries and the observed field layout.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use iced_x86::{Decoder, DecoderOptions, FlowControl};
use victory_core::title;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const ENV: &str = "VICTORY_OWNERSHIP_OBSERVER";
const MAX_LIVE: usize = 8192;
const MAX_EVENTS: u64 = 32768;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static ATTEMPTED: AtomicBool = AtomicBool::new(false);
static CREATE: AtomicUsize = AtomicUsize::new(0);
static LOCK: AtomicUsize = AtomicUsize::new(0);
static UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static LAYOUT: OnceLock<Layout> = OnceLock::new();
static STATE: Mutex<Option<Ledger>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buffer {
    address: usize,
    len: usize,
    resource: usize,
    bind: u16,
    memory: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Object {
    generation: u64,
    buffer: Buffer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Open {
    object: usize,
    generation: u64,
    address: usize,
    len: usize,
    mode: Option<u8>,
}

#[derive(Default)]
struct Ledger {
    generation: u64,
    events: u64,
    objects: HashMap<usize, Object>,
    locks: HashMap<usize, Open>,
}

impl Ledger {
    fn created(&mut self, key: usize, buffer: Buffer) -> (Object, Option<Object>) {
        self.generation += 1;
        let object = Object { generation: self.generation, buffer };
        (object, self.objects.insert(key, object))
    }

    fn opened(&mut self, key: usize, object: usize, address: usize, len: usize, mode: Option<u8>) -> Option<(Open, Option<Open>)> {
        let generation = self.objects.get(&object)?.generation;
        let open = Open { object, generation, address, len, mode };
        Some((open, self.locks.insert(key, open)))
    }

    fn closed(&mut self, key: usize) -> Option<(Open, bool)> {
        let open = self.locks.remove(&key)?;
        let current = self.objects.get(&open.object).is_some_and(|o| o.generation == open.generation);
        Some((open, current))
    }

    fn released(&mut self, key: usize) -> Option<Object> {
        // Keep the lock's captured generation until its unlock, so an old
        // lock cannot be accidentally attributed to a replacement object.
        self.objects.remove(&key)
    }
}

struct Layout {
    count: usize,
    stride: usize,
    bind: usize,
    memory: usize,
    address: usize,
    resource: usize,
    lock_object: usize,
    lock_address: usize,
    lock_len: usize,
    lock_mode: usize,
    stride_mask: u16,
    bind_mask: u16,
    bind_value: u16,
    memory_mask: u16,
    memory_value: u16,
}

impl Layout {
    fn from_facts() -> Option<Self> {
        let number = |key: &str| title::number(&format!("ownership_observer.{key}"));
        let word = |key| u16::try_from(number(key)?).ok();
        let buffer_size = usize::try_from(number("buffer_size")?).ok()?;
        let lock_size = usize::try_from(number("lock_size")?).ok()?;
        // Bound the externally certified layout; no access to an entire
        // object, or to bytes pointed to by any recorded pointer.
        if buffer_size == 0 || buffer_size > 4096 || lock_size == 0 || lock_size > 4096 {
            return None;
        }
        let field = |key, width: usize, size| {
            let at = usize::try_from(number(key)?).ok()?;
            (at.checked_add(width)? <= size).then_some(at)
        };
        let layout = Self {
            count: field("count", 4, buffer_size)?,
            stride: field("stride", 2, buffer_size)?,
            bind: field("bind", 2, buffer_size)?,
            memory: field("memory", 2, buffer_size)?,
            address: field("address", 8, buffer_size)?,
            resource: field("resource", 8, buffer_size)?,
            lock_object: field("lock_object", 8, lock_size)?,
            lock_address: field("lock_address", 8, lock_size)?,
            lock_len: field("lock_len", 4, lock_size)?,
            lock_mode: field("lock_mode", 1, lock_size)?,
            stride_mask: word("stride_mask")?,
            bind_mask: word("bind_mask")?,
            bind_value: word("bind_value")?,
            memory_mask: word("memory_mask")?,
            memory_value: word("memory_value")?,
        };
        (layout.stride_mask != 0
            && layout.bind_value != 0
            && layout.bind_value & !layout.bind_mask == 0
            && layout.memory_value != 0
            && layout.memory_value & !layout.memory_mask == 0)
            .then_some(layout)
    }

    /// A successful creation's buffer header is alive for this call.
    /// The externally certified layout, checked before arming, names the
    /// individual fields. Do not follow pointers to resource memory.
    unsafe fn buffer(&self, object: *const u8) -> Option<Buffer> {
        // SAFETY: the caller's live header and the certified field layout.
        unsafe {
            let bind = object.add(self.bind).cast::<u16>().read_unaligned();
            let memory = object.add(self.memory).cast::<u16>().read_unaligned();
            if bind & self.bind_mask != self.bind_value || memory & self.memory_mask != self.memory_value {
                return None;
            }
            let count = object.add(self.count).cast::<u32>().read_unaligned();
            let stride = object.add(self.stride).cast::<u16>().read_unaligned() & self.stride_mask;
            let address = object.add(self.address).cast::<usize>().read_unaligned();
            // Overflow and empty intervals are retained as unknown length,
            // never converted into evidence that a range may be skipped.
            let len = count.checked_mul(u32::from(stride)).unwrap_or(0) as usize;
            let len = if address != 0 && address.checked_add(len).is_some() { len } else { 0 };
            let resource = object.add(self.resource).cast::<usize>().read_unaligned();
            Some(Buffer { address, len, resource, bind, memory })
        }
    }
}

fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn observe(f: impl FnOnce(&mut Ledger)) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    // A concurrent observer may already have stopped the census.
    if !active() {
        return;
    }
    let Some(state) = state.as_mut() else { return };
    if state.events >= MAX_EVENTS || state.objects.len() >= MAX_LIVE || state.locks.len() >= MAX_LIVE {
        ACTIVE.store(false, Ordering::Release);
        tracing::warn!(id = "E-LOADER-OWNERSHIP-OBSERVER-LIMIT", events = state.events,
            objects = state.objects.len(), locks = state.locks.len(),
            "ownership observer stopped at its diagnostic limit; the event stream is incomplete");
        return;
    }
    f(state);
}

extern "system" fn creating(object: *mut u8, init: *const u8) -> u64 {
    // SAFETY: the exact build's certified creation ABI; installed original
    // is published before the entry can reach us. Preserve all of RAX.
    let original: extern "system" fn(*mut u8, *const u8) -> u64 =
        unsafe { std::mem::transmute(CREATE.load(Ordering::Acquire)) };
    let result = original(object, init);
    // SAFETY: the original just returned from the certified creation entry.
    unsafe { created(object, init, result) };
    result
}

/// Also called by the production pieces replacement, at the same boundary.
/// # Safety
/// `object` is the live title object just returned from creation, `init` the
/// original argument (only its presence is observed), `result` the return.
pub unsafe fn created(object: *mut u8, init: *const u8, result: u64) {
    if active() && !object.is_null() {
        let key = object as usize;
        let buffer = if result & 0xff != 0 {
            // SAFETY: on success the title's buffer header is initialized
            // and remains alive at the return boundary.
            LAYOUT.get().and_then(|layout| unsafe { layout.buffer(object) })
        } else {
            None
        };
        observe(|state| {
            if let Some(buffer) = buffer {
                let (object, previous) = state.created(key, buffer);
                state.events += 1;
                tracing::info!(event = "create", seq = state.events, object = key,
                    generation = object.generation, address = buffer.address, len = buffer.len,
                    resource = buffer.resource, bind = buffer.bind, memory = buffer.memory,
                    init_present = !init.is_null(), replaced = ?previous.map(|o| o.generation),
                    "ownership candidate");
            } else if let Some(previous) = state.released(key) {
                state.events += 1;
                tracing::info!(event = "replace_unknown", seq = state.events, object = key,
                    generation = previous.generation, success = result & 0xff != 0,
                    "ownership candidate");
            }
        });
    }
}

extern "system" fn locking(lock: *mut u8) -> u64 {
    // SAFETY: the exact build's certified lock ABI and published original.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(LOCK.load(Ordering::Acquire)) };
    let result = original(lock);
    // SAFETY: the original just returned from the certified lock entry.
    unsafe { locked(lock, result) };
    result
}

/// Observe the same successful/failed lock return in a shared replacement.
/// # Safety
/// `lock` is the original live title lock record; `result` is its return.
pub unsafe fn locked(lock: *mut u8, result: u64) {
    if active() && result & 0xff == 0 {
        let key = lock as usize;
        observe(|state| {
            if let Some((previous, current)) = state.closed(key) {
                state.events += 1;
                tracing::info!(event = "lock_failed_reuse", seq = state.events, lock = key,
                    object = previous.object, generation = previous.generation, current,
                    "ownership candidate");
            }
        });
    } else if active() && !lock.is_null() {
        let Some(layout) = LAYOUT.get() else { return };
        // SAFETY: the original lock reads this member of its live record.
        let object = unsafe { lock.add(layout.lock_object).cast::<usize>().read_unaligned() };
        let key = lock as usize;
        observe(|state| {
            if state.objects.contains_key(&object) {
                // SAFETY: a successful lock of a tracked buffer initializes
                // these two members of the live lock record. The returned
                // memory is recorded as an address, never dereferenced.
                let (address, len) = unsafe {
                    (lock.add(layout.lock_address).cast::<usize>().read_unaligned(),
                     lock.add(layout.lock_len).cast::<u32>().read_unaligned() as usize)
                };
                // The mode byte is caller-supplied, not necessarily initialized
                // by every caller. Copy its raw representation through the OS
                // rather than treating it as an initialized Rust value.
                let mut mode = 0u8;
                let mut copied = 0;
                // SAFETY: the OS checks the source; the destination is one
                // initialized writable byte and the count is a valid out-param.
                let readable = unsafe {
                    ReadProcessMemory(GetCurrentProcess(), lock.wrapping_add(layout.lock_mode).cast(),
                        (&mut mode as *mut u8).cast(), 1, &mut copied)
                } != 0 && copied == 1;
                let Some((open, previous)) = state.opened(key, object, address, len, readable.then_some(mode)) else { return };
                state.events += 1;
                tracing::info!(event = "lock", seq = state.events, lock = key, object,
                    generation = open.generation, address = open.address, len = open.len,
                    raw_mode = ?open.mode, replaced = ?previous.map(|o| o.generation),
                    "ownership candidate");
            } else if let Some((previous, current)) = state.closed(key) {
                state.events += 1;
                tracing::info!(event = "lock_replaced_unknown", seq = state.events, lock = key,
                    object = previous.object, generation = previous.generation, current,
                    "ownership candidate");
            }
        });
    }
}

extern "system" fn unlocking(lock: *mut u8) -> u64 {
    // SAFETY: the exact build's certified unlock ABI and published original.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(UNLOCK.load(Ordering::Acquire)) };
    if active() {
        let key = lock as usize;
        observe(|state| {
            if let Some((open, current)) = state.closed(key) {
                state.events += 1;
                tracing::info!(event = "unlock", seq = state.events, lock = key,
                    object = open.object, generation = open.generation, current,
                    "ownership candidate");
            }
        });
    }
    original(lock)
}

extern "system" fn releasing(object: *mut u8) -> u64 {
    // SAFETY: the exact build's certified release ABI and published original.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    released(object as usize);
    original(object)
}

/// Object release entry, before the production pieces owner is ended.
pub fn released(key: usize) {
    if active() {
        observe(|state| {
            if let Some(object) = state.released(key) {
                state.events += 1;
                tracing::info!(event = "release", seq = state.events, object = key,
                    generation = object.generation,
                    open_locks = state.locks.values().filter(|l| l.object == key && l.generation == object.generation).count(),
                    "ownership candidate");
            }
        });
    }
}

/// Only straight-line, position-independent whole instructions. Refuse
/// malformed facts instead of guessing a relocation in the trampoline.
fn valid_prefix(bytes: &[u8]) -> bool {
    if !(5..=19).contains(&bytes.len()) {
        return false;
    }
    let mut decoder = Decoder::new(64, bytes, DecoderOptions::NONE);
    while decoder.can_decode() {
        let ins = decoder.decode();
        if ins.is_invalid() || ins.flow_control() != FlowControl::Next || ins.is_ip_rel_memory_operand() {
            return false;
        }
    }
    true
}

/// Preflight receipt for the still-unmodified ownership entries. Consumed
/// after the production pieces installation reports whether it took them.
pub struct Prepared {
    base: usize,
    size: usize,
    hash: blake3::Hash,
    layout: Layout,
    checked: Vec<(usize, Vec<u8>)>,
    shared: bool,
}

fn entries() -> [(&'static str, usize, &'static AtomicUsize); 4] {
    [
        ("ownership_observer.release", releasing as *const () as usize, &RELEASE),
        ("ownership_observer.unlock", unlocking as *const () as usize, &UNLOCK),
        ("ownership_observer.lock", locking as *const () as usize, &LOCK),
        ("ownership_observer.create", creating as *const () as usize, &CREATE),
    ]
}

/// Preflight all four entries before production replacements are installed.
/// Nothing is patched or armed at this point.
///
/// # Safety
/// The image and hash satisfy title_detour's contract, with the exact entry
/// ABIs and complete displaced-instruction certificates in the title facts.
pub unsafe fn prepare(base: usize, size: usize, hash: &blake3::Hash) -> Option<Prepared> {
    if !std::env::var_os(ENV).is_some_and(|v| v == "1") {
        return None;
    }
    if ATTEMPTED.swap(true, Ordering::AcqRel) {
        ACTIVE.store(false, Ordering::Release);
        tracing::warn!("ownership observer only supports one title mapping; disabled");
        return None;
    }
    let Some(layout) = Layout::from_facts() else {
        tracing::info!("ownership observer not armed: layout facts missing or invalid");
        return None;
    };
    let mut checked: Vec<(usize, Vec<u8>)> = Vec::new();
    for (key, _, _) in entries() {
        let found = title::number(&format!("{key}.rva")).and_then(|v| usize::try_from(v).ok())
            .zip(title::bytes(&format!("{key}.expect")));
        let Some((rva, bytes)) = found else {
            tracing::info!(key, "ownership observer not armed: entry facts missing");
            return None;
        };
        if !valid_prefix(&bytes) || title::has(&format!("{key}.rip"))
            // SAFETY: the caller's mapped image and hash, before any title code runs.
            || !unsafe { crate::title_detour::present(base, size, hash, key) }
            || checked.iter().any(|(at, old)| *at < rva + bytes.len() && rva < *at + old.len())
        {
            tracing::info!(key, "ownership observer not armed: entry certificate rejected");
            return None;
        }
        checked.push((rva, bytes));
    }
    // The three shared callbacks are tied to exact entry identity, not to
    // whether a switch was requested. Both sets of certificates are checked
    // against the pristine image. Unlock must remain a distinct entry.
    let shared = [(0, "pieces.buffer_release"), (2, "pieces.lock"), (3, "pieces.create")]
        .into_iter().all(|(i, key)| {
            title::number(&format!("{key}.rva")) == Some(checked[i].0 as u64)
                // SAFETY: the same quiescent certified image as above.
                && unsafe { crate::title_detour::present(base, size, hash, key) }
        });
    Some(Prepared { base, size, hash: *hash, layout, checked, shared })
}

/// Finish the observer on the same still-quiescent image. If production
/// pieces owns the three overlapping entries, install only unlock; otherwise
/// use the four original detours. No event is emitted on partial admission.
/// # Safety
/// The prepared image remains mapped, no title code has run, and `pieces`
/// is true only after all pieces replacements were successfully installed
/// with the matching create/lock/release callbacks in this build.
pub unsafe fn finish(prepared: Prepared, pieces: bool) {
    let Prepared { base, size, hash, layout, checked, shared } = prepared;
    if pieces && !shared {
        tracing::info!("ownership observer not armed: production entries do not match");
        return;
    }
    if LAYOUT.set(layout).is_err() {
        return;
    }
    let mut applied: Vec<(usize, Vec<u8>, Vec<u8>)> = Vec::new();
    for (i, ((key, hook, original), (rva, old))) in entries().into_iter().zip(checked).enumerate() {
        if pieces && i != 1 { continue; }
        // SAFETY: all four certificates were checked above; no title code
        // runs yet and these are their exact calling conventions.
        if !unsafe { crate::title_detour::entry(base, size, &hash, key, hook, original) } {
            for (rva, old, patched) in applied.into_iter().rev() {
                // SAFETY: these are the exact bytes just installed in this
                // still-quiescent image, and the original certified prefix.
                if !unsafe { crate::title_detour::bytes_at(base, size, rva, &patched, &old) } {
                    tracing::warn!(id = "E-LOADER-OWNERSHIP-OBSERVER-ROLLBACK", rva,
                        "ownership observer rollback failed; dormant wrapper forwards original");
                }
            }
            tracing::warn!(key, "ownership observer not armed: incomplete detour installation");
            return;
        }
        // SAFETY: the checked prefix lies inside the mapped image and we
        // just installed its detour. Save the exact replacement for rollback.
        let patched = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, old.len()) }.to_vec();
        applied.push((rva, old, patched));
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ledger::default());
    ACTIVE.store(true, Ordering::Release);
    tracing::info!(env = ENV, pieces, "ownership observer armed: candidate events only, no coherence changes");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer() -> Buffer {
        Buffer { address: 4096, len: 64, resource: 23, bind: 1, memory: 2 }
    }

    #[test]
    fn reused_object_does_not_inherit_old_lock() {
        let mut ledger = Ledger::default();
        let (old, _) = ledger.created(1, buffer());
        let (open, _) = ledger.opened(10, 1, 4096, 64, Some(1)).unwrap();
        assert_eq!(open.generation, old.generation);
        assert_eq!(ledger.released(1), Some(old));
        let (new, _) = ledger.created(1, buffer());
        assert_ne!(new.generation, old.generation);
        assert_eq!(ledger.closed(10), Some((open, false)));
        let (open, _) = ledger.opened(10, 1, 4096, 64, Some(1)).unwrap();
        assert_eq!(ledger.closed(10), Some((open, true)));
    }

    #[test]
    fn unknown_objects_do_not_become_candidates_through_locks() {
        let mut ledger = Ledger::default();
        assert_eq!(ledger.opened(10, 1, 4096, 64, None), None);
        assert_eq!(ledger.closed(10), None);
        assert_eq!(ledger.released(1), None);
    }

    #[test]
    fn reused_lock_reports_previous_object_and_generation() {
        let mut ledger = Ledger::default();
        let (first, _) = ledger.created(1, buffer());
        let (second, _) = ledger.created(2, buffer());
        let (previous, _) = ledger.opened(10, 1, 4096, 64, Some(1)).unwrap();
        let (open, replaced) = ledger.opened(10, 2, 4096, 64, None).unwrap();
        assert_eq!(replaced, Some(previous));
        assert_eq!(previous.generation, first.generation);
        assert_eq!(open.generation, second.generation);
        assert_eq!(ledger.closed(10), Some((open, true)));
    }

    #[test]
    fn prefix_rejects_branches_relative_operands_and_partial_instructions() {
        assert!(valid_prefix(&[0x90; 5]));
        assert!(!valid_prefix(&[0xe9, 0, 0, 0, 0]));
        assert!(!valid_prefix(&[0x48, 0x8b, 0x05, 0, 0, 0, 0]));
        assert!(!valid_prefix(&[0x90, 0x90, 0x90, 0x90, 0x48]));
    }
}
