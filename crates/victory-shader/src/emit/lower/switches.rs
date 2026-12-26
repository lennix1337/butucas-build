//! Environment switches and thread-local test or retry settings of the lowering,
//! and the host settings (wave size, vendor, RDNA flavour) that `emit` sets before a
//! translation. Each switch is read once. Re-exported by `emit::lower`; no emission here.

use super::*;

/// Snapshot of process-wide translator configuration and host device caps.
/// Can be scoped per-thread via [`with_translate_config`] for isolated tests.
#[derive(Clone, Debug)]
pub struct TranslateConfig {
    pub raw_cbv_diamond: bool,
    pub loop_lane_exit: u8,
    pub counted_loops: bool,
    pub self_mul: bool,
    pub f16_nearest: bool,
    pub filter_3d: bool,
    pub own_bits: bool,
    pub ticket: bool,
    pub bfm64_allowed: bool,
    pub host_max_wave: u32,
    pub host_rdna: u32,
    pub host_nvidia: bool,
}

impl TranslateConfig {
    /// Captures the current process environment and host capability settings.
    pub fn from_env() -> Self {
        Self {
            raw_cbv_diamond: raw_cbv_diamond_on(),
            loop_lane_exit: loop_lane_exit_mode(),
            counted_loops: counted_loops(),
            self_mul: self_mul(),
            f16_nearest: f16_nearest_on(),
            filter_3d: filter_3d_on(),
            own_bits: own_bits_on(),
            ticket: ticket_on(),
            bfm64_allowed: bfm64_allowed(),
            host_max_wave: host_max_wave(),
            host_rdna: host_rdna(),
            host_nvidia: host_nvidia(),
        }
    }
}

/// Per-translation lowering retry mode, replacing the scattered retry TLS flags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LowerMode {
    pub local_waves: bool,
    pub local_any: bool,
    pub pair_meetings: bool,
    pub paired: bool,
    pub early_exits: Vec<usize>,
    pub first_half_pairs: bool,
    pub idle_lds_reads: bool,
    pub mask_ops_on_numbers: bool,
    pub bfm64: bool,
    /// Set for a program with host ray queries ([`with_f16_nearest`]).
    pub f16_nearest: bool,
}

/// Per-translation diagnostics collected during lowering (blocks needing every
/// lane and paired-form branch heads that failed to lower).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LowerDiagnostics {
    pub needs: Vec<usize>,
    pub paired_heads: Vec<usize>,
}

thread_local! {
    static ACTIVE_CONFIG: std::cell::RefCell<Option<TranslateConfig>> = const { std::cell::RefCell::new(None) };
    static LOWER_MODE: std::cell::RefCell<LowerMode> = const { std::cell::RefCell::new(LowerMode {
        local_waves: false,
        local_any: false,
        pair_meetings: false,
        paired: false,
        early_exits: Vec::new(),
        first_half_pairs: false,
        idle_lds_reads: false,
        mask_ops_on_numbers: false,
        bfm64: false,
        f16_nearest: false,
    }) };
    static LOWER_DIAG: std::cell::RefCell<LowerDiagnostics> = const { std::cell::RefCell::new(LowerDiagnostics {
        needs: Vec::new(),
        paired_heads: Vec::new(),
    }) };
    /// See [`firstlane_fuse`].
    static FUSE_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    pub(in crate::emit) static TEST_LDS_SUB_CAS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with `config` active on this thread, restoring the previous config even on panic.
#[cfg(test)]
pub(crate) fn with_translate_config<R>(config: TranslateConfig, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<TranslateConfig>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_CONFIG.with_borrow_mut(|c| *c = self.0.take());
        }
    }
    let _restore = Restore(ACTIVE_CONFIG.with_borrow_mut(|c| c.replace(config)));
    f()
}

/// Runs `f` with `mode` active on this thread, restoring the previous mode even on panic.
pub fn with_lower_mode<R>(mode: LowerMode, f: impl FnOnce() -> R) -> R {
    struct Restore(LowerMode);
    impl Drop for Restore {
        fn drop(&mut self) {
            LOWER_MODE.with_borrow_mut(|m| *m = std::mem::take(&mut self.0));
        }
    }
    let _restore = Restore(LOWER_MODE.with_borrow_mut(|m| std::mem::replace(m, mode)));
    f()
}

