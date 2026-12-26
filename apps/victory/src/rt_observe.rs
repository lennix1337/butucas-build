//! Opt-in observation of a verified title's real compact-size consumer.
//! This records correlations, not permission to substitute native RT. All
//! code locations, signatures and object offsets are external build facts.
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const CAP: usize = 512;
const MAX_BATCH: usize = 1024;
static ARMED: AtomicBool = AtomicBool::new(false);
static LOST: AtomicBool = AtomicBool::new(false);
static LOSS_REPORTED: AtomicBool = AtomicBool::new(false);
static PRINTED: AtomicUsize = AtomicUsize::new(0);
static FACTS: OnceLock<Facts> = OnceLock::new();
static SCOPE_ORIG: AtomicUsize = AtomicUsize::new(0);
static GET_ORIG: AtomicUsize = AtomicUsize::new(0);
static LOCK_ORIG: AtomicUsize = AtomicUsize::new(0);
static ALLOC_ORIG: AtomicUsize = AtomicUsize::new(0);
static INNER_ORIG: AtomicUsize = AtomicUsize::new(0);
static FREE_ORIG: AtomicUsize = AtomicUsize::new(0);
static CREATE_ORIG: AtomicUsize = AtomicUsize::new(0);
static DESTROY_ORIG: AtomicUsize = AtomicUsize::new(0);
static COMPACT_A: AtomicUsize = AtomicUsize::new(0);
static COMPACT_B: AtomicUsize = AtomicUsize::new(0);

struct Facts {
    source: usize,
    dest: usize,
    readback: usize,
    size: usize,
    key: usize,
    build_frame: usize,
    compact_frame: usize,
    lock_pointer: usize,
    readback_resource: Option<usize>,
    arena_global: usize,
    arena_state: usize,
    arena_base: usize,
    mask: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Entry {
    at: usize,
    source: u64,
    dest: u64,
    object: u64,
    bytes: u64,
    key: u64,
    build_frame: u32,
    compact_frame: u32,
}

fn read<const N: usize>(at: usize, off: usize) -> Option<[u8; N]> {
    if at == 0 {
        return None;
    }
    let at = at.checked_add(off)?;
    at.checked_add(N)?;
    let mut out = [0; N];
    let mut copied = 0;
    // Do not use the GPU title-read helper here: it may materialize pages or
    // substitute an alias. This does not invoke the runtime materializer.
    // SAFETY: `out` is a writable `N`-byte buffer and `copied` is a valid out-pointer;
    // `ReadProcessMemory` validates readability of `at` in this process without faulting.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            at as *const c_void,
            out.as_mut_ptr().cast(),
            N,
            &mut copied,
        )
    };
    (ok != 0 && copied == N).then_some(out)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn ReadProcessMemory(
        process: *mut c_void,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        copied: *mut usize,
    ) -> i32;
}

fn word(at: usize, off: usize) -> Option<u64> {
    read(at, off).map(u64::from_le_bytes)
}
fn dword(at: usize, off: usize) -> Option<u32> {
    read(at, off).map(u32::from_le_bytes)
}
fn entry(at: usize) -> Option<Entry> {
    let f = FACTS.get()?;
    Some(Entry {
        at,
        source: word(at, f.source)?,
        dest: word(at, f.dest)?,
        object: word(at, f.readback)?,
        bytes: word(at, f.size)? & f.mask,
        key: word(at, f.key)?,
        build_frame: dword(at, f.build_frame)?,
        compact_frame: dword(at, f.compact_frame)?,
    })
}

#[derive(Clone, Copy, Default)]
struct Scope {
    before: Entry,
    reading: bool,
    getter_seen: bool,
    address: u64,
    qword: u64,
    copy_witness: Option<victory_gpu::CopyWitness>,
    requested: u64,
    state: usize,
    base: u64,
    generation: u64,
    result: u64,
}

thread_local! { static SCOPE: Cell<Option<Scope>> = const { Cell::new(None) }; }
fn current() -> Option<Scope> {
    SCOPE.try_with(Cell::get).ok().flatten()
}
fn set(scope: Option<Scope>) {
    if SCOPE.try_with(|s| s.set(scope)).is_err() {
        lose();
    }
}
fn active() -> bool {
    ARMED.load(Ordering::Acquire) && !LOST.load(Ordering::Acquire)
}
fn lose() {
    LOST.store(true, Ordering::Release);
}

