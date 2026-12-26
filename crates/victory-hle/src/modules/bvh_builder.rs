//! `XboxBvhBuilder.dll`: the console's ray-tracing structure builder, as the
//! title calls it. Not the 52 compute programs it records (those the layer
//! sees as dispatches, `victory_gpu::pipeline`), but the class in front of
//! them: one object the title makes at start, and seven of its functions,
//! which take Direct3D's own descriptions of what to build (geometry and
//! instances by address, where the structure goes, where its scratch memory
//! is, where a size is to be stored afterwards).
//!
//! With `VICTORY_RT_NATIVE=1` the title's imports of those seven are bound to
//! the functions here ([`Interpose`]), which call the title's own DLL and
//! keep count: how many structures the title asks to be built, unpacked and
//! copied, and how long the DLL takes to record that on the title's thread.
//! The same switch lets the builder's programs run (as `VICTORY_BVH_BUILDER=1`
//! does, `victory_gpu::pipeline`), so the structures are built on the card,
//! in the layer's copies of title memory, and nothing of them is staged in
//! between. Without the switch the imports are bound as before and none of
//! this is reached.
//!
//! `VICTORY_RT_TRACE=1` (with the switch) also logs the first calls of each
//! kind with the descriptions they were given, as dwords: the batched build's
//! description is the console's own and its layout is not public, so it is
//! read off a run before anything here relies on it.
//!
//! `VICTORY_RT_HOST=1` (docs/rt-host-plan.md) binds the build, copy, prebuild
//! and rehydrate imports to the host ray tracing (`victory_gpu::bvh`) instead:
//! the title's DLL is not called for them.
//!
//! This is the place where the title says what it wants in terms the host
//! understands. A dispatch of the builder names its memory in a spilled table
//! of addresses and constants (`victory_shader::spill`); a call here names a
//! destination, a source and a size.
// The exported names are the title's.
#![allow(non_snake_case)]
// Title code calls these through its import table.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;

/// The DLL the title imports the builder from (it ships beside the
/// executable and is mapped like it).
pub const BUILDER_DLL: &str = "XboxBvhBuilder.dll";

// The seven functions, by their place in [`NAMES`].
const CONSTRUCT: usize = 0;
const DESTROY: usize = 1;
const BUILD: usize = 2;
const COPY: usize = 3;
const PREBUILD: usize = 4;
const REHYDRATE: usize = 5;
const MORTON: usize = 6;

/// What the title imports, as its import table spells them (the retail build; the DLL exports five more that the title does not use).
const NAMES: [&str; 7] = [
    "??0XboxBvhBuilder@@QEAA@PEAUID3D12Device11@@_N@Z",
    "??1XboxBvhBuilder@@QEAA@XZ",
    "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z",
    "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z",
    "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z",
    "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z",
    "?Set64BitMortonCodes@XboxBvhBuilder@@QEAAX_N@Z",
];

/// Short names for the log, in the same order.
const KINDS: [&str; 7] = ["construct", "destroy", "build", "copy", "prebuild", "rehydrate", "morton"];

/// The title's own functions, by [`NAMES`].
static ORIGINALS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

// Member functions of a class: the object first, then the arguments, in the
// host's one calling convention.
type Construct = unsafe extern "system" fn(*mut c_void, *mut c_void, u8) -> *mut c_void;
type Destroy = unsafe extern "system" fn(*mut c_void);
type Build = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void);
type Copy = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64, i32);
type Prebuild = unsafe extern "system" fn(*mut c_void, *const Inputs, *const c_void, *mut PrebuildInfo);
type Rehydrate = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const BuildDesc, *const u64) -> i32;
type Morton = unsafe extern "system" fn(*mut c_void, u8);

/// What is to be built, as Direct3D 12 describes it on every platform
/// (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`): top or bottom
/// level, build flags, how many instances or geometries, how they are laid
/// out, and where they are (instances: a title address; geometries: an array
/// of descriptions, or of pointers to them).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Inputs {
    kind: u32,
    flags: u32,
    count: u32,
    layout: u32,
    descs: u64,
}

/// One build or one unpacking (`D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC`):
/// where the structure goes, what it is made of, the structure it updates or
/// is unpacked from, and its scratch memory. All title addresses.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BuildDesc {
    dest: u64,
    inputs: Inputs,
    source: u64,
    scratch: u64,
}

/// What a build needs at most (`D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO`):
/// bytes of the result, of scratch memory, and of scratch memory for an update.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PrebuildInfo {
    result: u64,
    scratch: u64,
    update_scratch: u64,
}

/// One build of a batch (`D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2`,
/// not public). Read off traced calls: every batch seen was an array of
/// 80-byte entries, each a [`BuildDesc`] followed by the facts the title
/// wants back about the structure once it is built.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BatchedDesc {
    build: BuildDesc,
    /// How many [`PostbuildDesc`] `postbuild` points at (1 in every call
    /// seen, of builds that allow compaction).
    postbuild_count: u32,
    /// Zero in every call seen (padding before the pointer).
    unused: u32,
    /// Memory of the title's (its stack, in the calls seen).
    postbuild: u64,
    /// Zero in every call seen.
    rest: [u64; 2],
}

