//! IR to DXIL, one machine instruction at a time (decision 0003).
//!
//! Every register dword is an `i32` (SCC an `i1`); float operations bitcast
//! their operands. Lane masks exist only as the per-lane booleans of
//! structurisation; branches and guards are built from them. A value the
//! emitter cannot express is `Missing` with a reason, and only fails the
//! program when something with an effect (an export, a branch) needs it.
//!
//! This file keeps the types (`Lowered`, `Parts`, `Fixed`, `Lower`), the entry points and the
//! re-exports. The methods of `Lower` live in the child modules by family (`driver`, `flow`,
//! `operands`, `valu*`, `memory`, `buffer`, `image`, `descriptors`, `inputs`, `outputs`,
//! `exchange`, `lds_ops`, `scalar`, ...); `switches` holds the environment switches and
//! `masks` and `signature` the pure analyses. See "Code map" in docs/field-notes.md.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::UserData;
use super::bitcode::{Attr, Bin, Cast, Rmw, Tag, Term, V, pred};
use super::container::SigElement;
use super::pack16;
use super::shader::{Shader, flags};
use crate::ShaderError;
use crate::gfx10::{Dpp, Fields, NULL, Operand};
use crate::io::{Barycentric, Export, Input, Interp, Io, Target};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, Value};
use crate::native::{HwStage, NativeProgram, ResourceType, RootType, StageIo, Usage, UsedResource};
use crate::resource::{Address, CODE, MEMORY, Resources, Role, Site, Source};
use crate::structure::{Atom, Bool, LaneExit, Structured};

/// The ray-tracing node test (`image_bvh_intersect_ray`), a child module so
/// it shares the emitter's state.
#[path = "intersect.rs"]
pub(super) mod intersect;

/// Host ray queries in place of structure walks (`emit::sites`), a child module likewise.
#[path = "rayquery.rs"]
mod rayquery;
/// What a query takes from the host beside its ray and getters (`emit::sites::hostdata`).
#[path = "rayquery_hostdata.rs"]
mod rayquery_hostdata;

mod descriptor_data;
mod geometry;
mod lanes;
use lanes::lane_uniform;
pub(super) use lanes::wave_local;
pub(super) mod marks;
mod mesh_first;
mod perm;
#[cfg(test)]
pub(super) use perm::TEST_ENABLED as TEST_PERM_COMPACT;
mod reciprocal;
mod rewrites;
use rewrites::{med3_clamp_on, minmax_nonzero};
#[cfg(test)]
pub(super) use mesh_first::with_test as with_test_mesh_firstlane;

mod alu_helpers;
mod buffer;
mod descriptors;
mod driver;
mod exchange;
mod flow;
mod image;
mod inputs;
mod lds_ops;
mod masks;
mod scc_mask_fill;
pub(super) use scc_mask_fill::mask_fill_scc;
#[cfg(test)]
pub(super) use masks::TEST_GUARDED_SKIP;
mod memory;
mod operands;
mod outputs;
mod scalar;
mod signature;
mod switches;
mod valu;
mod valu16;
mod valu64;
mod valu_int;

use descriptors::linear_clamp_sampler;
#[cfg(test)]
use inputs::{TEST_USER_ZERO, user_zero_for, user_zero_slot};
use masks::{
    all_lane_blocks, all_lane_blocks_of, from_pieces, lane_constant_masks, selects_by_number,
};
pub(super) use masks::{branches_around, branches_around_each, reads_mask_as_data, complement_ps_scc};
#[cfg(test)]
use signature::half_input_partners;
use signature::{half_outputs, input_packs, packed_half};
#[cfg(test)]
use switches::counted_loops_enabled;
use switches::{
    bfm64_on, f16_nearest_on, filter_3d_on, firstlane_fuse, geometry_view,
    is_first_half_pairs, is_idle_lds_reads, is_local_any, is_local_waves,
    is_mask_ops_on_numbers, is_pair_meetings, is_paired, meeting_mode, need, own_bits_on,
    push_paired_head, raw_cbv_diamond_on, restore_needs, self_mul, snapshot_needs, ticket_on,
};
pub use switches::{
    LowerDiagnostics, LowerMode, TranslateConfig, host_nvidia, host_settings, set_host_max_wave,
    set_host_nvidia, set_host_rdna, with_lower_mode,
};
pub(crate) use switches::{
    COUNTED_APPLIED, LANE_EXIT_APPLIED, SELF_MUL_APPLIED, bfm64_allowed, counted_loops,
    loop_lane_exit_mode, with_bfm64,
};
pub(super) use switches::{
    FIRST_HALF, host_max_wave, host_rdna, needs_every_lane, take_needs, take_paired_blame,
    with_first_half_pairs, with_idle_lds_reads, with_local_waves, with_local_waves_any,
    with_mask_ops_on_numbers, with_pair_meetings, with_paired, with_early_exits, with_f16_nearest,
};
#[cfg(test)]
pub(super) use switches::{
    TEST_F16_NEAREST, TEST_FILTER_3D, TEST_FLOAT_REWRITES, TEST_HOST_WAVE, TEST_LDS_SUB_CAS,
    TEST_RAW_CBV_DIAMOND, TEST_RDNA, with_firstlane_fuse,
};