#[derive(Clone, Copy, Debug, Default)]
struct Record {
    generation: u64,
    state: usize,
    offset: u64,
    extent: u64,
    source: Entry,
    address: u64,
    qword: u64,
    copy_witness: Option<victory_gpu::CopyWitness>,
    destination: u64,
    ready: bool,
}

struct Ledger {
    records: [Option<Record>; CAP],
    next: u64,
}

impl Ledger {
    const fn new() -> Self {
        Self {
            records: [None; CAP],
            next: 0,
        }
    }

    fn allocated(
        &mut self,
        state: usize,
        offset: u64,
        extent: u64,
        candidate: Option<Scope>,
    ) -> Option<u64> {
        let end = offset.checked_add(extent)?;
        if extent == 0 {
            return None;
        }
        // All successful allocations (not just compact ones) revoke reuse
        // of a retained interval before a new candidate can be admitted.
        for slot in &mut self.records {
            if slot.is_some_and(|r| {
                let source = r
                    .destination
                    .checked_sub(r.offset)
                    .and_then(|base| r.source.source.checked_sub(base));
                r.state == state
                    && ((r.offset < end && offset < r.offset.saturating_add(r.extent))
                        || source.is_some_and(|s| offset <= s && s < end))
            }) {
                *slot = None;
            }
        }
        let Some(s) = candidate else {
            return Some(0);
        };
        let destination = s.base.checked_add(offset)?;
        if destination <= s.before.source && s.before.source < destination.checked_add(extent)? {
            return Some(0);
        }
        let next = self.next.checked_add(1)?;
        let slot = self.records.iter_mut().find(|r| r.is_none())?;
        self.next = next;
        *slot = Some(Record {
            generation: next,
            state,
            offset,
            extent,
            source: s.before,
            address: s.address,
            qword: s.qword,
            copy_witness: s.copy_witness,
            destination,
            ready: false,
        });
        Some(next)
    }

    fn freed(&mut self, state: usize, offset: u64) {
        for slot in &mut self.records {
            if slot.is_some_and(|r| {
                r.state == state
                    && (r.offset == offset
                        || r.destination
                            .checked_sub(r.offset)
                            .and_then(|base| r.source.source.checked_sub(base))
                            == Some(offset))
            }) {
                *slot = None;
            }
        }
    }

    fn retire(&mut self, state: usize) {
        for slot in &mut self.records {
            if slot.is_some_and(|r| r.state == state) {
                *slot = None;
            }
        }
    }

    fn revoke_entry(&mut self, at: usize) {
        for slot in &mut self.records {
            if slot.is_some_and(|r| r.source.at == at) {
                *slot = None;
            }
        }
    }

    fn finish(&mut self, s: Scope, after: Option<Entry>) {
        if let Some(slot) = self
            .records
            .iter_mut()
            .find(|r| r.is_some_and(|r| r.generation == s.generation))
        {
            let Some(r) = slot.as_mut() else { return };
            if let Some(a) = after.filter(|a| {
                a.at == s.before.at
                    && a.key == s.before.key
                    && a.source == s.before.source
                    && a.object == s.before.object
                    && a.build_frame == s.before.build_frame
                    && a.dest == s.result
                    && a.dest == r.destination
                    && a.bytes == s.requested
            }) {
                r.source = a;
                r.ready = true;
            } else {
                *slot = None;
            }
        }
    }

    fn unique(&self, source: u64, destination: u64, bytes: u64, mask: u64) -> Option<Record> {
        let mut matches = self.records.iter().flatten().filter(|r| {
            r.ready
                && r.source.source == source
                && r.destination == destination
                && r.qword & mask == bytes
                && r.source.bytes == bytes
        });
        let r = *matches.next()?;
        matches.next().is_none().then_some(r)
    }

    fn consume(&mut self, generation: u64, after: Entry) -> bool {
        let Some(slot) = self
            .records
            .iter_mut()
            .find(|r| r.is_some_and(|r| r.generation == generation && r.ready))
        else {
            return false;
        };
        let matched = slot.is_some_and(|r| r.source == after);
        *slot = None;
        matched
    }
}

