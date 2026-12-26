//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A
//!   descriptor table is the byte offset of its first descriptor in its
//!   heap: the descriptor index times 32 for CBV/SRV/UAV tables, times 16
//!   for sampler tables (the console's descriptor sizes; the code adds
//!   offsets in those units). The heap bases of dynamic resources are 0
//!   and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`, at the index the console address gives, so
//!   the host heaps keep the title's descriptor order. The root signature
//!   needs `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and
//!   `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling (added 2026-11-23): an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch** (added 2026-11-23). The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.
//! * **Geometry programs** ([`HwStage::Gs`], `gs_6_6`): the console's
//!   merged export and geometry stage reads the vertices the vertex stage
//!   left in LDS and writes the vertices it emits to LDS again. The host
//!   geometry shader takes triangles from the vertex shader (the same
//!   container's vertex program) and emits one triangle strip, one
//!   instance; the two rings become `loadInput` and `storeOutput` (see
//!   `lower/geometry.rs`). Straight-line programs only. The pipeline has
//!   the title's vertex, geometry and pixel shaders, the geometry stage's
//!   user data and tables as those of the other stages.

mod bitcode;
mod container;
mod counted;
#[cfg(all(test, windows))]
mod compute_lod_tests;
#[cfg(all(test, windows))]
mod cube_lod_tests;
#[cfg(all(test, windows))]
mod diff_tests;
#[cfg(all(test, windows))]
mod helper_lane_tests;
#[cfg(all(test, windows))]
mod filter3d_tests;
#[cfg(all(test, windows))]
mod intersect_tests;
#[cfg(all(windows, any(test, feature = "host")))]
pub mod host;
mod load_skips;
#[cfg(feature = "diagnostics")]
pub mod mul_count;
mod lower;
mod own_bits;
#[cfg(all(test, windows))]
mod permlane_tests;
#[cfg(all(test, windows))]
mod page_boundary_tests;
// (No translated program uses it yet: its caller is its test.)
#[cfg_attr(not(test), allow(dead_code))]
mod rect;
mod sampler;
mod shader;
/// Host ray queries in place of listed structure walks (`VICTORY_RT_HOST=1`).
pub mod sites;
mod threading;
mod title_rules;
#[cfg(windows)]
pub mod validator;
#[cfg(all(test, windows))]
mod probe_tests;
#[cfg(all(test, windows))]
mod size_tests;
#[cfg(all(test, windows))]
mod valu_tests;
#[cfg(all(test, windows))]
mod waterfall_tests;
#[cfg(all(test, windows))]
mod wave64_tests;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use bitcode::census;
pub use sampler::StaticSampler;
pub use lower::{
    LowerDiagnostics, LowerMode, TranslateConfig, host_nvidia, host_settings, set_host_max_wave,
    set_host_nvidia, set_host_rdna, with_lower_mode,
};
pub use rect::{rect_list_gs, rect_list_gs_with};
pub use shader::{
    GEOMETRY_VIEW_END, MEMORY_BASE_ARENA, MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY, ROOT_CBV_SPACE, SAMPLER_SPACE,
    SLOT_ARENA, SLOT_FAULTS, SLOT_MEMORY, SLOT_RT_MARKS, SLOT_STRIDES, SLOT_STRIDES_BYTES, SLOT_STRIDES_COUNT, SLOT_TABLE_STRIDES, TABLE_CBV_SPACE, USER_DATA_SPACE, VIEW_ADDRESSES,
    VIEW_INTEGER, VIEW_NOT_CONSTANT, VIEW_SIGNED, VIEW_STRIDE_BITS, USER_DISPATCH_THREADS_X, USER_MEMORY_BASE, USER_ROOT_ADDRESS,
    USER_MARK_ELEMENT, USER_MARK_ORIGIN, USER_MARK_SLOT, USER_VIEW_ADDRESS, USER_VIEW_BIAS, USER_ZERO, constants_raw, index_tables, mesh_wave32, raw_views, root_cbv, set_index_tables, set_raw_views, set_view_heap_limit, view_heap_limit,
};
pub use shader::mesh_compute::{
    MESH_GROUP_MOST, MESH_OUT_BASE, MESH_ROW_ENTRIES, SLOT_MESH_OUT, SLOT_MESH_ROW, mesh_compute_asked, mesh_compute_cap, mesh_compute_names,
};
use shader::mesh_compute;

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `VICTORY_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`victory-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: crate::asked::Memo<u32> = crate::asked::Memo::new();
    *LIMIT.get(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(crate::asked::var("VICTORY_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// `VICTORY_FIRSTLANE_FUSE=1`: a first-lane read (`v_readfirstlane_b32`, the heart of every
/// waterfall loop) in a console wave64 program run as two host waves of 32 asks the other half
/// two things, whether it has a lane in EXEC and its first lane's value, and each asked for its
/// own pair of group barriers (four a read, in a loop four an iteration). With the switch both
/// go through LDS in one round (two barriers) and the exchange pairs reserve four dwords a
/// console wave instead of two. Off by default: with it unset the translation is as before.
/// Part of the translation: it is asked through [`crate::asked`], apart from [`shader_hot`].
pub fn firstlane_fuse() -> bool {
    firstlane_fuse_asked() || shader_hot() & hot::FUSE != 0
}

/// Whether `VICTORY_FIRSTLANE_FUSE=1` itself is set, apart from [`shader_hot`]'s FUSE bit.
pub fn firstlane_fuse_asked() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_FIRSTLANE_FUSE"))
}

/// The bits of [`shader_hot`].
pub mod hot {
    /// The two exchanges of a guarded first-lane read of a console wave64 program in two host
    /// waves go through LDS in one round ([`super::firstlane_fuse`]): two group barriers, not
    /// four.
    pub const FUSE: u32 = 2;
    /// The barrier that ends an exchange (the slots are free to write again) is left out where
    /// another group barrier follows in the same block before the exchange's slots are written
    /// again; exchanges take their slots in turn so that the next one does not write them
    /// (`bitcode::opt::TRAIL`).
    pub const TRAIL: u32 = 4;
    /// A heap handle (and what its index is made of) that two blocks neither of which
    /// dominates the other make again is made once where every path to either passes one of
    /// them (`bitcode::opt::HOIST`).
    pub const HOIST: u32 = 8;
    /// The group barriers between runs of stores of constants to shared memory (a program
    /// that clears it with a lane-guarded store after another) are left out where no two stores
    /// across one hit the same dword with different values (`bitcode::opt::RUNS`; what a branch
    /// taken says of its condition is carried to the selects that were made before the branch,
    /// `bitcode::opt::SELECTS`, which is what makes the stores' constants known).
    pub const RUNS: u32 = 16;
    /// Intermediate register selects used only under the same condition through pure
    /// arithmetic give the observed arm (`bitcode::opt::GUARDS`).
    pub const GUARDS: u32 = 32;
    /// A literal-false wave vote becomes false, so ordinary cleanup removes its
    /// impossible loop backedge and single-input phis (`bitcode::opt::VOTES`).
    pub const VOTES: u32 = 64;
    pub const ALL: u32 = FUSE | TRAIL | HOIST | RUNS | GUARDS | VOTES;
}

#[cfg(test)]
thread_local! {
    /// [`shader_hot`] for the tests of one thread.
    static HOT_FOR_TESTS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`shader_hot`] at `bits` on this thread.
#[cfg(test)]
pub(crate) fn with_hot<R>(bits: u32, f: impl FnOnce() -> R) -> R {
    let was = HOT_FOR_TESTS.replace(Some(bits & hot::ALL));
    let r = f();
    HOT_FOR_TESTS.set(was);
    r
}

/// `VICTORY_SHADER_HOT`: cuts to what the card spends inside the translated compute programs
/// (the heaviest ones are wave64 console programs in two host waves of 32 that talk through LDS
/// and group barriers, and recreate the same descriptor heap handle in many blocks). Off by
/// default: with it unset the translation is as before. A translation switch, not a run-time
/// one: a program is translated once and kept (`victory-gpu`'s shader cache keys on the value, only while non-zero, and on the
/// source of this crate through `build.rs`), so a run compares it with another run, not with
/// `VICTORY_AB`.
/// - unset or `0`: none.
/// - `1`: every cut below.
/// - a number (decimal or `0x` hex): those of [`hot`]'s bits, 2 [`hot::FUSE`], 4 [`hot::TRAIL`],
///   8 [`hot::HOIST`], 16 [`hot::RUNS`], 32 [`hot::GUARDS`], 64 [`hot::VOTES`]
///   (`22`: the barrier cuts without the hoisting).
///
/// Every cut is exact: the program computes the same values and makes the same writes. What
/// changes is the control flow and how many group barriers, LDS round trips and handle creations stand between.
pub fn shader_hot() -> u32 {
    #[cfg(test)]
    if let Some(bits) = HOT_FOR_TESTS.with(std::cell::Cell::get) {
        return bits;
    }
    static BITS: crate::asked::Memo<u32> = crate::asked::Memo::new();
    *BITS.get(|| parse_hot(crate::asked::var("VICTORY_SHADER_HOT").ok().as_deref()))
}

/// `VICTORY_SHADER_HOT`'s value. Pure, for testing.
fn parse_hot(value: Option<&str>) -> u32 {
    let Some(v) = value.map(str::trim) else { return 0 };
    if v == "1" {
        return hot::ALL;
    }
    let parsed = match v.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    };
    parsed.map_or(0, |n| n & hot::ALL)
}

#[test]
fn guards_hot_bit_is_opt_in() {
    assert_eq!(parse_hot(None), 0);
    assert_eq!(parse_hot(Some("0")), 0);
    assert_eq!(parse_hot(Some("32")), hot::GUARDS);
    assert_eq!(parse_hot(Some("0x20")), hot::GUARDS);
    assert_eq!(parse_hot(Some("1")), hot::ALL);
}

#[test]
fn votes_hot_bit_is_opt_in() {
    // Numeric until the matching implementation is applied: this is also a before-fix gate.
    assert_eq!(parse_hot(None), 0);
    assert_eq!(parse_hot(Some("0")), 0);
    assert_eq!(parse_hot(Some("64")), 64);
    assert_eq!(parse_hot(Some("0x40")), 64);
    assert_eq!(parse_hot(Some("96")), 64 | hot::GUARDS);
    assert_eq!(parse_hot(Some("1")) & 64, 64);
}

/// Whether a pixel shader's helper lane reads its own value where the console reads the first
/// lane's (`lower.rs` `first_lane`); on unless `VICTORY_HELPER_OWN=0`. Part of the translation:
/// the shader cache keys on it.
pub fn helper_own() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_HELPER_OWN"))
}

/// `DB_SHADER_CONTROL.DEPTH_BEFORE_SHADER` of a console pixel program: the
/// depth and stencil tests (and the depth write) run before the program, as
/// HLSL's `[earlydepthstencil]` asks.
pub(crate) const DEPTH_BEFORE_SHADER: u32 = 1 << 12;
/// `DB_SHADER_CONTROL`'s Z_EXPORT_ENABLE, STENCIL_TEST_VAL_EXPORT_ENABLE and
/// STENCIL_OP_VAL_EXPORT_ENABLE: the program writes depth or stencil.
const DEPTH_STENCIL_EXPORT: u32 = 0b111;