/// A fact asked for about a built structure
/// (`D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC`): the
/// title address the builder's programs store it at, and which fact (0:
/// the size the structure compacts to). The title reads that address a
/// frame or two later and allocates the compacted copy by it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct PostbuildDesc {
    dest: u64,
    kind: u32,
    unused: u32,
}

const _: () = assert!(size_of::<Inputs>() == 24);
const _: () = assert!(size_of::<BuildDesc>() == 48);
const _: () = assert!(size_of::<BatchedDesc>() == 80);
const _: () = assert!(size_of::<PostbuildDesc>() == 16);
const _: () = assert!(size_of::<PrebuildInfo>() == 24);

/// `VICTORY_RT_NATIVE=1`: the title's ray tracing with the builder's calls
/// through here. Read once; the imports are bound before the title runs.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_NATIVE").is_some_and(|v| v == "1"))
}

/// `VICTORY_RT_TRACE=1`: the first calls of each kind are logged in full.
fn traced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_TRACE").is_some_and(|v| v == "1"))
}

/// Calls of each kind logged in full, at most.
const TRACED: u64 = 12;
/// Bytes of a description of unknown length that are logged, at most.
const PEEK: usize = 256;

/// Binds the title's imports of [`BUILDER_DLL`] to the functions here when
/// `VICTORY_RT_NATIVE=1` or `VICTORY_RT_HOST=probe`, keeping what `inner` binds them to (the title's own
/// DLL) for them to call; otherwise binds as `inner` does.
pub struct Interpose<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for Interpose<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        let host = HOST.load(Relaxed) != 0;
        if !dll.eq_ignore_ascii_case(BUILDER_DLL) || !(on() || host) {
            return found;
        }
        // Only what the title's DLL itself provides is wrapped: a stub for a
        // missing function has nothing behind it to call.
        match (&found, symbol) {
            (&Resolution::Found { address, provenance: Provenance::Title }, ImportSymbol::Name { name, .. }) => {
                match if host { host_import(name, address) } else { interpose(name, address) } {
                    Some(ours) => Resolution::Found { address: ours, provenance: Provenance::Hle },
                    None => found,
                }
            }
            _ => found,
        }
    }
}

/// Set before the title's imports are bound: its structure memory's functions are detoured,
/// so the four calls that make structures go to the host ray tracing.
static HOST: AtomicUsize = AtomicUsize::new(0);

/// The DLL's prebuild, as the title's import would have been bound.
static HOST_PREBUILD: AtomicUsize = AtomicUsize::new(0);

/// Whether `inner` binds all four calls host ray tracing replaces to the title's own DLL: all
/// four or none are replaced.
pub fn host_imports_there(inner: &dyn ImportResolver) -> bool {
    [BUILD, COPY, PREBUILD, REHYDRATE].iter().all(|&i| {
        let symbol = ImportSymbol::Name { hint: 0, name: NAMES[i].into() };
        matches!(
            inner.resolve(BUILDER_DLL, &symbol),
            Resolution::Found { address, provenance: Provenance::Title } if address != 0
        )
    })
}

/// The four are to be replaced as the imports are bound (call after [`host_imports_there`] and
/// the detours).
pub fn host_replace() {
    HOST.store(1, Relaxed);
}

/// The imports are bound: from here the detoured memory functions make host buffers.
pub fn host_bound() {
    if HOST.load(Relaxed) != 0 {
        victory_gpu::bvh::now_hooked(HOST_PREBUILD.load(Relaxed));
        println!("host ray tracing (VICTORY_RT_HOST): installed 7 hooks (4 builder imports, 2 structure memory functions, the pager release)");
    }
}

fn host_import(name: &str, original: usize) -> Option<usize> {
    let i = NAMES.iter().position(|n| *n == name)?;
    match i {
        BUILD => Some(victory_gpu::bvh::build as *const () as usize),
        COPY => Some(host_copy as *const () as usize),
        REHYDRATE => Some(host_rehydrate as *const () as usize),
        PREBUILD => {
            HOST_PREBUILD.store(original, Relaxed);
            Some(victory_gpu::bvh::prebuild as *const () as usize)
        }
        _ => None,
    }
}

/// The console builder records a copy only for COMPACT (1). In particular,
/// cloning an existing host structure for a console no-op could overwrite
/// another live structure at the supplied destination.
fn compact_mode(mode: u32) -> bool {
    mode == 1
}

extern "system" fn host_copy(this: usize, list: usize, dest: u64, source: u64, mode: u32) {
    if compact_mode(mode) {
        victory_gpu::bvh::copy(this, list, dest, source, mode);
    }
}