static LEDGER: Mutex<Ledger> = Mutex::new(Ledger::new());
fn ledger<R>(f: impl FnOnce(&mut Ledger) -> R) -> Option<R> {
    // No allocation, blocking lock, IO, or guest memory reads inside the
    // arena lock. Lost coverage invalidates every subsequent observation.
    if !active() {
        return None;
    }
    let Ok(mut guard) = LEDGER.try_lock() else {
        lose();
        return None;
    };
    Some(f(&mut guard))
}

macro_rules! original {
    ($slot:ident, $ty:ty) => {{
        // SAFETY: installed only at a verified ABI, pointer published before patch.
        unsafe { std::mem::transmute::<usize, $ty>($slot.load(Ordering::Acquire)) }
    }};
}

extern "system" fn observe_scope(at: usize) {
    let original = original!(SCOPE_ORIG, extern "system" fn(usize));
    if !active() {
        original(at);
        return;
    }
    if current().is_some() {
        lose();
        original(at);
        return;
    }
    let Some(before) = entry(at) else {
        ledger(|l| l.revoke_entry(at));
        original(at);
        return;
    };
    if before.dest == 0 {
        ledger(|l| l.revoke_entry(at));
    }
    if before.source == 0 || before.dest != 0 || before.object == 0 {
        original(at);
        return;
    }
    set(Some(Scope {
        before,
        ..Scope::default()
    }));
    original(at);
    let s = current();
    set(None);
    if let Some(s) = s.filter(|s| s.generation != 0) {
        let after = entry(at);
        ledger(|l| l.finish(s, after));
    }
}

extern "system" fn observe_lock(desc: usize) -> u8 {
    let result = original!(LOCK_ORIG, extern "system" fn(usize) -> u8)(desc);
    if active()
        && let Some(mut s) = current().filter(|s| s.reading)
    {
        if s.address != 0 {
            lose();
        }
        if result != 0
            && let Some(f) = FACTS.get()
        {
            s.address = word(desc, f.lock_pointer).unwrap_or(0);
            set(Some(s));
        }
    }
    result
}

extern "system" fn observe_getter(object: u64) -> u64 {
    let original = original!(GET_ORIG, extern "system" fn(u64) -> u64);
    let observe = active()
        && current().is_some_and(|s| !s.getter_seen && !s.reading && s.before.object == object);
    let resource = || {
        let off = FACTS.get()?.readback_resource?;
        word(usize::try_from(object).ok()?, off).and_then(|v| usize::try_from(v).ok())
    };
    let before_resource = observe.then(resource).flatten();
    if observe && let Some(mut s) = current() {
        s.reading = true;
        set(Some(s));
    }
    let qword = original(object);
    if observe && let Some(mut s) = current() {
        s.reading = false;
        s.getter_seen = true;
        s.qword = qword;
        if let Some(r) = before_resource.filter(|r| Some(*r) == resource())
            && let Ok(address) = usize::try_from(s.address)
        {
            s.copy_witness = victory_gpu::take_copy_witness(r, address, qword);
        }
        set(Some(s));
    }
    qword
}

extern "system" fn observe_alloc(size: u64, mode: u8) -> u64 {
    let original = original!(ALLOC_ORIG, extern "system" fn(u64, u8) -> u64);
    if active()
        && let Some(f) = FACTS.get()
        && let Some(mut s) = current().filter(|s| {
            s.getter_seen
                && s.address != 0
                && s.requested == 0
                && mode == 0
                && size > 64
                && size == s.qword & f.mask
        })
        && let Some(arena) = word(f.arena_global, 0)
            .and_then(|a| usize::try_from(a).ok())
            .filter(|&a| a != 0)
            && let Some(state) = arena.checked_add(f.arena_state)
            && let Some(base) = word(arena, f.arena_base).filter(|&b| b != 0)
    {
        s.requested = size;
        s.state = state;
        s.base = base;
        set(Some(s));
    }
    let dest = original(size, mode);
    if active()
        && let Some(mut s) = current().filter(|s| s.generation != 0)
    {
        s.result = dest;
        set(Some(s));
    }
    dest
}