fn update_lower_mode<R>(edit: impl FnOnce(&mut LowerMode), f: impl FnOnce() -> R) -> R {
    let mut next = LOWER_MODE.with_borrow(Clone::clone);
    edit(&mut next);
    with_lower_mode(next, f)
}

pub(super) fn is_paired() -> bool {
    LOWER_MODE.with_borrow(|m| m.paired)
}
pub(super) fn is_local_waves() -> bool {
    LOWER_MODE.with_borrow(|m| m.local_waves)
}
pub(super) fn is_local_any() -> bool {
    LOWER_MODE.with_borrow(|m| m.local_any)
}
pub(super) fn is_pair_meetings() -> bool {
    LOWER_MODE.with_borrow(|m| m.pair_meetings)
}
pub(super) fn is_first_half_pairs() -> bool {
    LOWER_MODE.with_borrow(|m| m.first_half_pairs)
}
pub(super) fn is_idle_lds_reads() -> bool {
    LOWER_MODE.with_borrow(|m| m.idle_lds_reads)
}
pub(super) fn is_mask_ops_on_numbers() -> bool {
    LOWER_MODE.with_borrow(|m| m.mask_ops_on_numbers)
}
pub(super) fn early_exit_contains(block: usize) -> bool {
    LOWER_MODE.with_borrow(|m| m.early_exits.contains(&block))
}
pub(super) fn push_paired_head(head: usize) {
    LOWER_DIAG.with_borrow_mut(|d| d.paired_heads.push(head));
}
pub(super) fn snapshot_needs() -> Vec<usize> {
    LOWER_DIAG.with_borrow(|d| d.needs.clone())
}
pub(super) fn restore_needs(needs: Vec<usize>) {
    LOWER_DIAG.with_borrow_mut(|d| d.needs = needs);
}

pub(super) fn raw_cbv_diamond_on() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.raw_cbv_diamond)) {
        return on;
    }
    #[cfg(test)]
    if let Some(on) = TEST_RAW_CBV_DIAMOND.get() { return on }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_RAW_CBV_DIAMOND"))
}

#[cfg(test)]
thread_local! {
    pub(in crate::emit) static TEST_RAW_CBV_DIAMOND: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `VICTORY_LOOP_LANE_EXIT` (off by default, read once, part of the shader cache key): a compute loop closed by an
/// unconditional jump, which only the hang guard ([`LOOP_LIMIT`]) ends when no lane takes one of its exits, also
/// leaves, through the guard's own exit, once no lane of the host wave has its EXEC bit set at the back edge. Without it
/// such a wave spins to the limit (4,096 passes) doing nothing: c4183d3c ran 0.46 ms of it in the replay (a console
/// wave64 run as two host waves of 32 that do not meet: the half whose lanes are all done never sees the other half end).
/// `1`: only where [`Lowerer::loop_live`] proves it exact: no group barrier in the loop; every way out is a lane's own
/// branch whose condition, with what reaching its block says, implies the header's EXEC bit (a lane without it cannot
/// leave, and its vector instructions are guarded by the same bit, so each pass left out did nothing visible, and the
/// guard's exit is where the spin ended). `2`: the same without the proof about the ways out (the diagrams cannot relate
/// an `s_cbranch_scc0` on a mask to the header's bit): the replay's pictures are the test.
pub(crate) fn loop_lane_exit_mode() -> u8 {
    if let Some(mode) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.loop_lane_exit)) {
        return mode;
    }
    static MODE: crate::asked::Memo<u8> = crate::asked::Memo::new();
    *MODE.get(|| match crate::asked::var("VICTORY_LOOP_LANE_EXIT").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// Loops that got the lane exit, in the programs translated by this process (the flight recorder says the rate).
pub(crate) static LANE_EXIT_APPLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `VICTORY_COUNTED_LOOPS=0` disables recognizing loops bounded by a literal (on by default,
/// read once, part of the shader cache key). The safety guard stops pixel loops after 128
/// iterations even when their own fixed-count branch would finish later, leaving lighting
/// tables incomplete. Only loops whose scalar counter, unique back edge and finite exit are
/// proven by `super::super::counted` are exempt, and never with `VICTORY_SHADER_LOOP_LIMIT` set.
pub(super) fn counted_loops_enabled(value: Option<&str>) -> bool {
    value != Some("0")
}

pub(crate) fn counted_loops() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.counted_loops)) {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| counted_loops_enabled(crate::asked::var("VICTORY_COUNTED_LOOPS").ok().as_deref()))
}