#[cfg(test)]
thread_local! {
    /// [`early_depth`] for the tests of one thread.
    static EARLY_DEPTH_FOR_TESTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `VICTORY_EARLY_DEPTH=1`: a pixel program whose console code tests depth and
/// stencil before it runs ([`DEPTH_BEFORE_SHADER`]) gets D3D12's early
/// depth-stencil test too (DXIL shader flag ForceEarlyDepthStencil). Without
/// it the host tests after the program wherever the program writes to
/// unordered views or discards, and its writes to unordered views land for
/// pixels the depth test then rejects. The title's transparent pass (glass)
/// keeps its nearest depth and motion with 64-bit atomics into a texture that
/// a later full-screen draw writes into the scene depth and motion vectors
/// with the depth test off: glass behind a character's hair took the hair's
/// place there, and the heat-haze and in-scattering pass,
/// which picks its effect by each pixel's distance, read
/// those pixels at the glass's (or the world's beyond it) distance. Off by
/// default. Part of the translation: the shader cache keys on it
/// (`victory-gpu`'s does, while it is on).
pub fn early_depth() -> bool {
    #[cfg(test)]
    if let Some(on) = EARLY_DEPTH_FOR_TESTS.with(std::cell::Cell::get) {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_EARLY_DEPTH"))
}

thread_local! {
    /// [`pack16`] for the tests of one thread.
    static PACK16_FOR_TESTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `VICTORY_SHADER_PACK16=1`: translate `s_pack_{ll,lh,hh}_b32_b16` and the pixel input
/// POS_FIXED_PT, which are refused without it (ANCILLARY stays refused, see `lower/pack_ops.rs`). Off by default. Part of the
/// translation: asked through [`crate::asked`].
pub fn pack16() -> bool {
    #[cfg(test)]
    if let Some(on) = PACK16_FOR_TESTS.with(std::cell::Cell::get) {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_SHADER_PACK16"))
}

/// `VICTORY_SHADER_PS_MIXED_INTERP=1`: a pixel input row read in two interpolation modes (or
/// interpolated and flat) is declared constant and weighed from its vertex values, as a row read
/// per vertex already is, instead of failing with "one input interpolated two ways". Off by
/// default. Load-time; part of the translation: the shader cache keys on it.
pub fn mixed_interp() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_SHADER_PS_MIXED_INTERP"))
}

/// What a pixel program gets of its console code's early depth test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EarlyDepth {
    /// The console tests after the program (or it is no pixel program).
    NotAsked,
    /// D3D12's early test ([`early_depth`] on).
    Given,
    /// D3D12's early test whatever [`early_depth`] says: the console code
    /// tests depth before the program and the program is also marked as
    /// writing memory (EXEC_ON_HIER_FAIL or EXEC_ON_NOOP). The title asked
    /// for both, and the late test would let the program's memory writes land
    /// for pixels that depth rejects.
    GivenForMemory,
    /// The late test: [`early_depth`] is off.
    Off,
    /// The late test: the program writes depth or stencil, which the early
    /// test would not take.
    Exports,
}

/// [`EarlyDepth`] of a pixel program with `db_shader_control` and these
/// outputs, with [`early_depth`] `on`. Pure, for testing.
pub(crate) fn early_depth_of(db_shader_control: u32, outputs: &[container::SigElement], on: bool) -> EarlyDepth {
    if db_shader_control & DEPTH_BEFORE_SHADER == 0 {
        EarlyDepth::NotAsked
    } else if db_shader_control & DEPTH_STENCIL_EXPORT != 0
        // SV_Depth, SV_DepthLessEqual, SV_DepthGreaterEqual, SV_StencilRef.
        || outputs.iter().any(|o| (17..=20).contains(&o.kind))
    {
        EarlyDepth::Exports
    } else if db_shader_control & DB_EXEC_ON_MEMORY != 0 {
        // the combination the driver sets for a program that writes memory
        // with forced early tests (Mesa/RADV set EXEC_ON_* for writes_memory
        // together with DEPTH_BEFORE_SHADER for early_fragment_tests)
        EarlyDepth::GivenForMemory
    } else if on {
        EarlyDepth::Given
    } else {
        EarlyDepth::Off
    }
}

/// EXEC_ON_HIER_FAIL (bit 9) and EXEC_ON_NOOP (bit 10) of DB_SHADER_CONTROL.
const DB_EXEC_ON_MEMORY: u32 = 0x600;

static EARLY_DEPTH_COUNTS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Pixel programs translated since the start whose console code tests depth
/// before them ([`early_depth`]): given D3D12's early test, left with the
/// late one because the switch is off, left with it because they write
/// depth or stencil, and (last) given it because the program also writes
/// memory (the early test then does not depend on the switch). (Translations served from the shader cache are not
/// counted: a first run with the switch on translates every program anew.)
pub fn early_depth_counts() -> [u64; 4] {
    EARLY_DEPTH_COUNTS.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed))
}

/// Which of a translated program's group barriers wait for the whole
/// group (`GroupMemoryBarrierWithGroupSync`); the others keep their memory
/// fence and lose the wait. A wait that some thread of the group never
/// reaches is undefined on the host, and NVIDIA's wait is for every
/// thread: the group stands until Windows resets the card. (The console's
/// barrier is the wave's, whatever lanes are live, and a wave that ended
/// is not waited for.) `VICTORY_GROUP_SYNC`:
/// - unset or `2`: every barrier waits, as before.
/// - `1`: the title's `s_barrier` waits only in a block every lane runs,
///   in a program no lane can be cut out of at the iteration limit.
/// - `0`: no barrier waits, neither the title's nor the ones the
///   translation adds (wave64 programs in two host waves exchange through
///   them, so such programs compute wrong values). For one run that tells
///   whether a barrier is what stops the card: with it no run can stand in
///   a barrier.
///
/// Part of the translation: the shader cache keys on it (`victory-gpu`'s
/// does).
pub fn group_sync() -> u8 {
    static MODE: crate::asked::Memo<u8> = crate::asked::Memo::new();
    *MODE.get(|| match crate::asked::var("VICTORY_GROUP_SYNC").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("1") => 1,
        _ => 2,
    })
}

/// `VICTORY_WAVE_BARRIER_CUT=1` (off by default, read once): a console wave64 program run
/// as two host waves leaves out the meetings (group barriers) that order nothing:
/// - before an LDS access that follows others with nothing of the other kind between
///   (a read after reads, or after a meeting; a write right after a meeting): the halves
///   run the same instruction stream, so what the other half could see or overwrite there
///   is what the meeting before the first access already ordered;
/// - the two exchanges of a double-precision wave sum, in a group of several console
///   waves, are one meeting (their exchange buffers then start on a multiple of four dwords,
///   as one 64-bit store of the two values may be made of them).
///
/// The count of accesses starts again at any meeting, and at a title `s_barrier` that
/// waits. Not live (`VICTORY_AB` cannot flip it): the translation is cached per program.
/// Part of the translation: `victory-gpu`'s shader cache keys on it (only while on).
pub fn barrier_cut() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_BARRIER_CUT.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_WAVE_BARRIER_CUT"))
}

thread_local! {
    /// The group barriers of the last module made on this thread ([`note_barriers`]): in its
    /// text, and as a thread passes them ([`bitcode::repeat`]).
    static LAST_BARRIERS: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
    /// The same of each translation made on this thread, by a hash of its code
    /// ([`record_barriers`], [`barriers_of`], [`repeats_of`]).
    static BARRIERS: std::cell::RefCell<std::collections::HashMap<u64, (u32, u32)>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

fn code_hash(dxil: &[u8]) -> u64 {
    dxil.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// The group barriers of the module being finished (`Shader::finish`).
pub(crate) fn note_barriers(written: u32, repeated: u32) {
    LAST_BARRIERS.set((written, repeated));
}

/// Ties the barriers of the module just finished to its code.
pub(crate) fn record_barriers(dxil: &[u8]) {
    let n = LAST_BARRIERS.get();
    BARRIERS.with_borrow_mut(|m| {
        m.insert(code_hash(dxil), n);
    });
}

/// The group barriers in the text of a translation made on this thread.
fn barriers_of(dxil: &[u8]) -> Option<u32> {
    BARRIERS.with_borrow(|m| m.get(&code_hash(dxil)).map(|n| n.0))
}

/// The group barriers a thread of a translation made on this thread passes, counted loops
/// round by round.
fn repeats_of(dxil: &[u8]) -> Option<u32> {
    BARRIERS.with_borrow(|m| m.get(&code_hash(dxil)).map(|n| n.1))
}

/// How many group barriers a thread has to be spared for the paired form to be taken from a
/// form that translates ([`paired_for_repeats`]).
///
/// A group barrier of 1,024 threads took 40 to 50 ns (two programs, 3,004 and 2,966 barriers a
/// thread in counted loops against 5 and 4, 0.155 and 0.124 ms less a title frame; replay of the
/// street frame, RTX 4070 SUPER, 22/12). The paired form has costs of its own (twice the values a
/// lane holds, half the warps): programs with a few hundred barriers or fewer lost 0.004 to
/// 0.029 ms a frame with it. 1,000 barriers are 0.04 to 0.05 ms, above the dearest loss seen. Of
/// the title's 1,166 console wave64 compute programs only the two passes of its 1,024-thread sort,
/// in two key variants each, make a thread pass that many.
pub const PAIRED_REPEATS: u32 = 1000;

/// `VICTORY_PAIRED_LOOPS=0` (on by default, read once) keeps the split form of a program whose
/// counted loops stand at group barriers ([`paired_for_repeats`]). It is asked through
/// [`crate::asked`], so the cache key of each program that reads it holds its answer.
pub fn paired_loops() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_PAIRED_LOOPS"))
}

/// `plain`, or the paired form where the plain one makes every host wave walk counted loops that
/// stand at group barriers.
///
/// The split form gives each console wave two host waves, which meet at a group barrier for every
/// wave-wide operation. A branch around such a meeting that only some lanes take cannot stay: the
/// form without the console's skips is taken, and every wave of the group walks the loop with
/// EXEC clear, meeting at each round (a loop one thread runs, a histogram's running total, was
/// 400 rounds of four barriers in each of 32 waves). The paired form runs both halves in one
/// host wave, keeps the skips and needs none of those barriers.
///
/// Only the program as it is, in the paired form: a form made by taking early-outs or skips out of
/// it is not taken here, and neither is a program the title's facts name a form for. A count of
/// barriers says nothing of loops whose count is not constant, so those keep their form.
fn paired_for_repeats(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    plain: Result<HostShader, ShaderError>,
) -> Result<HostShader, ShaderError> {
    let Ok(shader) = &plain else { return plain };
    let Some(n) = repeats_of(&shader.dxil).filter(|&n| n >= PAIRED_REPEATS) else { return plain };
    if !paired_loops() || structure::per_lane() || wide_kernel(c, native) || load_skips::selected(c, native) {
        return plain;
    }
    let made = paired_form(c, native, p);
    let left = made.as_ref().ok().and_then(|s| repeats_of(&s.dxil));
    if crate::asked::diag_set("VICTORY_WAVE_WHY") {
        match &made {
            Ok(_) => wave_why!("PAIRED loops: {left:?} group barriers a thread against {n} of the split form"),
            Err(e) => wave_why!("PAIRED loops: {n} group barriers a thread, kept: {e}"),
        }
    }
    match (made, left) {
        (Ok(paired), Some(left)) if n.saturating_sub(left) >= PAIRED_REPEATS => Ok(paired),
        _ => plain,
    }
}

#[cfg(test)]
thread_local! {
    static PAIRED_FOR_TESTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_paired_lanes<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            PAIRED_FOR_TESTS.set(self.0);
        }
    }
    let _restore = Restore(PAIRED_FOR_TESTS.replace(Some(on)));
    f()
}

/// `VICTORY_PAIRED_LANES=1` (off by default, read once): a console wave64 compute program on a
/// host of 32-lane waves may take the paired form ([`bitcode::paired`]): each host lane runs two
/// console lanes, so the wave-wide operations of the console need no group barrier. A program
/// that translates only in a form with more than [`PAIRED_EXTRA_BARRIERS`] group barriers the
/// console program lacks, or in none, is taken that way when it has fewer barriers (and
/// translates). The others keep the translation they had. Part of the translation: `victory-gpu`'s
/// shader cache keys on the switch.
pub fn paired_lanes() -> bool {
    #[cfg(test)]
    if let Some(on) = PAIRED_FOR_TESTS.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_PAIRED_LANES"))
}

/// Group barriers beyond the console program's own that a translation may have before the
/// paired form is tried for it.
const PAIRED_EXTRA_BARRIERS: u32 = 8;