extern "system" fn observe_inner(state: usize, size: u64, alignment: u64) -> u64 {
    let offset =
        original!(INNER_ORIG, extern "system" fn(usize, u64, u64) -> u64)(state, size, alignment);
    if active() && offset != u64::from(u32::MAX) {
        let a = alignment.max(4);
        // Verified allocator rounds the request to this alignment. Unknown
        // shapes invalidate rather than fabricate an interval.
        let Some(extent) = size
            .checked_add(a - 1)
            .filter(|_| a.is_power_of_two())
            .map(|n| n & !(a - 1))
        else {
            lose();
            return offset;
        };
        let candidate = current().filter(|s| {
            s.state == state && s.requested == size && alignment == 256 && s.generation == 0
        });
        match ledger(|l| l.allocated(state, offset, extent, candidate)).flatten() {
            Some(generation) if generation != 0 => {
                if let Some(mut s) = candidate {
                    s.generation = generation;
                    set(Some(s));
                }
            }
            Some(_) => {}
            None => lose(),
        }
    }
    offset
}

extern "system" fn observe_free(state: usize, offset: u64) {
    // Revoking on an attempted free is conservative even if it fails.
    ledger(|l| l.freed(state, offset));
    original!(FREE_ORIG, extern "system" fn(usize, u64))(state, offset);
}

fn retire(arena: usize) {
    if let Some(state) = FACTS.get().and_then(|f| arena.checked_add(f.arena_state)) {
        ledger(|l| l.retire(state));
    }
}

extern "system" fn observe_create(
    arena: usize,
    size: u64,
    base: u64,
    count: u32,
    records: usize,
) -> usize {
    retire(arena);
    original!(
        CREATE_ORIG,
        extern "system" fn(usize, u64, u64, u32, usize) -> usize
    )(arena, size, base, count, records)
}

extern "system" fn observe_destroy(arena: usize, flags: u32) -> usize {
    retire(arena);
    original!(DESTROY_ORIG, extern "system" fn(usize, u32) -> usize)(arena, flags)
}

fn observe_batch(sources: usize, destinations: usize, sizes: usize, count: u32) {
    if !active() {
        if ARMED.load(Ordering::Acquire)
            && LOST.load(Ordering::Acquire)
            && !LOSS_REPORTED.swap(true, Ordering::AcqRel)
        {
            eprintln!("bvh guest observation: capture lost; discard this run's correlations");
        }
        return;
    }
    let Some(f) = FACTS.get() else {
        lose();
        return;
    };
    if count as usize > MAX_BATCH {
        lose();
        return;
    }
    for i in 0..count as usize {
        let Some((source, dest, size)) = word(sources, i * 8)
            .zip(word(destinations, i * 8))
            .zip(word(sizes, i * 8))
            .map(|((s, d), n)| (s, d, n))
        else {
            lose();
            return;
        };
        let Some(r) = ledger(|l| l.unique(source, dest, size, f.mask)).flatten() else {
            continue;
        };
        let Some(after) = entry(r.source.at) else {
            lose();
            return;
        };
        if ledger(|l| l.consume(r.generation, after)) == Some(true) && active() {
            // Diagnostic correlation only: the thunk received these actual
            // arrays. No receipt for guest GPU publication or actual GPU use.
            if PRINTED.fetch_add(1, Ordering::Relaxed) < 64 {
                eprintln!(
                    "bvh guest observation: correlated getter/allocation/compact thunk generation={} entry={:#x} source={:#x} readback={:#x} read={:#x} qword={:#x} destination={:#x} size={} extent={} allocator={:#x} offset={:#x}",
                    r.generation,
                    after.at,
                    source,
                    after.object,
                    r.address,
                    r.qword,
                    dest,
                    size,
                    r.extent,
                    r.state,
                    r.offset
                );
                if let Some(copy) = r.copy_witness {
                    eprintln!("bvh guest observation: ordinary whole-copy witness for allocation={} copy={copy:?} (not GPU producer proof)", r.generation);
                }
            }
        }
    }
}

type Compact = extern "system" fn(usize, usize, usize, usize, u32);
extern "system" fn compact_a(ctx: usize, src: usize, dst: usize, sizes: usize, count: u32) {
    observe_batch(src, dst, sizes, count);
    original!(COMPACT_A, Compact)(ctx, src, dst, sizes, count);
}
extern "system" fn compact_b(ctx: usize, src: usize, dst: usize, sizes: usize, count: u32) {
    observe_batch(src, dst, sizes, count);
    original!(COMPACT_B, Compact)(ctx, src, dst, sizes, count);
}