/// `VICTORY_SELF_MUL=1` (off by default, read once; part of the shader cache key): a legacy multiply of a source
/// by itself has no zero guard. Exact for every input: the guard gives +0 where x == 0 holds (+-0, or a denormal
/// where the host's compare flushes it), and there x*x is +0 too (a denormal's square is below half the least
/// denormal); everywhere else the legacy product is the plain one.
pub(super) fn self_mul() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.self_mul)) {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::var("VICTORY_SELF_MUL").is_ok_and(|v| v == "1"))
}

/// `VICTORY_GEOMETRY_VIEW=1` (off by default, read once; part of the shader cache key): the loads of the title's
/// root SRVs add a word to their byte offsets (`shader.rs` `USER_VIEW_BIAS`), so that the host shows each host copy
/// through one view instead of one for every address. Asked only by programs that read a root SRV.
pub(super) fn geometry_view() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_GEOMETRY_VIEW"))
}

/// Loops left without the guard and legacy multiplies left without it, in the programs translated by this
/// process (the flight recorder says the rate).
pub(crate) static COUNTED_APPLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static SELF_MUL_APPLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a refusal is of code that needs every lane of the wave where it stands (two host
/// waves meeting there), which the other forms of the program may give it.
pub(in crate::emit) fn needs_every_lane(what: &str) -> bool {
    what.ends_with("where not every lane runs") || what == MASK_ELSEWHERE
}

/// The blocks where the last lowering on this thread wanted every lane and did not have it
/// (its "... where not every lane runs" refusals), which it forgets.
pub(in crate::emit) fn take_needs() -> Vec<usize> {
    LOWER_DIAG.with_borrow_mut(|d| std::mem::take(&mut d.needs))
}

pub(super) fn need(block: usize) {
    LOWER_DIAG.with_borrow_mut(|d| {
        if !d.needs.contains(&block) {
            d.needs.push(block);
        }
    });
}

/// The mode of a group barrier the translation adds (host waves meeting):
/// a wait for the group with a shared-memory fence; the fence alone with
/// `VICTORY_GROUP_SYNC=0` ([`super::super::group_sync`]).
pub(super) fn meeting_mode() -> u32 {
    if super::super::group_sync() == 0 { 8 } else { 1 | 8 }
}

/// The widest wave the host GPU runs (0: not known – no host-specific forms); see
/// [`set_host_max_wave`].
static HOST_MAX_WAVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The host GPU's `WaveLaneCountMax`: 32 lets console wave64 compute programs whose cross-lane
/// code stays inside 32-lane halves run in waves of 32 instead of being refused.
pub fn set_host_max_wave(lanes: u32) {
    HOST_MAX_WAVE.store(lanes, std::sync::atomic::Ordering::Relaxed);
}

/// [`super::super::firstlane_fuse`] (`VICTORY_FIRSTLANE_FUSE=1`), unless a test of this thread picked
/// the form ([`with_firstlane_fuse`]).
pub(super) fn firstlane_fuse() -> bool {
    FUSE_TEST.get().unwrap_or_else(super::super::firstlane_fuse)
}

/// Runs `f` with the two exchanges of a first-lane read fused (or not) whatever the switch says.
#[cfg(test)]
pub(in crate::emit) fn with_firstlane_fuse<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let was = FUSE_TEST.replace(Some(on));
    let r = f();
    FUSE_TEST.set(was);
    r
}