const INVALID_ARGUMENT: i32 = 0x8007_0057_u32 as i32;

/// The console DLL checks every destination and CPU source header before it
/// records any rehydration work. The optional CPU address array overrides
/// the source address in the build description. The host rebuilds from
/// geometry, but must still reject a batch the console would reject.
fn rehydrate_headers(descs: u64, cpu: u64, count: u32, mut read: impl FnMut(u64, &mut [u8]) -> bool) -> bool {
    if count == 0 {
        return true;
    }
    // The host recorder takes at most BATCH_MOST entries; never report
    // successful rehydration of a silently truncated batch.
    if descs == 0 || count > BATCH_MOST {
        return false;
    }
    let mut word = [0u8; 8];
    for n in 0..u64::from(count) {
        let Some(d) = descs.checked_add(n * size_of::<BuildDesc>() as u64).filter(|at| at.checked_add(8).is_some()) else { return false };
        if !read(d, &mut word) || u64::from_le_bytes(word) == 0 {
            return false;
        }
        let source_at = if cpu != 0 { cpu.checked_add(n * 8) } else { d.checked_add(32) };
        let Some(source_at) = source_at.filter(|at| at.checked_add(8).is_some()) else { return false };
        if !read(source_at, &mut word) {
            return false;
        }
        let source = u64::from_le_bytes(word);
        let mut header = [0u8; 4];
        if source == 0 || source.checked_add(4).is_none() || !read(source, &mut header)
            || u32::from_le_bytes(header) & 0x0100_0000 == 0
        {
            return false;
        }
    }
    true
}

extern "system" fn host_rehydrate(this: usize, list: usize, count: u32, descs: *const u8, cpu: *const u64) -> i32 {
    if !rehydrate_headers(descs as u64, cpu as u64, count, |at, bytes| victory_gpu::read_title_bytes(at as *const u8, bytes)) {
        return INVALID_ARGUMENT;
    }
    victory_gpu::bvh::rehydrate(this, list, count, descs, cpu)
}

/// Keeps `original` as the title's `name` and gives ours, if we have one.
fn interpose(name: &str, original: usize) -> Option<usize> {
    let i = NAMES.iter().position(|n| *n == name)?;
    if original == 0 {
        return None;
    }
    ORIGINALS[i].store(original, Relaxed);
    let ours = [
        construct as *const () as usize,
        destroy as *const () as usize,
        build_batched as *const () as usize,
        copy_structure as *const () as usize,
        prebuild_info as *const () as usize,
        rehydrate_batched as *const () as usize,
        set_morton as *const () as usize,
    ][i];
    tracing::info!(
        kind = KINDS[i],
        original = format_args!("{original:#x}"),
        "ray tracing: the title's call of its structure builder goes through ours"
    );
    Some(ours)
}

fn original(i: usize) -> Option<*const ()> {
    let address = ORIGINALS.get(i)?.load(Relaxed);
    (address != 0).then_some(address as *const ())
}

/// Since the last report: calls of each kind, the structures they named, and
/// the time the title's DLL took for them on the calling thread (ns).
struct Counts {
    calls: [AtomicU64; 7],
    structures: [AtomicU64; 7],
    nanos: [AtomicU64; 7],
    /// Calls of each kind since the start (for [`TRACED`]).
    ever: [AtomicU64; 7],
}

static COUNTS: Counts = Counts {
    calls: [const { AtomicU64::new(0) }; 7],
    structures: [const { AtomicU64::new(0) }; 7],
    nanos: [const { AtomicU64::new(0) }; 7],
    ever: [const { AtomicU64::new(0) }; 7],
};

/// When the counts were last reported.
static REPORTED: Mutex<Option<Instant>> = Mutex::new(None);
/// How often they are.
const REPORT: Duration = Duration::from_secs(10);

/// Notes a call of kind `i` that named `structures` and took `took`; whether
/// it is one of the first, to be logged in full.
fn note(i: usize, structures: u64, took: Duration) {
    if i >= KINDS.len() {
        return;
    }
    COUNTS.calls[i].fetch_add(1, Relaxed);
    COUNTS.structures[i].fetch_add(structures, Relaxed);
    COUNTS.nanos[i].fetch_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX), Relaxed);
    report();
}

/// Whether this call of kind `i` is logged in full (the first of them, with
/// `VICTORY_RT_TRACE=1`).
fn first(i: usize) -> bool {
    let Some(ever) = COUNTS.ever.get(i) else { return false };
    let n = ever.fetch_add(1, Relaxed);
    traced() && n < TRACED
}