/// `VICTORY_WAVE_WIDE_LAST=1` or `=groups` (off by default, read once): a console wave64 compute
/// program that every other form left without a lowering on a 32-lane host (its pipelines' draws
/// are then dropped) is taken the wave-wide way ([`widen`]: the per-lane branches around its
/// cross-lane code taken by the whole console wave, two group barriers each) as a last resort.
/// Programs another form translates are untouched, which `VICTORY_WAVE_WIDE=1` does not promise
/// (it was off after two programs that moved to it lost the card). `1` covers thread groups of
/// one console wave (64 threads); `groups` also those of several, whose host waves meet per
/// console wave ([`lower::with_pair_meetings`]), a form checked on one program only. Its
/// barriers sit inside branches that all the host waves of a console wave take together, which
/// is what keeps them from waiting for threads that never come; where that fails the lowering is
/// refused, as before. Not live: the translation is cached per program. Part of the translation:
/// `victory-gpu`'s shader cache keys on the switch.
fn wide_last() -> Option<bool> {
    static MODE: crate::asked::Memo<Option<bool>> = crate::asked::Memo::new();
    *MODE.get(|| match crate::asked::var("VICTORY_WAVE_WIDE_LAST").ok().as_deref().map(str::trim) {
        Some("1") => Some(false),
        Some("groups") => Some(true),
        _ => None,
    })
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_BARRIER_CUT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Barrier calls made by the lowerings on this thread.
    pub(crate) static TEST_BARRIERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

static BARRIER_CUT_COUNTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// With `VICTORY_WAVE_BARRIER_CUT=1`, over the programs translated since the start:
/// [meetings of host waves left out, meetings made for an LDS access]. (Translations served
/// from the shader cache are not counted.)
pub fn barrier_cut_counts() -> [u64; 2] {
    BARRIER_CUT_COUNTS.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed))
}

/// `VICTORY_COMPUTE_IMPLICIT_LOD=1` (off by default, read once): an implicit-level sample
/// (`image_sample`, `_cl`, `_b`) in a compute program takes its level from the lanes' own
/// coordinates, as the console does, instead of reading level 0 (the bias, as the level).
/// The console takes the derivatives of a compute wave from quads of consecutive lanes (lane
/// 0 top left, 1 top right, 2 bottom left, 3 bottom right); the translation reads the
/// neighbours' coordinates with wave reads (the host lane of a compute program is its console
/// lane, so the quads match) and samples with those gradients. Cube samples keep level 0.
/// A lane of a quad that is out of EXEC at the sample gives the others a coordinate that is
/// not one (the console has the same hole); so does a quad split across a branch.
///
/// Not live (`VICTORY_AB` cannot flip it): the translation is cached per program. Part of the
/// translation: `victory-gpu`'s shader cache keys on it (only while on). How many programs
/// take this path is [`compute_implicit_counts`].
pub fn compute_implicit_lod() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_COMPUTE_IMPLICIT_LOD.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_COMPUTE_IMPLICIT_LOD"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_COMPUTE_IMPLICIT_LOD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Compute programs translated since the start that sample with an implicit level, by the
/// thread counts of their group: (numthreads, programs). Counted with the switch on or off
/// (off: how many it would affect). A program counts once however many samples it has; a
/// program translated again (another form after a failure) counts again, and one served from
/// the shader cache not at all.
static COMPUTE_IMPLICIT: std::sync::Mutex<Vec<([u32; 3], u64)>> = std::sync::Mutex::new(Vec::new());

pub(super) fn note_compute_implicit(threads: [u32; 3]) {
    let mut all = COMPUTE_IMPLICIT.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(t, _)| *t == threads) {
        Some((_, n)) => *n += 1,
        None => all.push((threads, 1)),
    }
}

static COMPUTE_IMPLICIT_LANES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A program given the console's lanes only because of [`compute_implicit_lod`] (it has a
/// sample, cube or not, and nothing else that needs them). Same counting limits as above.
pub(super) fn note_compute_implicit_lanes() {
    COMPUTE_IMPLICIT_LANES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// How many programs [`note_compute_implicit_lanes`] counted.
pub fn compute_implicit_lanes() -> u64 {
    COMPUTE_IMPLICIT_LANES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The programs [`compute_implicit_lod`] concerns, by numthreads (see `COMPUTE_IMPLICIT`).
pub fn compute_implicit_counts() -> Vec<([u32; 3], u64)> {
    let mut all = COMPUTE_IMPLICIT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    all.sort_unstable();
    all
}

/// Whether buffer atomics of the ray-tracing structure builder stand between
/// two fences (`VICTORY_BVH_FENCES=0`: they do not). Part of the
/// translation: the shader cache keys on it.
pub fn builder_fences() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_BVH_FENCES"))
}

/// Whether the structure builder's accesses through its root views stay near
/// them, and a size in a structure's header that cannot be one counts as none
/// (`VICTORY_BVH_BOUNDS=0`: neither). Part of the translation: the shader
/// cache keys on it.
pub fn builder_bounds() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_BVH_BOUNDS"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_FAST_MEMORY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Fast raw-address memory path (`VICTORY_BVH_FAST_MEM=1`; off by default
/// until A/B-proven):
/// - read-only trace/gather shaders use a uniform root SRV ([`SLOT_ARENA`])
///   when all active lanes hit `copy == 1` (the unified reserved arena),
///   skipping descriptor-heap lookups, `nonUniform` waterfalls, and fault
///   checks on the hot path;
/// - fallback reads use a parallel read-only SRV run (`ByteAddressBuffer`,
///   at `base + MEMORY_SRV_OFFSET`) instead of `RWByteAddressBuffer` UAVs;
/// - fault hashing uses a shift/xor/mask instead of `urem 4095`, and pages
///   marked `MEMORY_READ_ONLY` with `copy == 0` skip fault stores;
/// - `image_bvh*` runs `bvh_memory` inside the lane guard and skips the
///   second directory lookup for 128-byte box nodes when no active lane
///   straddles a 64 KiB boundary.
///
/// Part of the translation: the shader cache keys on it.
pub fn fast_memory() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_FAST_MEMORY.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_BVH_FAST_MEM"))
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `VICTORY_SHADER_OPT`:
/// - unset: every pass but the last one below (63).
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 the dwords of one console load read by one call for every four
///   (not on unless asked: `127` is every pass with it).
///
/// Part of the translation: the shader cache keys on it (`victory-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    static PASSES: crate::asked::Memo<u32> = crate::asked::Memo::new();
    *PASSES.get(|| {
        let passes = parse_shader_opt(crate::asked::var("VICTORY_SHADER_OPT").ok().as_deref());
        // VICTORY_SHADER_CFG=1: narrow CFG cleanup, off by default. Include
        // its bit in the existing shader cache settings fingerprint.
        let passes = if crate::asked::is_one("VICTORY_SHADER_CFG") {
            passes | bitcode::opt::CFG
        } else {
            passes
        };
        // VICTORY_SHADER_EXACT=1: exact integer idioms and bounded raw read
        // coalescing. Off until measured; the existing fingerprint includes this bit.
        if crate::asked::is_one("VICTORY_SHADER_EXACT") {
            passes | bitcode::opt::EXACT
        } else {
            passes
        }
    })
}

/// On a host whose shaders run on the console's own kind of hardware (AMD
/// RDNA, [`set_host_rdna`]): which of the console's float instructions are
/// written as the one host operation the driver makes the same instruction
/// of, instead of spelled out in operations every host agrees on.
/// `VICTORY_RDNA_FLOAT`: a set of [`rdna`]'s bits (decimal or `0x` hex); all
/// of them when it is unset, `0` none. Nothing on other hosts.
///
/// Measured on an RX 7900 XTX (a frame of the yard, replayed turn by turn with
/// and without): the title's dispatches and draws 18.4 -> 17.6 ms, 0.4 of it
/// without [`rdna::LEGACY`]. Tried and worth nothing there: `v_mad_f32` as one
/// multiply-add, a fast reciprocal, scalar buffer loads of four dwords at once,
/// a wave size for every compute program (32, 64, the console's).
///
/// Part of the translation: the shader cache keys on it ([`host_settings`]).
pub fn rdna_float() -> u32 {
    static BITS: crate::asked::Memo<u32> = crate::asked::Memo::new();
    *BITS.get(|| {
        let value = crate::asked::var("VICTORY_RDNA_FLOAT").ok();
        parse_set(value.as_deref(), rdna::ALL, rdna::ALL)
    })
}

/// The bits of [`rdna_float`].
pub mod rdna {
    /// `v_max_f32` and the like: the host's FMax and FMin, without the code
    /// that orders -0 below +0.
    pub const MAX_MIN: u32 = 1;
    /// `v_mul_legacy_f32` and the like (0 times anything is 0): a plain product
    /// where no factor can be an infinity or no number where the other is 0,
    /// and one comparison where it can. A zero may have the other sign.
    pub const LEGACY: u32 = 2;
    /// `v_med3_f32` of a value between two ordered constants: a minimum of a
    /// maximum.
    pub const MED3: u32 = 4;
    /// `v_fract_f32`: the host's Frc as it is.
    pub const FRACT: u32 = 8;
    pub const ALL: u32 = 15;
}

/// A switch's set of bits; `unset` when it is unset or unreadable. Pure, for
/// testing.
fn parse_set(value: Option<&str>, unset: u32, all: u32) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(unset, |n| n & all)
}

thread_local! {
    /// The hash of the shader this thread translates ([`with_shader`]), named by the
    /// `VICTORY_WAVE_WHY` lines: translations on several threads interleave them.
    static SHADER: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// `eprintln!` for the `VICTORY_WAVE_WHY` lines, with the shader's hash in front when the
/// translation was started through [`with_shader`]. Output only: not part of any translation.
macro_rules! wave_why {
    ($($arg:tt)*) => {
        $crate::emit::SHADER.with_borrow(|hash| {
            if hash.is_empty() {
                eprintln!($($arg)*)
            } else {
                eprintln!("[{hash}] {}", format_args!($($arg)*))
            }
        })
    };
}
pub(crate) use wave_why;

/// `VICTORY_LEGACY_MUL_PROGRAMS` (off unset, read once; part of the shader cache key): programs named one by one by
/// their 16-hex title hash, written as the mesh programs' list is ([`mesh_compute_names`]). On a host that is not
/// RDNA their legacy multiplies are the card's multiply-add with a +0 the driver cannot prove, with no zero guard,
/// whatever `VICTORY_LEGACY_MUL_PLAIN` says of their stage. The sign of a zero is the console's; NOT exact for 0 times
/// infinity or NaN, which gives NaN where the console gives 0: the list is for programs compared one by one, and for
/// compute programs (over the graphics programs of the replayed street frame this form cost more than the guard). With
/// `VICTORY_LEGACY_MUL_WATCH` on (diagnostics builds) they keep the guard instead and are the only programs watched.
pub fn legacy_mul_programs() -> &'static [u64] {
    static LIST: crate::asked::Memo<Vec<u64>> = crate::asked::Memo::new();
    LIST.get(|| crate::asked::var("VICTORY_LEGACY_MUL_PROGRAMS").map(|v| mesh_compute_names(&v).collect()).unwrap_or_default())
}

/// `VICTORY_LEGACY_MUL_PROVEN=1` (off unset, read once; part of the shader cache key): on a host that is not an AMD
/// RDNA card, a test of a legacy multiply's guard goes where the finished module proves that the card's multiply gives
/// the console's result without it (`bitcode::legacy`). Exact: nothing is assumed of what a buffer or a texture holds.
/// The replay of the recorded street frame of 19/12 (RTX 4070 SUPER, 24/12, three process starts a side) gave -0.23 ms
/// of card a title frame, -0.17 in compute and -0.09 in graphics, with the textures its shaders write the same. Under
/// the 0.3 ms of noise of a live A/B, and it would have every player's pipelines compiled anew: off.
pub fn legacy_mul_proven() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_LEGACY_MUL_PROVEN"))
}