type Why = &'static str;

/// How an interpolation evaluates an input channel.
#[derive(Debug, Clone, Copy)]
enum Eval {
    /// Loaded with this DXIL interpolation mode (1: constant, P0).
    Mode(u8),
    /// From the vertex values of a constant element: P0 when `p0`, plus
    /// i (P1 - P0), plus j (P2 - P0), weights as floats.
    Weights {
        p0: bool,
        i: Option<V>,
        j: Option<V>,
    },
}

#[derive(Debug, Clone, Copy)]
enum Val {
    I32(V),
    Bit(V),
    Missing(Why),
}

pub(crate) struct Lowered {
    pub dxil: Vec<u8>,
    /// [`super::bitcode::Module::writes_buffers`].
    pub writes_buffers: bool,
    /// [`super::bitcode::Module::stores_textures`].
    pub stores_textures: bool,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    pub root_cbvs: Vec<u8>,
    pub root_srvs: Vec<u8>,
    pub root_uavs: Vec<u8>,
    /// Whether it picks a ray-tracing structure from the view heap.
    pub heap_structures: bool,
    pub table_cbvs: Vec<(u8, u32, u32)>,
    pub user_data: Vec<UserData>,
    pub samplers: Vec<[u32; 4]>,
    /// The wave size the shader requires of the host, if any.
    pub wave_size: Option<u32>,
    /// Heap handles made with a non-uniform index.
    #[cfg(test)]
    pub nonuniform_handles: u32,
    /// Whether the program uses wave operations.
    #[cfg(test)]
    pub wave_ops: bool,
    /// Whether the program declares D3D12's early depth-stencil test.
    #[cfg(test)]
    pub early_depth: bool,
    #[cfg(test)]
    pub(super) user_rows: Vec<(i64, Option<V>)>,
}

pub(crate) struct Parts<'a> {
    pub native: &'a NativeProgram,
    pub p: &'a Program,
    pub st: &'a Structured,
    pub io: &'a Io,
    pub res: &'a Resources,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    pub prims: Vec<SigElement>,
    /// Mesh: what the group id arrives multiplied by.
    pub mesh_stride: u32,
}

enum Stop {
    /// A phi whose incoming value has no DXIL form was read: redo with it missing.
    Retry(Value, Why),
    Fail(ShaderError),
}

pub(crate) fn lower(parts: &Parts) -> Result<Lowered, ShaderError> {
    lower_counted(parts, counted_in_threads(parts))
}

/// Whether the title dispatches the program by a count of threads whose last
/// group may be partial: the structure builder's programs of one dimension.
/// Their lanes past the count must not run (they count the lanes of a wave
/// and store). Not where a group barrier would wait for lanes that left, nor
/// where two host waves of 32 stand for a console wave (they exchange, which
/// takes all lanes).
fn counted_in_threads(parts: &Parts) -> bool {
    let crate::native::StageIo::Cs(cs) = &parts.native.io else {
        return false;
    };
    cs.threads[0] > 1
        && cs.threads[1..] == [1, 1]
        && crate::spill::is_spilled(parts.native)
        && (!parts.native.wave64 || host_max_wave() >= 64)
        && !parts.p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == "s_barrier")
}