/// Runs `f` with console wave64 compute programs lowered as for a host wave of 64 lanes, and
/// then made into the paired form for the 32-lane host (`bitcode::paired`): each host lane
/// stands for two console lanes, so what the console's wave does as one wave (a sum, a lane
/// read, "some lane") is one host wave operation, with no group barrier. What the pass cannot
/// make of the code is refused.
pub(in crate::emit) fn with_paired<R>(f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.paired = true, f)
}

/// Runs `f` with a wave-wide early exit at the end of each IR block of `blocks`: the block's
/// early-out (`s_cbranch_execz` to the end of the program) was left out of the program
/// ([`crate::ir::without_early_outs`]), so every console wave walks the whole body with EXEC
/// clear. The exit is the console's own branch put back where it needs no lane branch: a
/// wave leaves when no lane of its console wave is live there (one host wave operation over
/// both halves in the paired form), and goes on as before when one is. Only where the block's
/// successor is entered by every lane and its first vector instruction has the lane's EXEC bit
/// for its guard ([`Lower::early_exit`]).
pub(in crate::emit) fn with_early_exits<R>(blocks: &[usize], f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.early_exits = blocks.to_vec(), f)
}

/// The program's lane branch the paired form's pass could not make (the lowering also names
/// the blocks it could not make through [`take_needs`]), which it forgets.
pub(in crate::emit) fn take_paired_blame() -> Vec<usize> {
    LOWER_DIAG.with_borrow_mut(|d| std::mem::take(&mut d.paired_heads))
}

/// Runs `f` with the two host waves of each console wave meeting on their own
/// ([`Lower::meet`]) in console wave64 programs on 32-lane hosts whose thread group holds
/// several console waves, instead of with the whole group. Every console wave of such a group
/// takes its wave-wide branches ([`crate::structure::structure_wide`]) its own way, as the
/// console does: a group barrier inside one would wait for threads that took the other way.
/// The meeting is an LDS counter per console wave that its 64 lanes count up and wait on
/// (spinning, bounded): the host has no barrier for part of a group. Groups of whole console
/// waves only.
pub(in crate::emit) fn with_pair_meetings<R>(f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.pair_meetings = true, f)
}

/// As [`with_local_waves`], with every other use of a lane mask as a number
/// and every lane read and write taken per host wave too: the program runs
/// as it would on a console of 32-lane waves, lanes numbered 0..31 or
/// 32..63 by half. Right for code that only relies on what HLSL's wave
/// operations promise; a program that takes one wave to be its whole
/// thread group gets per-half results. The last resort for programs that
/// do not translate otherwise.
pub(in crate::emit) fn with_local_waves_any<R>(f: impl FnOnce() -> R) -> R {
    update_lower_mode(
        |m| {
            m.local_any = true;
            m.local_waves = true;
        },
        f,
    )
}

/// Runs `f` with console wave64 programs on 32-lane hosts lowered with each
/// host wave as a wave of its own ("local"): no exchange between the two
/// halves of a console wave, so no barriers and no need for every lane to
/// reach the code. What HLSL's wave operations promise holds for any
/// division of the threads into waves, and the idiom the title's compute
/// programs use them for does not care which wave a thread is in: count or
/// sum over the wave, the first lane reserves that many slots with an atomic
/// add, every lane takes the base (`WaveReadLaneFirst`) plus its prefix.
/// Each lane still gets a slot of its own; only the order differs.
/// Only that idiom's operations are lowered this way: a lane mask read as
/// a number by anything but a bit count, a first-set-bit or `v_mbcnt`, and
/// lane reads and writes outside whole-wave sections, stop the translation.
/// shortcut: where a count or sum goes is not checked. A program that uses
/// a wave-wide result as data for the whole console wave (a tile's maximum,
/// say, with one wave per thread group) gets its half's result. It is used
/// only for programs that do not translate otherwise.
pub(in crate::emit) fn with_local_waves<R>(f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.local_waves = true, f)
}

/// Runs `f` with [`f16_nearest_on`] true, whatever the switch says: for a program whose
/// structure walks became host queries. Its console code sets the rounding mode to nearest, the
/// proof of these programs was made with it, and a program left to the walks keeps the switch's
/// choice.
pub(in crate::emit) fn with_f16_nearest<R>(f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.f16_nearest = true, f)
}