/// Whether the program in hand is one `VICTORY_LEGACY_MUL_TRUST` names (off unset; [`crate::asked::trust_list`]): its
/// guards go as with [`legacy_mul_proven`], and what it loads from a buffer or a texture is taken as finite. NOT a
/// proof: where a trusted load is an infinity or a NaN and a factor beside it 0, the card gives NaN for the console's
/// +0. The list is for programs seen to meet no such case, and `VICTORY_LEGACY_MUL_WATCH` checks every test the trust
/// would take.
fn legacy_mul_trusted() -> bool {
    SHADER.with_borrow(|name| u64::from_str_radix(name, 16).is_ok_and(crate::asked::trusted))
}

/// The programs the live watch looks at when a list names any: [`legacy_mul_programs`], then the trusted ones, as many
/// as there are counters. The place here is a program's counter; empty, every program is watched by its hash's low
/// bits.
pub fn legacy_mul_watched() -> Vec<u64> {
    let mut all = legacy_mul_programs().to_vec();
    all.extend_from_slice(crate::asked::trust_list());
    all.truncate(shader::MEMORY_FAULTS as usize);
    all
}

/// The programs `VICTORY_LEGACY_MUL_TRUST` names, and why it names none where it should; `None` with the switch
/// unset. For the layer's log.
pub fn legacy_mul_trust() -> Option<(usize, Option<&'static str>)> {
    crate::asked::var("VICTORY_LEGACY_MUL_TRUST").ok()?;
    Some((crate::asked::trust_list().len(), crate::asked::trust_fault()))
}

/// Whether the watch looks at listed programs alone. (The trust list's switch is asked whole here, so that a
/// translation made with a list is not taken for one made without: the watch is for diagnostics builds.)
pub fn watch_listed() -> bool {
    !legacy_mul_programs().is_empty() || crate::asked::var("VICTORY_LEGACY_MUL_TRUST").is_ok()
}

/// The counter of a program in the watch of `VICTORY_LEGACY_MUL_WATCH`. Without a list: the low 12 bits of the first
/// eight hex digits of its hash, which programs may share (the layer logs counters with the hashes that share them).
/// With a list ([`legacy_mul_watched`]): its place in it, a counter of its own; `None` for every other program, which
/// is not watched, and past the counters' number.
pub fn watch_index(hash: &str) -> Option<u32> {
    let listed = legacy_mul_programs();
    if !watch_listed() {
        let shared = hash.get(..8).and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap_or(0);
        return Some(shared & (shader::MEMORY_FAULTS - 1));
    }
    let hash = u64::from_str_radix(hash, 16).ok()?;
    listed
        .iter()
        .position(|&h| h == hash)
        .or_else(|| crate::asked::trusted_place(hash).map(|p| listed.len() + p))
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&p| p < shader::MEMORY_FAULTS)
}

/// Runs a translation of the shader `hash` (16 hex digits) on this thread with its hash in
/// front of the `VICTORY_WAVE_WHY` lines; the previous name is restored after.
pub fn with_shader<T>(hash: &str, translate: impl FnOnce() -> T) -> T {
    struct Restore(String);
    impl Drop for Restore {
        fn drop(&mut self) {
            SHADER.set(std::mem::take(&mut self.0));
        }
    }
    let _restore = Restore(SHADER.replace(hash.to_owned()));
    translate()
}

/// The translator's code and the form of this build of it: the tokens of its sources and the
/// packages it links (`build.rs`), and the two build flags that change what it makes.
pub fn build_identity() -> Vec<u8> {
    let mut out = env!("VICTORY_SHADER_SOURCE_HASH").as_bytes().to_vec();
    out.push(u8::from(cfg!(feature = "diagnostics")));
    out.push(u8::from(cfg!(debug_assertions)));
    out
}

/// Every switch the translator knows with its value now: for what has to be done again when one
/// changes and is not kept per program (`victory-gpu`'s preload marker and list of failures). The
/// cache of translations keys on the ones each program asked ([`crate::asked`]).
pub fn switch_values() -> Vec<u8> {
    let mut out = Vec::new();
    for name in env!("VICTORY_SHADER_SWITCHES").split(',').filter(|n| !n.is_empty()) {
        out.extend_from_slice(name.as_bytes());
        out.push(b'=');
        if let Some(value) = crate::asked::var_os(name) {
            out.extend_from_slice(value.as_encoded_bytes());
        }
        out.push(0);
    }
    out
}

/// `VICTORY_SHADER_OPT`'s value; every pass when it is unset or
/// unreadable. Pure, for testing.
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(bitcode::opt::DEFAULT, |n| n & bitcode::opt::ALL)
}

/// `VICTORY_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0. Pure, for testing.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// It traces structures it picks from the view heap (`sites::View::Heap`): the host keeps
    /// what the heap's structure slots show for each list that binds it.
    pub heap_structures: bool,
    /// Table CBVs promoted to direct root SRVs `t0..` in [`TABLE_CBV_SPACE`]
    /// (`VICTORY_ROOT_CBV=1`): `(title_root_slot, table_offset_dwords, end)`; `end` is the byte
    /// the furthest read at a fixed offset ends at (0: not said). A root view has no size, so
    /// the host gives a view shorter than that a copy with zeros after it.
    pub table_cbvs: Vec<(u8, u32, u32)>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// What the code reads of its descriptor tables.
    pub table_reads: Vec<crate::resource::TableRead>,
    /// Whether `dxil` writes anything but textures by plain stores (`bitcode::Module::writes_buffers`).
    pub writes_buffers: bool,
    /// Whether `dxil` stores into textures (`bitcode::Module::stores_textures`).
    pub stores_textures: bool,
    /// The forms of a mesh program that does its work in a compute pass (`VICTORY_MESH_COMPUTE`): `dxil` is then the
    /// mesh form that reads the outputs.
    pub mesh_compute: Option<MeshCompute>,
}

/// What a mesh program taken by `VICTORY_MESH_COMPUTE` has beside [`HostShader::dxil`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshCompute {
    /// The program as a compute program.
    pub code: Vec<u8>,
    /// The mesh program as it is without the option (for a pipeline whose root signature has no room for the two
    /// views). [`HostShader::root_uavs`] is that of both: it does not name [`SLOT_MESH_OUT`] or [`SLOT_MESH_ROW`],
    /// which the host adds to the signature itself.
    pub plain: Vec<u8>,
    /// Whether the compute program takes any texture: its work then does not go in front of a draw that stored into
    /// one (the host's runs).
    pub takes_textures: bool,
}

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }
}

/// Every dword of the title's constants and tables in `program`'s user data, at the index the translation
/// gives it, whether the translation reads it or not (it leaves out a table whose constant buffers are all
/// promoted, [`root_cbv`]): for hand-written code that stands for it.
pub fn title_user_data(program: &crate::NativeProgram) -> Vec<UserData> {
    let first = if crate::spill::is_spilled(program) { 16 } else { 0 };
    let mut user = std::collections::BTreeMap::new();
    for p in program.layout.iter().filter(|p| matches!(p.root, RootType::Constants | RootType::Table)) {
        for dword in 0..p.sgprs {
            if let Some(index) = (u32::from(p.user_data) + dword).checked_sub(first) {
                user.entry(index).or_insert(UserData { index, slot: p.slot, root: p.root, dword });
            }
        }
    }
    user.into_values().collect()
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
///
/// A program refused because the first half of an interpolation is read as
/// data is translated once more with first halves evaluated as the pair
/// they start (`lower::with_first_half_pairs`), and only such a program:
/// with that on for every program, 8,551 pixel programs of the title that
/// already translated came out changed (an extra evaluation in each), for
/// the sake of 9 that did not translate.
///
/// A program refused at a lane mask with lanes elsewhere read as data is
/// translated once more with mask operations on numbers read as the
/// numbers they compute (`lower::with_mask_ops_on_numbers`), and only such
/// a program.
///
/// A program made from pieces that is refused is taken once more with the
/// resource and sampler heap pointers both placed in the last two user
/// SGPRs (`VICTORY_PIECES_HEAP_PAIR=1`): a program that reads only the
/// resource heap has it one SGPR before the last, and where it was put
/// instead every descriptor it loads came out "outside the heaps". Only
/// refused programs are taken again, so what translated stays as it was.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    // Preserve the entire existing translation (including the marked ->
    // unmarked policy). Only a final Unsupported permits the recovery.
    let first = translate_with_marks(container);
    static RECOVERY: crate::asked::Memo<bool> = crate::asked::Memo::new();
    if !matches!(&first, Err(ShaderError::Unsupported { .. }))
        || graphics_recovery_active()
        || !*RECOVERY.get(|| crate::asked::is_one("VICTORY_GRAPHICS_EXACT_RECOVERY"))
    {
        return first;
    }
    recover_unsupported(first, || translate_with_marks(container))
}

thread_local! {
    static GRAPHICS_RECOVERY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn graphics_recovery_active() -> bool {
    GRAPHICS_RECOVERY.get()
}

fn recovery_stage(stage: HwStage, wave64: bool) -> bool {
    wave64 && matches!(stage, HwStage::Vs | HwStage::Ps)
}

fn recover_unsupported<T>(
    first: Result<T, ShaderError>,
    retry: impl FnOnce() -> Result<T, ShaderError>,
) -> Result<T, ShaderError> {
    if !matches!(&first, Err(ShaderError::Unsupported { .. })) || graphics_recovery_active() {
        return first;
    }
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { GRAPHICS_RECOVERY.set(self.0); }
    }
    let _restore = Restore(GRAPHICS_RECOVERY.replace(true));
    // A successful retry publishes its own marked/unmarked census.
    // A failed retry must leave the original error AND original census.
    let census = lower::marks::snapshot_last();
    match retry() {
        Ok(shader) => Ok(shader),
        Err(_) => {
            lower::marks::restore_last(census);
            first
        }
    }
}

fn translate_with_marks(container: &[u8]) -> Result<HostShader, ShaderError> {
    if !store_marks() {
        return translate_forms(container);
    }
    // With marks, and where some store of the program has none, as without them.
    match lower::marks::with(|| translate_forms(container)) {
        (Ok(marked), true) => Ok(marked),
        _ => translate_forms(container),
    }
}

#[cfg(test)]
mod graphics_recovery_tests {
    use super::*;
    fn unsupported() -> ShaderError {
        ShaderError::Unsupported { offset: 4, what: "original refusal" }
    }

    #[test]
    fn only_final_unsupported_retries_and_scope_restores() {
        assert_eq!(recover_unsupported(Ok(7), || panic!("baseline success")), Ok(7));
        assert_eq!(recover_unsupported::<u8>(Err(ShaderError::NotDxbc), || panic!("not Unsupported")), Err(ShaderError::NotDxbc));
        assert_eq!(recover_unsupported::<u8>(Err(ShaderError::Malformed("bad")), || panic!("not Unsupported")), Err(ShaderError::Malformed("bad")));
        assert_eq!(recover_unsupported::<u8>(Err(ShaderError::Isa { offset: 4, reason: "bad" }), || panic!("not Unsupported")), Err(ShaderError::Isa { offset: 4, reason: "bad" }));
        assert!(!graphics_recovery_active());
        assert_eq!(recover_unsupported(Err(unsupported()), || {
            assert!(graphics_recovery_active());
            assert!(!std::thread::spawn(graphics_recovery_active).join().unwrap());
            assert_eq!(recover_unsupported::<u8>(Err(unsupported()), || panic!("nested retry")), Err(unsupported()));
            Ok(9)
        }), Ok(9));
        assert!(!graphics_recovery_active());
        assert_eq!(recover_unsupported::<u8>(Err(unsupported()), || Err(ShaderError::Malformed("retry failed"))), Err(unsupported()));
        assert!(!graphics_recovery_active());
        assert!(std::panic::catch_unwind(|| recover_unsupported::<u8>(Err(unsupported()), || panic!("scope unwind"))).is_err());
        assert!(!graphics_recovery_active());
    }