/// Every ten seconds: what the title asked of the builder since the last
/// line, a second, and what recording it cost the calling thread.
fn report() {
    // (Not waited for: another thread's call reports as well.)
    let Ok(mut last) = REPORTED.try_lock() else { return };
    let now = Instant::now();
    let since = match *last {
        Some(at) => now.duration_since(at),
        None => {
            *last = Some(now);
            return;
        }
    };
    if since < REPORT {
        return;
    }
    *last = Some(now);
    drop(last);
    let seconds = since.as_secs_f64().max(1e-3);
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let per = |i: usize| take(&COUNTS.structures[i]) as f64 / seconds;
    // The three that name structures, then the time of all seven together.
    let (built, unpacked) = (per(BUILD), per(REHYDRATE));
    let copies = take(&COUNTS.calls[COPY]) as f64 / seconds;
    let calls: u64 = [BUILD, REHYDRATE, PREBUILD].iter().map(|&i| take(&COUNTS.calls[i])).sum();
    let nanos: u64 = COUNTS.nanos.iter().map(take).sum();
    tracing::info!(
        "ray tracing (the title's builder calls): structures built {built:.1}/s, unpacked {unpacked:.1}/s, copied {copies:.1}/s; \
         {:.1} calls/s of the builder, {:.3} ms/s on the title's threads",
        calls as f64 / seconds,
        nanos as f64 / 1e6 / seconds,
    );
}

/// The bytes at `at` up to the end of its 4 KiB page, `most` of them at most:
/// what of a description can be read without knowing how long it is.
fn peek<'a>(at: *const u8, most: usize) -> &'a [u8] {
    if at.is_null() {
        return &[];
    }
    let left = 4096 - (at as usize & 4095);
    // SAFETY: a description the title passes is readable at `at`, and a page
    // that is readable at one byte is readable to its end.
    unsafe { std::slice::from_raw_parts(at, left.min(most)) }
}

/// `bytes` as dwords, eight to a line, each line with its byte offset.
fn dwords(bytes: &[u8]) -> String {
    let mut text = String::new();
    for (line, row) in bytes.chunks(32).enumerate() {
        text.push_str(&format!("\n    +{:#05x}:", line * 32));
        for word in row.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*word);
            text.push_str(&format!(" {word:08x}"));
        }
    }
    text
}

/// The title's builder object is made: `flag` is the constructor's second
/// argument (not named publicly).
extern "system" fn construct(this: *mut c_void, device: *mut c_void, flag: u8) -> *mut c_void {
    let Some(f) = original(CONSTRUCT) else {
        tracing::error!(id = "E-HLE-BVH-BUILDER-RAY-TRACING-STRUCTURE-BUILDER", "ray tracing: the structure builder's constructor is not bound; the title's object is left as it is");
        return this;
    };
    let started = Instant::now();
    // SAFETY: the title's own constructor, with the title's arguments.
    let made = unsafe { std::mem::transmute::<*const (), Construct>(f)(this, device, flag) };
    note(CONSTRUCT, 0, started.elapsed());
    tracing::info!(
        object = format_args!("{:#x}", this as usize),
        device = format_args!("{:#x}", device as usize),
        flag,
        "ray tracing: the title made its structure builder"
    );
    made
}