/// `VICTORY_F16_NEAREST=1`: the results of 16-bit float operations (`v_add_f16`,
/// `v_mul_f16`, `v_cvt_f16_f32` ...) are rounded to nearest as the console rounds them
/// ([`Lower::f16_nearest`]) instead of as the host's `f32tof16` does (toward zero on NVIDIA:
/// the last place of a result that is not exact is then one lower than the console's).
/// Off by default: it is exact but untried in a game run, and adds instructions to every
/// such operation. The wave sum of 16-bit floats ([`Lower::half_sum`]) is always exact.
pub(super) fn f16_nearest_on() -> bool {
    if LOWER_MODE.with_borrow(|m| m.f16_nearest) {
        return true;
    }
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.f16_nearest)) {
        return on;
    }
    #[cfg(test)]
    if let Some(on) = TEST_F16_NEAREST.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_F16_NEAREST"))
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`f16_nearest_on`], for its thread only.
    pub(in crate::emit) static TEST_F16_NEAREST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's choice for [`filter_3d_on`], for its thread only.
    pub(in crate::emit) static TEST_FILTER_3D: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `VICTORY_FILTER_3D=1`: a level-0 sample of a 3D texture with an immediate
/// sampler that filters linearly and clamps (`image_sample_lz`: the colour
/// grading's 33^3 and 64^3 tables in the composite pass) is done in the shader:
/// the eight texels around the point are read as they are (`textureLoad`)
/// and weighted by distance, instead of the card's filtered sample.
/// Off by default: an experiment. In some runs the composite's first table
/// came out unfiltered (each pixel exactly one table entry: posterized light
/// in steps of 0.44 stops, green and magenta fringes where the channels step
/// apart), with every static part right: the root signature's sampler
/// linear, the view a Texture3D of the 33^3 RGBA16F texture, its contents
/// smooth, and the card filtering such a texture in a test program. Reads
/// that bypass the sampler say whether the sampling is what fails.
pub(super) fn filter_3d_on() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.filter_3d)) {
        return on;
    }
    #[cfg(test)]
    if let Some(on) = TEST_FILTER_3D.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_FILTER_3D"))
}

/// `VICTORY_WAVE_OWN_BITS=0`: a wave OR where not every lane runs is refused as before
/// ([`super::super::own_bits`]).
pub(super) fn own_bits_on() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.own_bits)) {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_WAVE_OWN_BITS"))
}

/// What the translator was told of the host, for a cache's key: the widest
/// wave, the view heap's limit, where the raw twins of its views start, and
/// what it writes for the console's own hardware.
pub fn host_settings() -> [u32; 5] {
    [
        host_max_wave(),
        super::super::shader::view_heap_limit(),
        super::super::shader::raw_views(),
        host_rdna(),
        super::super::shader::index_tables(),
    ]
}

static HOST_RDNA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static HOST_NVIDIA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_host_nvidia(on: bool) {
    HOST_NVIDIA.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn host_nvidia() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.host_nvidia)) {
        return on;
    }
    HOST_NVIDIA.load(std::sync::atomic::Ordering::Relaxed)
}

/// Tells the translator that the host's shaders run on AMD RDNA hardware
/// ([`super::super::rdna_float`]).
pub fn set_host_rdna(on: bool) {
    HOST_RDNA.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`host_rdna`], for its thread only.
    pub(in crate::emit) static TEST_RDNA: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// The bits of [`super::super::rdna`] that count on this host.
pub(in crate::emit) fn host_rdna() -> u32 {
    if let Some(bits) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.host_rdna)) {
        return bits;
    }
    #[cfg(test)]
    if let Some(bits) = TEST_RDNA.get() {
        return bits;
    }
    if HOST_RDNA.load(std::sync::atomic::Ordering::Relaxed) { super::super::rdna_float() } else { 0 }
}

#[cfg(test)]
thread_local! {
    /// This thread's translations can compare both forms without changing process settings.
    pub(in crate::emit) static TEST_FLOAT_REWRITES: std::cell::Cell<Option<(bool, bool)>> = const { std::cell::Cell::new(None) };
}