    #[test]
    fn only_wave64_vertex_and_pixel_recovery() {
        for stage in [HwStage::Vs, HwStage::Ps, HwStage::Cs, HwStage::Ms, HwStage::Gs, HwStage::Ls, HwStage::Hs, HwStage::Es] {
            assert!(!recovery_stage(stage, false));
            assert_eq!(recovery_stage(stage, true), matches!(stage, HwStage::Vs | HwStage::Ps));
        }
    }

    #[test]
    fn failed_retry_restores_marks_census_success_publishes_own() {
        let original = (Some("baseline"), vec!["baseline", "also baseline"]);
        let changed = (Some("retry"), vec!["retry"]);
        let before = lower::marks::snapshot_last();
        lower::marks::restore_last(original.clone());
        let failed = recover_unsupported::<u8>(Err(unsupported()), || {
            lower::marks::restore_last(changed.clone());
            Err(ShaderError::Malformed("retry"))
        });
        assert_eq!(failed, Err(unsupported()));
        assert_eq!(lower::marks::snapshot_last(), original);
        let ok = recover_unsupported(Err(unsupported()), || {
            lower::marks::restore_last(changed.clone());
            Ok(11)
        });
        assert_eq!(ok, Ok(11));
        assert_eq!(lower::marks::snapshot_last(), changed);
        lower::marks::restore_last(before);
    }
}

/// `VICTORY_STORE_MARKS=1`: programs that store to buffer views whose every store is one the
/// translator can mark write a mark for each piece of 64 KiB of the host's copy they store to
/// (`lower/marks.rs`), and have a [`USER_MARK_SLOT`] user-data dword. Off by default, read once.
/// Part of the translation: the shader cache keys on it while it is on.
pub fn store_marks() -> bool {
    lower::marks::asked()
}

/// `VICTORY_LOOP_LANE_EXIT` as read (0 off, 1, 2) and the loops that got the exit so far in this process.
pub fn lane_exit() -> (u8, u64) {
    (lower::loop_lane_exit_mode(), lower::LANE_EXIT_APPLIED.load(std::sync::atomic::Ordering::Relaxed))
}

/// Loops left without the hang guard (`VICTORY_COUNTED_LOOPS`) and legacy multiplies left without the zero guard
/// (`VICTORY_SELF_MUL`) by the programs translated in this process so far.
pub fn guards_left_off() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (lower::COUNTED_APPLIED.load(Relaxed), lower::SELF_MUL_APPLIED.load(Relaxed))
}

/// `VICTORY_STORE_MARKS_TYPED=1` (with the switch above): stores through typed buffer views
/// (`buffer_store_format_*`) are marked too, by the element size the host gives
/// ([`USER_MARK_ELEMENT`]); without it a program with one is left unmarked, as before. Off by
/// default, read once; part of the translation (the shader cache keys on it).
pub fn store_marks_typed() -> bool {
    lower::marks::typed_asked()
}

/// Exact opt-in private mark-store coalescing on native Wave32 compute.
/// The shader cache includes this setting only while it is requested.
pub fn store_marks_wave_coalesce() -> bool {
    lower::marks::coalesce_asked()
}

/// Why the program this thread last translated with marks ([`translate`], [`emit_with_marks`]) is
/// not marked, a class name; `None` when it is. Only for the census of what is left unmarked
/// (`VICTORY_STORE_MARKS_CENSUS`, `victory translate`): the translation does not depend on it.
pub fn marks_why() -> Option<&'static str> {
    lower::marks::last_why()
}

/// Every class of store without a mark that program has (`marks_why` is the first of them).
pub fn marks_why_all() -> Vec<&'static str> {
    lower::marks::last_all()
}