extern "system" fn destroy(this: *mut c_void) {
    let Some(f) = original(DESTROY) else { return };
    if on() {
        SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    let started = Instant::now();
    // SAFETY: the title's own destructor, on the title's object.
    unsafe { std::mem::transmute::<*const (), Destroy>(f)(this) };
    note(DESTROY, 0, started.elapsed());
}

/// `count` builds recorded on `list`, described by the console's batched
/// descriptions at `descs` ([`BatchedDesc`]; when traced, the first of
/// them are logged as read and as dwords, with the facts each asks back).
extern "system" fn build_batched(this: *mut c_void, list: *mut c_void, count: u32, descs: *const c_void) {
    let Some(f) = original(BUILD) else { return };
    if first(BUILD) {
        let shown = (count as usize).min(4);
        let batch = descs.cast::<BatchedDesc>();
        let some: Vec<BatchedDesc> = if batch.is_null() {
            Vec::new()
        } else {
            (0..shown)
                .map(|n| {
                    // SAFETY: non-null `descs` holds `count` entries per the title's call contract, and `n < shown <= count`.
                    unsafe { batch.add(n).read_unaligned() }
                })
                .collect()
        };
        // What each asks back: read through `peek`, which stops at the end
        // of the page (the count is the title's and is not trusted).
        let asked: Vec<Vec<PostbuildDesc>> = some
            .iter()
            .map(|d| {
                let bytes = peek(d.postbuild as *const u8, (d.postbuild_count as usize).min(4) * size_of::<PostbuildDesc>());
                bytes
                    .as_chunks::<{ size_of::<PostbuildDesc>() }>()
                    .0
                    .iter()
                    // SAFETY: sixteen readable bytes, read unaligned as plain integers.
                    .map(|c| unsafe { c.as_ptr().cast::<PostbuildDesc>().read_unaligned() })
                    .collect()
            })
            .collect();
        tracing::info!(
            list = format_args!("{:#x}", list as usize),
            count,
            descs = format_args!("{:#x}", descs as usize),
            some = format_args!("{some:x?}"),
            asked = format_args!("{asked:x?}"),
            "ray tracing trace: build batched{}",
            dwords(peek(descs.cast(), PEEK))
        );
        // What the first build is made of: its geometry descriptions (a
        // bottom level's; the console's layout of them is not known to be
        // the PC's) or the start of its instances (a top level's), as
        // dwords. The title's memory, which its builder reads on the CPU
        // for the sizes.
        if let Some(first) = some.first() {
            tracing::info!(
                kind = first.build.inputs.kind,
                count = first.build.inputs.count,
                layout = first.build.inputs.layout,
                "ray tracing trace: the first build's inputs{}",
                dwords(peek(first.build.inputs.descs as *const u8, PEEK))
            );
        }
    }
    if on() {
        extents(this, descs.cast(), count);
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Build>(f)(this, list, count, descs) };
    note(BUILD, u64::from(count), started.elapsed());
}

/// Builds of one batch looked at for their extents, at most (the title's
/// batches are of 16).
const BATCH_MOST: u32 = 4096;

/// A compacted-size slot is a hint, not a receipt that its GPU write has
/// landed. Forget associations when either address is reused by a later
/// observed build; a nonzero value in a recycled slot is not its identity.
struct SizeSlots {
    by_source: BTreeMap<u64, u64>,
    by_slot: BTreeMap<u64, u64>,
}

impl SizeSlots {
    const fn new() -> Self {
        Self { by_source: BTreeMap::new(), by_slot: BTreeMap::new() }
    }

    fn clear(&mut self) {
        self.by_source.clear();
        self.by_slot.clear();
    }

    fn forget(&mut self, source: u64) -> Option<u64> {
        let slot = self.by_source.remove(&source)?;
        self.by_slot.remove(&slot);
        Some(slot)
    }

    fn record(&mut self, source: u64, slot: Option<u64>) {
        let _ = self.forget(source);
        let Some(slot) = slot else { return };
        if let Some(previous) = self.by_slot.get(&slot).copied() {
            let _ = self.forget(previous);
        }
        if self.by_source.len() >= SLOTS_MOST {
            self.clear();
        }
        self.by_source.insert(source, slot);
        self.by_slot.insert(slot, source);
    }

    fn compact(&mut self, dest: u64, source: u64, mode: i32) -> Option<u64> {
        // Only COMPACT records work in the console builder. A no-op must
        // neither consume a size association nor declare an extent.
        if !compact_mode(mode as u32) {
            return None;
        }
        let _ = self.forget(dest);
        // A later copy of the same source falls back to the ordinary page
        // preparation path; the size slot may have rotated by then.
        self.forget(source)
    }
}

static SIZE_SLOTS: Mutex<SizeSlots> = Mutex::new(SizeSlots::new());
/// Slots kept at most; past it all are let go (a copy whose slot is not
/// known is sized by the GPU side's guess, as without this).
const SLOTS_MOST: usize = 1 << 16;

/// The observed compaction batches ask for one 8-byte size. Unknown
/// postbuild output layouts could overwrite a prior slot, so discard the
/// hints rather than interpreting a partial description as a proof.
fn size_slot(desc: &BatchedDesc, read: impl FnOnce(u64, &mut [u8]) -> bool) -> Result<Option<u64>, ()> {
    if desc.postbuild_count == 0 {
        return Ok(None);
    }
    if desc.postbuild_count != 1 || desc.postbuild == 0 || desc.postbuild.checked_add(size_of::<PostbuildDesc>() as u64).is_none() {
        return Err(());
    }
    let mut bytes = [0; size_of::<PostbuildDesc>()];
    if !read(desc.postbuild, &mut bytes) {
        return Err(());
    }
    let dest = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let kind = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if kind != 0 || dest < 1 << 32 || !dest.is_multiple_of(8) || dest.checked_add(8).is_none() {
        return Err(());
    }
    Ok(Some(dest))
}

/// Tells the GPU side how long each structure and each scratch memory of a
/// batch is, before the builder's dispatches for it are recorded
/// (`victory_gpu::title_memory::structure_extent`): the dispatches name both by their
/// start alone. The lengths are the builder's own, from the calculation the
/// title used to allocate them (asked again here: it runs on the CPU and
/// records nothing).
fn extents(this: *mut c_void, batch: *const BatchedDesc, count: u32) {
    let Some(sizes) = original(PREBUILD) else { return };
    if batch.is_null() {
        SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        return;
    }
    let mut incomplete = count > BATCH_MOST;
    for n in 0..count.min(BATCH_MOST) as usize {
        // SAFETY: `count` descriptions at `batch`, as the title says.
        let desc = unsafe { batch.add(n).read_unaligned() };
        let build = desc.build;
        if build.dest == 0 {
            incomplete = true;
            continue;
        }
        // Where the compacted size is to be stored, for the copy to come.
        let slot = size_slot(&desc, |at, bytes| victory_gpu::read_title_bytes(at as *const u8, bytes));
        {
            let mut slots = SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            match slot {
                Ok(slot) => slots.record(build.dest, slot),
                Err(()) => {
                    slots.clear();
                    incomplete = true;
                }
            }
        }
        let mut needs = PrebuildInfo::default();
        // SAFETY: the title's own function, as the title calls it (no stream
        // description in any call seen), on a copy of the title's inputs.
        unsafe { std::mem::transmute::<*const (), Prebuild>(sizes)(this, &raw const build.inputs, std::ptr::null(), &raw mut needs) };
        victory_gpu::title_memory::structure_extent(build.dest, needs.result);
        if build.scratch != 0 {
            // (An update has a scratch size of its own; the larger covers both.)
            victory_gpu::title_memory::structure_extent(build.scratch, needs.scratch.max(needs.update_scratch));
        }
    }
    if incomplete {
        SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// A structure copied (or compacted, by `mode`) from `source` to `dest`, both
/// title addresses, recorded on `list`.
extern "system" fn copy_structure(this: *mut c_void, list: *mut c_void, dest: u64, source: u64, mode: i32) {
    let Some(f) = original(COPY) else { return };
    if first(COPY) {
        tracing::info!(
            list = format_args!("{:#x}", list as usize),
            dest = format_args!("{dest:#x}"),
            source = format_args!("{source:#x}"),
            mode,
            "ray tracing trace: copy"
        );
    }
    // The copy's length is the compacted size the title read back from the
    // slot its build named (`SIZE_SLOTS`); the GPU side reads it there.
    let slot = if on() {
        SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).compact(dest, source, mode)
    } else {
        None
    };
    // (Only the builder's programs are sized by it.)
    let sized = slot.and_then(|slot| victory_gpu::title_memory::structure_copied(dest, source, slot));
    if traced() && COUNTS.ever[COPY].load(Relaxed) <= 64 {
        tracing::info!(
            dest = format_args!("{dest:#x}"),
            source = format_args!("{source:#x}"),
            slot = format_args!("{:#x}", slot.unwrap_or(0)),
            whole = ?victory_gpu::title_memory::structure_extent_from(source),
            compacted = ?sized,
            "ray tracing trace: a copy's length, from the size the title read (none: what its slot held was not a size of this structure)"
        );
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Copy>(f)(this, list, dest, source, mode) };
    note(COPY, 1, started.elapsed());
}

/// The sizes a build of `inputs` needs at most, stored at `info` (computed
/// on the CPU by the title's DLL; nothing is recorded).
extern "system" fn prebuild_info(this: *mut c_void, inputs: *const Inputs, stream: *const c_void, info: *mut PrebuildInfo) {
    let Some(f) = original(PREBUILD) else { return };
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Prebuild>(f)(this, inputs, stream, info) };
    note(PREBUILD, 1, started.elapsed());
    if first(PREBUILD) {
        // SAFETY: the title's description, read where it is; null is skipped.
        let asked = (!inputs.is_null()).then(|| unsafe { inputs.read_unaligned() });
        // SAFETY: what the title's function has just stored; null is skipped.
        let needs = (!info.is_null()).then(|| unsafe { info.read_unaligned() });
        tracing::info!(
            ?asked,
            ?needs,
            stream = format_args!("{:#x}", stream as usize),
            "ray tracing trace: prebuild info{}",
            dwords(peek(stream.cast(), 64))
        );
    }
}

/// `count` packed structures unpacked, recorded on `list`: each of `descs`
/// names where the packed bytes are and where the structure goes; `more` is
/// an array of one value a structure (not named publicly).
extern "system" fn rehydrate_batched(
    this: *mut c_void,
    list: *mut c_void,
    count: u32,
    descs: *const BuildDesc,
    more: *const u64,
) -> i32 {
    // (E_NOTIMPL: the title is told the structures were not unpacked.)
    let Some(f) = original(REHYDRATE) else { return 0x8000_4001_u32 as i32 };
    if on() {
        // Rehydrating replaces the structure at its destination. Never
        // associate that replacement with an earlier build's size request.
        if count > BATCH_MOST || (count != 0 && descs.is_null()) {
            SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        } else {
            for n in 0..count as usize {
                let Some(at) = (descs as usize).checked_add(n * size_of::<BuildDesc>()) else {
                    SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    break;
                };
                let mut bytes = [0; 8];
                if !victory_gpu::read_title_bytes(at as *const u8, &mut bytes) {
                    SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    break;
                }
                let _ = SIZE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).forget(u64::from_le_bytes(bytes));
            }
        }
    }
    if first(REHYDRATE) {
        let shown = (count as usize).min(4);
        let some: Vec<BuildDesc> = if descs.is_null() {
            Vec::new()
        } else {
            (0..shown)
                .map(|n| {
                    // SAFETY: non-null `descs` holds `count` entries per the title's call contract, and `n < shown <= count`.
                    unsafe { descs.add(n).read_unaligned() }
                })
                .collect()
        };
        tracing::info!(
            list = format_args!("{:#x}", list as usize),
            count,
            ?some,
            "ray tracing trace: rehydrate batched, descriptions then the second array{}{}",
            dwords(peek(descs.cast(), shown * size_of::<BuildDesc>())),
            dwords(peek(more.cast(), shown * 8))
        );
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    let result = unsafe { std::mem::transmute::<*const (), Rehydrate>(f)(this, list, count, descs, more) };
    note(REHYDRATE, u64::from(count), started.elapsed());
    if result < 0 {
        tracing::warn!(result = format_args!("{result:#x}"), count, id = "E-HLE-BVH-BUILDER-RAY-TRACING-TITLE-S", "ray tracing: the title's builder refused to unpack structures");
    }
    result
}

extern "system" fn set_morton(this: *mut c_void, wide: u8) {
    let Some(f) = original(MORTON) else { return };
    // (The title sets it around every batch: only the first few are logged.)
    if first(MORTON) {
        tracing::info!(wide, "ray tracing trace: the title sets the builder's Morton codes to 64 bits (1) or 32 (0)");
    }
    let started = Instant::now();
    // SAFETY: the title's own function, with the title's arguments.
    unsafe { std::mem::transmute::<*const (), Morton>(f)(this, wide) };
    note(MORTON, 0, started.elapsed());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_console_compaction_mode_records_a_copy() {
        for mode in 0..16 {
            assert_eq!(compact_mode(mode), mode == 1);
        }
        assert!(!compact_mode(u32::MAX));
        assert_eq!(host_import(NAMES[COPY], 1), Some(host_copy as *const () as usize));
    }

    #[test]
    fn host_rehydration_checks_the_entire_batch_and_cpu_source_override() {
        const DESCS: u64 = 0x1000;
        const CPU: u64 = 0x2000;
        const PACKED: u64 = 0x3000;
        const UNPACKED: u64 = 0x4000;
        let mut words = BTreeMap::<u64, Vec<u8>>::new();
        words.insert(DESCS, 1u64.to_le_bytes().to_vec());
        words.insert(DESCS + 32, PACKED.to_le_bytes().to_vec());
        words.insert(DESCS + 48, 2u64.to_le_bytes().to_vec());
        words.insert(DESCS + 48 + 32, UNPACKED.to_le_bytes().to_vec());
        words.insert(CPU, PACKED.to_le_bytes().to_vec());
        words.insert(CPU + 8, PACKED.to_le_bytes().to_vec());
        words.insert(PACKED, 0x0100_0006u32.to_le_bytes().to_vec());
        words.insert(UNPACKED, 6u32.to_le_bytes().to_vec());
        let check = |words: &BTreeMap<u64, Vec<u8>>, cpu, count| {
            rehydrate_headers(DESCS, cpu, count, |at, out| {
                let Some(bytes) = words.get(&at).filter(|v| v.len() == out.len()) else { return false };
                out.copy_from_slice(bytes);
                true
            })
        };
        assert!(check(&words, 0, 1));
        assert!(!check(&words, 0, 2)); // a later invalid source refuses the whole batch
        assert!(check(&words, CPU, 2)); // the CPU array, not the GPU source, is checked
        words.insert(CPU + 8, 0u64.to_le_bytes().to_vec());
        assert!(!check(&words, CPU, 2));
        words.insert(CPU + 8, PACKED.to_le_bytes().to_vec());
        words.insert(DESCS + 48, 0u64.to_le_bytes().to_vec());
        assert!(!check(&words, CPU, 2));
        words.insert(DESCS + 48, 2u64.to_le_bytes().to_vec());
        words.remove(&PACKED);
        assert!(!check(&words, CPU, 2));
        assert!(rehydrate_headers(0, 0, 0, |_, _| panic!("empty batch")));
        assert!(!rehydrate_headers(0, 0, 1, |_, _| panic!("null descriptions")));
        assert!(!rehydrate_headers(DESCS, 0, BATCH_MOST + 1, |_, _| panic!("truncated batch")));
        assert!(!rehydrate_headers(u64::MAX, 0, 1, |_, _| panic!("overflow")));
        assert_eq!(host_rehydrate(0, 0, BATCH_MOST + 1, std::ptr::null(), std::ptr::null()), INVALID_ARGUMENT);
        assert_eq!(host_import(NAMES[REHYDRATE], 1), Some(host_rehydrate as *const () as usize));
    }

    #[test]
    fn compact_slots_match_a_one_use_reference_across_reuse_and_noops() {
        // The reference keeps a simple list of associations, independently
        // of the two production indexes. Exercise reuse in a short
        // address domain, including copying over an existing source.
        let mut slots = SizeSlots::new();
        let mut reference: Vec<(u64, u64)> = Vec::new();
        for n in 0..1024 {
            let source = 1 + (n / 7) % 5;
            let slot = 100 + (n / 11) % 3;
            let dest = 1 + (n / 13) % 5;
            match n % 7 {
                0..=2 => {
                    slots.record(source, Some(slot));
                    reference.retain(|&(a, b)| a != source && b != slot);
                    reference.push((source, slot));
                }
                3 => {
                    slots.record(source, None);
                    reference.retain(|&(a, _)| a != source);
                }
                4 => assert_eq!(slots.compact(dest, source, 0), None),
                5 => {
                    reference.retain(|&(a, _)| a != dest);
                    let expected = reference.iter().find(|&&(a, _)| a == source).map(|&(_, b)| b);
                    reference.retain(|&(a, _)| a != source);
                    assert_eq!(slots.compact(dest, source, 1), expected);
                }
                _ => {
                    slots.clear();
                    reference.clear();
                }
            }
            assert_eq!(slots.by_source.len(), reference.len());
            assert_eq!(slots.by_slot.len(), reference.len());
            for &(a, b) in &reference {
                assert_eq!(slots.by_source.get(&a), Some(&b));
                assert_eq!(slots.by_slot.get(&b), Some(&a));
            }
        }
    }

    #[test]
    fn compact_slot_is_read_as_a_whole_bounded_description() {
        let mut desc = BatchedDesc {
            build: BuildDesc {
                dest: 1 << 32,
                inputs: Inputs { kind: 1, flags: 0, count: 0, layout: 0, descs: 0 },
                source: 0,
                scratch: 0,
            },
            postbuild_count: 1,
            unused: 0,
            postbuild: (1 << 32) + 4090,
            rest: [0; 2],
        };
        let at = (1u64 << 32) + 8192;
        let mut raw = [0u8; 16];
        raw[..8].copy_from_slice(&at.to_le_bytes());
        assert_eq!(size_slot(&desc, |p, out| {
            assert_eq!(p, desc.postbuild);
            out.copy_from_slice(&raw);
            true
        }), Ok(Some(at)));
        assert_eq!(size_slot(&desc, |_, _| false), Err(()));
        raw[8] = 1;
        assert_eq!(size_slot(&desc, |_, out| { out.copy_from_slice(&raw); true }), Err(()));
        desc.postbuild_count = 2;
        assert_eq!(size_slot(&desc, |_, _| panic!("ambiguous output")), Err(()));
        desc.postbuild_count = 0;
        assert_eq!(size_slot(&desc, |_, _| panic!("no output")), Ok(None));
    }

    struct Fixed;
    impl ImportResolver for Fixed {
        fn resolve(&self, dll: &str, _: &ImportSymbol) -> Resolution {
            if dll.eq_ignore_ascii_case(BUILDER_DLL) {
                Resolution::Found { address: 0x1234, provenance: Provenance::Title }
            } else {
                Resolution::Missing
            }
        }
    }

    /// Without the switch the title's imports bind as before, whatever their
    /// name; the names we serve are the seven the title imports.
    #[test]
    fn without_the_switch_the_titles_own_binds() {
        let name = |n: &str| ImportSymbol::Name { hint: 0, name: n.into() };
        let interposed = Interpose { inner: &Fixed };
        // (The test process has no VICTORY_RT_NATIVE.)
        assert!(!on());
        for n in NAMES {
            assert_eq!(
                interposed.resolve("XBOXBVHBUILDER.DLL", &name(n)),
                Resolution::Found { address: 0x1234, provenance: Provenance::Title }
            );
        }
        assert_eq!(interposed.resolve("other.dll", &name(NAMES[BUILD])), Resolution::Missing);
        assert_eq!(interpose("?CpuValidateResultX@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z", 1), None);
        assert_eq!(interpose(NAMES[COPY], 0), None);
        assert!(interpose(NAMES[COPY], 0x5678).is_some());
        assert_eq!(original(COPY), Some(0x5678 as *const ()));
        ORIGINALS[COPY].store(0, Relaxed);
    }

    /// A description of unknown length is read to the end of its page and no
    /// further, and shown as dwords with their offsets.
    #[test]
    fn a_description_is_read_to_the_end_of_its_page() {
        let page = vec![0u8; 8192];
        let start = page.as_ptr() as usize;
        // The last 8 bytes of a 4 KiB page inside the allocation.
        let edge = ((start + 4095) & !4095) + 4096 - 8;
        assert!(edge + 8 <= start + page.len());
        assert_eq!(peek(edge as *const u8, PEEK).len(), 8);
        assert_eq!(peek(std::ptr::null(), PEEK).len(), 0);
        assert_eq!(dwords(&[1, 0, 0, 0, 0xff, 0xff, 0, 0x80]), "\n    +0x000: 00000001 8000ffff");
    }
}