/// [`lower`]; `counted`: the lanes past a dispatch's count of threads leave
/// at once (`shader.rs` `USER_DISPATCH_THREADS_X`; after DexNom/VIctory
/// bc3cd4b0, which does so for two of the programs by their digests).
pub(super) fn lower_counted(parts: &Parts, counted: bool) -> Result<Lowered, ShaderError> {
    lds::check_water_init_sites(parts.p, counted)?;
    let fixed = Fixed::new(parts.p);
    let mut bad = HashMap::new();
    loop {
        match Lower::new(parts, &bad, &fixed).run(counted) {
            Ok(l) => return Ok(l),
            Err(Stop::Retry(v, why)) => {
                if bad.insert(v, why).is_some() {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a phi that does not settle",
                    });
                }
            }
            Err(Stop::Fail(e)) => return Err(e),
        }
    }
}

/// Facts of a single input program and structure, unchanged by a retry
/// with another missing phi. The lazy indices retain their original order
/// and are never shared across different forms of a program.
struct Fixed {
    phi_at: HashMap<Value, (usize, usize)>,
    def_block: HashMap<Value, usize>,
    readers: std::cell::OnceCell<HashMap<Value, Vec<Reader>>>,
    rcp_quantized: std::cell::OnceCell<HashSet<Value>>,
    descriptor_uses: std::cell::OnceCell<HashMap<Site, Vec<(Site, u8)>>>,
    whole_blocks: std::cell::OnceCell<Option<Vec<bool>>>,
}

impl Fixed {
    fn new(p: &Program) -> Self {
        let mut phi_at = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, phi) in block.phis.iter().enumerate() {
                phi_at.insert(phi.value, (b, i));
            }
        }
        Self {
            phi_at,
            def_block: p.blocks.iter().enumerate().flat_map(|(b, block)| {
                block.insts.iter().flat_map(move |i| i.writes.iter().map(move |w| (w.1, b)))
                    .chain(block.phis.iter().map(move |phi| (phi.value, b)))
            }).collect(),
            readers: Default::default(),
            rcp_quantized: Default::default(),
            descriptor_uses: Default::default(),
            whole_blocks: Default::default(),
        }
    }

    fn whole_blocks(&self, st: &Structured) -> Option<&[bool]> {
        self.whole_blocks.get_or_init(|| all_lane_blocks(st)).as_deref()
    }
}

const TWO_PI: f32 = std::f32::consts::TAU;
/// `s_sendmsg` id of a mesh or NGG stage's output allocation request.
const GS_ALLOC_REQ: u16 = 9;
/// `s_sendmsg` id that ends a pixel wave's ordered section.
const ORDERED_PS_DONE: u16 = 7;
/// Hardware register (of `s_setreg_b32`) a pixel wave names its packer in
/// before it waits for the waves it overlaps.
const POPS_PACKER: u16 = 25;
/// The operand `src_pops_exiting_wave_id`.
const POPS_EXITING: u8 = 239;

/// The instructions inside a pixel program's ordered section
/// (primitive-ordered pixel shading, which the console compiler makes of
/// rasterizer ordered views): from the write of `POPS_PACKER`, along every
/// path, to the message that ends the section or the program's end. The
/// console waits there until the waves holding earlier primitives' samples
/// of the same pixels have left their sections; a host's rasterizer ordered
/// views wait by themselves, at their first access. Empty for a program
/// without such a section.
fn ordered_section(p: &Program) -> HashSet<Site> {
    let starts = |i: &Inst| {
        i.name() == "s_setreg_b32"
            && matches!(i.fields, Fields::Sop { imm: Some(imm), .. } if imm & 0x3F == POPS_PACKER)
    };
    let ends = |i: &Inst| {
        i.name() == "s_sendmsg"
            && matches!(i.fields, Fields::Sopp { imm } if imm & 0xF == ORDERED_PS_DONE)
    };
    let mut section = HashSet::new();
    let mut entered = vec![false; p.blocks.len()];
    let mut work: Vec<Site> = p
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(b, block)| {
            (0..block.insts.len())
                .filter(|&i| starts(&block.insts[i]))
                .map(move |i| (b, i))
        })
        .collect();
    while let Some((b, from)) = work.pop() {
        let block = &p.blocks[b];
        let mut done = false;
        for i in from..block.insts.len() {
            if ends(&block.insts[i]) {
                done = true;
                break;
            }
            section.insert((b, i));
        }
        if done {
            continue;
        }
        for (t, next) in p.blocks.iter().enumerate() {
            if next.preds.contains(&b) && !std::mem::replace(&mut entered[t], true) {
                work.push((t, 0));
            }
        }
    }
    section
}