pub(crate) fn report() {
    if ARMED.load(Ordering::Acquire) {
        let (admitted, published, consumed, lost) = victory_gpu::copy_witness_status();
        eprintln!("bvh guest observation: ordinary-copy admitted={admitted} published={published} consumed={consumed} lost={lost}");
        eprintln!(
            "bvh guest observation: correlated={} lost={} (diagnostic only; no GPU publication or native admission)",
            PRINTED.load(Ordering::Relaxed),
            LOST.load(Ordering::Acquire)
        );
    }
}

/// Install before any title code runs. A partial installation remains an
/// unarmed passthrough; neither it nor a full capture enables native RT.
pub(crate) unsafe fn install(base: usize, size: usize, hash: &blake3::Hash) -> bool {
    use victory_core::title;
    use victory_loader::title_detour::{call, entry, present};
    if !std::env::var_os("VICTORY_BVH_GUEST_OBSERVE").is_some_and(|v| v == "1") {
        return false;
    }
    if victory_gpu::bvh::on() || std::env::var_os("VICTORY_RT_NATIVE").is_some_and(|v| v == "1") {
        eprintln!("bvh guest observation: refused native mode");
        return false;
    }
    // Its keys (`rt_observe.*`) are not among the executable's facts: only the developer's override has them. The
    // launchers do not pass that on, so it is `victory run` only.
    if title::override_folder().is_none() {
        eprintln!("bvh guest observation: complete external title facts required (VICTORY_TITLE_DIR with `victory run`; the launchers do not pass it on)");
        return false;
    }
    let get = |key: &str| title::number(key).and_then(|n| usize::try_from(n).ok());
    let fields = || -> Option<Facts> {
        let global = get("rt_observe.arena_global")?;
        if global.checked_add(8)? > size {
            return None;
        }
        let field = |key| get(key).filter(|&n| n <= 4096);
        Some(Facts {
            source: field("rt_observe.source")?,
            dest: field("rt_observe.dest")?,
            readback: field("rt_observe.readback")?,
            size: field("rt_observe.size")?,
            key: field("rt_observe.key")?,
            build_frame: field("rt_observe.build_frame")?,
            compact_frame: field("rt_observe.compact_frame")?,
            lock_pointer: field("rt_observe.lock_pointer")?,
            readback_resource: field("rt_observe.readback_resource"),
            arena_global: base.checked_add(global)?,
            arena_state: field("rt_observe.arena_state")?,
            arena_base: field("rt_observe.arena_base")?,
            mask: title::number("rt_observe.size_mask")?,
        })
    };
    let Some(f) = fields() else {
        eprintln!("bvh guest observation: missing external fields");
        return false;
    };
    if f.mask == 0 || FACTS.set(f).is_err() {
        return false;
    }
    let entries = [
        (
            "rt_observe.scope",
            observe_scope as *const () as usize,
            &SCOPE_ORIG,
        ),
        (
            "rt_observe.create",
            observe_create as *const () as usize,
            &CREATE_ORIG,
        ),
        (
            "rt_observe.destroy",
            observe_destroy as *const () as usize,
            &DESTROY_ORIG,
        ),
        (
            "rt_observe.compact_a",
            compact_a as *const () as usize,
            &COMPACT_A,
        ),
        (
            "rt_observe.compact_b",
            compact_b as *const () as usize,
            &COMPACT_B,
        ),
    ];
    let calls = [
        (
            "rt_observe.getter",
            observe_getter as *const () as usize,
            &GET_ORIG,
        ),
        (
            "rt_observe.lock",
            observe_lock as *const () as usize,
            &LOCK_ORIG,
        ),
        (
            "rt_observe.alloc",
            observe_alloc as *const () as usize,
            &ALLOC_ORIG,
        ),
        (
            "rt_observe.inner",
            observe_inner as *const () as usize,
            &INNER_ORIG,
        ),
        (
            "rt_observe.free",
            observe_free as *const () as usize,
            &FREE_ORIG,
        ),
    ];
    if !entries
        .iter()
        .chain(calls.iter())
        .all(|&(key, _, _)| {
            // SAFETY: caller guarantees `base..base + size` is the mapped, quiescent title image matching `hash`.
            unsafe { present(base, size, hash, key) }
        })
    {
        eprintln!("bvh guest observation: refused absent/mismatched signatures");
        return false;
    }
    for &(key, _, slot) in &calls {
        let Some(rva) = get(&format!("{key}.rva")) else {
            return false;
        };
        let Some(callee) = get(&format!("{key}.callee")) else {
            return false;
        };
        let Some(b) = title::array::<5>(&format!("{key}.expect")) else {
            return false;
        };
        if b[0] != 0xe8
            || callee >= size
            || rva.checked_add(5).and_then(|v| {
                v.checked_add_signed(i32::from_le_bytes([b[1], b[2], b[3], b[4]]) as isize)
            }) != Some(callee)
        {
            return false;
        }
        let Some(target) = base.checked_add(callee) else {
            return false;
        };
        slot.store(target, Ordering::Release);
    }
    let installed = entries
        .iter()
        .all(|&(key, hook, slot)| {
            // SAFETY: same mapped, quiescent title image verified by `present`; `hook` matches the entry ABI.
            unsafe { entry(base, size, hash, key, hook, slot) }
        })
        && calls
            .iter()
            .all(|&(key, hook, _)| {
                // SAFETY: same mapped, quiescent title image with verified call displacements; `hook` matches the callee ABI.
                unsafe { call(base, size, hash, key, hook) }
            });
    ARMED.store(installed, Ordering::Release);
    eprintln!(
        "bvh guest observation: armed={installed} (first semantic path only; native admission disabled)"
    );
    installed
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> Scope {
        Scope {
            before: Entry {
                at: 1,
                source: 2,
                object: 3,
                key: 4,
                build_frame: 5,
                ..Entry::default()
            },
            address: 8,
            qword: 128,
            requested: 128,
            state: 9,
            base: 0x1000,
            ..Scope::default()
        }
    }
    #[test]
    fn successful_allocation_requires_completed_scope_and_unique_live_generation() {
        let mut l = Ledger::new();
        let mut s = scope();
        s.generation = l.allocated(9, 256, 256, Some(s)).unwrap();
        s.result = 0x1100;
        assert!(l.unique(2, s.result, 128, u64::MAX).is_none());
        let a = Entry {
            dest: s.result,
            bytes: 128,
            compact_frame: 7,
            ..s.before
        };
        l.finish(s, Some(a));
        let r = l.unique(2, s.result, 128, u64::MAX).unwrap();
        assert_eq!(r.generation, s.generation);
        assert!(l.unique(2, s.result, 129, u64::MAX).is_none());
        assert!(l.consume(r.generation, a));
        assert!(!l.consume(r.generation, a));
    }
    #[test]
    fn free_overlap_and_arena_recreation_revoke_actual_candidate() {
        for how in 0..3 {
            let mut l = Ledger::new();
            let mut s = scope();
            s.generation = l.allocated(9, 256, 256, Some(s)).unwrap();
            s.result = 0x1100;
            let a = Entry {
                dest: s.result,
                bytes: 128,
                ..s.before
            };
            match how {
                0 => l.freed(9, 256),
                1 => {
                    l.allocated(9, 384, 256, None).unwrap();
                }
                _ => l.retire(9),
            }
            l.finish(s, Some(a));
            assert!(l.unique(2, s.result, 128, u64::MAX).is_none());
        }
    }
    #[test]
    fn different_entry_and_generation_cannot_reuse_same_tuple() {
        let mut l = Ledger::new();
        let mut s = scope();
        s.generation = l.allocated(9, 256, 256, Some(s)).unwrap();
        s.result = 0x1100;
        let a = Entry {
            dest: s.result,
            bytes: 128,
            ..s.before
        };
        l.finish(s, Some(a));
        assert!(!l.consume(s.generation, Entry { key: 99, ..a }));
        let old = s.generation;
        s.generation = l.allocated(9, 256, 256, Some(s)).unwrap();
        l.finish(s, Some(a));
        assert_ne!(old, s.generation);
        assert!(!l.consume(old, a));
    }

    // Exercise the actual typed wrappers with a synthetic ABI-compatible
    // call chain, not the title image or a GPU. The getter returns what its
    // lock mapped; the allocation wrapper calls the inner allocator once.
    static BATCH_CALLS: AtomicUsize = AtomicUsize::new(0);
    extern "system" fn fake_lock(_: usize) -> u8 {
        1
    }
    extern "system" fn fake_get(object: u64) -> u64 {
        let pointer = object;
        if observe_lock((&raw const pointer) as usize) != 0 {
            // SAFETY: fixture supplies the live qword's address.
            unsafe { *(object as *const u64) }
        } else {
            0
        }
    }
    extern "system" fn fake_inner(_: usize, _: u64, _: u64) -> u64 {
        0x200
    }
    extern "system" fn fake_alloc(size: u64, _: u8) -> u64 {
        let Some(f) = FACTS.get() else { return 0 };
        let Some(arena) = word(f.arena_global, 0) else {
            return 0;
        };
        0x1000 + observe_inner(arena as usize + f.arena_state, size, 256)
    }
    extern "system" fn fake_scope(at: usize) {
        // SAFETY: fixture owns seven aligned qwords, initialized below.
        unsafe {
            let p = at as *mut u64;
            let size = observe_getter(*p.add(2));
            *p.add(3) = size;
            *p.add(1) = observe_alloc(size, 0);
            *p.add(5) |= 7 << 32;
        }
    }
    extern "system" fn fake_batch(_: usize, _: usize, _: usize, _: usize, _: u32) {
        BATCH_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    extern "system" fn fake_free(_: usize, _: u64) {}

    #[test]
    fn real_typed_wrappers_observe_actual_return_values_and_reject_freed_allocation() {
        let arena = [0x1000u64, 0, 0, 0];
        let global = arena.as_ptr() as u64;
        assert!(
            FACTS
                .set(Facts {
                    source: 0,
                    dest: 8,
                    readback: 16,
                    size: 24,
                    key: 32,
                    build_frame: 40,
                    compact_frame: 44,
                    lock_pointer: 0,
                    readback_resource: None,
                    arena_global: (&raw const global) as usize,
                    arena_state: 16,
                    arena_base: 0,
                    mask: u64::MAX
                })
                .is_ok()
        );
        for (slot, ptr) in [
            (&SCOPE_ORIG, fake_scope as *const () as usize),
            (&GET_ORIG, fake_get as *const () as usize),
            (&LOCK_ORIG, fake_lock as *const () as usize),
            (&ALLOC_ORIG, fake_alloc as *const () as usize),
            (&INNER_ORIG, fake_inner as *const () as usize),
            (&FREE_ORIG, fake_free as *const () as usize),
            (&COMPACT_A, fake_batch as *const () as usize),
        ] {
            slot.store(ptr, Ordering::Release);
        }
        ARMED.store(true, Ordering::Release);
        let qword = 128u64;
        let mut record = [0x1100, 0, (&raw const qword) as u64, 0, 3, 5, 0];
        observe_scope(record.as_mut_ptr() as usize);
        assert_eq!(record[1], 0x1200);
        assert_eq!(record[3], qword);
        let observed = ledger(|l| l.unique(0x1100, 0x1200, qword, u64::MAX))
            .flatten()
            .unwrap();
        assert_eq!(observed.address, (&raw const qword) as u64);
        let src = [0x1100u64];
        let dst = [0x1200u64];
        let sizes = [qword];
        compact_a(
            0,
            src.as_ptr() as usize,
            dst.as_ptr() as usize,
            sizes.as_ptr() as usize,
            1,
        );
        assert_eq!(BATCH_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(PRINTED.load(Ordering::Relaxed), 1);
        record[1] = 0;
        observe_scope(record.as_mut_ptr() as usize);
        observe_free(arena.as_ptr() as usize + 16, 0x200);
        compact_a(
            0,
            src.as_ptr() as usize,
            dst.as_ptr() as usize,
            sizes.as_ptr() as usize,
            1,
        );
        assert_eq!(
            BATCH_CALLS.load(Ordering::Relaxed),
            2,
            "original always runs"
        );
        assert_eq!(
            PRINTED.load(Ordering::Relaxed),
            1,
            "freed incarnation not joined"
        );
        ARMED.store(false, Ordering::Release);
    }
}