/// [`emit`] as [`translate`] makes it with `VICTORY_STORE_MARKS=1` (the offline tools' census of
/// the marks): the result with the marks, and whether every store of the program has one (the
/// program is then marked if it has a [`USER_MARK_SLOT`] user-data dword). Without the switch
/// the plain result and `false`.
pub fn emit_with_marks(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> (Result<HostShader, ShaderError>, bool) {
    if !store_marks() {
        return (emit_with_retries(c, native, p, st, io, res), false);
    }
    lower::marks::with(|| emit_with_retries(c, native, p, st, io, res))
}

fn translate_forms(container: &[u8]) -> Result<HostShader, ShaderError> {
    let first = match translate_plain(container) {
        Err(ShaderError::Unsupported { what, .. }) if what == lower::FIRST_HALF => {
            lower::with_first_half_pairs(|| translate_plain(container))
        }
        Err(ShaderError::Unsupported { what, .. }) if what == lower::MASK_ELSEWHERE => {
            lower::with_mask_ops_on_numbers(|| translate_plain(container))
        }
        other => other,
    };
    if first.is_ok() {
        return first;
    }
    // `VICTORY_SHADER_BFM64=1`: the refusal is `s_bfm_b64`, which was not lowered.
    let bfm = lower::bfm64_allowed();
    if bfm
        && matches!(&first, Err(ShaderError::Unsupported { what, .. }) if *what == "s_bfm_b64")
        && let Ok(again) = lower::with_bfm64(|| translate_plain(container))
    {
        return Ok(again);
    }
    if !crate::native::pieces::heap_pair_retry() {
        return first;
    }
    // (without `s_bfm_b64` lowered first, as an earlier translator had it: what that
    // translated stays as it was)
    let paired = crate::native::pieces::with_heap_pair(|| {
        match translate_plain(container) {
            Err(ShaderError::Unsupported { what, .. }) if bfm && what == "s_bfm_b64" => {
                lower::with_bfm64(|| translate_plain(container))
            }
            other => other,
        }
    });
    match paired {
        Ok(again) => Ok(again),
        Err(_) => first,
    }
}

fn translate_plain(container: &[u8]) -> Result<HostShader, ShaderError> {
    // The rules of the title's facts for this one program (`title_rules`): none for any other.
    title_rules::with(container, || translate_plain_in(container))
}

fn translate_plain_in(container: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    c.native_part().ok_or(ShaderError::Malformed("no DXIL part"))?;
    let mut programs = crate::native::container_programs(container, &c)?;
    // (a geometry program only where there is no other to take: what holds a vertex, pixel,
    // compute or mesh program translates as it did)
    let Some(at) = programs
        .iter()
        .position(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
        .or_else(|| programs.iter().position(|p| p.stage == HwStage::Gs))
    else {
        // Told apart so that a summary of failures can count the containers that hold
        // no program at all (nothing to draw) apart from those whose only programs are
        // of a stage this translator does not handle (a draw that would be dropped).
        let only = |a: HwStage, b: HwStage| programs.iter().all(|p| p.stage == a || p.stage == b);
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: if programs.is_empty() {
                "a container with no shader program"
            } else if only(HwStage::Ls, HwStage::Hs) {
                "a container with only local or hull programs"
            } else if only(HwStage::Es, HwStage::Gs) {
                "a container with only export programs"
            } else {
                "a container without a vertex, pixel, compute or mesh program"
            },
        });
    };
    let native = programs.swap_remove(at);
    // Use precisely the same selected native program as the baseline.
    // Check again on every existing forms/heap-pair attempt, before IR.
    if graphics_recovery_active() && !recovery_stage(native.stage, native.wave64) {
        return Err(ShaderError::Unsupported { offset: 0, what: "graphics recovery requires a Wave64 vertex or pixel program" });
    }
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`], `VICTORY_RT_HOST=1`);
    // with its walks if that form does not translate.
    if let Some(q) = sites::substituted(container, &native, &p) {
        // (with free memo, as the sites' checks ran: the same resource loops are proven; f32 to
        // f16 to nearest, as the program's own mode says ([`lower::with_f16_nearest`]))
        match lower::with_f16_nearest(|| structure::with_free_memo(|| translate_built(&c, &native, &q))) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(sites::hash(container), &format!("translated with its walks: {e}")),
        }
    }
    if native.stage == HwStage::Ms && mesh_compute::listed(sites::hash(container)) {
        // The plain translation says whether the form and the rule take the program: one they leave is translated once.
        let (shader, taken) = mesh_compute::with_form(mesh_compute::Form::Ask, || translate_built(&c, &native, &p));
        let shader = shader?;
        if taken.is_none() {
            return Ok(shader);
        }
        return Ok(mesh_forms(shader, |form| mesh_compute::with_form(form, || translate_built(&c, &native, &p))));
    }
    translate_built(&c, &native, &p)
}

/// `plain` with the forms of `VICTORY_MESH_COMPUTE`, where the program takes them.
fn mesh_forms(
    plain: HostShader,
    translate: impl Fn(mesh_compute::Form) -> (Result<HostShader, ShaderError>, Option<bool>),
) -> HostShader {
    let (Ok(mut mesh), Some(_)) = translate(mesh_compute::Form::Mesh) else { return plain };
    let (Ok(compute), Some(takes_textures)) = translate(mesh_compute::Form::Compute) else { return plain };
    mesh.mesh_compute = Some(MeshCompute { code: compute.dxil, plain: plain.dxil, takes_textures });
    mesh
}

/// The stages of [`translate`] on the program built.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Runs `f` as on a host whose widest wave has `lanes` lanes, on this
/// thread only (tests outside this module that translate for both kinds of
/// host).
#[cfg(test)]
pub(crate) fn with_test_host_wave<R>(lanes: u32, f: impl FnOnce() -> R) -> R {
    let was = lower::TEST_HOST_WAVE.replace(Some(lanes));
    let r = f();
    lower::TEST_HOST_WAVE.set(was);
    r
}

/// [`emit`] with the same second tries as [`translate`] (first halves of
/// interpolations as pairs, mask operations on numbers), for tools that
/// run the stages themselves.
pub fn emit_with_retries(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    match emit(c, native, p, st, io, res) {
        Err(ShaderError::Unsupported { what, .. }) if what == lower::FIRST_HALF => {
            lower::with_first_half_pairs(|| emit(c, native, p, st, io, res))
        }
        Err(ShaderError::Unsupported { what, .. }) if what == lower::MASK_ELSEWHERE => {
            lower::with_mask_ops_on_numbers(|| emit(c, native, p, st, io, res))
        }
        other => other,
    }
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let first = emit_masks(c, native, p, st, io, res);
    // `VICTORY_SHADER_MASK_SELECT=1` tracks `s_cselect -1, 0` as a mask; 682 stock pixel
    // programs that translate with the select untracked were refused for it (host wave 32,
    // `translate --list`). A refused program is taken again with the select untracked, as
    // without the switch, so the switch only adds translations.
    if first.is_ok() || !structure::mask_select_on() {
        return first;
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            structure::NO_MASK_SELECT.set(false);
        }
    }
    structure::NO_MASK_SELECT.set(true);
    let _restore = Restore;
    let again = (|| {
        let st = structure::structure(p)?;
        let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
        emit_masks(c, native, p, &st, io, &res)
    })();
    if again.is_err() { first } else { again }
}

fn emit_masks(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let exact = emit_forms(c, native, p, st, io, res);
    // `VICTORY_SCC_WAVE=1`: a branch on a mask operation's SCC is the wave's
    // ([`structure::Structured::wave_scc`]) and needs every lane where it stands. A program
    // none of whose forms gives it that is taken with those branches split per lane, as
    // without the switch: inexact where an arm runs lanes whose own bit went the other way,
    // but drawn. Dropped, its dispatch leaves what it writes unwritten (a title read that
    // back as a pointer, in DoubleGhosty's run). `VICTORY_LANE_SPLIT=exact` refuses such a
    // program instead. Without the switch `wave_scc` is empty and this does nothing.
    // (Any refusal, not only DoubleGhosty's "a wave-wide branch where not every lane runs": with
    // the switch on, 65 programs of the stock set that translate without it were refused for
    // other reasons by the wave-wide form (`translate --list`, host wave 32). The split form is
    // the program as without the switch, so the switch then only adds translations.)
    let refused_wide = matches!(&exact, Err(ShaderError::Unsupported { .. }));
    // This is an exact, read-only pixel complement partition, not the
    // general inexact lane-split fallback below. The sole vote is certified.
    static COMPLEMENT: crate::asked::Memo<bool> = crate::asked::Memo::new();
    if matches!(&exact, Err(ShaderError::Unsupported { what, .. })
        if *what == "a wave-wide branch where not every lane runs")
        && (graphics_recovery_active()
            || *COMPLEMENT.get(|| crate::asked::is_one("VICTORY_COMPLEMENT_PS_SCC")))
        && lower::complement_ps_scc(p, native, st, res).is_some()
    {
        let certified = structure::with_per_lane(|| -> Result<Option<HostShader>, ShaderError> {
            let split = structure::structure(p)?;
            let tracked = resource::track(p, &native.layout, native.stage, Some(&split))?;
            if !split.wave_scc.is_empty() || !split.wide.is_empty() || !split.load_skips.is_empty()
                || tracked.scalar != res.scalar || tracked.descriptors != res.descriptors
            { return Ok(None); }
            emit_forms(c, native, p, &split, io, &tracked).map(Some)
        });
        if let Ok(Some(shader)) = certified { return Ok(shader); }
    }
    // Two mask-fill arms with a fixed read-only image test and exact
    // reconvergence before WQM. This is not the general split fallback.
    static MASK_FILL: crate::asked::Memo<bool> = crate::asked::Memo::new();
    if matches!(&exact, Err(ShaderError::Unsupported { what, .. })
        if *what == "a wave-wide branch where not every lane runs")
        && (graphics_recovery_active()
            || *MASK_FILL.get(|| crate::asked::is_one("VICTORY_MASK_FILL_SCC")))
        && let Some(branches) = lower::mask_fill_scc(p,native,st,res)
    {
        let certified = structure::with_exact_scc_split(branches, || -> Result<Option<HostShader>, ShaderError> {
            let split = structure::structure(p)?;
            let tracked = resource::track(p, &native.layout, native.stage, Some(&split))?;
            if !split.wave_scc.is_empty() || !split.wide.is_empty() || !split.load_skips.is_empty()
                || &tracked != res { return Ok(None); }
            emit_forms(c,native,p,&split,io,&tracked).map(Some)
        });
        if let Ok(Some(shader)) = certified { return Ok(shader); }
    }
    if !refused_wide || st.wave_scc.is_empty() || graphics_recovery_active()
        || crate::asked::var_os("VICTORY_LANE_SPLIT").is_some_and(|v| v == "exact") {
        return exact;
    }
    let again = structure::with_per_lane(|| {
        let st = structure::structure(p)?;
        let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
        emit_forms(c, native, p, &st, io, &res)
    });
    if crate::asked::diag_set("VICTORY_WAVE_WHY") {
        match &again {
            Ok(_) => eprintln!("WAVE64-RETRY branches on a mask's SCC split per lane (inexact): translated"),
            Err(e) => eprintln!("WAVE64-RETRY branches on a mask's SCC split per lane: {e}"),
        }
    }
    // the exact form's refusal says more than the inexact one's
    if again.is_err() { exact } else { again }
}

const NO_WAVE32_LOWERING: &str = "no wave32 lowering for this wave64 program";

/// Refusal-only paired recovery. Keep the established translation for every
/// successful shader and preserve the original diagnostic if the paired
/// lowering cannot prove a 32-lane form. Do not turn an unrelated refusal
/// (descriptor, ISA, etc.) into a paired attempt.
fn retry_paired_refusal<T>(
    enabled: bool,
    plain: Result<T, ShaderError>,
    retry: impl FnOnce() -> Result<T, ShaderError>,
) -> Result<T, ShaderError> {
    if enabled && matches!(&plain, Err(ShaderError::Unsupported { offset: 0, what }) if *what == NO_WAVE32_LOWERING) {
        retry().or(plain)
    } else {
        plain
    }
}

/// Off by default. Unlike PAIRED_LANES, this never replaces a successful
/// ordinary shader, and cannot enable independent/approximate half-waves.
fn paired_refusal() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_PAIRED_REFUSAL"))
}

#[cfg(test)]
mod paired_refusal_tests {
    use super::*;

    fn wave_refusal() -> ShaderError {
        ShaderError::Unsupported { offset: 0, what: NO_WAVE32_LOWERING }
    }

    #[test]
    fn paired_refusal_preserves_success_disabled_and_unrelated_errors() {
        assert_eq!(retry_paired_refusal(true, Ok(7), || panic!("successful plain shader")), Ok(7));
        assert_eq!(retry_paired_refusal(false, Err::<u32, _>(wave_refusal()), || panic!("disabled")), Err(wave_refusal()));
        for error in [
            ShaderError::NotDxbc,
            ShaderError::Unsupported { offset: 0, what: "opaque lane mask" },
            ShaderError::Unsupported { offset: 4, what: NO_WAVE32_LOWERING },
        ] {
            let expected = format!("{error}");
            let got = retry_paired_refusal(true, Err::<u32, _>(error), || panic!("unrelated refusal"));
            assert_eq!(got.unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn paired_refusal_selects_only_a_successful_retry_and_keeps_first_error() {
        assert_eq!(retry_paired_refusal(true, Err(wave_refusal()), || Ok(32)), Ok(32));
        assert_eq!(
            retry_paired_refusal(true, Err::<u32, _>(wave_refusal()), || Err(ShaderError::Malformed("paired"))),
            Err(wave_refusal()),
        );
    }
}

/// The program's translation, and with `VICTORY_PAIRED_LANES` the paired form for a console
/// wave64 compute program on a 32-lane host where that form has fewer group barriers than the
/// exact forms of [`emit_in_forms_plain`] (or they give none). Independent host waves are a
/// fallback after both exact routes fail.
fn emit_in_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let host_pair = native.stage == HwStage::Cs && native.wave64 && lower::host_max_wave() == 32;
    // (the switch is asked only of a program it can change: it is part of the key of those that ask)
    let can_pair = host_pair && paired_lanes();
    let plain = emit_in_forms_plain(c, native, p, st, io, res, !can_pair);
    if !can_pair {
        // Never admit the new fallback from the separate inexact SCC split.
        // emit_paired rebuilds structure and resource tracking and accepts
        // only paired_form's explicit HOST_HALF result, with the existing
        // barrier, divergence and memory-effect checks.
        let chosen = retry_paired_refusal(host_pair && paired_refusal() && !structure::per_lane(), plain, || {
            let result = emit_paired(c, native, p);
            if crate::asked::diag_set("VICTORY_WAVE_WHY") {
                match &result {
                    Ok(shader) => wave_why!("PAIRED refusal recovery: translated, {} group barriers", barriers_of(&shader.dxil).unwrap_or(0)),
                    Err(e) => wave_why!("PAIRED refusal recovery: {e}"),
                }
            }
            result
        });
        return if host_pair { paired_for_repeats(c, native, p, chosen) } else { chosen };
    }
    let why = crate::asked::diag_set("VICTORY_WAVE_WHY");
    let console = p.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.name() == "s_barrier").count() as u32;
    let have = match &plain {
        Ok(shader) => match barriers_of(&shader.dxil) {
            Some(n) if n.saturating_sub(console) > PAIRED_EXTRA_BARRIERS => Some(n),
            // (few barriers, or not known: the translation stays)
            other => {
                if why {
                    wave_why!("PAIRED lanes: not tried, {other:?} group barriers (console program: {console})");
                }
                return plain;
            }
        },
        Err(_) => None,
    };
    let paired = emit_paired(c, native, p);
    match (&paired, have) {
        (Ok(shader), Some(n)) => {
            let now = barriers_of(&shader.dxil).unwrap_or(u32::MAX);
            if why {
                wave_why!("PAIRED lanes: {now} group barriers against {n} of the other form (console program: {console})");
            }
            if now < n { paired } else { plain }
        }
        (Ok(shader), None) => {
            if why {
                wave_why!("PAIRED lanes: translated, {} group barriers (console program: {console})", barriers_of(&shader.dxil).unwrap_or(0));
            }
            paired
        }
        (Err(e), _) => {
            if why {
                wave_why!("PAIRED lanes: {e}");
            }
            if plain.is_err()
                && crate::asked::not_zero("VICTORY_WAVE_LOCAL")
            {
                if why {
                    wave_why!("PAIRED lanes: exact forms failed; trying local fallback");
                }
                emit_in_forms_plain(c, native, p, st, io, res, true)
            } else {
                plain
            }
        }
    }
}

/// The program as the paired form takes it, in the first of its forms the pass accepts: as it is,
/// then without its early-outs, without its skips, and without the skips its scalars follow
/// ([`ir::without_early_outs`], [`ir::without_skips`]). The branches around code no lane is left
/// for are what the paired form cannot make where lanes differ; without them the code is made of
/// instructions each guarded by its lanes, which the pass makes bank by bank.
fn emit_paired(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    let why = crate::asked::diag_set("VICTORY_WAVE_WHY");
    let first = paired_form(c, native, p);
    if first.is_ok() {
        return first;
    }
    let others: [(&str, Option<ir::Program>); 3] = [
        ("without early-outs", ir::without_early_outs(p)),
        ("without skips", ir::without_skips(p, false)),
        ("without skips, scalars followed", ir::without_skips(p, true)),
    ];
    for (name, form) in others {
        let Some(form) = form else { continue };
        let again = if name == "without early-outs" && early_exits() {
            // The early-outs the form left out are put back as one wave-wide exit each (`lower::with_early_exits`).
            lower::with_early_exits(&ir::early_out_blocks(p), || paired_form(c, native, &form))
        } else {
            paired_form(c, native, &form)
        };
        if why {
            match &again {
                Ok(_) => wave_why!("PAIRED lanes: {name}: translated"),
                Err(e) => wave_why!("PAIRED lanes: {name}: {e}"),
            }
        }
        if again.is_ok() {
            return again;
        }
    }
    first
}

/// `VICTORY_PAIRED_EARLY_EXIT=0` (on by default, read once): the paired form of a program whose
/// early-outs it can only make by leaving them out ([`ir::without_early_outs`]) keeps each as
/// one wave-wide exit, as the console takes it (when no lane of the console wave is left),
/// where it can say exactly where that is. Without it a wave with no lane to run walks the
/// whole program with EXEC clear: a program over a screen where a few tiles have work cost most
/// of its time in the tiles with none. Part of the translation: `victory-gpu`'s shader cache
/// keys on the switch while it is off.
pub fn early_exits() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_PAIRED_EARLY_EXIT"))
}

fn paired_form(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Branches taken wave-wide ([`structure::structure_wide`]) where the pass cannot make a lane
    // branch: a host wave operation over both halves needs no barrier, so those cost nothing.
    // Those around the blocks it named, and the branch itself when it has no join.
    let mut wide = std::collections::HashSet::new();
    loop {
        let st = structure::structure_wide(p, &wide)?;
        let io = io::raise(p, native)?;
        let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
        lower::take_needs();
        lower::take_paired_blame();
        let made = lower::with_paired(|| emit_program(c, native, p, &st, &io, &res));
        let needs = lower::take_needs();
        let heads = lower::take_paired_blame();
        let e = match made {
            Ok((shader, Some(HOST_HALF))) => return Ok(shader),
            Ok(_) => ShaderError::Unsupported { offset: 0, what: "the paired form did not make 32-lane waves" },
            Err(e) => e,
        };
        let mut more = lower::with_paired(|| lower::branches_around_each(&st, &needs));
        more.extend(heads.into_iter().filter(|&b| st.wave_any.get(b).copied().flatten().is_some()));
        more.retain(|b| !wide.contains(b));
        more.sort_unstable();
        more.dedup();
        if more.is_empty() {
            return Err(e);
        }
        wide.extend(more);
    }
}

/// The wave size of a host lane of the paired form.
const HOST_HALF: u32 = 32;

fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    if res.proven.is_empty() {
        return emit_in_forms(c, native, p, st, io, res);
    }
    resource::with_proven(&res.proven, || emit_in_forms(c, native, p, st, io, res))
}

/// `VICTORY_WAVE_DEEP_REUSE=1`: keep the deep skip form (including refusal)
/// for the last-resort retry of this same lowering. Off until corpus A/B.
fn deep_reuse() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_WAVE_DEEP_REUSE"))
}

fn deep_form<T>(cache: &mut Option<Option<T>>, make: impl FnOnce() -> Option<T>) -> &Option<T> {
    cache.get_or_insert_with(make)
}

fn emit_in_forms_plain(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    allow_local: bool,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    let mut original = emit_program(c, native, p, st, io, res);
    if let Ok((shader, wave)) = &mut original
        && load_skips::selected(c, native)
        && let Some(replacement) = load_skips::replacement(c, native, p, st, io, res, shader, *wave)
    {
        *shader = replacement;
    }
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    if stuck && native.stage == HwStage::Cs && native.wave64 && lower::host_max_wave() == 32 {
        let why = crate::asked::diag_set("VICTORY_WAVE_WHY");
        let report = |what: &str, r: &Result<(HostShader, Option<u32>), ShaderError>| {
            if why {
                match r {
                    Ok((_, wave)) => wave_why!("WAVE64-RETRY {what}: wave {wave:?}"),
                    Err(e) => wave_why!("WAVE64-RETRY {what}: {e}"),
                }
            }
        };
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs.
        let local_on = allow_local && crate::asked::not_zero("VICTORY_WAVE_LOCAL");
        // Where the wave operations are the allocation idiom
        // ([`lower::wave_local`]) that is exact. Other programs are taken
        // the same way last of all, each half-wave giving its own results
        // (approximate: a tile-wide result becomes two half-tile ones);
        // `VICTORY_WAVE_LOCAL=idiom` refuses those instead.
        let strict = crate::asked::var_os("VICTORY_WAVE_LOCAL").is_some_and(|v| v == "idiom");
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err((offset, what)) => {
                if why {
                    wave_why!("WAVE64-RETRY local waves: not the allocation idiom at {offset:#x}: {what}");
                }
                false
            }
        };
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let form = |label: &str, p: Option<ir::Program>| {
            let Some(p) = p else {
                if why {
                    wave_why!("WAVE64-FORM {label}: ir returned None");
                }
                return None;
            };
            let st = match structure::structure(&p) {
                Ok(st) => st,
                Err(e) => {
                    if why {
                        wave_why!("WAVE64-FORM {label}: structure failed: {e}");
                    }
                    return None;
                }
            };
            let io = match io::raise(&p, native) {
                Ok(io) => io,
                Err(e) => {
                    if why {
                        wave_why!("WAVE64-FORM {label}: io::raise failed: {e}");
                    }
                    return None;
                }
            };
            let res = match resource::track(&p, &native.layout, native.stage, Some(&st)) {
                Ok(res) => res,
                Err(e) => {
                    if why {
                        wave_why!("WAVE64-FORM {label}: resource::track failed: {e}");
                    }
                    return None;
                }
            };
            Some((p, st, io, res))
        };
        let forms = [
            ("without early-outs", form("without early-outs", ir::without_early_outs(p))),
            ("without skips", form("without skips", ir::without_skips(p, false))),
        ];
        for (name, f) in &forms {
            if let Some((p, st, io, res)) = f {
                let again = emit_program(c, native, p, st, io, res);
                report(name, &again);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        // Off unless asked for (`VICTORY_WAVE_WIDE=1`), for a console wave run as two host
        // waves: this form puts group barriers inside branches and loops, and runs 121-124
        // lost the card in a submission of two programs that had just moved to it
        // (two light atlas programs of the particle effects). The 32-lane programs' form below, which
        // has no barrier, stays on.
        let wide_option = crate::asked::var_os("VICTORY_WAVE_WIDE");
        // These kernels use one logical wave per group and have validated wave32 PSOs on RTX:
        // the two archived scene kernels, the water volumetrics programs, which no other form
        // translates (without them their draws were dropped on a 32-lane host), and the heap
        // defragmentation of the triangle clip, whose groups of 128 hold two console waves that
        // walk the heap each its own way: their host waves meet per console wave ([`widen`]).
        // Explicit policy wins (`VICTORY_WAVE_WIDE=0` leaves the water ones untranslated again).
        // (The triangle clip's collection program, groups of 1024, does not fit that way: its own
        // LDS is the host group's whole 32 KiB.) All of them are listed in [`wide_kernels`].
        let scene_kernel = wide_kernel(c, native);
        // So is a program whose walks are host queries: the forms tried after this one give each
        // half-wave its own reductions, or split a branch on a mask's SCC per lane.
        let queried = p.blocks.iter().flat_map(|b| &b.insts).any(|i| sites::Synthetic::of(&i.machine).is_some());
        let wide_on = wide_option.as_ref().map_or(scene_kernel || queried, |v| v == "1");
        // A single guest wave can iterate an active-lane loop until both host
        // halves have finished. The precise latch and convergence conditions
        // for the driver compute route are checked by widen().
        let driver_loop = wide_option.is_none()
            && c.part(FourCC::DXIL).is_none()
            && c.part(FourCC::ACCC).is_some()
            && matches!(&original, Err(ShaderError::Unsupported { what, .. })
                if *what == lower::DIVERGENT_MASK_EXCHANGE);
        // Keep it only for a possible second attempt; tracing retains the
        // original preparation and its diagnostics on both attempts.
        let reuse_deep = deep_reuse() && !why && wide_last().is_some() && !wide_on;
        let mut deep_cache = None;
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                // (`VICTORY_WAVE_DEEP_SKIPS=0` and `VICTORY_WAVE_WIDE=0` turn the two off.)
                let deep_on = crate::asked::not_zero("VICTORY_WAVE_DEEP_SKIPS");
                let mut temporary = None;
                let deep = deep_form(if reuse_deep { &mut deep_cache } else { &mut temporary }, || {
                    if deep_on { form("without skips, scalars followed", ir::without_skips(p, true)) } else { None }
                });
                if let Some((p, st, io, res)) = deep {
                    let again = emit_program(c, native, p, st, io, res);
                    report("without skips, scalars followed", &again);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                // Still stopped where not every lane runs: the per-lane branches around
                // those places taken as the console takes them, by the whole wave at once
                // ([`widen`]), at two group barriers per such branch.
                if wide_on || driver_loop {
                    // (a program with host queries is widened as written: without its skips
                    // every wave runs every region with EXEC clear, 1.6 times the card time
                    // of the screen-probe traces in the proof harness)
                    let bases = [
                        queried.then_some(p),
                        deep.as_ref().map(|f| &f.0),
                        forms[1].1.as_ref().map(|f| &f.0),
                        forms[0].1.as_ref().map(|f| &f.0),
                        Some(p),
                    ];
                    if let Some(base) = bases.into_iter().flatten().next() {
                        let again = widen(c, native, base, why, driver_loop, wide_on);
                        report("wave-wide branches", &again);
                        if done(&again) {
                            return again.map(|(shader, _)| shader);
                        }
                    }
                }
                if strict {
                    break;
                }
            }
            if !local_on || exact_only {
                continue;
            }
            for (name, f) in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    report(&format!("local waves ({}), {name}", if exact { "idiom" } else { "APPROXIMATE" }), &local);
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                report(if exact { "local waves (idiom)" } else { "local waves (APPROXIMATE)" }, &local);
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
        }
        if local_on && !exact_only {
            // Last: every mask and lane read per host wave.
            if !strict {
                for (name, f) in &forms {
                    if let Some((p, st, io, res)) = f {
                        let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                        report(&format!("local waves (APPROXIMATE, any mask), {name}"), &local);
                        if done(&local) {
                            return local.map(|(shader, _)| shader);
                        }
                    }
                }
                let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                report("local waves (APPROXIMATE, any mask)", &local);
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
        }
        // Last resort (`VICTORY_WAVE_WIDE_LAST`): nothing above gave this program a lowering, so
        // its draws would be dropped. The wave-wide form is tried then, and only then, so that no
        // program another form translates moves to it (as `VICTORY_WAVE_WIDE=1` would move it).
        if let Some(groups) = wide_last()
            && !wide_on
        {
            let deep_on = crate::asked::not_zero("VICTORY_WAVE_DEEP_SKIPS");
            let mut temporary = None;
            let deep = deep_form(if reuse_deep { &mut deep_cache } else { &mut temporary }, || {
                if deep_on { form("without skips, scalars followed", ir::without_skips(p, true)) } else { None }
            });
            let bases = [
                deep.as_ref().map(|f| &f.0),
                forms[1].1.as_ref().map(|f| &f.0),
                forms[0].1.as_ref().map(|f| &f.0),
                Some(p),
            ];
            if let Some(base) = bases.into_iter().flatten().next() {
                let again = widen(c, native, base, why, false, groups);
                report("wave-wide branches (last resort)", &again);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs): right once the wave takes that skip together ([`widen`]; the
    // lowering has named the skipped blocks).
    let original = match original {
        Err(ShaderError::Unsupported { what, .. })
            if native.stage == HwStage::Cs
                && what == lower::LANE_MASK
                && crate::asked::not_zero("VICTORY_WAVE_WIDE") =>
        {
            let again = widen(c, native, p, crate::asked::diag_set("VICTORY_WAVE_WHY"), false, false);
            match again {
                Ok(_) => again,
                Err(_) => emit_program(c, native, p, st, io, res),
            }
        }
        other => other,
    };
    let supported = |(shader, wave): (HostShader, Option<u32>)| {
        if wave == Some(64) && lower::host_max_wave() == 32 {
            Err(ShaderError::Unsupported {
                offset: 0,
                what: NO_WAVE32_LOWERING,
            })
        } else {
            Ok(shader)
        }
    };
    let original = original.and_then(supported);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return original;
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return original;
    }
    let p = ir::thread_edges(p, &edges)?;
    let st = structure::structure(&p)?;
    let io = io::raise(&p, native)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    emit_program(c, native, &p, &st, &io, &res).and_then(supported)
}

/// Whether `c` is one of the console wave64 compute programs that only a wave-wide lowering
/// ([`widen`]) gives a 32-lane host, in a thread group of the size listed for it: the
/// `emit.wide_kernels` list of the title's facts ([`victory_core::title`]), `digest:threads`
/// (hex); none without them, and then no program takes this form.
///
/// Most dispatch little: a group per particle emitter, per decal trail, or a single group that
/// walks one table, so their group barriers (27-400 in the emitted code, most in loops) are
/// paid by a few groups of 64 threads (inferred from the code, not measured in the game). The
/// last seven translate here and are left out of the run by default, where a switch runs them
/// (`victory-gpu`, `pipeline/make.rs`, `VICTORY_WIDE_HEAVY=1`): a heap defragmentation (the same
/// kind took 5.7-11.9 ms of the card a frame), the hair shadow masks and the water volumetrics
/// (a group per 8x8 tile of the screen), and two decal programs in groups of 512, whose eight
/// console waves meet by spinning.
fn wide_kernel(c: &Container, native: &NativeProgram) -> bool {
    let crate::native::StageIo::Cs(cs) = native.io else { return false };
    let threads = cs.threads.iter().product::<u32>();
    crate::asked::by_digest("emit.wide_kernels", &c.digest)
        .into_iter()
        .any(|entry| entry.split_once(':').and_then(|(_, n)| n.parse::<u32>().ok()) == Some(threads))
}

/// `VICTORY_IDLE_LDS_READS=1`: redirect inactive lanes' LDS reads only in
/// the programs named by the external `emit.idle_lds_reads` digest list.
/// Off by default; the switch is asked only of a program the list names.
fn idle_lds_kernel(digest: &[u8; 16]) -> bool {
    !crate::asked::by_digest("emit.idle_lds_reads", digest).is_empty()
        && crate::asked::is_one("VICTORY_IDLE_LDS_READS")
}

/// The restoration gate only names exact containers with both the selected
/// LDS initialization sites and inactive-read protection enabled.
pub fn water_restore_selected(bytes: &[u8]) -> bool {
    let Ok(c) = Container::parse(bytes) else { return false };
    idle_lds_kernel(&c.digest) && !lower::water_init_sites(&c.digest).is_empty()
}

/// Whether the program this thread is translating takes the sun tile code rules (`title_rules`).
pub(crate) fn sun_tile_pack_now() -> bool {
    title_rules::current().sun_tile_pack
}

/// What the translation takes from the title's facts, as one string: for what has to be done
/// again when they change (`victory-gpu`'s preload marker). The cache of translations does not
/// use it: it asks per program ([`crate::asked`]).
pub fn title_key() -> String {
    let mut key = crate::asked::list("emit.wide_kernels").join(",");
    key.push_str(&crate::patch::key());
    for (switch, list) in [
        ("VICTORY_IDLE_LDS_READS", "emit.idle_lds_reads"),
        ("VICTORY_WATER_INIT", "emit.water_init"),
        ("VICTORY_EXEC_LOAD_SKIPS", "emit.exec_load_skips"),
    ] {
        if crate::asked::is_one(switch) {
            key.push(';');
            key.push_str(list);
            key.push('=');
            key.push_str(&crate::asked::list(list).join(";"));
        }
    }
    key
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Where a thread group is several console
/// waves, those decide differently and a group barrier inside such a branch would wait for
/// threads that never come: the host waves of each console wave meet on their own there
/// ([`lower::with_pair_meetings`]; whole console waves only), when `groups` allows it.
fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    why: bool,
    active_loop_only: bool,
    groups: bool,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && lower::host_max_wave() == 32) => {}
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        crate::native::StageIo::Cs(cs) if groups && cs.threads.iter().product::<u32>() % 64 == 0 => {}
        crate::native::StageIo::Cs(cs) => {
            if why {
                wave_why!("WAVE64-WIDE not tried: thread groups of {:?}", cs.threads);
            }
            return Err(NOT);
        }
        _ => return Err(NOT),
    }
    // (several console waves to a group, each two host waves)
    let pairs = native.wave64
        && lower::host_max_wave() == 32
        && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() > 64);
    // (a ray query's loop keeps its branches per lane: each lane there is at its own candidate,
    // and the host waves cannot meet)
    let queries = sites::bodies::query_loops(p);
    let mut wide = std::collections::HashSet::new();
    loop {
        let st = structure::structure_wide(p, &wide)?;
        let io = io::raise(p, native)?;
        let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
        lower::take_needs();
        let r = if pairs {
            lower::with_pair_meetings(|| emit_program(c, native, p, &st, &io, &res))
        } else {
            emit_program(c, native, p, &st, &io, &res)
        };
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            if why {
                let order = ir::reverse_postorder(&p.blocks);
                let mut rpo = vec![0usize; p.blocks.len()];
                for (i, &b) in order.iter().enumerate() {
                    rpo[b] = i;
                }
                let mut sorted: Vec<usize> = wide.iter().copied().collect();
                sorted.sort_unstable();
                let desc: Vec<String> = sorted
                    .iter()
                    .map(|&b| {
                        let back = matches!(p.blocks[b].exit, ir::Exit::Branch { taken, not_taken } if rpo[taken] <= rpo[b] || rpo[not_taken] <= rpo[b]);
                        let nm = p.blocks[b].insts.last().map_or("?", |i| i.name());
                        format!("B{b}({nm}{})", if back { ",BACK" } else { "" })
                    })
                    .collect();
                wave_why!("WAVE64-WIDE {} branches taken wave-wide: [{}]", wide.len(), desc.join(", "));
            }
            return r;
        }
        let around = || lower::branches_around(&st, &needs);
        let more: Vec<usize> = if pairs { lower::with_pair_meetings(around) } else { around() }
            .unwrap_or_default()
            .into_iter()
            .filter(|&b| !wide.contains(&b) && !queries.holds(b))
            .collect();
        if more.is_empty() {
            if why {
                wave_why!("WAVE64-WIDE stopped with {} branches wave-wide: a branch around it cannot be", wide.len());
            }
            return r;
        }
        if active_loop_only {
            // Only a single backward branch on the SCC just set by
            // s_andn2_wrexec_b64. This instruction restricts EXEC to the
            // unfinished lanes. The guest repeats the loop if *either*
            // half still has work, while individual vector writes retain
            // their EXEC predicates.
            let [latch] = more.as_slice() else {
                return r;
            };
            let block = &p.blocks[*latch];
            let [.., update, branch] = block.insts.as_slice() else {
                return r;
            };
            if !wide.is_empty()
                || update.name() != "s_andn2_wrexec_b64"
                || branch.name() != "s_cbranch_scc1"
                || !matches!(
                    block.exit,
                    ir::Exit::Branch { taken, not_taken } if taken <= *latch && not_taken > *latch
                )
            {
                return r;
            }
        }
        wide.extend(more);
    }
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    if native.stage == HwStage::Vs && crate::pieces::packed_fetch() {
        for e in crate::pieces::packed_vertex_elements(c)? {
            let expected = container::SigElement {
                name: e.name.to_owned(), index: e.index, kind: 0, comp: 5, interp: 0,
                row: Some(e.row as u32), col: 0, cols: 4, usage: 0, half: false, norm: 0,
            };
            let mut same = inputs.iter().filter(|r| {
                r.row == expected.row || (r.index == e.index && r.name.eq_ignore_ascii_case(e.name))
            });
            match (same.next(), same.next()) {
                (None, None) => inputs.push(expected),
                (Some(r), None) if *r == expected => {},
                _ => return Err(ShaderError::Malformed("a packed vertex signature disagrees with its layout")),
            }
        }
    }
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as DXC declares it by default; pixel inputs that are
    // read get the mode their barycentrics say.
    let interpolation = |e: &mut container::SigElement| {
        e.interp = match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
    };
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    interpolated.iter_mut().for_each(interpolation);
    // A geometry program's inputs carry the modes of the vertex outputs they link to
    // (`rect.rs` does the same for its stage).
    if native.stage == HwStage::Gs {
        inputs.iter_mut().for_each(interpolation);
    }
    // (DexNom/VIctory 5f4c3df4.)
    if native.stage == HwStage::Vs
        && let Some(psv) = c.part(FourCC::PSV0)
    {
        vertex_output_interpolation(psv.data, &mut outputs)?;
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            e.interp = 5;
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    // (as `lower` decides it, counted for a program that translates)
    let early = match &native.io {
        crate::native::StageIo::Ps { db_shader_control, .. } => {
            early_depth_of(*db_shader_control, &outputs, early_depth())
        }
        _ => EarlyDepth::NotAsked,
    };
    let idle_lds = native.stage == HwStage::Cs && idle_lds_kernel(&c.digest);
    let init = if native.stage == HwStage::Cs && native.wave64 && lower::host_max_wave() == 32 {
        lower::water_init_sites(&c.digest)
    } else {
        &[]
    };
    let l = lower::with_water_init(init, || {
        lower::with_idle_lds_reads(idle_lds, || {
            lower::lower(&lower::Parts {
                native,
                p,
                st,
                io,
                res,
                inputs,
                outputs,
                prims,
                mesh_stride,
            })
        })
    })?;
    let counted = match early {
        EarlyDepth::NotAsked => None,
        EarlyDepth::Given => Some(0),
        EarlyDepth::Off => Some(1),
        EarlyDepth::Exports => Some(2),
        EarlyDepth::GivenForMemory => Some(3),
    };
    if let Some(n) = counted {
        EARLY_DEPTH_COUNTS[n].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    s.filter |= 0x80;
                }
                s
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        heap_structures: l.heap_structures,
        table_cbvs: l.table_cbvs,
        root_indexed_views: res.root_indexed_views.clone(),
        table_reads: resource::table_reads(p, &native.layout, res),
        writes_buffers: l.writes_buffers,
        stores_textures: l.stores_textures,
        mesh_compute: None,
    };
    Ok((shader, wave_size))
}

/// The title's vertex output interpolation lives in PSV0. A float packed
/// beside an integer can be explicitly constant, as can a float on its own.
/// OSG1 supplies the physical rows and columns used to match both tables.
fn vertex_output_interpolation(
    mut data: &[u8],
    outputs: &mut [container::SigElement],
) -> Result<(), ShaderError> {
    const TRUNCATED: ShaderError =
        ShaderError::Malformed("truncated vertex pipeline validation data");
    fn take<'a>(data: &mut &'a [u8], len: usize) -> Result<&'a [u8], ShaderError> {
        let (head, tail) = data.split_at_checked(len).ok_or(TRUNCATED)?;
        *data = tail;
        Ok(head)
    }
    fn size(data: &mut &[u8]) -> Result<usize, ShaderError> {
        Ok(u32::from_le_bytes(take(data, 4)?.try_into().unwrap()) as usize)
    }
    let info_size = size(&mut data)?;
    let info = take(&mut data, info_size)?;
    // PSVRuntimeInfo0 has no signature. PSVRuntimeInfo1 and later share
    // these stage and signature count fields.
    if info.len() < 36 || info[24] != 1 || info[29] == 0 {
        return Ok(());
    }
    let resources = size(&mut data)?;
    if resources != 0 {
        let stride = size(&mut data)?;
        take(&mut data, resources.checked_mul(stride).ok_or(TRUNCATED)?)?;
    }
    let strings = size(&mut data)?;
    take(&mut data, strings)?;
    let indices = size(&mut data)?;
    take(&mut data, indices.checked_mul(4).ok_or(TRUNCATED)?)?;
    let stride = size(&mut data)?;
    if stride < 16 {
        return Err(TRUNCATED);
    }
    let count = usize::from(info[28]) + usize::from(info[29]);
    let elements = take(&mut data, count.checked_mul(stride).ok_or(TRUNCATED)?)?;
    for record in elements.chunks_exact(stride).skip(usize::from(info[28])) {
        let packed = record[10];
        if packed & 0x40 == 0 {
            continue;
        }
        if record[13] > 7 {
            return Err(ShaderError::Malformed("invalid vertex output interpolation"));
        }
        let first = u32::from(record[9]);
        let rows = first..first + u32::from(record[8]);
        for output in outputs.iter_mut().filter(|e| {
            e.row.is_some_and(|r| rows.contains(&r))
                && e.col == ((packed >> 4) & 3)
                && e.cols == (packed & 15)
                && e.kind == record[11]
        }) {
            output.interp = record[13];
        }
    }
    Ok(())
}

/// Verify that the final translated signature agrees with every packed element
/// before either the runtime or the offline checker remaps its IA layout.
pub fn verify_packed_vertex_signature(c: &Container, dxil: &[u8]) -> Result<(), ShaderError> {
    let packed = crate::pieces::packed_vertex_elements(c)?;
    if packed.is_empty() { return Ok(()); }
    let actual = Container::parse(dxil)?;
    let part = actual.part(FourCC::ISG1).ok_or(ShaderError::Malformed("no packed vertex signature"))?;
    let rows = signature(part.data)?;
    for e in packed {
        let mut same = rows.iter().filter(|r| r.row == Some(e.row as u32)
            || (r.index == e.index && r.name.eq_ignore_ascii_case(e.name)));
        if !matches!((same.next(), same.next()), (Some(r), None)
            if r.row == Some(e.row as u32) && r.name == e.name && r.index == e.index
                && r.kind == 0 && r.comp == 5 && r.col == 0 && r.cols == 4 && !r.half)
        {
            return Err(ShaderError::Malformed("a translated packed vertex signature disagrees with its layout"));
        }
    }
    Ok(())
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    // A DXBC signature can pack several semantics into one register. Bound
    // the element count by the actual part, not by the native register count.
    count.checked_mul(32)
        .and_then(|bytes| base.checked_add(bytes))
        .filter(|&end| end <= part.len())
        .ok_or(ShaderError::Malformed("signature elements out of bounds"))?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6 | 7 | 8) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=8).contains(&raw),
            // 7 and 8 are no D3D component types: a program made from pieces
            // names its compressed unorm and snorm exports so with them
            norm: match raw {
                7 => 1,
                8 => 2,
                _ => 0,
            },
        });
    }
    Ok(out)
}

#[cfg(test)]
mod emit_tests;

#[cfg(test)]
mod atomic_tests;

#[cfg(test)]
mod barycentric_tests;