/// The f16 bits of inline float constant `c` (240..=248: 0.5, -0.5, 1.0,
/// -1.0, 2.0, -2.0, 4.0, -4.0, 1/(2 pi)).
fn inline_f16(c: u8) -> u32 {
    [
        0x3800, 0xB800, 0x3C00, 0xBC00, 0x4000, 0xC000, 0x4400, 0xC400, 0x3118,
    ][usize::from(c - 240)]
}

/// The bits of inline constant `c` as a 64-bit operand reads it: the integers
/// (128..=208) sign-extended, the floats (240..=248) as doubles, not as the f32
/// bits a 32-bit operand reads (`s_mov_b64 s[0:1], 1.0` sets s1 to 0x3FF00000).
/// The hardware's 1/(2 pi) is 0x3FC45F306DC9C882, one below the nearest double.
pub(super) fn inline64(c: u8) -> Option<u64> {
    const FLOATS: [u64; 9] = [
        0x3FE0_0000_0000_0000,
        0xBFE0_0000_0000_0000,
        0x3FF0_0000_0000_0000,
        0xBFF0_0000_0000_0000,
        0x4000_0000_0000_0000,
        0xC000_0000_0000_0000,
        0x4010_0000_0000_0000,
        0xC010_0000_0000_0000,
        0x3FC4_5F30_6DC9_C882,
    ];
    match c {
        128..=208 => crate::resource::inline(c).map(|x| i64::from(x as i32) as u64),
        240..=248 => Some(FLOATS[usize::from(c - 240)]),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Numeric {
    Unorm,
    Snorm,
    Uscaled,
    Sscaled,
    Uint,
    Sint,
    Float,
}

/// A GFX10 buffer format (the unified format of typed buffer loads): the
/// channel widths from the lowest bits up, and how the channels convert.
/// Formats are numbered in families (`8`, `16`, `8_8`, ...: AMD names
/// list channels from the highest bits), each with its numeric formats in
/// the order unorm, snorm, uscaled, sscaled, uint, sint, float.
fn buffer_format(format: u8) -> Option<(&'static [u32], Numeric)> {
    use Numeric::*;
    const NORM: &[Numeric] = &[Unorm, Snorm, Uscaled, Sscaled, Uint, Sint];
    const ALL: &[Numeric] = &[Unorm, Snorm, Uscaled, Sscaled, Uint, Sint, Float];
    const WIDE: &[Numeric] = &[Uint, Sint, Float];
    // Numbers and order from LLVM's `UfmtGFX10` (`SIDefines.h`); the GFX10
    // buffer formats have no 5_9_9_9. Channel order from Mesa
    // (`ac_formats.c`): R11G11B10_FLOAT is 10_11_11, and 10_10_10_2 has
    // its 2-bit channel in the lowest bits.
    const FAMILIES: [(&[u32], &[Numeric]); 14] = [
        (&[8], NORM),
        (&[16], ALL),
        (&[8, 8], NORM),
        (&[32], WIDE),
        (&[16, 16], ALL),
        (&[11, 11, 10], ALL),     // 10_11_11
        (&[10, 11, 11], ALL),     // 11_11_10
        (&[2, 10, 10, 10], NORM), // 10_10_10_2
        (&[10, 10, 10, 2], NORM), // 2_10_10_10
        (&[8, 8, 8, 8], NORM),
        (&[32, 32], WIDE),
        (&[16, 16, 16, 16], ALL),
        (&[32, 32, 32], WIDE),
        (&[32, 32, 32, 32], WIDE),
    ];
    let mut n = usize::from(format.checked_sub(1)?);
    for (bits, numerics) in FAMILIES {
        if n < numerics.len() {
            return Some((bits, numerics[n]));
        }
        n -= numerics.len();
    }
    None
}

/// How far a float channel of `width` bits (16, or the unsigned 11- and
/// 10-bit floats of the packed formats) shifts up to be a half:
/// the small floats are a half's exponent (5 bits, biased 15) and the top
/// of its mantissa, without the sign, so `legacyF16ToF32` widens them
/// exactly, denormals, infinities and NaNs included.
fn half_shift(width: u32) -> u32 {
    debug_assert!(matches!(width, 10 | 11 | 16), "{width}-bit float");
    if width == 16 { 0 } else { 15 - width }
}

mod lds;
mod pack_ops;
mod trail;

use lds::lds_meetings;
pub(super) use lds::{lds_order, single_thread_lds};
pub(super) use lds::{water_init_sites, with_water_init};
use trail::trail;

struct Lower<'a> {
    s: Shader,
    x: &'a Parts<'a>,
    bad: &'a HashMap<Value, Why>,
    lane_fail: HashMap<Value, Why>,
    vals: HashMap<Value, Val>,
    floats: HashMap<Value, V>,
    /// See [`Self::readers`].
    readers: &'a std::cell::OnceCell<HashMap<Value, Vec<Reader>>>,
    /// See [`Self::descriptor_uses`].
    descriptor_uses: &'a std::cell::OnceCell<HashMap<Site, Vec<(Site, u8)>>>,
    fixed: &'a Fixed,
    /// DXIL block per IR block (unreachable: none).
    block: Vec<Option<usize>>,
    cur: usize,
    bools: HashMap<(usize, Bool), V>,
    lane_bits: HashMap<Value, V>,
    /// IR phi location by value.
    phi_at: &'a HashMap<Value, (usize, usize)>,
    /// Descriptor dwords with no host value (addresses, formats, all of a constant
    /// buffer's): no program reads them as numbers ([`Self::dead`]).
    stale: HashSet<Value>,
    /// See [`ordered_section`] (pixel programs).
    ordered: HashSet<Site>,
    /// Raw UAV buffers (see [`Lower::entry`]) the program loads from past its
    /// wave's cache (GLC): other groups write what it waits for. On the host
    /// they are globally coherent; a load in a loop that only waits would
    /// be made once otherwise.
    coherent: HashSet<(usize, u32)>,
    /// In the instruction being lowered: the host copy its root view's bytes
    /// are in ([`Lower::root_memory`]).
    root_copy: Option<V>,
    /// Whether the page [`Lower::memory`] last looked for has a copy.
    page_there: Option<V>,
    mask_phis: HashMap<Value, V>,
    pending_masks: Vec<(V, usize, usize)>,
    data_phis: Vec<(V, usize, usize)>,
    read_phis: HashSet<Value>,
    params: HashMap<Value, (usize, u32)>,
    user_data: Option<V>,
    user_reads: BTreeMap<u32, UserData>,
    // None: not considered; Some(None): no safe slot (also while loading
    // the zero itself); Some(Some(v)): an already bound, exact zero.
    user_zero: Option<Option<V>>,
    /// The unprovable +0 of the listed programs' multiply ([`Lower::hidden_zero`]), once made.
    hidden_zero: Option<V>,
    /// The watch has noted that this program ran a legacy multiply ([`Lower::legacy_note`]).
    #[cfg(feature = "diagnostics")]
    watch_ran: bool,
    /// `VICTORY_LEGACY_MUL_COUNT`: the lanes the instruction in hand writes (`None`: every lane that runs it), the
    /// addend of its product, and the counters' view once made.
    #[cfg(feature = "diagnostics")]
    count: (Option<V>, Option<V>, Option<V>),
    /// Of the same: the site that counts the lanes of each (IR block, lane mask).
    #[cfg(feature = "diagnostics")]
    count_groups: Vec<((usize, Option<V>), u32)>,
    samplers: Vec<[u32; 4]>,
    descriptors: HashMap<(Site, bool), &'a Source>,
    scalar: HashMap<Site, Address>,
    /// Table entries the program reads at computed offsets: never a root view
    /// ([`Lower::find_constant_reads`]).
    computed_constants: HashSet<(u8, u32)>,
    /// Table entries it reads at fixed offsets, and the byte the furthest of those reads ends at.
    constant_ends: HashMap<(u8, u32), u32>,
    /// The queries of the sites with a candidate body, by site ordinal
    /// ([`rayquery::OpenQuery`]).
    ray_queries: HashMap<u32, rayquery::OpenQuery>,
    /// The query loops of the substituted sites with a candidate body.
    query_loops: super::sites::bodies::QueryLoops,
    exports: HashMap<Site, &'a Export>,
    color_outputs: [Option<usize>; 8],
    interps: HashMap<Site, &'a Interp>,
    handles: HashMap<(usize, Site, u8, bool, (u32, u32)), V>,
    /// Element strides read from the host's table by heap slot
    /// ([`super::shader::SLOT_STRIDES`]), by block and descriptor load.
    strides: HashMap<(usize, Site, u8), V>,
    /// Blocks splitting the edge from one IR block to another.
    edges: HashMap<(usize, usize), usize>,
    /// Per IR block: a `done` export is behind every lane entering it.
    exported: Vec<bool>,
    /// Reverse-postorder index per IR block.
    rpo: Vec<usize>,
    /// DXIL block each IR block ends in (guarded stores split blocks).
    tail: Vec<Option<usize>>,
    /// The program writes UAVs: barriers fence them too.
    writes_uavs: bool,
    /// src0 of the current instruction as DPP fetched it.
    src0: Option<V>,
    /// Compute code that reads other lanes: thread ids follow the host
    /// lanes, so lane n is console lane n.
    console_lanes: bool,
    /// `emit.submerged_volume_columns`: partition 3D volume stores across owned XY columns.
    submerged_volume_columns: bool,
    /// Entry-block `pixelUV` IR values `(x, y)` captured for `submerged_volume_columns`.
    submerged_pixel_uv: Option<(Value, Value)>,
    /// Mesh: the thread index in the group (made in the entry block).
    flat: Option<V>,
    /// Mesh first-lane exchange in blocks every thread reaches exactly once.
    mesh_first: Option<mesh_first::Plan>,
    /// Mesh: IR blocks whose `s_barrier` is left out.
    no_barrier: HashSet<usize>,
    /// The program stores to buffers or memory (any store that is not an image store): what it
    /// writes may decide what exists (`VICTORY_LEGACY_MUL_PLAIN=cs-tex`).
    writes_buffers: bool,
    /// IR blocks whose `s_barrier` not every lane is sure to reach (a lane
    /// branch lies between the entry and the block, or the program has a
    /// loop a lane can be cut out of): the barrier there keeps its fences
    /// and does not wait for the group ([`super::group_sync`]).
    fence_only: HashSet<usize>,
    /// A group barrier before every LDS access (a console wave run as two host waves).
    split_lds: bool,
    /// With `split_lds`, LDS accesses in lane branches: per IR block whether every lane runs
    /// it, and whether the host waves meet at its start and before its exit ([`lds_meetings`]).
    lds_meet: Option<(Vec<bool>, Vec<(bool, bool)>)>,
    /// A console wave64 program run as two host waves of 32 that exchange through LDS: the first
    /// of two exchange dwords, whether the group has no upper half (32 threads or fewer), and per
    /// IR block whether every lane runs it (exchanges need both halves there).
    exchange: Option<(u32, bool, Vec<bool>)>,
    /// With `exchange`: nothing is exchanged, each host wave acts as a wave
    /// of its own ([`with_local_waves`]).
    local: bool,
    /// The first block of a ray query's loop a meeting of the host waves was asked in: each
    /// lane is at its own candidate there, so the halves of a console wave cannot meet.
    met_in_query_loop: Option<usize>,
    /// The instruction being lowered may read a lane mask as a number under
    /// `local` (a bit count, a first set bit, `v_mbcnt`).
    local_ok: bool,
    /// With `local`: every mask read and lane read is taken per host wave
    /// ([`with_local_waves_any`]).
    local_any: bool,
    /// With `exchange`: VGPR values every lane holds alike ([`lane_uniform`]); a first-lane
    /// read of one needs nothing from the other host wave.
    uniform: HashSet<Value>,
    /// With `exchange`: the wave ORs that only steer a loop over each lane's own bits, which
    /// a host wave takes over its own lanes wherever they stand ([`super::own_bits`]).
    own_bits: super::own_bits::OwnBits,
    /// The console lane (0..63) of this thread, made in the entry block.
    clane: Option<V>,
    /// A compute program's implicit-level sample was counted ([`super::compute_implicit_counts`]).
    implicit_noted: bool,
    /// The first exchange dword of this thread's console wave ([`Self::exchange_pair`]).
    pair: Option<V>,
    /// A console wave64 program in host waves of 32: the LDS dword counting the console threads
    /// handed to host waves (`wave_base`), and the base made in the entry block.
    halves: Option<u32>,
    /// A program with console lanes in a group of several host waves (not `halves`): the LDS
    /// dword of `wave_base`'s counter. A host need not give a host wave a wave-aligned run of
    /// flat thread ids (NVIDIA fills 2-D groups from 16 x 2 tiles), so the waves take their
    /// console threads from a counter as with `halves` (fxceless issue #1243, Vice-Tay c125c0c).
    ticket: Option<u32>,
    wave_base: Option<V>,
    /// With `wave_base`: this thread's place among the active lanes of its host wave.
    wave_rank: Option<V>,
    /// The host waves of a console wave meet on their own ([`with_pair_meetings`]): the first
    /// of the LDS dwords that count each console wave's arrivals, and the dword of this
    /// thread's console wave (made in the entry block).
    pairs: Option<u32>,
    meeting: Option<V>,
    /// With `pairs`: the LDS accesses that need no meeting ([`LdsOrder`]).
    lds_unordered: HashSet<(usize, usize)>,
    /// `VICTORY_WAVE_BARRIER_CUT` ([`super::barrier_cut`]), with `split_lds` and a waiting
    /// group sync: the LDS accesses made since the host waves last met in the block being
    /// lowered, (reads, writes); writes include atomics.
    lds_seen: (bool, bool),
    water_init_seen: HashSet<usize>,
    barrier_cut: bool,
    /// With `pairs`: the console waves of the group, and the first of this console wave's
    /// exchange dwords ([`Self::exchange_dword`], made in the entry block).
    pair_waves: u32,
    pair_base: Option<V>,
    /// With [`trail`]: the set of slots (0 or 1) the next host-wave exchange writes.
    xcolor: u8,
    /// Vertex and mesh outputs holding 16-bit values: row, whether two per
    /// dword, and the row packed after it.
    half_outputs: HashMap<u8, (bool, Option<u8>)>,
    /// How lane masks become data.
    mask_data: MaskData,
    /// The instruction being lowered may read lane masks as data.
    mask_ok: bool,
    /// Ballots of masks read as data, by low dword: (low, high).
    ballots: HashMap<Value, (V, V)>,
    /// Masks whose ballot is being built: a mask whose lane bit needs its
    /// own value as a number (an opaque mask keyed by a dword it shares
    /// with another) would otherwise recurse until the stack overflows.
    balloting: HashSet<Value>,
    /// Block writing each value.
    def_block: &'a HashMap<Value, usize>,
    /// IR block being lowered.
    cur_ir: usize,
    /// Whole-wave sections by block and start index.
    sections: HashMap<usize, HashMap<usize, super::wave::Section>>,
    /// Values written in a section that code outside it reads.
    section_out: HashSet<Value>,
    /// The program's constant table (the code from the first byte read
    /// through `s_getpc_b64` on): global, first byte, dwords.
    code_table: Option<(V, u32, u32)>,
    /// Loop headers' iteration counters (see [`LOOP_LIMIT`]): the phi by
    /// IR block, and its incoming (value, DXIL block) pairs.
    counters: HashMap<usize, (V, Vec<(V, usize)>)>,
    /// Group barriers emitted when each loop header's lowering began ([`Self::loop_live`]).
    loop_barriers: HashMap<usize, u32>,
    /// The block a loop stopped by [`LOOP_LIMIT`] leaves the program from.
    abort: Option<usize>,
    /// A geometry program's rings (`geometry.rs`).
    gs: geometry::State,
}

/// Iterations after which a loop is left (per entry into it), unless
/// [`super::loop_limit`] says otherwise. The console runs a loop as long as
/// its data says; data the host has not mirrored yet (a null view reads
/// zeros) can make that four billion iterations, which hangs the host GPU
/// until the driver resets it. A lane that reaches the limit leaves the
/// program as killed (a pixel discards).
// shortcut: a genuine loop of more iterations than this is cut short too.
pub(super) const LOOP_LIMIT: u32 = 1 << 20;

/// What reads a value.
#[derive(Clone, Copy)]
enum Reader {
    Phi,
    Inst(Site),
}

/// Lane masks read as numbers (`s_bcnt1`, `s_ff1`, `v_mbcnt`, scalar
/// compares, bit tests) are ballots of the lanes' booleans, taken where the
/// mask is written: structurisation's `active` masks hold only lanes that
/// reach that block, so the ballot misses none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaskData {
    /// Compute: host lane n is console lane n (the program declares the
    /// console's wave size), so ballots are the console's masks bit for bit
    /// and any use is exact.
    Console,
    /// Pixel and vertex programs: ballots over the host's wave, whatever its
    /// size. Only uses that mean the same on any wave are allowed: counts,
    /// the first lane, the count below a lane, equality (the HLSL wave
    /// operations the console compiler expands). Lane numbers stay host
    /// lanes throughout (`v_mbcnt`, `v_readlane` at a computed lane).
    Host,
    /// Mesh programs: their lanes and waves (LDS per console wave) are the
    /// console's but no host wave size can be declared.
    None,
}