/// The refusal of a first half of an interpolation whose result is read
/// as data ([`Lower::interp`]).
pub(in crate::emit) const FIRST_HALF: &str = "the first half of an interpolation";

/// Runs `translate` with first halves of interpolations evaluated as the
/// pair they start: the translation of a program refused with
/// [`FIRST_HALF`] (`VICTORY_FIRST_HALF=0`: refused again, as before).
pub(in crate::emit) fn with_first_half_pairs<R>(translate: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.first_half_pairs = true, translate)
}

/// Runs `translate` with 32-bit scalar bit operations that structurisation
/// took for lane masks, but whose operands are numbers, read as data as the
/// numbers they compute (`Lower::mask_op_on_numbers`): the translation of a
/// program refused with [`MASK_ELSEWHERE`] and only of such a program, so
/// no program that translated without it changes.
pub(in crate::emit) fn with_mask_ops_on_numbers<R>(translate: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.mask_ops_on_numbers = true, translate)
}

/// Whether programs with console lanes in groups of several host waves take their console
/// threads from a group counter (`ticket`). `VICTORY_THREAD_TICKET=0`: as before.
pub(super) fn ticket_on() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.ticket)) {
        return on;
    }
    crate::asked::not_zero("VICTORY_THREAD_TICKET")
}

pub(in crate::emit) fn host_max_wave() -> u32 {
    if let Some(lanes) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.host_max_wave)) {
        return lanes;
    }
    #[cfg(test)]
    if let Some(lanes) = TEST_HOST_WAVE.get() {
        return lanes;
    }
    HOST_MAX_WAVE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `VICTORY_SHADER_BFM64=1`, read once: a program refused for `s_bfm_b64` is taken once more
/// with it lowered (a mask of S0 & 63 bits from bit S1 & 63, in 64 bits). Programs that
/// translated without it came out changed when it was lowered for every program (323 of
/// 5,085 from pieces: a result nothing used was made), so only a refused one is taken again
/// ([`crate::emit::translate`]). Part of the shader cache key.
pub(crate) fn bfm64_allowed() -> bool {
    if let Some(on) = ACTIVE_CONFIG.with_borrow(|c| c.as_ref().map(|c| c.bfm64_allowed)) {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_SHADER_BFM64"))
}

/// Only for programs whose inactive lanes can reach a widened LDS read with
/// a stale address. Restore the per-program setting even if lowering unwinds.
pub(in crate::emit) fn with_idle_lds_reads<R>(on: bool, f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.idle_lds_reads = on, f)
}

pub(super) fn bfm64_on() -> bool {
    LOWER_MODE.with_borrow(|m| m.bfm64)
}

/// Runs `f` with `s_bfm_b64` lowered, on this thread.
pub(crate) fn with_bfm64<R>(f: impl FnOnce() -> R) -> R {
    update_lower_mode(|m| m.bfm64 = true, f)
}

#[cfg(test)]
thread_local! {
    /// A test's host wave size, for its thread only ([`set_host_max_wave`] is the process's).
    pub(in crate::emit) static TEST_HOST_WAVE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod mode_tests {
    use super::*;

    #[test]
    fn lower_mode_and_config_restore_across_panic() {
        assert!(!is_paired());
        assert!(!is_local_waves());
        assert!(!is_local_any());

        let base = TranslateConfig::from_env();
        let mut custom = base.clone();
        custom.raw_cbv_diamond = !base.raw_cbv_diamond;

        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_translate_config(custom, || {
                assert_ne!(raw_cbv_diamond_on(), base.raw_cbv_diamond);
                with_paired(|| {
                    with_local_waves_any(|| {
                        assert!(is_paired());
                        assert!(is_local_waves());
                        assert!(is_local_any());
                        panic!("simulated lowering unwind");
                    });
                });
            });
        }));
        assert!(res.is_err());
        assert!(!is_paired());
        assert!(!is_local_waves());
        assert!(!is_local_any());
        assert_eq!(raw_cbv_diamond_on(), base.raw_cbv_diamond);
    }
}
