//! Environment switches and thread-local test or retry settings of the lowering,
//! and the host settings (wave size, vendor, RDNA flavour) that `emit` sets before a
//! translation. Each switch is read once. Re-exported by `emit::lower`; no emission here.

use super::*;

pub(super) fn raw_cbv_diamond_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RAW_CBV_DIAMOND.get() { return on }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_CBV_DIAMOND").is_some_and(|v| v == "1"))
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
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_LOOP_LANE_EXIT").as_deref() {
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
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| counted_loops_enabled(std::env::var("VICTORY_COUNTED_LOOPS").ok().as_deref()))
}

/// `VICTORY_SELF_MUL=1` (off by default, read once; part of the shader cache key): a legacy multiply of a source
/// by itself has no zero guard. Exact for every input: the guard gives +0 where x == 0 holds (+-0, or a denormal
/// where the host's compare flushes it), and there x*x is +0 too (a denormal's square is below half the least
/// denormal); everywhere else the legacy product is the plain one.
pub(super) fn self_mul() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SELF_MUL").is_ok_and(|v| v == "1"))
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
    NEEDS.take()
}

pub(super) fn need(block: usize) {
    NEEDS.with_borrow_mut(|n| {
        if !n.contains(&block) {
            n.push(block);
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

thread_local! {
    /// See [`take_needs`].
    pub(super) static NEEDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    /// See [`with_local_waves`].
    pub(super) static LOCAL_WAVES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// See [`with_local_waves_any`].
    pub(super) static LOCAL_ANY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// See [`with_pair_meetings`].
    pub(super) static PAIR_MEETINGS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// See [`with_paired`].
    pub(super) static PAIRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// See [`take_paired_blame`].
    pub(super) static PAIRED_HEADS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    /// See [`firstlane_fuse`].
    static FUSE_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    pub(in crate::emit) static TEST_LDS_SUB_CAS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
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
    let was = PAIRED.replace(true);
    let r = f();
    PAIRED.set(was);
    r
}

/// The program's lane branch the paired form's pass could not make (the lowering also names
/// the blocks it could not make through [`take_needs`]), which it forgets.
pub(in crate::emit) fn take_paired_blame() -> Vec<usize> {
    PAIRED_HEADS.take()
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
    let was = PAIR_MEETINGS.replace(true);
    let r = f();
    PAIR_MEETINGS.set(was);
    r
}

/// As [`with_local_waves`], with every other use of a lane mask as a number
/// and every lane read and write taken per host wave too: the program runs
/// as it would on a console of 32-lane waves, lanes numbered 0..31 or
/// 32..63 by half. Right for code that only relies on what HLSL's wave
/// operations promise; a program that takes one wave to be its whole
/// thread group gets per-half results. The last resort for programs that
/// do not translate otherwise.
pub(in crate::emit) fn with_local_waves_any<R>(f: impl FnOnce() -> R) -> R {
    let was = LOCAL_ANY.replace(true);
    let r = with_local_waves(f);
    LOCAL_ANY.set(was);
    r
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
    let was = LOCAL_WAVES.replace(true);
    let r = f();
    LOCAL_WAVES.set(was);
    r
}

/// `VICTORY_F16_NEAREST=1`: the results of 16-bit float operations (`v_add_f16`,
/// `v_mul_f16`, `v_cvt_f16_f32` ...) are rounded to nearest as the console rounds them
/// ([`Lower::f16_nearest`]) instead of as the host's `f32tof16` does (toward zero on NVIDIA:
/// the last place of a result that is not exact is then one lower than the console's).
/// Off by default: it is exact but untried in a game run, and adds instructions to every
/// such operation. The wave sum of 16-bit floats ([`Lower::half_sum`]) is always exact.
pub(super) fn f16_nearest_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_F16_NEAREST.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_F16_NEAREST").is_some_and(|v| v == "1"))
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
    #[cfg(test)]
    if let Some(on) = TEST_FILTER_3D.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FILTER_3D").is_some_and(|v| v == "1"))
}

/// `VICTORY_WAVE_OWN_BITS=0`: a wave OR where not every lane runs is refused as before
/// ([`super::super::own_bits`]).
pub(super) fn own_bits_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WAVE_OWN_BITS").is_none_or(|v| v != "0"))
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

thread_local! {
    /// Whether first halves of interpolations are evaluated as the pair
    /// they start ([`with_first_half_pairs`]).
    pub(super) static FIRST_HALF_PAIRS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `translate` with first halves of interpolations evaluated as the
/// pair they start: the translation of a program refused with
/// [`FIRST_HALF`] (`VICTORY_FIRST_HALF=0`: refused again, as before).
pub(in crate::emit) fn with_first_half_pairs<R>(translate: impl FnOnce() -> R) -> R {
    let before = FIRST_HALF_PAIRS.replace(true);
    let result = translate();
    FIRST_HALF_PAIRS.set(before);
    result
}

thread_local! {
    /// Whether a mask operation on numbers read as data is the number it
    /// computes ([`with_mask_ops_on_numbers`]).
    pub(super) static MASK_OPS_ON_NUMBERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `translate` with 32-bit scalar bit operations that structurisation
/// took for lane masks, but whose operands are numbers, read as data as the
/// numbers they compute (`Lower::mask_op_on_numbers`): the translation of a
/// program refused with [`MASK_ELSEWHERE`] and only of such a program, so
/// no program that translated without it changes.
pub(in crate::emit) fn with_mask_ops_on_numbers<R>(translate: impl FnOnce() -> R) -> R {
    let before = MASK_OPS_ON_NUMBERS.replace(true);
    let result = translate();
    MASK_OPS_ON_NUMBERS.set(before);
    result
}

/// Whether programs with console lanes in groups of several host waves take their console
/// threads from a group counter (`ticket`). `VICTORY_THREAD_TICKET=0`: as before.
pub(super) fn ticket_on() -> bool {
    std::env::var_os("VICTORY_THREAD_TICKET").is_none_or(|v| v != "0")
}

pub(in crate::emit) fn host_max_wave() -> u32 {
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
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_BFM64").is_some_and(|v| v == "1"))
}

thread_local! {
    static BFM64: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static IDLE_LDS_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Only for programs whose inactive lanes can reach a widened LDS read with
/// a stale address. Restore the per-program setting even if lowering unwinds.
pub(in crate::emit) fn with_idle_lds_reads<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IDLE_LDS_READS.set(self.0);
        }
    }
    let _restore = Restore(IDLE_LDS_READS.replace(on));
    f()
}

pub(super) fn bfm64_on() -> bool {
    BFM64.get()
}

/// Runs `f` with `s_bfm_b64` lowered, on this thread.
pub(crate) fn with_bfm64<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BFM64.set(self.0);
        }
    }
    let _restore = Restore(BFM64.replace(true));
    f()
}

#[cfg(test)]
thread_local! {
    /// A test's host wave size, for its thread only ([`set_host_max_wave`] is the process's).
    pub(in crate::emit) static TEST_HOST_WAVE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}