/// What a value holding a lane mask read as a number stops with.
pub(super) const LANE_MASK: Why = "a lane mask read as data";
pub(super) const DIVERGENT_MASK_EXCHANGE: Why = "a lane mask exchanged where not every lane runs";
/// A mask with lanes outside EXEC where it is written, read as a number where the lanes that
/// run that block are not all of the wave.
pub(super) const MASK_ELSEWHERE: Why = "a lane mask holding lanes elsewhere read as data";

/// LDS accesses of a console wave run as two host waves, where some sit in blocks that only
/// some lanes run (`all` is [`all_lane_blocks`]): per IR block, whether the host waves meet (a
/// group barrier) at its start and before its exit. `None` if barriers cannot keep the
/// console's order.
///
/// The console runs the wave's lanes in step, so an LDS write is seen by every later read. Two
/// host waves keep that order if they meet between any two accesses of which one writes. A
/// barrier must be run by every thread, so it cannot stand in a lane branch's region; but
/// every way into and out of such a region passes a block all lanes run, and the waves meet
/// LDS accesses (block, instruction) whose order against the other lanes of their console wave
/// does not count, and of those the reads that may see an LDS atomic of another lane
/// ([`with_pair_meetings`] only).
#[derive(Default)]
pub(super) struct LdsOrder {
    /// No plain write (`ds_write*`) can stand between them and another access without a group
    /// barrier (`s_barrier`) between: what they read was written before the last barrier, or
    /// is changed by atomics only, whose order among the lanes is any the console may take
    /// between its waves too (the triangle clip's relocation pass: a compare-exchange loop
    /// over the list a first pass wrote). They need no meeting of the host waves.
    pub(super) unordered: HashSet<(usize, usize)>,
    /// Of `unordered`, the reads near an LDS atomic: the two halves of a console wave may see
    /// different values there ([`lane_uniform`] does not take them as alike).
    pub(super) unstable: HashSet<(usize, usize)>,
}


/// LDS dwords a host thread group has (D3D12: 32 KiB).
const HOST_LDS_DWORDS: u32 = 8192;

/// Polls of a meeting's counter before a host wave goes on without its partner
/// ([`Lower::meet`]): a partner that never comes (lanes cut out of a loop at
/// [`LOOP_LIMIT`]) costs wrong values, not a hung card. A poll is a few hundred
/// nanoseconds; the partner, in the same group on the same unit, is at most a memory
/// fetch behind.
const MEETING_POLLS: u32 = 1 << 12;

fn unsupported(offset: usize, what: Why) -> Stop {
    Stop::Fail(ShaderError::Unsupported { offset, what })
}

#[cfg(test)]
mod fixed_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_CONSOLE_BARRIER_MODE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}
