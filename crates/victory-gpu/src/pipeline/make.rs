//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default graphics budget ends half a second after the frame's first
//! wait; parallel waits share that deadline instead of reserving it away
//! from one another. A pass the title runs only once and whose pipeline takes
//! longer is lost. Passes over the screen (no vertex input, no depth) have
//! workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

struct CriticalCompute {
    shader: Arc<Shader>,
    host: Arc<HostPipeline>,
    ms: u64,
    reported: AtomicBool,
}

static CRITICAL_COMPUTE: OnceLock<Vec<CriticalCompute>> = OnceLock::new();

/// Only explicit full title keys are accepted. No speculative inventory
/// expansion; at most sixteen successful compute objects stay resident.
fn critical_keys(value: &str) -> Option<Vec<&str>> {
    let mut keys = Vec::new();
    for key in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return None;
        }
        if !keys.contains(&key) { keys.push(key); }
        if keys.len() > super::library::critical_waits::COMPUTE_CAP { return None; }
    }
    Some(keys)
}

// Borrow the same pre-title book only within one preparation call. The
// appendable book is not kept as an immutable shader backing or pinned
// for gameplay; the caller drops both views and indexes before title startup.
type StartupBook = std::cell::OnceCell<Option<super::known::Kept>>;

fn startup_book(book: &StartupBook) -> Option<&super::known::Kept> {
    book.get_or_init(|| {
        let began = Instant::now();
        let book = super::library::folder().and_then(|dir| super::known::Kept::open(&dir));
        tracing::info!(records = book.as_ref().map_or(0, |book| book.count()),
            ms = began.elapsed().as_millis() as u64, "critical PSO startup book opened once");
        book
    }).as_ref()
}

pub(super) fn prepare_critical() -> ((usize, usize), (usize, usize)) {
    let book = StartupBook::new();
    let compute = prepare_critical_compute(&book);
    let graphics = prepare_critical_graphics(&book);
    (compute, graphics)
}

fn prepare_critical_compute(book: &StartupBook) -> (usize, usize) {
    let value = std::env::var("VICTORY_CRITICAL_COMPUTE_KEYS").unwrap_or_default();
    let Some(keys) = critical_keys(&value) else {
        tracing::warn!("invalid VICTORY_CRITICAL_COMPUTE_KEYS; expected at most 16 full hexadecimal title keys");
        return (0, 1);
    };
    let mut keys: Vec<String> = keys.into_iter().map(str::to_owned).collect();
    super::library::critical_waits::extend(&mut keys, true);
    let total = keys.len();
    if total == 0 { return (0, 0); }
    let seeds = CRITICAL_COMPUTE.get_or_init(|| {
        let Some(book) = startup_book(book) else {
            tracing::warn!("critical compute: pipeline book unavailable");
            return Vec::new();
        };
        let mut seeds = Vec::new();
        let Some(wanted) = keys.iter().map(|key| title_key_bytes(key)).collect::<Option<Vec<_>>>() else {
            return seeds;
        };
        for (key, index) in keys.into_iter().zip(book.exact_compute_indices(&wanted)) {
            if (super::library::critical_waits::enabled() || crate::asked_for!("VICTORY_CRITICAL_COMPUTE_BUILD"))
                && (!crate::host::available_physical_ram().is_some_and(|bytes| bytes >= EXTRA_FREE)
                    || crate::residency::critical_commit()) {
                tracing::warn!(retained = seeds.len(), "critical compute: host memory reserve reached");
                break;
            }
            let Some(shader) = index.and_then(|n| book.critical_shader(n)) else {
                tracing::warn!(title_key = key, "critical compute: exact book entry unavailable");
                continue;
            };
            let p = Pending::new(vec![shader.clone()], None);
            if p.key() != key || p.left_out.is_some() || super::of_builder(&p.shaders) {
                tracing::warn!(title_key = key, "critical compute: request not eligible");
                continue;
            }
            let began = Instant::now();
            // Normal live sampler limit and interner. No driver compilation
            // on a miss, no fake receipt, no changes to the shader itself.
            // A learned one-shot compute producer may never execute again
            // if its first dispatch is lost. Optionally build its exact PSO
            // before title startup when the ordinary library load misses.
            // VICTORY_CRITICAL_COMPUTE_BUILD=1 (off by default).
            let host = catch_unwind(AssertUnwindSafe(|| {
                super::library::live_load_only(|| HostPipeline::new(&p.shaders, None)).or_else(|| {
                    (crate::asked_for!("VICTORY_CRITICAL_COMPUTE_BUILD")
                        && crate::host::available_physical_ram().is_some_and(|bytes| bytes >= EXTRA_FREE)
                        && !crate::residency::critical_commit()).then(|| {
                            super::library::startup_create_reserve(EXTRA_FREE, || HostPipeline::new(&p.shaders, None))
                        }).flatten()
                })
            })).ok().flatten();
            let ms = began.elapsed().as_millis() as u64;
            if let Some(host) = host.filter(|host| host.compute && (host.loaded || crate::asked_for!("VICTORY_CRITICAL_COMPUTE_BUILD"))) {
                tracing::info!(target: "victory_gpu::critical_compute", title_key = key, ms, loaded = host.loaded, "critical compute: live PSO retained");
                seeds.push(CriticalCompute { shader, host: Arc::new(host), ms, reported: AtomicBool::new(false) });
            } else {
                tracing::warn!(title_key = key, ms, "critical compute: live library load unavailable; normal request path preserved");
            }
        }
        seeds
    });
    (seeds.len(), total)
}

/// Same interned immutable shader (not the truncated title key), no
/// graphics state, and no builder or omitted stage. Each title object keeps
/// its own Pending bookkeeping and a strong reference to the live PSO.
pub(super) fn adopt_critical_compute(p: &mut Pending) {
    if !p.compute || p.graphics.is_some() || p.left_out.is_some() || p.packed_provenance != 0 { return; }
    let Some(seeds) = CRITICAL_COMPUTE.get() else { return };
    let [shader] = p.shaders.as_slice() else { return };
    let Some(seed) = seeds.iter().find(|seed| Arc::ptr_eq(&seed.shader, shader)) else { return };
    p.made = Made::Primed(seed.host.clone());
    p.compile_ms.store(seed.ms, Ordering::Relaxed);
    p.worker_done.store(true, Ordering::Release);
    if !seed.reported.swap(true, Ordering::Relaxed) {
        tracing::info!(target: "victory_gpu::critical_compute", title_key = %p.key, "critical compute: exact live request adopted retained PSO");
    }
}

struct CriticalGraphics {
    shaders: Vec<Arc<Shader>>,
    state: Vec<u8>,
    host: Arc<HostPipeline>,
    ms: u64,
    reported: AtomicBool,
}

static CRITICAL_GRAPHICS: OnceLock<std::collections::HashMap<String, CriticalGraphics>> = OnceLock::new();
const GRAPHICS_SEED_CAP: usize = super::library::critical_waits::GRAPHICS_CAP;
const GRAPHICS_KEY_FILE_CAP: u64 = 16 * 1024;

fn title_key_bytes(key: &str) -> Option<[u8; 16]> {
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut bytes = [0; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn graphics_seed_keys(value: &str) -> Option<Vec<(&str, [u8; 16])>> {
    let mut keys = Vec::new();
    for key in value.split_whitespace() {
        let bytes = title_key_bytes(key)?;
        if !keys.iter().any(|(_, prior)| *prior == bytes) {
            keys.push((key, bytes));
        }
        if keys.len() > GRAPHICS_SEED_CAP { return None; }
    }
    Some(keys)
}

/// VICTORY_CRITICAL_GRAPHICS_KEYS_FILE: explicit external list of full title
/// keys, highest priority first, up to 256. Prepare these exact graphics
/// objects before the title starts; live sampler allocation and driver
/// library policy still apply. A cache miss may build the object in this
/// process, including the normal static-sampler bypass. No unsafe load override.
fn prepare_critical_graphics(book: &StartupBook) -> (usize, usize) {
    use std::io::Read;
    let mut value = String::new();
    if let Some(path) = std::env::var_os("VICTORY_CRITICAL_GRAPHICS_KEYS_FILE")
        && (std::fs::File::open(path).and_then(|file| file.take(GRAPHICS_KEY_FILE_CAP + 1).read_to_string(&mut value)).is_err()
            || value.len() as u64 > GRAPHICS_KEY_FILE_CAP)
    {
        tracing::warn!("critical graphics: key file unavailable or exceeds size limit");
        return (0, 1);
    }
    let Some(keys) = graphics_seed_keys(&value) else {
        tracing::warn!("critical graphics: expected up to 256 full hexadecimal title keys");
        return (0, 1);
    };
    let mut merged: Vec<String> = keys.into_iter().map(|(key, _)| key.to_owned()).collect();
    super::library::critical_waits::extend(&mut merged, false);
    let value = merged.join("\n");
    let Some(keys) = graphics_seed_keys(&value) else { return (0, 1) };
    let total = keys.len();
    if total == 0 { return (0, 0); }
    // Keep live diagnostic request/build provenance and its bounded proof
    // samples independent of speculative startup objects.
    if super::packed_provenance::enabled() || crate::host::packed_draw_proof::enabled() {
        tracing::warn!("critical graphics: disabled during packed/recovered stage provenance probes");
        return (0, total);
    }
    let seeds = CRITICAL_GRAPHICS.get_or_init(|| {
        let mut seeds = std::collections::HashMap::new();
        let Some(book) = startup_book(book) else {
            tracing::warn!("critical graphics: pipeline book unavailable");
            return seeds;
        };
        let wanted: Vec<_> = keys.iter().map(|(_, bytes)| *bytes).collect();
        for ((key, _), index) in keys.into_iter().zip(book.exact_title_indices(&wanted)) {
            // These are extra live objects until the title creates its own
            // requests. Preserve a physical RAM reserve and the existing
            // emergency commit floor; a count cap is not a byte guarantee.
            if !crate::host::available_physical_ram().is_some_and(|bytes| bytes >= EXTRA_FREE)
                || crate::residency::critical_commit()
            {
                tracing::warn!(retained = seeds.len(), "critical graphics: host memory reserve reached");
                break;
            }
            let Some((shaders, graphics)) = index.and_then(|n| book.critical_graphics(n)) else {
                tracing::warn!(title_key = key, "critical graphics: exact book entry unavailable");
                continue;
            };
            let p = Pending::new(shaders, Some(graphics));
            if p.key() != key || p.left_out.is_some() || p.compute || super::of_builder(&p.shaders) {
                tracing::warn!(title_key = key, "critical graphics: request not eligible");
                continue;
            }
            let Some(g) = p.graphics.as_deref() else { continue };
            let Some(state) = g.exact_seed_bytes() else { continue };
            let began = Instant::now();
            let span = tracing::debug_span!(target: "victory_gpu::pso", "startup build", title_key = key);
            let _entered = span.enter();
            let host = catch_unwind(AssertUnwindSafe(|| {
                super::library::startup_create_reserve(EXTRA_FREE, || HostPipeline::new(&p.shaders, Some(g)))
            })).ok().flatten();
            let ms = began.elapsed().as_millis() as u64;
            // Do not pin a rectangle whose proper geometry stage failed.
            if let Some(host) = host.filter(|host| !host.compute
                && (g.topology.0 != super::host::RECTANGLES || host.rects))
            {
                tracing::info!(target: "victory_gpu::critical_graphics", title_key = key, ms,
                    loaded = host.loaded, mesh = host.mesh, rects = host.rects, "critical graphics: live PSO retained");
                seeds.insert(key.to_owned(), CriticalGraphics {
                    shaders: p.shaders, state, host: Arc::new(host), ms, reported: AtomicBool::new(false),
                });
            } else {
                tracing::warn!(title_key = key, ms, "critical graphics: full live PSO unavailable; normal request path preserved");
            }
        }
        seeds
    });
    (seeds.len(), total)
}

fn same_seed_shaders<T>(a: &[Arc<T>], b: &[Arc<T>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
}

/// The title key only locates a seed. Ordered interned containers and the
/// complete graphics state must match, including bits lost by a Debug
/// description (e.g. NaN payloads). Keep independent Pending bookkeeping.
pub(super) fn adopt_critical_graphics(p: &mut Pending) {
    if p.compute || p.left_out.is_some() || p.packed_provenance != 0 { return; }
    let Some(seed) = CRITICAL_GRAPHICS.get().and_then(|seeds| seeds.get(p.key())) else { return };
    if !same_seed_shaders(&p.shaders, &seed.shaders)
        || p.graphics.as_deref().and_then(GraphicsState::exact_seed_bytes).as_deref() != Some(seed.state.as_slice())
    {
        return;
    }
    p.made = Made::Primed(seed.host.clone());
    p.compile_ms.store(seed.ms, Ordering::Relaxed);
    p.worker_done.store(true, Ordering::Release);
    if !seed.reported.swap(true, Ordering::Relaxed) {
        tracing::info!(target: "victory_gpu::critical_graphics", title_key = %p.key,
            loaded = seed.host.loaded, "critical graphics: exact live request adopted retained PSO");
    }
}

/// The persisted pipeline name is always the first 32 lowercase hexadecimal
/// digits of its digest. Keep those bytes inline instead of a separately
/// allocated String; consumers still see exactly the old textual identity.
#[derive(Clone, Copy)]
struct InlineKey([u8; 32]);

impl InlineKey {
    fn new(hash: blake3::Hash) -> Self {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(&hash.to_hex().as_bytes()[..32]);
        Self(bytes)
    }
}

impl std::ops::Deref for InlineKey {
    type Target = str;

    fn deref(&self) -> &str {
        // SAFETY: the private constructor only copies hexadecimal ASCII.
        unsafe { std::str::from_utf8_unchecked(&self.0) }
    }
}

impl std::fmt::Display for InlineKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    /// When the last run that drew with it first did ([`library::first_use`]);
    /// `u64::MAX`: not known, or [`first_use_order`] is off.
    first_use: AtomicU64,
    made: Made<HostPipeline>,
    /// A thread is making it ([`Pending::make_with`]); others wait for `made`
    /// or `failed` instead of making it too.
    building: AtomicBool,
    /// The worker has finished its queue accounting; an idle release must
    /// never reset the generation before that point.
    worker_done: AtomicBool,
    in_make: AtomicUsize,
    last_used: AtomicU64,
    evicted: AtomicBool,
    /// Its making ended the thread making it twice ([`reap`], [`rescue`]):
    /// `made` is then never set and no one waits for it.
    failed: AtomicBool,
    /// Made again on a thread with [`RESCUE_STACK`] after its worker ended.
    rescued: AtomicBool,
    /// A one-time scene draw with it was dropped when the frame's shared
    /// scene deadline ended ([`wait_for_worker`]): its next draw waits with a
    /// deadline of its own ([`scene_wait_deadline`]).
    dropped_once: AtomicBool,
    /// A cold compute compile outlived [`WORKER_WAIT_CAP`] while still pending
    /// on a worker: subsequent dispatches skip the 10 s wait so repeated
    /// dispatches across a frame or consecutive frames cannot stack into a
    /// 20-30 s freeze and trip the title's watchdog while the worker finishes.
    compute_wait_expired: AtomicBool,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: InlineKey,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]) or a confirmed
    /// opening-scene / bake producer that must never sit behind cold RT shaders.
    screen: bool,
    /// Confirmed first-scene / bake producer prepared early even on a cold cache.
    scene_input: bool,
    /// One compute program: the frame's own passes (culling, lights, probes,
    /// the air, post-processing), few beside the material draws.
    compute: bool,
    /// Why this pipeline is intentionally skipped (e.g. RT resolve without BVH).
    left_out: Option<&'static str>,
    /// Run by a shader patch ([`runs_patched`]); its dispatches are counted.
    patched: bool,
    /// When a draw or dispatch first asked for it ([`stamp`]; 0: none has),
    /// and when it was put on [`Queue::requested`] (0: it was not). Both for
    /// [`skip_wait`].
    asked_ms: AtomicU64,
    queued_ms: AtomicU64,
    /// How long its last make took, in ms (`u64::MAX`: not made by us yet);
    /// said by [`waits_text`].
    compile_ms: AtomicU64,
    /// When a dropped draw of it was last noted ([`stamp`]): a drop is noted
    /// once in [`NOTE_EVERY_MS`], not once for each of the hundreds of draws.
    noted_ms: AtomicU64,
    /// Diagnostic-only bitset of states observed after a missing dispatch.
    /// Tied to the lifetime of this exact pending pipeline, not its address.
    dispatch_drop_seen: AtomicU8,
    /// Zero unless the optional exact-target live request census selected it.
    pub(super) packed_provenance: u64,
    /// Its second PSO when shader sets are compared (`VICTORY_AB_SHADERS`).
    #[cfg(feature = "ab")]
    pub(super) ab: super::ab_shaders::Slot,
    /// Threads the title waits for that stand on it now, and the pipeline thread
    /// making it (its id; 0: none): see [`Standing`].
    waiters: AtomicU32,
    maker: AtomicU32,
}

/// Whether a compute shader of the pipeline carries `name`, a pipeline from
/// pieces by the book's record of its program (`Shader::has_name`). `name` counts
/// in [`known::names`]; without the title's facts nothing is named.
fn named(shaders: &[Arc<Shader>], name: usize) -> bool {
    let Some(name) = super::known::names().get(name) else { return false };
    shaders.iter().any(|s| s.stage == "compute" && s.has_name(name))
}

/// Shader hashes whose pipelines are left out in every build
/// (`VICTORY_LEAVE_OUT=<16 hex digits>[,..]`; `VICTORY_SKIP_PIPELINES` does
/// the same in diagnostics builds only). Without the variable the list is the
/// title's facts' `leave_out` (`victory_core::title`, the user's `title`
/// folder): a decal heap's defragmentation that hosts of 32 lanes can only run
/// through host waves that meet by spinning, and a heat-haze pass. The
/// variable wins, and an empty one leaves nothing out. (The first took 11.85 ms
/// of the card a frame in the first gameplay area: timing run, 2026-11-26.)
/// The hashes are those of the title's own containers, and a pipeline made
/// from pieces (`VICTORY_PIPELINE_PIECES=1`) is left out when the title's
/// container of the same program is named (`Shader::is`).
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let asked: Vec<String> = match std::env::var("VICTORY_LEAVE_OUT") {
            Ok(set) => set.split(',').map(str::to_owned).collect(),
            Err(_) => victory_core::title::list("leave_out").into_iter().map(str::to_owned).collect(),
        };
        asked
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect()
    })
}

/// The light in the water's volume, in tiles (two programs, `pipeline.water_light` of the
/// title's facts, [`victory_core::title`]; none without them): programs of one 64-lane wave a group, which a
/// host of 32-lane waves gets in the wave-wide form only (`victory_shader::emit`, 4 and 7
/// branches taken wave-wide). In that form they leave whole tiles of open water dark, around
/// boats, along shores and under bridges, and take about 15 ms of the card a frame (RTX 5070,
/// runs r_water1 and r_water3 of 2026-11-26: 25 fps with them, 30 without, the blocks gone;
/// another fork's notes of 2026-11-27 name the same two programs and form). Left
/// out there, the water has no light of its own depth (darker, bluer) and no blocks;
/// `VICTORY_WATER_LIGHT=1` runs them as before.
fn water_light() -> &'static [&'static str] {
    static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("pipeline.water_light"))
}

fn water_light_left_out(shaders: &[Arc<Shader>]) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    !*ASKED.get_or_init(|| std::env::var_os("VICTORY_WATER_LIGHT").is_some_and(|v| v == "1"))
        && victory_shader::emit::host_settings()[0] == 32
        && shaders.iter().any(|s| water_light().iter().any(|h| s.is(h)))
}

/// Programs of 64-lane waves that a host of 32-lane waves gets in the wave-wide form only and
/// that would run for the whole screen or spin, by their containers' hashes: the hair's shadow
/// masks, the water's volumetrics, the decal heap's defragmentation and the two decal programs
/// in groups of 512. The wave-wide forms on together took 25 ms of the card a frame (runs d2
/// to d5, docs/findings.md); which of these it was is not measured one by one, so none runs
/// unless `VICTORY_WIDE_HEAVY=1` asks for them (as before they translated: their dispatches
/// were dropped). The hashes are `pipeline.wide_heavy` of the title's facts; none without them.
fn wide_heavy() -> &'static [&'static str] {
    static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("pipeline.wide_heavy"))
}

fn wide_heavy_left_out(shaders: &[Arc<Shader>]) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    !*ASKED.get_or_init(|| std::env::var_os("VICTORY_WIDE_HEAVY").is_some_and(|v| v == "1"))
        && victory_shader::emit::host_settings()[0] == 32
        && shaders.iter().any(|s| wide_heavy().iter().any(|h| s.is(h)))
}

/// `VICTORY_WATER_RESTORE=1` (off): allow only the exact water compute
/// containers named by the external candidate, with both LDS fixes selected.
/// Do not restore other expensive wave-wide programs or reconstructed aliases.
fn water_restore(shaders: &[Arc<Shader>]) -> bool {
    static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let off = |name| std::env::var_os(name).is_none_or(|v| v.is_empty() || v == "0");
        if std::env::var_os("VICTORY_WATER_RESTORE").is_some_and(|v| v == "1")
            && !victory_shader::patch::on()
            && off("VICTORY_NATIVE_PASSES")
        {
            victory_core::title::list("pipeline.water_restore")
        } else {
            Vec::new()
        }
    });
    matches!(shaders, [s] if s.stage == "compute"
        && list.contains(&s.hash.as_str())
        && (water_light().contains(&s.hash.as_str()) || wide_heavy().contains(&s.hash.as_str()))
        && victory_shader::emit::host_settings()[0] == 32
        && victory_shader::emit::water_restore_selected(&s.container))
}

/// Whether the title's own ray tracing is asked for: its structure builder
/// runs (`VICTORY_BVH_BUILDER=1`), which `VICTORY_RT_NATIVE=1` asks for as
/// well (the title's calls of the builder then also go through
/// `victory_hle::modules::bvh_builder`). With neither, nothing changes.
pub(super) fn builder_asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        ["VICTORY_BVH_BUILDER", "VICTORY_RT_NATIVE"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
    })
}

/// Which of the two ray passes are left out: (resolve, activate rays).
/// With the builder, only `VICTORY_ACTIVATE_RAYS=0` leaves activation out;
/// without it both are left out unless asked for or `reflect_fix` is on.
fn skip_flags(
    builder: bool,
    reflect_fix: bool,
    rt_resolve: Option<std::ffi::OsString>,
    activate: Option<std::ffi::OsString>,
) -> (bool, bool) {
    let off = |v: &Option<std::ffi::OsString>| v.as_ref().is_some_and(|v| v == "0");
    let unset_or_off = |v: &Option<std::ffi::OsString>| v.as_ref().is_none_or(|v| v == "0");
    if builder {
        return (false, off(&activate));
    }
    (!reflect_fix && unset_or_off(&rt_resolve), !reflect_fix && unset_or_off(&activate))
}

#[cfg(test)]
mod skip_tests {
    use super::skip_flags;
    use std::ffi::OsString;

    #[test]
    fn reflect_fix_keeps_both_passes() {
        assert_eq!(skip_flags(false, false, None, None), (true, true));
        assert_eq!(skip_flags(false, true, None, None), (false, false));
        assert_eq!(skip_flags(false, false, Some(OsString::from("1")), None), (false, true));
        assert_eq!(skip_flags(true, false, None, Some(OsString::from("0"))), (false, true));
    }
}

/// The exact original compute container must be eligible for the actual code
/// patch. A matching stock alias or an enabled legacy switch alone is not proof.
fn runs_patched(shaders: &[Arc<Shader>]) -> bool {
    matches!(shaders, [s] if s.stage == "compute" && s.program.is_none()
        && victory_shader::patch::decal_selected(&s.container))
}

/// Immutable admission, including when the host PSO is not ready yet.
pub(super) fn decal_capture_admitted(p: &Pending) -> bool {
    p.patched
}

/// Draws and dispatches asked of pipelines of [`runs_patched`] since the last [`patch_line`].
static PATCHED_ASKED: AtomicU64 = AtomicU64::new(0);

/// The periodic line of the shader patch switches; none with all off.
pub(crate) fn patch_line() -> Option<String> {
    let legacy = victory_shader::patch::on();
    let decal = victory_shader::patch::decal_on();
    let water = victory_shader::patch::tile_alloc_on();
    (legacy || decal || water).then(|| {
        format!(
            "shader patches (VICTORY_SHADER_PATCH={legacy}, VICTORY_DECAL_DEFRAG_PATCH={decal}, VICTORY_WATER_TILE_ALLOC={water}): {} programs patched in translations made since the start; \
             {} dispatches of exact decal patch programs asked for since the last line",
            victory_shader::patch::applied(),
            PATCHED_ASKED.swap(0, Ordering::Relaxed)
        )
    })
}

fn left_out(shaders: &[Arc<Shader>], patched: bool) -> Option<&'static str> {
    if !patched && !leave_out().is_empty() && shaders.iter().any(|s| leave_out().iter().any(|h| s.is(h))) {
        return Some("named in VICTORY_LEAVE_OUT, left out");
    }
    // (the two rules below are about the wave-wide translation: a program with a replacement written for
    // 32 lanes, `replace.rs`, has none of its cost nor its dark blocks)
    let restore_water = water_restore(shaders) || matches!(shaders, [s] if super::replace::installed(&s.hash, s.stage));
    if !restore_water && water_light_left_out(shaders) {
        return Some("the water's tiled light on a host of 32-lane waves (dark blocks; VICTORY_WATER_LIGHT=1 runs it), left out");
    }
    if !patched && !restore_water && wide_heavy_left_out(shaders) {
        return Some("a wave-wide program on a host of 32-lane waves (slow; VICTORY_WIDE_HEAVY=1 runs it), left out");
    }
    // VICTORY_REFLECT_FIX=1 (off by default, read once): without the structure
    // builder, still run the ray resolve and the ray activation passes.
    // The title traces reflections at half rate and these passes fill and
    // upsample the other half; leaving them out left the mirror's image
    // checkerboarded (owner's screenshot, start cell; the dispatch counts in
    // allon-1128-1156 show ~600 indirect passes left out on purpose). Rays
    // find nothing, so the miss stand-in (ambient.rs) still gives the colour.
    // Compiled, not run in the game: the cost is the ~1,000 extra pipelines
    // the cold compiler queue then holds (they are made on workers).
    static SKIP: OnceLock<(bool, bool)> = OnceLock::new();
    let (skip_rt, skip_activate) = *SKIP.get_or_init(|| {
        let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
        skip_flags(builder_asked(), on("VICTORY_REFLECT_FIX"), std::env::var_os("VICTORY_RT_RESOLVE"), std::env::var_os("VICTORY_ACTIVATE_RAYS"))
    });
    if skip_rt && named(shaders, 0) {
        return Some("shades ray-tracing hits without BVH, left out");
    }
    if skip_activate && named(shaders, 1) {
        return Some("ray activation shader without BVH, left out");
    }
    None
}

/// The programs of the first scene's producers, by the hashes of the title's
/// own containers (`Shader::is` also matches them when made from pieces):
/// `pipeline.scene_input` and `draw.bake_geometry` of the title's facts,
/// none without them. The shared geometry of a one-shot ped/decoration bake
/// also identifies pixel-shader variants not present in `draw.bake_pixel`.
fn scene_inputs_from_lists(
    scene: Vec<&'static str>,
    bake_geometry: Vec<&'static str>,
) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(scene.len() + bake_geometry.len());
    for name in scene.into_iter().chain(bake_geometry) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn scene_inputs() -> &'static [&'static str] {
    static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
    LIST.get_or_init(|| {
        scene_inputs_from_lists(
            victory_core::title::list("pipeline.scene_input"),
            victory_core::title::list("draw.bake_geometry"),
        )
    })
}

/// Confirmed first-scene producers. Prepare these at creation even on a cold
/// launch so cutscene lighting, tiling, and bakes never miss their first frame.
fn matches_scene_input(shaders: &[Arc<Shader>], scene: &[&str], bake_pixel: &[&str]) -> bool {
    shaders.iter().any(|s| scene.iter().chain(bake_pixel).any(|h| s.is(h)))
}

fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    matches_scene_input(shaders, scene_inputs(), crate::draw::bake_pixel_shaders())
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    /// The structure builder is off for the run. Do not compile its stages
    /// on a speculative bind or on a warm start: every dispatch drops them.
    pub(super) fn exclude_disabled_builder(&mut self, asked: bool) {
        if !asked {
            self.left_out.get_or_insert("the ray-tracing structure builder is off");
        }
    }

    /// The list bench's host pipeline, given as a worker would have made it; `reloadable` as the
    /// player's triangle pipelines are (`VICTORY_PIPELINE_IDLE_S`).
    #[cfg(test)]
    pub(super) fn bench_made(&mut self, host: HostPipeline, reloadable: bool) {
        self.made = Made::new(reloadable);
        assert!(self.made.set(Some(host)).is_ok(), "a new pending pipeline");
    }

    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        let scene_input = scene_input(&shaders);
        // `VICTORY_SCREEN_RECTS=1` (off unless exactly 1, read once; joins the
        // in-run A/B in diagnostics builds): a full-screen pass drawn as a
        // rectangle list (console topology 19) is a pass over the screen, with
        // the screen workers and `screen_budget` (10 s) instead of
        // `wait_budget` (0.5 s). Their `topology` is never the host's triangle
        // type, so they were taken for material draws and, behind a cold
        // world's pipelines, dropped (`E-GPU-PIPELINE-PIPELINE-PIECES-HAS-HOST`
        // with topology 17 and 1 to 3 vertices). Compiled, not run in the game.
        let rects = crate::asked_for!("VICTORY_SCREEN_RECTS");
        let screen = (graphics.as_ref().is_some_and(|g| g.screen_pass(rects))
            && shaders.iter().all(|s| s.stage != "mesh"))
            || scene_input;
        let patched = runs_patched(&shaders);
        let left_out = left_out(&shaders, patched);
        let compute = matches!(shaders.as_slice(), [cs] if cs.stage == "compute");
        let reloadable = idle_after() != 0 && !compute && !screen && !scene_input
            && graphics.as_ref().is_some_and(|g| g.topology == windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE);
        Pending {
            screen,
            scene_input,
            compute,
            left_out,
            patched,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            first_use: AtomicU64::new(u64::MAX),
            made: Made::new(reloadable),
            building: AtomicBool::new(false),
            worker_done: AtomicBool::new(false),
            in_make: AtomicUsize::new(0),
            last_used: AtomicU64::new(0),
            evicted: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            rescued: AtomicBool::new(false),
            dropped_once: AtomicBool::new(false),
            compute_wait_expired: AtomicBool::new(false),
            key: InlineKey::new(key.finalize()),
            used: AtomicBool::new(false),
            asked_ms: AtomicU64::new(0),
            queued_ms: AtomicU64::new(0),
            compile_ms: AtomicU64::new(u64::MAX),
            noted_ms: AtomicU64::new(0),
            dispatch_drop_seen: AtomicU8::new(0),
            packed_provenance: 0,
            #[cfg(feature = "ab")]
            ab: Default::default(),
            waiters: AtomicU32::new(0),
            maker: AtomicU32::new(0),
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    /// What the host pipeline is made from.
    #[cfg(feature = "ab")]
    pub(super) fn parts(&self) -> (&[Arc<Shader>], Option<&GraphicsState>) {
        (&self.shaders, self.graphics.as_deref())
    }

    /// The host pipeline, if it is made; asks for nothing.
    #[cfg(feature = "ab")]
    pub(super) fn made_now(&self) -> Option<Lease<'_, HostPipeline>> {
        self.made.get().flatten()
    }

    fn make(&self) {
        self.make_with(|| {
            let began = Instant::now();
            let trace = tracing::debug_span!(target: "victory_gpu::pso", "build", title_key = %self.key);
            let _entered = trace.enter();
            tracing::debug!(target: "victory_gpu::pso", at_ms = stamp(), "pipeline build began");
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            let ms = began.elapsed().as_millis() as u64;
            self.compile_ms.store(ms, Ordering::Relaxed);
            super::library::note_time(&self.key, ms);
            made
        });
    }

    /// Makes it with `build` unless made; if another thread is making it, waits
    /// until it is made or given up ([`reap`]). A build that panics completes
    /// the entry as refused (`None`), wakes its waiters and leaves the worker
    /// running: before, the panic ended the worker with the pipeline still
    /// "being made" and `WAITING` never counted down. Ported from DoubleGhosty
    /// 744c09ba (panic) and 5e7faabe (the `building` flag in place of the
    /// `OnceLock`'s own initialisation, so a thread that ends without unwinding
    /// does not hold the pipeline for good). Which thread: any (a worker, or the
    /// title's when [`now`] is asked).
    fn make_with(&self, build: impl FnOnce() -> Option<HostPipeline>) {
        let _inside = self.made.reloadable().then(|| InMake::new(&self.in_make));
        if !self.made.is_set() {
            if self.building.swap(true, Ordering::AcqRel) {
                self.wait_made();
                return;
            }
            let made = match catch_unwind(AssertUnwindSafe(build)) {
                Ok(pipeline) => pipeline,
                Err(_) => {
                    tracing::warn!(
                        shaders = ?self.shaders,
                        id = "E-GPU-PIPELINE-MAKE-BUILD-PANICKED",
                        "host pipeline build panicked: the pipeline is refused"
                    );
                    None
                }
            };
            super::packed_provenance::build(self.packed_provenance, &self.key, made.as_ref(), "live-build-result");
            count_made(made.as_ref());
            let _ = self.made.set(made);
            crate::title_races::pipeline_finished();
            // `now` and `made_here` can finish a requested pipeline before a
            // worker takes its queued entry. The old head is not backlog for
            // another draw: refresh the age hint while holding the queue lock,
            // but only for this uncommon synchronous completion.
            if self.queue_state.load(Ordering::Relaxed) == REQUESTED {
                let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                FRONT_MS.store(queue.front_ms(), Ordering::Relaxed);
            }
        } else {
            // Already published by another maker, which owns the wakeup.
            // A later queue claim must not wake every unrelated PSO waiter.
            return;
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    /// Waits until it is made or given up. Every second, asks for the rescue
    /// of a worker that ended ([`reap`], only with `VICTORY_PIPELINE_RESCUE=1`),
    /// outside [`DONE`]'s lock, which [`give_up`] takes: with no frame budget
    /// (`VICTORY_PIPELINE_WAIT_MS=0`) nothing else would. Ported from
    /// DoubleGhosty 42b95b99.
    fn wait_made(&self) {
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut asked = Instant::now();
        while !self.made.is_set() && !self.failed.load(Ordering::Acquire) {
            // (timed: a notification may come between the test and the wait)
            held = done.wait_timeout(held, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
            if asked.elapsed() >= Duration::from_secs(1) && rescues() {
                drop(held);
                reap();
                asked = Instant::now();
                held = lock.lock().unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// A thread the title waits for stands on `p` (a list thread at a draw or
/// dispatch, the title's thread at the structure builder). While it does,
/// finished pipelines feed the title's watchdog ([`crate::title_races::Held`]),
/// and the worker making `p` runs at the normal priority: the workers are at
/// the lowest or below normal so as not to take the title's time, and a thread
/// of normal priority standing on one of them waited for a thread the system
/// puts behind every other (the boost of a starved draw, [`boosted`], comes
/// after 100 ms and reaches the pipelines taken after it).
struct Standing<'a> {
    p: &'a Pending,
    _held: crate::title_races::Held,
}

impl<'a> Standing<'a> {
    fn new(p: &'a Pending) -> Self {
        // `SeqCst` on both sides ([`make_noted`]): either the maker sees this
        // waiter or this waiter sees the maker.
        p.waiters.fetch_add(1, Ordering::SeqCst);
        let maker = p.maker.load(Ordering::SeqCst);
        if maker != 0 {
            raise(maker);
        }
        Standing { p, _held: crate::title_races::Held::new() }
    }
}

impl Drop for Standing<'_> {
    fn drop(&mut self) {
        self.p.waiters.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Sets pipeline thread `id` to the normal priority; it goes back to its own at
/// the next pipeline it takes ([`worker_loop`]).
fn raise(id: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenThread, SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_SET_LIMITED_INFORMATION};
    // SAFETY: OpenThread takes plain values; the handle is used and closed here.
    unsafe {
        let handle = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, id);
        if !handle.is_null() {
            SetThreadPriority(handle, THREAD_PRIORITY_NORMAL);
            CloseHandle(handle);
        }
    }
}

/// An empty slot can be made, a failed slot stays failed, and a successful
/// slot owns the pipeline. Recording threads take their own Arc before the
/// lock is released; recorded lists independently keep the PSO and root COM
/// objects until their GPU fence has landed (HostList::bind_pipeline).
enum Made<T> {
    Permanent(OnceLock<Option<T>>),
    Reloadable(RwLock<Option<Option<Arc<T>>>>),
    /// A bounded startup seed shared by exact title requests. Like the
    /// permanent slot, this is never eligible for idle eviction.
    Primed(Arc<T>),
}

/// Permanent pipelines keep the original lock-free borrowed readiness path.
/// Only a pipeline eligible for idle release needs an owned recording lease.
pub(crate) enum Lease<'a, T> {
    Permanent(&'a T),
    Reloadable(Arc<T>),
}

impl<T> std::ops::Deref for Lease<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        match self {
            Self::Permanent(value) => value,
            Self::Reloadable(value) => value,
        }
    }
}

impl<T> AsRef<T> for Lease<'_, T> {
    fn as_ref(&self) -> &T { self }
}

impl<T> Made<T> {
    const fn new(reloadable: bool) -> Self {
        if reloadable { Self::Reloadable(RwLock::new(None)) } else { Self::Permanent(OnceLock::new()) }
    }

    fn reloadable(&self) -> bool {
        matches!(self, Self::Reloadable(_))
    }

    fn is_set(&self) -> bool {
        match self {
            Self::Permanent(slot) => slot.get().is_some(),
            Self::Reloadable(slot) => slot.read().unwrap_or_else(|e| e.into_inner()).is_some(),
            Self::Primed(_) => true,
        }
    }

    fn ready_probe(&self, readonly: bool) -> bool {
        if readonly { self.is_set() } else { self.get().is_some() }
    }

    fn get(&self) -> Option<Option<Lease<'_, T>>> {
        match self {
            Self::Permanent(slot) => slot.get().map(|value| value.as_ref().map(Lease::Permanent)),
            Self::Reloadable(slot) => slot.read().unwrap_or_else(|e| e.into_inner()).clone()
                .map(|value| value.map(Lease::Reloadable)),
            Self::Primed(value) => Some(Some(Lease::Permanent(value.as_ref()))),
        }
    }

    fn set(&self, value: Option<T>) -> Result<(), Option<T>> {
        let slot = match self {
            Self::Permanent(slot) => return slot.set(value),
            Self::Reloadable(slot) => slot,
            Self::Primed(_) => return Err(value),
        };
        let mut slot = slot.write().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(value);
        }
        *slot = Some(value.map(Arc::new));
        Ok(())
    }

    /// `eligible` and `reset` run under the same lock as `get`; a reader
    /// can only see the old owned generation or the fully reset slot.
    fn take_idle(&self, eligible: impl FnOnce() -> bool, reset: impl FnOnce()) -> Option<Arc<T>> {
        let Self::Reloadable(slot) = self else { return None; };
        let mut slot = slot.write().unwrap_or_else(|e| e.into_inner());
        let made = slot.as_ref()?.as_ref()?;
        if Arc::strong_count(made) != 1 || !eligible() {
            return None;
        }
        reset();
        slot.take().flatten()
    }
}

/// A maker or a pending draw waiter cannot lose its generation to an idle reset.
struct InMake<'a>(&'a AtomicUsize);

impl<'a> InMake<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count)
    }
}

impl Drop for InMake<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

static WATCHED: Mutex<Vec<Weak<Pending>>> = Mutex::new(Vec::new());

/// Host pipelines the workers and rescues have made since the start (one made
/// by both counts twice) and those let go idle (`VICTORY_PIPELINE_IDLE_S`),
/// for the memory owners line: the driver keeps memory for each alive.
static HOST_MADE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn count_made(made: Option<&HostPipeline>) {
    if made.is_some() {
        HOST_MADE[0].fetch_add(1, Ordering::Relaxed);
    }
}

/// [`HOST_MADE`].
pub(crate) fn host_made_count() -> [u64; 2] {
    HOST_MADE.each_ref().map(|n| n.load(Ordering::Relaxed))
}

/// `VICTORY_PIPELINE_IDLE_S=<seconds>` (0/off by default, read once):
/// release a previously drawn, cheap graphics pipeline after this much
/// idleness. A worker remakes it on demand. Keep scene/screen producers,
/// compute, failures and rescued generations. Never release by elapsed time
/// alone: CPU Arc readers and the recorded list's COM owners remain live.
fn idle_after() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::replay::record::on() {
            return 0;
        }
        std::env::var("VICTORY_PIPELINE_IDLE_S").ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map_or(0, |s| s.saturating_mul(1000))
    })
}

fn idle_eligible(p: &Pending, now: u64, idle: u64) -> bool {
    let last = p.last_used.load(Ordering::Acquire);
    last != 0 && now.saturating_sub(last) >= idle
        // A material that returned after retirement is worth keeping for the
        // rest of this run: reloading it again can block the whole frame.
        && !p.evicted.load(Ordering::Acquire)
        && p.worker_done.load(Ordering::Acquire)
        && p.in_make.load(Ordering::Acquire) == 0
        && !p.failed.load(Ordering::Acquire)
        && !p.rescued.load(Ordering::Acquire)
}

/// The exact loaded object is stronger evidence than a title key's historic
/// timing: a quick compilation, or a driver cache hit outside our library,
/// is not proof that the library can supply this generation again.
fn idle_reload_known(p: &Pending) -> bool {
    if crate::asked_for!("VICTORY_PIPELINE_IDLE_LOADED") {
        p.made.get().flatten().is_some_and(|made| made.loaded)
    } else {
        super::library::cheap_known(&p.key)
    }
}

/// Detach one eligible generation while excluding new readers and removing
/// its old scheduling aliases. The caller holds QUEUE; drop the returned
/// owner outside that lock. Recorded lists keep their own COM references.
fn detach_idle(queue: &mut Queue, p: &Arc<Pending>, now: u64, idle: u64) -> Option<Arc<HostPipeline>> {
    p.made.take_idle(
        || idle_eligible(p, now, idle),
        || {
            queue.remove_aliases(p);
            p.worker_done.store(false, Ordering::Relaxed);
            p.building.store(false, Ordering::Release);
            p.asked_ms.store(0, Ordering::Relaxed);
            p.queued_ms.store(0, Ordering::Relaxed);
            p.evicted.store(true, Ordering::Release);
            p.compute_wait_expired.store(false, Ordering::Release);
            p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        },
    )
}

/// `VICTORY_PIPELINE_IDLE_PRESSURE=1`: only retire idle PSOs when the
/// existing host-memory pressure policy asks us to reclaim memory, or its
/// sampled headroom falls below the compiler's reserve. Do not keep every
/// old PSO resident until the ten-minute mark on a memory-limited PC.
fn idle_pressure() -> bool {
    !crate::asked_for!("VICTORY_PIPELINE_IDLE_PRESSURE")
        || crate::residency::pressured()
        || crate::residency::headroom().is_some_and(|bytes| bytes < extra_free())
}

/// Start a single low-frequency worker from the host sweep. The driver's
/// releases and library checks stay off the recording/submission threads.
pub(crate) fn release_idle() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let idle = idle_after();
        if idle == 0 {
            return;
        }
        if let Err(error) = worker_builder().name("victory-idle-pipelines".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(10));
                #[cfg(feature = "diagnostics")]
                if crate::replay::record::on() {
                    continue;
                }
                if !idle_pressure() || WAITING.load(Ordering::Relaxed) != 0 {
                    continue;
                }
                let now = stamp();
                let watched: Vec<_> = {
                    let mut all = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
                    all.retain(|p| p.strong_count() != 0);
                    all.iter().filter_map(Weak::upgrade).collect()
                };
                let mut taken = Vec::new();
                for p in &watched {
                    if taken.len() == 300 {
                        break;
                    }
                    // Restrict to a prior known-cheap pipeline whose current
                    // creation was also cheap (including metadata and DXIL).
                    if !idle_eligible(p, now, idle) || p.compile_ms.load(Ordering::Relaxed) > 20
                        || !idle_reload_known(p)
                    {
                        continue;
                    }
                    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    if !idle_pressure() || WAITING.load(Ordering::Relaxed) != 0 {
                        break;
                    }
                    if let Some(made) = detach_idle(&mut queue, p, now, idle) {
                        taken.push(made);
                    }
                }
                if !taken.is_empty() {
                    let released = taken.len();
                    HOST_MADE[1].fetch_add(released as u64, Ordering::Relaxed);
                    drop(taken);
                    tracing::info!(released, "idle graphics pipelines released");
                }
            }
        }) {
            tracing::info!(%error, "idle pipeline worker could not start");
        }
    });
}

/// Why a pipeline has no host pipeline (diagnostics): left out on purpose
/// ([`left_out`]), its shaders that do not translate, else "refused" or
/// "being made"; `None` if it has one. (A pipeline left out is never made:
/// it was counted as "being made" in every frame, some 630 indirect
/// ray-tracing resolves a frame in gameplay, while no pipeline was queued.)
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    // Left out on purpose: never queued, so `made` stays empty for good.
    if let Some(why) = p.left_out {
        return Some(format!("left out: {why}"));
    }
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// What a pipeline without a host pipeline is waiting on: left out, queued,
/// in a worker's hands (its draw met the wait budget), or "refused" (made and
/// failed: the host or the translation said why in its own line).
pub(crate) fn state(p: &Pending) -> &'static str {
    if p.left_out.is_some() {
        "left out"
    } else {
        match p.made.get() {
            Some(Some(_)) => "made",
            Some(None) => "refused",
            None if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED => {
                if p.evicted.load(Ordering::Acquire) { "idle" } else { "never queued" }
            }
            None if p.queue_state.load(Ordering::Relaxed) == MAKING => "being made by a worker",
            None => "queued, no worker has it",
        }
    }
}

// Only called with VICTORY_DROP_REASONS=1. This is a sub-census of
// missing-host dispatches, not an additional count of dropped commands.
// Left-out policy is immutable; every other state is an observation *after*
// the failed lookup, since a worker may have changed it in the meantime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DispatchDropState {
    Null,
    LeftOut,
    Refused,
    Idle,
    NeverQueued,
    Making,
    Queued,
    Made,
}

impl DispatchDropState {
    const LABELS: [&'static str; 8] = [
        "null pipeline", "intentionally left out", "refused", "idle",
        "never queued", "making", "queued", "made since lookup",
    ];

    fn observe(p: Option<&Pending>) -> Self {
        match p.map(state) {
            None => Self::Null,
            Some("left out") => Self::LeftOut,
            Some("refused") => Self::Refused,
            Some("idle") => Self::Idle,
            Some("never queued") => Self::NeverQueued,
            Some("being made by a worker") => Self::Making,
            Some("queued, no worker has it") => Self::Queued,
            Some("made") => Self::Made,
            // `state` is exhaustive today; if it grows, do not silently
            // certify a new state as an intentional omission.
            Some(_) => Self::NeverQueued,
        }
    }
}

static DISPATCH_DROP_STATES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static DISPATCH_DROP_DETAILS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn note_dispatch_missing(p: Option<&Pending>, groups: [u32; 3]) {
    let observed = DispatchDropState::observe(p);
    let index = observed as usize;
    DISPATCH_DROP_STATES[index].fetch_add(1, Ordering::Relaxed);
    // The global cap bounds logging even when the title continually makes
    // new pipeline objects. No raw-address set or retained shader reference.
    let Some(p) = p else { return };
    let bit = 1u8 << index;
    if p.dispatch_drop_seen.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
        return;
    }
    if DISPATCH_DROP_DETAILS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < 256).then_some(n + 1)).is_err() {
        return;
    }
    tracing::info!(target: "victory_gpu::frames", key = %p.key,
        shaders = %hashes(p), state = DispatchDropState::LABELS[index],
        policy = p.left_out.unwrap_or("none"), ?groups,
        "missing dispatch host pipeline detail (state observed after lookup)");
}

pub(crate) fn dispatch_drop_line(frames: f64) {
    let counts = DISPATCH_DROP_STATES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    let names: Vec<_> = DispatchDropState::LABELS.iter().zip(counts)
        .filter(|(_, count)| *count != 0)
        .map(|(label, count)| format!("{label} {:.1}/frame", count as f64 / frames.max(1.0)))
        .collect();
    tracing::info!(target: "victory_gpu::frames", "missing dispatch host states (subset of drop reasons): {}",
        if names.is_empty() { "none".to_owned() } else { names.join(", ") });
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// One draw or dispatch that waited for a pipeline, or was dropped for it
/// (the freeze and perf-drop lines name them: [`waits_text`]).
struct Note {
    /// When ([`crate::host::now_us`]).
    at: u64,
    key: String,
    hashes: String,
    waited_ms: u64,
    dropped: bool,
    made: bool,
    compile_ms: Option<u64>,
    /// Where the pipeline stood and why it was not ready.
    why: String,
}

/// The newest notes; a note older than the freeze or window asking is left to age out.
static NOTES: Mutex<VecDeque<Note>> = Mutex::new(VecDeque::new());
const NOTES_KEPT: usize = 256;
/// A waited-for pipeline's dropped draws are noted once in this many ms.
const NOTE_EVERY_MS: u64 = 500;
/// A wait shorter than this is not noted (a load from the library).
const NOTE_WAIT_MS: u64 = 20;

/// Notes a wait of `waited` for `p` that began when it was in queue state `state0`,
/// or a draw dropped for it (`dropped`). Which thread: the waiting one; a lock
/// only for a wait of [`NOTE_WAIT_MS`] or more or a first drop in [`NOTE_EVERY_MS`].
fn note_wait(p: &Pending, state0: u8, waited: Duration, dropped: bool) {
    if dropped {
        let now = stamp();
        let before = p.noted_ms.load(Ordering::Relaxed);
        if now.saturating_sub(before) < NOTE_EVERY_MS
            || p.noted_ms.compare_exchange(before, now, Ordering::Relaxed, Ordering::Relaxed).is_err()
        {
            return;
        }
    } else if waited < Duration::from_millis(NOTE_WAIT_MS) {
        return;
    }
    if !dropped
        && super::library::critical_waits::enabled()
        && (waited >= Duration::from_millis(50) || !p.compute && super::library::critical_waits::sum_enabled())
        && p.left_out.is_none() && p.packed_provenance == 0 && !super::of_builder(&p.shaders)
        && matches!(worker_outcome(p), WorkerOutcome::Ready | WorkerOutcome::Pending) {
        super::library::critical_waits::note(&p.key, p.compute, waited.as_millis().min(u128::from(u64::MAX)) as u64);
    }
    let state = match state0 {
        NOT_QUEUED => "not queued",
        EARLY => "early list, no worker had it",
        REQUESTED => "asked for late, no worker had it",
        _ => "a worker was making it",
    };
    // `Some(None)` means the worker finished but the host refused the PSO.
    // Counting it as made hides a permanently missing first-scene producer.
    let (made, refused, library_loaded) = match p.made.get() {
        Some(Some(host)) => (true, false, if host.loaded { "yes" } else { "no" }),
        Some(None) => (false, true, "unknown"),
        None => (false, false, "unknown"),
    };
    let slow = super::library::slow_ms(&p.key);
    let why = format!(
        "state={state}{} early_list={} slow_mark={} translated={} before_run={} ever_evicted={} library_loaded={}",
        if refused { " refused" } else { "" },
        if super::library::wanted_early(&p.key) { "yes" } else { "no" },
        slow.map_or_else(|| "no".to_string(), |ms| format!("{ms}ms")),
        if p.shaders.iter().all(|s| s.translated.get().is_some_and(Option::is_some)) { "yes" } else { "no" },
        super::library::known_before(&p.key),
        p.evicted.load(Ordering::Acquire),
        library_loaded,
    );
    let compile = p.compile_ms.load(Ordering::Relaxed);
    let note = Note {
        at: crate::host::now_us(),
        key: p.key.to_string(),
        hashes: hashes(p),
        waited_ms: waited.as_millis() as u64,
        dropped,
        made,
        compile_ms: (compile != u64::MAX).then_some(compile),
        why,
    };
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if notes.len() >= NOTES_KEPT {
        notes.pop_front();
    }
    notes.push_back(note);
}

/// What the pipelines waited for since `since` ([`crate::host::now_us`]) were: the
/// total waited and the draws dropped, with the text of the worst `most`
/// (key, the title's shader hashes, time waited, compile time, why not ready).
/// `None` if no draw waited or was dropped.
pub(crate) fn waits_text(since: u64, most: usize) -> Option<(u64, u64, String)> {
    let notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    // (key, waits, ms, drops, last made, the last note's index)
    let mut by: Vec<(&str, u64, u64, u64, usize)> = Vec::new();
    for (i, n) in notes.iter().enumerate().filter(|(_, n)| n.at >= since) {
        match by.iter_mut().find(|b| b.0 == n.key) {
            Some(b) => (b.1, b.2, b.3, b.4) = (b.1 + u64::from(!n.dropped), b.2 + n.waited_ms, b.3 + u64::from(n.dropped), i),
            None => by.push((&n.key, u64::from(!n.dropped), n.waited_ms, u64::from(n.dropped), i)),
        }
    }
    if by.is_empty() {
        return None;
    }
    let (ms, drops) = by.iter().fold((0, 0), |a, b| (a.0 + b.2, a.1 + b.3));
    by.sort_by_key(|b| std::cmp::Reverse(b.2 + b.3));
    let said: Vec<String> = by
        .iter()
        .take(most)
        .map(|&(key, waits, ms, drops, i)| {
            let n = &notes[i];
            format!(
                "{key}[{}] waited={ms}ms x{waits} dropped={drops} made={} compile={} {}",
                n.hashes,
                if n.made { "yes" } else { "no" },
                n.compile_ms.map_or_else(|| "-".to_string(), |c| format!("{c}ms")),
                n.why,
            )
        })
        .collect();
    let more = by.len().saturating_sub(most);
    Some((ms, drops, format!("{}{}", said.join(" | "), if more > 0 { format!(" | +{more} more") } else { String::new() })))
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Wait budget of compute pipelines, apart from the graphics one
/// (`VICTORY_COMPUTE_WAIT_MS=<ms>`, read once; unset or 0: off, compute waits
/// like graphics, as before; capped at 10 s, below the title's 30 s
/// watchdog). Idea from the RAZDA4A-XEN fork: a compute pass the title asks
/// for once on a cold load (a blend-shape map, say) was dropped when the
/// frame's graphics budget was spent, or skipped by `VICTORY_PIPELINE_WAIT_BACKLOG`
/// / `VICTORY_PIPELINE_WAIT_ONCE`, and never asked for again. With this on,
/// those two rules do not apply to compute, and each compute wait takes what
/// is left of its own budget for the frame, not shared with the graphics
/// waits or with other compute waits (two threads with different one-off
/// programs each wait for their own). One thread's waits in a frame add up to
/// at most the budget. Not yet seen in a run.
fn compute_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_COMPUTE_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .min(10_000);
        if millis > 0 {
            tracing::info!(millis, "host compute pipelines wait on their own budget per frame");
        }
        Duration::from_millis(millis)
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Whether the compute programs a draw or dispatch asks for are made before
/// the material draws' pipelines (`VICTORY_PIPELINE_COMPUTE_FIRST=0`: in the
/// order asked, as before). A frame's lighting, probes, air and
/// post-processing are compute programs, a few hundred, recorded after the
/// geometry: behind a first frame's thousand material pipelines they came
/// last, and a cold start drew the geometry with no light in it for minutes.
fn compute_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_COMPUTE_FIRST").is_none_or(|v| v != "0"))
}

/// Whether the early list is made in the order the last run first drew with
/// its pipelines (`VICTORY_PIPELINE_FIRST_USE=0`: in the order the title
/// creates them, as before; a run's list notes the frame and the time each
/// was first requested, `library::note_used`). The title creates its
/// pipelines in the order of its own loading, not of the picture's needs:
/// of 2,600 to 3,000 early pipelines made at 12-14 a second by a cold start,
/// those of the first world frame were somewhere among them, and the world
/// ran dark and dropping draws while the others were made. Within a frame
/// the compute programs (lights, probes, air) go first, as the requested
/// ones do ([`compute_first`]).
fn first_use_order() -> bool {
    crate::toggled!("VICTORY_PIPELINE_FIRST_USE")
}

/// Where `p` stands in the early lists: the frame it was first drawn in
/// last time, then compute programs, then the time within the frame.
/// Those with no time known come last, all level: in the order queued.
fn early_key(p: &Pending) -> (u32, bool, u32) {
    match p.first_use.load(Ordering::Relaxed) {
        u64::MAX => (u32::MAX, true, u32::MAX),
        at => ((at >> 32) as u32, !p.compute, at as u32),
    }
}

/// Queues `p` after the entries that go before it or level with it.
fn insert_early(list: &mut VecDeque<Arc<Pending>>, p: &Arc<Pending>) {
    let key = early_key(p);
    list.insert(list.partition_point(|q| early_key(q) <= key), p.clone());
}

/// When (`crate::host::now_ms` plus one) the draws last waited in vain for a
/// pipeline: the picture is waiting for the workers.
static STARVED_AT: AtomicU64 = AtomicU64::new(0);

/// How long after a wait in vain the workers go on at full strength.
const STARVED_MS: u64 = 3_000;

/// The draw of `p` waited 100 ms or more in vain, or finds the frame's
/// budget spent: the picture is waiting for the workers.
fn note_starved(p: &Pending) {
    if p.made.is_set() {
        return;
    }
    let before = STARVED_AT.swap(crate::host::now_ms() + 1, Ordering::Relaxed);
    if !starved_since(before) {
        // The extra workers sleep until now.
        AVAILABLE.notify_all();
    }
}

fn starved_since(at: u64) -> bool {
    starved_between(at, crate::host::now_ms())
}

/// Whether `now` is within [`STARVED_MS`] of the wait in vain noted as `at`
/// (0: none).
fn starved_between(at: u64, now: u64) -> bool {
    at != 0 && now < at - 1 + STARVED_MS
}

/// Whether the picture is waiting for the workers now: they then work a step
/// above the lowest priority and with more threads, as the title's threads
/// wait for them. `VICTORY_PIPELINE_BOOST=0`: as before, the same workers at the
/// lowest priority however the title fares. A cold start (a new translator
/// or driver, nothing in the library) made 14 pipelines a second in the
/// world, 8 workers sharing the cores with the title's threads at the lowest
/// priority, where it made 18 a second while the title still showed menus.
fn boosted() -> bool {
    boost_on() && starved_since(STARVED_AT.load(Ordering::Relaxed))
}

fn boost_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_BOOST").is_none_or(|v| v != "0"))
}

/// Workers besides the others, awake only while [`boosted`] and while the PC
/// has memory to spare ([`EXTRA_FREE`]): the logical processors the others
/// leave but two, at most six (`VICTORY_PIPELINE_EXTRA=<n>`).
fn extra_workers(base: usize, processors: usize) -> usize {
    let asked = std::env::var("VICTORY_PIPELINE_EXTRA").ok().and_then(|v| v.trim().parse::<usize>().ok());
    asked.unwrap_or_else(|| processors.saturating_sub(base + 2).min(6)).min(32)
}

/// Memory that must be free for an extra worker, or a slow pipeline past
/// [`SLOW_POOR`], to be taken: a compile and a translation take a few
/// hundred MB.
const EXTRA_FREE: u64 = 4 << 30;

/// `VICTORY_PIPELINE_EXTRA_FREE_MB=<n>` (read once; 4096): the memory that
/// must be free for an extra worker. The 4 GB gate can keep the boosted
/// workers asleep in a run whose title holds the rest (a log of 2026-11-27
/// shows "boosted" with only 8 busy while 470 pipelines were requested; the
/// free memory was not logged, so that cause is not proven).
fn extra_free() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICTORY_PIPELINE_EXTRA_FREE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(EXTRA_FREE, |mb| mb << 20)
    })
}

fn free_enough(physical_free: Option<u64>) -> bool {
    physical_free.is_none_or(|free| free >= extra_free())
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Draws and dispatches (direct and indirect) asked of a pipeline left out on
/// purpose ([`left_out`]), since the last [`take_left_out`].
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// See [`LEFT_OUT`] (for the frame line).
pub(crate) fn take_left_out() -> u64 {
    LEFT_OUT.swap(0, Ordering::Relaxed)
}

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Counts as a draw waiting now ([`boosted`]), with none to name.
pub(crate) fn hurry() {
    STARVED_AT.store(stamp(), Ordering::Relaxed);
}

/// Workers making a pipeline now (diagnostics).
static BUSY: AtomicU64 = AtomicU64::new(0);

/// What is queued and what the workers do (diagnostics): the entries of each
/// list (an early one asked for since is counted until a worker skips it).
#[cfg(feature = "diagnostics")]
pub(crate) fn queue_line() -> String {
    let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    format!(
        "host pipeline queue: {} screen, {} compute, {} requested, {} early, {} slow ({} of them being made); {} workers busy{}",
        queue.screen.len(),
        queue.compute.len(),
        queue.requested.len(),
        queue.early.len(),
        queue.slow.len(),
        queue.slow_now,
        BUSY.load(Ordering::Relaxed),
        if boosted() { ", boosted" } else { "" }
    )
}

/// The host pipeline if it is made (or is made within its wait budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<Lease<'_, HostPipeline>> {
    ready_with_scene_wait(p, scene_waits)
}

fn ready_with_scene_wait(p: &Arc<Pending>, scene_wait: impl Fn() -> bool) -> Option<Lease<'_, HostPipeline>> {
    if p.left_out.is_some() {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if p.patched {
        PATCHED_ASKED.fetch_add(1, Ordering::Relaxed);
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    let watch = p.made.reloadable();
    if watch {
        // (The system's tick, a few nanoseconds where the performance counter is 25: each
        // draw of each list thread asks, and the idle time it is compared with is seconds.
        // Read before it is written: the word moves once a tick.)
        let now = crate::host::coarse_ms().max(1);
        if p.last_used.load(Ordering::Relaxed) < now {
            p.last_used.fetch_max(now, Ordering::Release);
        }
    }
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
        if watch {
            let mut all = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
            if all.len() < 100_000 {
                all.push(Arc::downgrade(p));
            }
        }
    }
    // Acquire the recording lease in the same read that checks readiness.
    // An eviction between two independent reads must not drop a draw.
    if let Some(ready) = p.made.get() {
        return ready;
    }
    // Protect the slow path through its final read, even if a caller waits
    // longer than the configured idle interval.
    let _waiting = watch.then(|| InMake::new(&p.in_make));
    if let Some(ready) = p.made.get() {
        return ready;
    }
    {
        // (Noted on every call until it is: beside `used` above, a second
        // thread could find `used` set and the time not yet.)
        let first = p.asked_ms.load(Ordering::Relaxed) == 0
            && p.asked_ms.compare_exchange(0, stamp(), Ordering::Relaxed, Ordering::Relaxed).is_ok();
        start(p, REQUESTED);
        if p.evicted.load(Ordering::Acquire) {
            // The material has drawn before; its reload is not a speculative
            // cold draw that may be skipped by the frame's shared budget.
            wait_for_worker(p, Instant::now() + WORKER_WAIT_CAP, true);
            return p.made.get().flatten();
        }
        match worker_wait_kind(p, scene_wait(), compute_waits(), depth_only_waits()) {
            WorkerWait::Scene => {
                // Graphics and compute producers named in the scene list
                // share one deadline, even if lists of different frames
                // arrive out of order on recording workers.
                let deadline = scene_wait_deadline(p, Instant::now(), || {
                    scene_deadline(crate::frame::current(), Instant::now())
                });
                wait_for_worker(p, deadline, true);
            }
            WorkerWait::Compute => {
                if !p.compute_wait_expired.load(Ordering::Acquire) {
                    // Share the frame's 10 s cap with scene waits so multiple
                    // dispatches in one frame cannot stack into 20+ s freezes.
                    let deadline = scene_deadline(crate::frame::current(), Instant::now());
                    wait_for_worker(p, deadline, false);
                }
            }
            WorkerWait::Budget => {
                made_here(p);
                if !p.made.is_set() {
                    wait(p, crate::frame::current(), first);
                }
            }
        }
    }
    p.made.get().flatten()
}

/// `VICTORY_PIPELINE_WAIT_SELF=1` (off unless exactly 1, read once; joins the
/// in-run A/B in diagnostics builds): a draw whose pipeline no worker has
/// begun makes it itself, when an earlier run drew with it and it was not slow
/// ([`super::library::cheap_known`]: a load from the pipeline library) and its
/// shaders are translated, instead of waiting in the line of the requested
/// ones. The line is first come first served, with the pipelines of the
/// world's first frames in front of a wanted one, and the budget of 500 ms a
/// frame was spent on waiting for a load that takes milliseconds when asked
/// (the freezes of 29/11 of up to 540 ms in "waiting for a host pipeline (the
/// frame's budget)"). It runs on the thread of the draw, a list thread of ours
/// with the thin path, never longer than a compile known to be under a second;
/// a pipeline a worker holds is waited for, as before (`make_with` lets only
/// one thread build). The queue entry stays: the worker that pops it finds it
/// made and counts it down. Compiled, not run in the game.
fn made_here(p: &Pending) {
    if p.queue_state.load(Ordering::Relaxed) == MAKING
        || !crate::asked_for!("VICTORY_PIPELINE_WAIT_SELF")
        || p.shaders.is_empty()
        || !p.shaders.iter().all(|s| s.translated.get().is_some())
        || !super::library::cheap_known(&p.key)
    {
        return;
    }
    let _standing = Standing::new(p);
    p.make();
}

/// The longest a dispatch waits for its compute pipeline ([`compute_waits`]):
/// below the title's 30 s watchdog, which ends the run.
const WORKER_WAIT_CAP: Duration = Duration::from_secs(10);

/// Whether a dispatch waits for its compute pipeline until a worker has made
/// it (or [`WORKER_WAIT_CAP`]), whatever the frame's budget
/// ([`wait_budget`]): `VICTORY_PIPELINE_COMPUTE_WAIT=1` (off unless exactly 1,
/// read once; with it unset a dispatch waits within the budget and is dropped
/// after it, as before; the older `VICTORY_COMPUTE_WAIT_MS` budget still
/// applies when this one is off). A dropped draw is drawn again in the next
/// frame; a dropped dispatch may not be: the title runs some compute passes
/// once, when a scene changes, and what they leave is read as long as the
/// scene lasts. Ported from DoubleGhosty 2a1965f2 (a compute program met for the
/// first time took 4.4 s to make there, its one dispatch was dropped after
/// the half second, and the picture stayed wrong for minutes) and 700fc784
/// (the same for a producer of head mappings); unlike theirs, the caller
/// waits for a WORKER and never compiles on the title's own thread, which has
/// the watchdog. A wait of seconds once (the library has it on the next run)
/// against a picture wrong until the scene ends. Compiled, not run in the game.
fn compute_waits() -> bool {
    crate::asked_for!("VICTORY_PIPELINE_COMPUTE_WAIT")
}

/// `VICTORY_SCENE_PIPELINE_WAIT=1` (off unless exactly 1, read once): wait for
/// the worker making a confirmed one-time scene producer independently of the
/// material graphics wait budget and queue backlog. Its draw may never recur:
/// skipping a lighting-table or decoration bake leaves its output unwritten.
/// All these waits share a 10 s frame deadline, below the title's watchdog.
fn scene_waits() -> bool {
    crate::asked_for!("VICTORY_SCENE_PIPELINE_WAIT")
}

/// VICTORY_DEPTH_ONLY_PIPELINE_WAIT=1: give depth-only shadow/prepass draws
/// the bounded scene wait (VODKA 08aa0a4). Keep the existing shared frame
/// deadline and worker-only compilation rather than waiting without a cap.
fn depth_only_waits() -> bool {
    crate::asked_for!("VICTORY_DEPTH_ONLY_PIPELINE_WAIT")
}

#[derive(Debug, PartialEq, Eq)]
enum WorkerWait {
    Scene,
    Compute,
    Budget,
}

#[derive(Debug, PartialEq, Eq)]
enum WorkerOutcome {
    Ready,
    Refused,
    Failed,
    Pending,
}

fn worker_outcome(p: &Pending) -> WorkerOutcome {
    match p.made.get() {
        Some(Some(_)) => WorkerOutcome::Ready,
        Some(None) => WorkerOutcome::Refused,
        None if p.failed.load(Ordering::Acquire) => WorkerOutcome::Failed,
        None => WorkerOutcome::Pending,
    }
}

fn worker_wait_kind(p: &Pending, scene: bool, compute: bool, depth: bool) -> WorkerWait {
    if (p.scene_input && scene) || (depth && p.graphics.as_ref().is_some_and(|g| g.depth_only())) {
        WorkerWait::Scene
    } else if p.compute && compute {
        WorkerWait::Compute
    } else {
        WorkerWait::Budget
    }
}

/// The deadline of a one-time scene draw's wait: the frame's shared one
/// ([`scene_deadline`]), unless a draw with the same pipeline was already
/// dropped at it. Then the wait has [`WORKER_WAIT_CAP`] of its own: a frame
/// whose first producers took the shared 10 s would otherwise drop it again,
/// and the target it writes once (skin decorations, env BRDF / area light /
/// hair LUTs) stays black. Ported from larp `dropped_once` (gamingwithhomie/larp
/// #335): a pipeline dropped once gets the full wait on its next use.
fn scene_wait_deadline(p: &Pending, now: Instant, shared: impl FnOnce() -> Instant) -> Instant {
    if p.dropped_once.load(Ordering::Relaxed) {
        now + WORKER_WAIT_CAP
    } else {
        shared()
    }
}

struct SceneFrameDeadlines {
    newest: u64,
    started: VecDeque<(u64, Instant)>,
}

fn scene_deadline(frame: u64, now: Instant) -> Instant {
    static FIRST: Mutex<SceneFrameDeadlines> = Mutex::new(SceneFrameDeadlines { newest: 0, started: VecDeque::new() });
    let mut first = FIRST.lock().unwrap_or_else(|e| e.into_inner());
    scene_deadline_from(&mut first, frame, now)
}

fn scene_deadline_from(first: &mut SceneFrameDeadlines, frame: u64, now: Instant) -> Instant {
    // A list from an older frame can reach this worker after a newer frame.
    // Keep its original absolute deadline; do not discard its one-shot LUT
    // solely because the other recording worker arrived first.
    if let Some(&(_, since)) = first.started.iter().find(|&&(f, _)| f == frame) {
        return since + WORKER_WAIT_CAP;
    }
    // Cap retained frames while covering at least ten seconds of 60 FPS
    // frame numbers. Once a frame falls outside this window, never renew a
    // previously expired deadline for that very old frame.
    const WINDOW: u64 = 1024;
    if frame < first.newest.saturating_sub(WINDOW) {
        return now;
    }
    first.newest = first.newest.max(frame);
    first.started.push_back((frame, now));
    let oldest = first.newest.saturating_sub(WINDOW);
    first.started.retain(|&(f, _)| f >= oldest);
    now + WORKER_WAIT_CAP
}

/// Waits for a worker until an absolute deadline. A worker
/// given up ([`give_up`]) ends the wait. Scene producers share one deadline;
/// compute pipelines keep their existing independent 10 s cap.
fn wait_for_worker(p: &Pending, deadline: Instant, scene: bool) {
    let state0 = p.queue_state.load(Ordering::Relaxed);
    let reload = p.evicted.load(Ordering::Acquire);
    let _span = crate::timeline::span(if reload {
        "waiting for an idle graphics pipeline reload (up to 10 s)"
    } else if scene {
        "waiting for a host scene pipeline (up to 10 s)"
    } else {
        "waiting for a host compute pipeline (up to 10 s)"
    });
    let _standing = Standing::new(p);
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut reaped = Instant::now();
    while !p.made.is_set() && !p.failed.load(Ordering::Acquire) {
        let rest = deadline.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest.min(Duration::from_secs(1))).unwrap_or_else(|e| e.into_inner()).0;
        // The independent scene/compute wait bypasses `wait`, which normally
        // tells the extra pipeline workers when a frame is starved. Keep that
        // signal alive while this producer is still pending: a worker already
        // making another cold pipeline may otherwise leave the extra workers
        // asleep for the entire wait, even though this request is queued.
        if started.elapsed() >= Duration::from_millis(100)
            && !p.made.is_set()
            && !p.failed.load(Ordering::Acquire)
        {
            note_starved(p);
        }
        if rescues() && reaped.elapsed() >= Duration::from_secs(1) {
            drop(held);
            reap();
            reaped = Instant::now();
            held = lock.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
    drop(held);
    let waited = started.elapsed();
    note_wait(p, state0, waited, false);
    let outcome = worker_outcome(p);
    if outcome != WorkerOutcome::Ready {
        if scene && !reload && outcome == WorkerOutcome::Pending {
            p.dropped_once.store(true, Ordering::Relaxed);
        } else if !scene && !reload && outcome == WorkerOutcome::Pending && waited >= WORKER_WAIT_CAP / 2 {
            // Once a cold compute pipeline has already received a substantial
            // wait without finishing, let the frame move on while the worker
            // completes it in the background; `p.made.get()` picks it up as
            // soon as it lands.
            p.compute_wait_expired.store(true, Ordering::Release);
        }
        if scene {
            tracing::warn!(
                ms = waited.as_millis() as u64,
                pipeline = %p.key,
                reason = ?outcome,
                reload,
                id = "E-GPU-PIPELINE-MAKE-SCENE-WAIT-ENDED",
                "a scene or idle-pipeline draw waited for its host pipeline but none was made (timeout, failed or refused): the draw is dropped"
            );
        } else {
            tracing::warn!(
                ms = waited.as_millis() as u64,
                pipeline = %p.key,
                reason = ?outcome,
                id = "E-GPU-PIPELINE-MAKE-COMPUTE-WAIT-ENDED",
                "a dispatch waited for its compute pipeline but none was made (timeout, failed or refused, wait capped at 10 s): the dispatch is dropped"
            );
        }
    } else if waited >= Duration::from_millis(500) {
        tracing::info!(ms = waited.as_millis() as u64, pipeline = %p.key, kind = if reload { "reload" } else if scene { "scene" } else { "compute" }, "a draw or dispatch waited for its host pipeline");
    }
}

/// [`crate::host::now_ms`], never 0 (its first call returns 0): 0 stands for
/// "never" where these are kept.
fn stamp() -> u64 {
    crate::host::now_ms().max(1)
}

/// How long ago `then` ([`stamp`]) was; `None` for 0.
fn since(then: u64, now: u64) -> Option<Duration> {
    (then != 0).then(|| Duration::from_millis(now.saturating_sub(then)))
}

/// Why [`wait`] does not wait ([`skip_wait`]).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Skip {
    /// It was first asked for longer ago than a frame's budget.
    Old,
    /// No worker has it, and the oldest requested pipeline no worker has
    /// taken has stood for longer than a frame's budget.
    Behind,
}

/// Whether a wait for a pipeline can be given up before it begins, because it
/// cannot end within `budget`: `in_hand` is whether a worker is making it,
/// `front` how long the oldest entry of [`Queue::requested`] has stood there
/// (`None`: the list is empty), `asked` how long ago it was first asked for
/// (`None`: just now).
///
/// A pipeline that was asked for a whole budget ago was waited for then (or
/// was skipped for the reason below) and is still not made: a wait in every
/// later frame only holds the list. And while the front of the line has stood
/// a whole budget with no worker free for it, one behind it that no worker has
/// begun cannot be made in a budget either. A burst of new pipelines on a warm
/// cache has a young front (the workers take them within milliseconds), so its
/// first uses keep their waits; the length of the line says nothing of that
/// and is not asked.
fn skip_wait(in_hand: bool, front: Option<Duration>, asked: Option<Duration>, budget: Duration) -> Option<Skip> {
    if asked.is_some_and(|asked| asked > budget) {
        Some(Skip::Old)
    } else if !in_hand && front.is_some_and(|front| front > budget) {
        Some(Skip::Behind)
    } else {
        None
    }
}

/// When the oldest entry of [`Queue::requested`] was put there ([`stamp`]; 0:
/// the list is empty). Written under [`QUEUE`]'s lock, read by [`wait`]
/// without it.
static FRONT_MS: AtomicU64 = AtomicU64::new(0);

/// Whether [`wait`] counts what it does and says so every few seconds:
/// `VICTORY_PIPELINE_WAIT_ONCE=1` or `=count` (the latter changes nothing
/// else, for the run to compare with).
fn waits_counted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_ONCE").is_some_and(|v| v == "1" || v == "count"))
}

/// Since the last line of [`waits_said`]: waits begun, microseconds waited,
/// waits that ended with the budget and no pipeline, waits not begun for
/// [`Skip::Old`], for [`Skip::Behind`], and those of the latter that were the
/// pipeline's first use.
static WAITS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// One line of [`WAITS`] at most every five seconds, from the thread that
/// ends a wait then (a list thread of ours, or a recording thread).
fn waits_said() {
    static SAID_MS: AtomicU64 = AtomicU64::new(0);
    let (now, last) = (stamp(), SAID_MS.load(Ordering::Relaxed));
    if now.saturating_sub(last) < 5_000 || SAID_MS.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let n: Vec<u64> = WAITS.iter().map(|n| n.swap(0, Ordering::Relaxed)).collect();
    tracing::info!(
        "waits for host pipelines by draws and dispatches in the last {:.1} s: {} begun, {} ms waited in all, {} ended with \
         the budget and no pipeline; not waited for: {} first asked for longer ago than the budget, {} behind a line that \
         stood longer than the budget ({} of them a first use); {} being made (VICTORY_PIPELINE_WAIT_ONCE=1 leaves those \
         waits out, =count only counts)",
        now.saturating_sub(last) as f64 / 1e3,
        n[0],
        n[1] / 1000,
        n[2],
        n[3],
        n[4],
        n[5],
        waiting(),
    );
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    if !p.made.is_set() {
        let _span = crate::timeline::span("a pipeline made or waited for by a thread of the title's");
        let _standing = Standing::new(p);
        p.make();
    }
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it),
/// or if it is a confirmed opening-scene / bake producer.
pub(crate) fn early(p: &Arc<Pending>) {
    if p.left_out.is_some() || matches!(p.made, Made::Primed(_)) {
        return;
    }
    if !p.shaders.is_empty() && (p.scene_input || super::library::wanted_early(&p.key)) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        if first_use_order() {
            // A legacy inventory entry without timing is still learned work,
            // distinct from a speculative bind of an unseen pipeline.
            p.first_use.store(super::library::first_use(&p.key).min(u64::MAX - 1), Ordering::Relaxed);
        }
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
}

/// Queues `p` for the workers at once, ahead of any draw or dispatch: for
/// pipelines that are all needed in the same instant (the structure
/// builder's, which run all or none). Nothing waits here; [`now`] waits
/// for one a worker has begun and makes one no worker has taken yet.
///
/// The builder's were made by [`now`] alone at first: one after the other
/// on the title's recording thread at the first builder dispatch, some
/// fifty programs at two to four a second on a cache that had none of
/// them. The frame stood for 32 s and the title's own watchdog (30 s)
/// ended the run.
pub(super) fn ahead(p: &Arc<Pending>) {
    // (One left out on purpose is never made; one without shaders has
    // nothing to make.)
    if p.left_out.is_some() || p.shaders.is_empty() {
        return;
    }
    start(p, REQUESTED);
}

/// At the title's bind of a pipeline no draw has asked for yet
/// (`VICTORY_THIN_PIPELINE_AHEAD`): queues it at the early priority, below
/// every pipeline a draw or dispatch asked for, so that idle workers make it
/// before the translating threads reach the draw, and a draw that does reach
/// it promotes it as usual. It is never a request: `queued_ms` and
/// `asked_ms` stay unset, so the budget and the queue's age stamp
/// ([`FRONT_MS`]) see only real asks. Never makes on the caller (a title
/// recording thread) when no worker runs. With a backlog limit set
/// (`VICTORY_PIPELINE_WAIT_BACKLOG`) it stops at half of it, so the binds of
/// a first world frame cannot push the count of waiting pipelines past the
/// limit and make every real draw skip its wait.
pub(super) fn bound_ahead(p: &Arc<Pending>) {
    // This is only a readiness probe, not a recording lease. Avoid an
    // unnecessary Arc increment/decrement for reloadable ready pipelines.
    if p.left_out.is_some() || p.shaders.is_empty() || p.made.ready_probe(super::pso_readonly_probe()) || !workers() {
        return;
    }
    if backlog().is_some_and(|most| WAITING.load(Ordering::Relaxed) >= most / 2) {
        return;
    }
    start(p, EARLY);
}

/// `VICTORY_PIPELINE_WAIT_COLD_MS=<ms>` (read once; unset: no separate budget):
/// the budget of a draw whose pipeline no earlier run drew with, or that took
/// long to make ([`super::library::cheap_known`] is false): a compile, not a
/// load from the library, which the draw cannot expect within a few
/// milliseconds. Past it the draw is left out for this frame, as past the
/// frame's budget: the object it draws is missing from the picture until its
/// pipeline is made (a few frames to some seconds; the next draw of it
/// finds the pipeline when it is). Never above `VICTORY_PIPELINE_WAIT_MS`;
/// passes over the screen and compute programs keep their own budgets.
fn cold_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_COLD_MS").ok().and_then(|v| v.trim().parse::<u64>().ok());
        if let Some(millis) = millis {
            tracing::info!(millis, "host pipelines that are no load from the library wait this long a frame at most");
        }
        millis.map(Duration::from_millis)
    })
}

/// The shared graphics budget is time since the frame's first wait: every
/// thread may wait for its pipeline until that deadline. Reserving the whole
/// budget for one waiter dropped parallel draws before their budget expired.
/// Time between waits counts too, so later waits get less than under the old
/// sum of completed waits. `VICTORY_PIPELINE_WAIT_DEADLINE=0` restores that
/// reservation; `VICTORY_PIPELINE_WAIT_SHARED=0` keeps its unreserved sum.
/// Read once, and joins the in-run A/B in diagnostics builds. Screen passes
/// and compute keep their own rules. The effect in the game is not measured.
fn deadline_budget() -> bool {
    crate::toggled!("VICTORY_PIPELINE_WAIT_DEADLINE")
}

/// Whether the frame's budget is one for all threads together. Graphics
/// uses [`deadline_budget`]; without it, and for screen passes, a waiter
/// reserves what is left and gives back what it did not use. Counted only
/// when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Time left from this frame's first wait. Called under its budget lock by
/// list threads; an older frame arriving late cannot restart either budget.
/// Each pipeline's budget applies to the same start, including a cold one.
fn deadline_left(first: &mut (u64, Option<Instant>), frame: u64, now: Instant, budget: Duration) -> Duration {
    if first.1.is_some() && frame < first.0 {
        return Duration::ZERO;
    }
    if first.0 != frame {
        *first = (frame, None);
    }
    let began = *first.1.get_or_insert(now);
    budget.saturating_sub(now.saturating_duration_since(began))
}

/// `VICTORY_PIPELINE_WAIT_BACKLOG=n` (read once, unset by default): past
/// `n` pipelines queued, a draw's pipeline is not waited for at all and the
/// draw is dropped at once, as it is when the budget runs out. Unset, every
/// draw waits as before.
fn backlog() -> Option<u64> {
    static MOST: OnceLock<Option<u64>> = OnceLock::new();
    *MOST.get_or_init(|| {
        let most = std::env::var("VICTORY_PIPELINE_WAIT_BACKLOG").ok().and_then(|v| v.trim().parse::<u64>().ok());
        if let Some(most) = most {
            tracing::info!(most, "host pipelines are not waited for while more than this many are queued");
        }
        most
    })
}

/// Waits for `p` while frame `frame` has budget left; `first` is whether this
/// is the first time a draw or dispatch asks for it.
fn wait(p: &Pending, frame: u64, first: bool) {
    let state0 = p.queue_state.load(Ordering::Relaxed);
    let compute = p.compute && !compute_budget().is_zero();
    let screen = !compute && p.screen && screens_first();
    let budget = if compute {
        compute_budget()
    } else if screen {
        screen_budget()
    } else if let Some(cold) = cold_budget().filter(|_| !super::library::cheap_known(&p.key)) {
        wait_budget().min(cold)
    } else {
        wait_budget()
    };
    if budget.is_zero() {
        return;
    }
    // with more queued than the workers can make within the budget, the
    // pipeline asked for here will not arrive in time, and waiting only
    // costs the frame: run 5 spent the whole 500 ms in every frame for two
    // minutes while 470 were queued (about 290 ms a frame, two frames in
    // the line), run 10 sat at 3 fps with 600 queued. passes over the
    // screen keep their own budget and workers.
    if !screen && !compute && backlog().is_some_and(|most| WAITING.load(Ordering::Relaxed) > most) {
        return;
    }
    // `VICTORY_PIPELINE_WAIT_ONCE=1` (off by default): a wait that cannot end
    // within the budget is not begun ([`skip_wait`]). Without it a thread
    // takes what is left of the frame's budget in every frame in which a
    // pipeline it draws with is unmade, whether or not a worker has it: the
    // list stands, the line behind it does, and the title waits at its
    // present. Up to about 215 ms a frame while pipelines asked for long ago
    // are unmade (run of 2026-11-26 with the title's ray tracing, the same
    // place before and after its queue ran empty: list threads 780 to 260 ms a
    // frame, the title at its presents 258 to 41 ms). A cold pipeline first
    // asked for while the workers keep up still costs one wait of up to the
    // budget, as before: of the two rules only the one about the line applies
    // to a first use, and a pass the title runs once is never asked for a
    // second time, so the rule about age cannot lose it. Passes over the
    // screen keep their own budget. Compiled and tested, not yet seen in a
    // run; the line of [`waits_said`] is what a run shows it by.
    let counted = !screen && waits_counted();
    if !screen && !compute && p.made.get().is_none() && crate::asked_for!("VICTORY_PIPELINE_WAIT_ONCE") {
        let now = stamp();
        let skip = skip_wait(
            p.queue_state.load(Ordering::Relaxed) == MAKING,
            since(FRONT_MS.load(Ordering::Relaxed), now),
            since(p.asked_ms.load(Ordering::Relaxed), now),
            budget,
        );
        if let Some(skip) = skip {
            note_wait(p, state0, Duration::ZERO, true);
            if counted {
                WAITS[if skip == Skip::Old { 3 } else { 4 }].fetch_add(1, Ordering::Relaxed);
                if skip == Skip::Behind && first {
                    WAITS[5].fetch_add(1, Ordering::Relaxed);
                }
                waits_said();
            }
            return;
        }
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    // (0 graphics, 1 screen passes, 2 compute.) Compute never reserves the
    // budget for the others: it counts what it waited, after the wait.
    static SPENT: [Mutex<(u64, Duration)>; 3] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 3];
    let spent_of = &SPENT[if compute { 2 } else { usize::from(screen) }];
    let shared = !compute && shared_budget();
    let deadline = shared && !screen && deadline_budget();
    let (left, timed_from) = if deadline {
        // One budget for the frame whose waits all end at the same time.
        // (From the frame's first wait, each pipeline's own budget: a compile
        // that is not known to be a load ends sooner than the others.)
        static FIRST: Mutex<(u64, Option<Instant>)> = Mutex::new((u64::MAX, None));
        let mut first = FIRST.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        (deadline_left(&mut first, frame, now, budget), Some(now))
    } else {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // The budget is the newest frame's, as in [`deadline_left`]: a thread still recording
        // an older frame once a newer one has begun used to reset the count to its own frame,
        // waited a whole budget, and was reset back by the next thread of the newer frame, which
        // waited another (larp a17f1384). Such a thread gets nothing and leaves the count alone.
        // `u64::MAX` is no frame yet. `VICTORY_PIPELINE_WAIT_OLDER=0` restores the reset.
        // Only a shared budget is the frame's: compute and the passes over the screen wait their
        // own budget each, and a zero here would drop the older frame's dispatch or pass outright,
        // so they wait it whole and leave the newer frame's count alone.
        if spent.0 != u64::MAX && frame < spent.0 && crate::toggled!("VICTORY_PIPELINE_WAIT_OLDER") {
            (if shared { Duration::ZERO } else { budget }, None)
        } else {
            if spent.0 != frame {
                *spent = (frame, Duration::ZERO);
            }
            let left = budget.saturating_sub(spent.1);
            if shared {
                spent.1 += left;
            }
            (left, None)
        }
    };
    if left.is_zero() {
        // The frame's budget is spent, and this draw is dropped.
        note_wait(p, state0, Duration::ZERO, true);
        note_starved(p);
        return;
    }
    // (Named for the freeze watchdog and the flight recorder: a list thread that stands here is
    // waiting for a worker.)
    let _span = crate::timeline::span(if compute {
        "waiting for a host compute pipeline (the frame's budget)"
    } else if screen {
        "waiting for a host pipeline of a pass over the screen (its own budget)"
    } else {
        "waiting for a host pipeline (the frame's budget)"
    });
    let _standing = Standing::new(p);
    // A deadline also counts scheduling and phase setup before the condvar wait.
    let started = timed_from.unwrap_or_else(Instant::now);
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut reaped = Instant::now();
    while p.made.get().is_none() && !p.failed.load(Ordering::Acquire) {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest.min(Duration::from_secs(1))).unwrap_or_else(|e| e.into_inner()).0;
        // With `VICTORY_PIPELINE_RESCUE=1`, a worker that ended is found every
        // second ([`reap`], outside [`DONE`]'s lock, which [`give_up`] takes).
        if rescues() && reaped.elapsed() >= Duration::from_secs(1) {
            drop(held);
            reap();
            reaped = Instant::now();
            held = lock.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
    drop(held);
    let waited = started.elapsed().min(left);
    note_wait(p, state0, waited, false);
    if counted {
        WAITS[0].fetch_add(1, Ordering::Relaxed);
        WAITS[1].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        if p.made.get().is_none() {
            WAITS[2].fetch_add(1, Ordering::Relaxed);
        }
        waits_said();
    }
    if waited >= Duration::from_millis(100) {
        note_starved(p);
    }
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    if !deadline {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: all but [`SLOW_RESERVE`]. On a fresh
/// cache (a change of the translator or the driver) the early list begins
/// with programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1). A quarter of the
/// workers for them kept that from happening, and left the rest asleep: in
/// a cold start's loading (menus, 30 s) 2 of 8 workers were busy with 1,400
/// such pipelines waiting, and the world's first frames found 800 made.
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before
/// that; `VICTORY_PIPELINE_SLOW_RESERVE=<n>` workers kept for the rest (2;
/// 6 of 8: the quarter).
fn slow_limit() -> usize {
    SLOW_LIMIT.load(Ordering::Relaxed)
}

/// Workers kept free of the early pipelines known to take long (what a draw
/// asked for goes first to anyone), and the number [`slow_limit`] gives.
const SLOW_RESERVE: usize = 2;
static SLOW_LIMIT: AtomicUsize = AtomicUsize::new(2);

/// The limit for `workers`: `reserve` (`VICTORY_PIPELINE_SLOW_RESERVE`,
/// [`SLOW_RESERVE`]) of them kept, at least one at work; none with `off`
/// (`VICTORY_PIPELINE_SLOW=0`).
fn slow_limit_for(workers: usize, reserve: Option<usize>, off: bool) -> usize {
    if off {
        usize::MAX
    } else {
        workers.saturating_sub(reserve.unwrap_or(SLOW_RESERVE)).max(1)
    }
}

/// How many of them may run while the PC lacks memory ([`EXTRA_FREE`]): the
/// quarter the limit was.
const SLOW_POOR: usize = 2;

/// Bounded best-effort scheduling hints, never a reason to deny a build.
const COMPILE_HINT_LIMIT: usize = 512;

struct CompileHint {
    owner: Weak<Pending>,
    shader: Weak<Shader>,
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    /// Requested compute programs ([`compute_first`]): before the material
    /// draws' pipelines.
    compute: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
    // Weak identity prevents address reuse while a hint exists without
    // retaining the shader's bytes or the pipeline's resources.
    compiling: Vec<CompileHint>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EarlyWork {
    None,
    Learned,
    All,
}

impl EarlyWork {
    fn permits(self, p: &Pending) -> bool {
        match self {
            Self::None => false,
            Self::Learned => p.first_use.load(Ordering::Relaxed) != u64::MAX,
            Self::All => true,
        }
    }
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            compute: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
            compiling: Vec::new(),
        }
    }

    fn begin_compile(&mut self, p: &Arc<Pending>) {
        self.compiling.retain(|hint| hint.owner.strong_count() != 0 && hint.shader.strong_count() != 0);
        if p.made.is_set() {
            return;
        }
        for shader in &p.shaders {
            if self.compiling.len() == COMPILE_HINT_LIMIT {
                break;
            }
            if !shader.worker_compiled.load(Ordering::Relaxed) {
                self.compiling.push(CompileHint { owner: Arc::downgrade(p), shader: Arc::downgrade(shader) });
            }
        }
    }

    fn finish_compile(&mut self, p: &Arc<Pending>) {
        if matches!(p.made.get(), Some(Some(_))) {
            for shader in &p.shaders {
                shader.worker_compiled.store(true, Ordering::Relaxed);
            }
        }
        self.compiling.retain(|hint| hint.owner.as_ptr() != Arc::as_ptr(p) && hint.owner.strong_count() != 0 && hint.shader.strong_count() != 0);
    }

    /// Upstream #4434: skip a graphics variant whose shared shader is being
    /// compiled for the first time, only within its own priority group and
    /// lane. A requested/scene/compute job always keeps its original place.
    fn pop_early(list: &mut VecDeque<Arc<Pending>>, compiling: &[CompileHint]) -> Option<Arc<Pending>> {
        let head = list.front()?;
        let key = early_key(head);
        let conflict = |p: &Pending| p.shaders.iter().any(|s| !s.worker_compiled.load(Ordering::Relaxed)
            && compiling.iter().any(|hint| hint.shader.as_ptr() == Arc::as_ptr(s) && hint.owner.strong_count() != 0));
        if head.compute || head.screen || compiling.is_empty() || !conflict(head) {
            return list.pop_front();
        }
        let at = list.iter().take(256).take_while(|p| early_key(p) == key && !p.compute && !p.screen)
            .position(|p| p.queue_state.load(Ordering::Relaxed) == EARLY && !conflict(p))
            .unwrap_or(0);
        list.remove(at)
    }

    /// A finished generation may still have an early alias after promotion.
    /// Remove every alias before its queue state can be reused.
    fn remove_aliases(&mut self, p: &Arc<Pending>) {
        for list in [&mut self.screen, &mut self.compute, &mut self.requested, &mut self.early, &mut self.slow] {
            list.retain(|q| !Arc::ptr_eq(q, p));
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        // Under QUEUE: a repeated request has no effect, and requested work
        // never enters the slow lane. Neither needs the global timing map.
        if p.queue_state.load(Ordering::Relaxed) >= priority {
            return None;
        }
        let slow = priority == EARLY
            && slow_limit() != usize::MAX
            && super::library::slow(&p.key);
        self.push_as(p, priority, slow)
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED && p.compute && compute_first() {
            self.compute.push_back(p.clone());
        } else if priority == REQUESTED {
            p.queued_ms.store(stamp(), Ordering::Relaxed);
            self.requested.push_back(p.clone());
        } else if slow {
            insert_early(&mut self.slow, p);
        } else {
            insert_early(&mut self.early, p);
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize, early_work: EarlyWork) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already: those
        // at the front of a list are dropped, the first one left is looked at.
        let first = |list: &mut VecDeque<Arc<Pending>>| {
            while list.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != EARLY) {
                list.pop_front();
            }
            list.front().filter(|p| early_work.permits(p)).map(|p| early_key(p))
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.compute.pop_front().or_else(|| self.requested.pop_front());
            if p.is_none() {
                // The slow ones go as their time comes (as many as the limit
                // lets), not after all the others.
                let slow = if self.slow_now < slow_limit { first(&mut self.slow) } else { None };
                let early = first(&mut self.early);
                let slow_first = match (early, slow) {
                    (Some(early), Some(slow)) => slow < early,
                    (None, Some(_)) => true,
                    _ => false,
                };
                if slow_first {
                    p = Self::pop_early(&mut self.slow, &self.compiling);
                    if let Some(p) = &p {
                        p.was_slow.store(true, Ordering::Relaxed);
                        self.slow_now += 1;
                    }
                } else if early.is_some() {
                    p = Self::pop_early(&mut self.early, &self.compiling);
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }

    /// For a thread of [`slow_extras`]: the first slow pipeline still
    /// unclaimed, only while nothing is requested and no pass over the
    /// screen waits. It does not count in `slow_now` and is not marked
    /// `was_slow`: the workers' own limit and places stay as they are.
    fn take_slow(&mut self, early_work: EarlyWork) -> Option<Arc<Pending>> {
        if !self.requested.is_empty() || !self.screen.is_empty() || !self.compute.is_empty() {
            return None;
        }
        // (One promoted since it was queued is skipped, as in `pop`.)
        while self.slow.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != EARLY) {
            self.slow.pop_front();
        }
        if self.slow.front().is_some_and(|p| !early_work.permits(p)) {
            return None;
        }
        let p = Self::pop_early(&mut self.slow, &self.compiling)?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }

    /// When the oldest still-unmade requested pipeline was queued
    /// ([`FRONT_MS`]). A synchronous `now` or `made_here` may have finished
    /// a head entry that a worker has not popped yet; that entry must not make
    /// a new material draw skip its first wait for an apparently old backlog.
    fn front_ms(&self) -> u64 {
        self.requested.iter()
            .find(|p| !p.made.ready_probe(super::pso_readonly_probe()) && !p.failed.load(Ordering::Acquire))
            .map_or(0, |p| p.queued_ms.load(Ordering::Relaxed))
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if matches!(p.made, Made::Primed(_)) || p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
        FRONT_MS.store(queue.front_ms(), Ordering::Relaxed);
        let at_ms = tracing::enabled!(target: "victory_gpu::pso", tracing::Level::DEBUG).then(stamp);
        drop(queue);
        if let Some(at_ms) = at_ms {
            tracing::debug!(target: "victory_gpu::pso", title_key = %p.key, at_ms, priority, "pipeline queued");
        }
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

/// What a worker takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Anything, always.
    Any,
    /// Passes over the screen alone ([`SCREEN_WORKERS`]).
    Screens,
    /// Anything, while the picture waits for the workers and the PC has
    /// memory to spare ([`boosted`], [`EXTRA_FREE`]).
    Extra,
}

/// `VICTORY_PIPELINE_PLAY_SPECULATIVE_CAP=1`: after world entry limit
/// speculative compiler work. Under memory pressure reserve all but two
/// ordinary workers for demanded work, including when the backlog is large.
fn play_speculative_cap() -> bool {
    crate::asked_for!("VICTORY_PIPELINE_PLAY_SPECULATIVE_CAP")
        && first_use_order()
        && super::failures::world_up()
}

fn small_play_backlog(waiting: u64, limit: Option<u64>) -> bool {
    waiting < limit.unwrap_or(64).max(1)
}

fn early_work(capped: bool, room: bool, reserved: bool, small: bool) -> EarlyWork {
    if !capped || reserved {
        EarlyWork::All
    } else if !room {
        EarlyWork::None
    } else if small {
        EarlyWork::Learned
    } else {
        EarlyWork::All
    }
}

/// VICTORY_PIPELINE_SEVERE_PHYSICAL_FLOOR=1 (off, read once): under the
/// existing world speculative cap, stop taking EARLY jobs below 1 GiB
/// available physical RAM, including on the two reserved workers. Requested
/// work, including promotions, keeps its existing admission and priority.
fn severe_physical_floor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("VICTORY_PIPELINE_SEVERE_PHYSICAL_FLOOR"))
}

fn pressure_early_work(physical_free: Option<u64>, enabled: bool, room: bool, reserved: bool, small: bool) -> EarlyWork {
    if enabled && physical_free.is_some_and(|bytes| bytes < 1 << 30) {
        EarlyWork::None
    } else {
        early_work(true, room, reserved, small)
    }
}

fn next(kind: Kind, index: usize) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        // Reuse the existing live RAM query; the once-per-second sweep may
        // not have run while the title is blocked in a pipeline wait.
        let physical_free = crate::host::available_physical_ram();
        let free = free_enough(physical_free);
        let may = kind != Kind::Extra || (boosted() && free);
        // (Slow ones: as many as the limit, or two with the PC short of memory.)
        let slow = if free { slow_limit() } else { slow_limit().min(SLOW_POOR) };
        let capped = play_speculative_cap();
        let early = if capped {
            pressure_early_work(physical_free, severe_physical_floor(), free && !crate::residency::pressured(), kind == Kind::Any && index < 2, small_play_backlog(WAITING.load(Ordering::Relaxed), backlog()))
        } else {
            EarlyWork::All
        };
        if may && let Some(p) = queue.pop(kind == Kind::Screens, slow, early) {
            if shader_compile_dedupe() {
                queue.begin_compile(&p);
            }
            FRONT_MS.store(queue.front_ms(), Ordering::Relaxed);
            // Nothing asked for is left: the extra threads may take slow
            // ones now ([`slow_extras`]).
            if EXTRAS.load(Ordering::Relaxed) > 0
                && queue.requested.is_empty()
                && queue.screen.is_empty()
                && queue.compute.is_empty()
                && !queue.slow.is_empty()
            {
                AVAILABLE.notify_all();
            }
            return p;
        }
        queue = if kind == Kind::Extra || (capped && (!queue.early.is_empty() || !queue.slow.is_empty())) {
            // (Looks again when a boost or memory pressure ends: no queue
            // notification is guaranteed at either transition.)
            AVAILABLE.wait_timeout(queue, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0
        } else {
            AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner())
        };
    }
}

/// For a thread of [`slow_extras`]: the next slow pipeline, waited for.
fn next_slow() -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let capped = play_speculative_cap();
        let early = if capped {
            let physical_free = crate::host::available_physical_ram();
            pressure_early_work(physical_free, severe_physical_floor(), free_enough(physical_free) && !crate::residency::pressured(), false, small_play_backlog(WAITING.load(Ordering::Relaxed), backlog()))
        } else {
            EarlyWork::All
        };
        if let Some(p) = queue.take_slow(early) {
            if shader_compile_dedupe() {
                queue.begin_compile(&p);
            }
            return p;
        }
        queue = if capped && !queue.slow.is_empty() {
            AVAILABLE.wait_timeout(queue, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0
        } else {
            AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner())
        };
    }
}

/// VICTORY_PIPELINE_SHADER_DEDUPE=1 (off, read once): avoid concurrent
/// first builds of shared shaders when an equally ranked early job can run.
/// Driver reuse and the local scheduling benefit still need measurement.
fn shader_compile_dedupe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("VICTORY_PIPELINE_SHADER_DEDUPE"))
}

fn finish_compile(p: &Arc<Pending>) {
    if shader_compile_dedupe() {
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).finish_compile(p);
    }
}

/// The threads of [`slow_extras`] that were started.
static EXTRAS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// More threads that make early pipelines known to take long, only while
/// nothing is requested (`VICTORY_PIPELINE_SLOW_WORKERS=<n>`, 0 by
/// default): at most `processors - workers - 4`, none where the PC's memory
/// is short or [`slow_limit`] puts nothing on the slow list. They take
/// nothing a draw asks for and do not count in the workers' slow limit, so
/// the workers keep their places for requested work.
///
/// It helps when the slow list is known but its pipelines are not cheap in
/// this run yet: after the shaders were translated again, a driver change,
/// or a run that ended before they were made. Runs that showed the queue
/// at the world's first frame (2026-11-26): -221426, -222450, -223904 and
/// -224808, 485 and 526 queued in the last two, where four workers took
/// slow ones while twelve stood idle through menu and loading; runs with
/// settled caches showed none (-220729, -225818, -230328, -231606), and
/// there the extra threads stay idle. Expected from the measured 3.5-4 a
/// second with sixteen threads: the queue at the world's first frame falls
/// to between 0 and about 150; not verified in a run. The risk to measure
/// in a pair of runs on an unsettled cache: in the world up to `n` slow
/// compiles run beside the workers at the same priority; if requested
/// pipelines come later with the switch ("dropped N without a host
/// pipeline", the time to "host pipelines all made"), the extras need a
/// further gate before this is recommended.
fn slow_extras(workers: usize, processors: usize) -> usize {
    if crate::residency::limited_host_ram() || slow_limit() == usize::MAX {
        return 0;
    }
    let asked = std::env::var("VICTORY_PIPELINE_SLOW_WORKERS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    extras_for(asked, workers, processors)
}

/// `asked` extra threads, capped at the processors left after `workers`
/// and four more.
fn extras_for(asked: usize, workers: usize, processors: usize) -> usize {
    asked.min(processors.saturating_sub(workers + 4))
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16 (three quarters, 2
/// to 8, on a PC of 32 GB or less). They run below the title's own threads,
/// and a cold cache queues hundreds at once.
fn worker_count_for(asked: Option<usize>, processors: usize, limited_ram: bool) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None if limited_ram => (processors * 3 / 4).clamp(2, 8),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count_for`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count_for(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            crate::cpus::logical(),
            crate::residency::limited_host_ram(),
        );
        let limit = slow_limit_for(
            workers,
            std::env::var("VICTORY_PIPELINE_SLOW_RESERVE").ok().and_then(|v| v.trim().parse().ok()),
            std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0"),
        );
        SLOW_LIMIT.store(limit, Ordering::Relaxed);
        tracing::info!(workers, slow_limit = limit.min(workers), "pipeline workers");
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        let processors = crate::cpus::logical();
        let extra = if boost_on() { extra_workers(workers, processors) } else { 0 };
        if extra > 0 {
            tracing::info!(extra, "extra pipeline workers while the picture waits for pipelines (VICTORY_PIPELINE_BOOST)");
        }
        for i in 0..workers + screens + extra {
            let kind = if i < workers {
                Kind::Any
            } else if i < workers + screens {
                Kind::Screens
            } else {
                Kind::Extra
            };
            let spawned = spawn_role(i, Role::Kind(kind));
            if let Err(e) = spawned {
                tracing::warn!(error = %e, id = "E-GPU-PIPELINE-MAKE-PIPELINE-WORKER", "no pipeline worker");
            } else {
                running = true;
            }
        }
        // Read once, here ([`slow_extras`]); none with it unset. the screen
        // workers count among the threads already making pipelines.
        let extras = if running { slow_extras(workers + screens, crate::cpus::logical()) } else { 0 };
        for i in 0..extras {
            let spawned = spawn_role(i, Role::Slow);
            match spawned {
                Ok(_) => {
                    EXTRAS.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => tracing::warn!(error = %e, id = "E-GPU-PIPELINE-MAKE-EXTRA-PIPELINE-THREAD-SLOW", "no extra pipeline thread for slow ones"),
            }
        }
        if extras > 0 {
            tracing::info!(
                extras = EXTRAS.load(Ordering::Relaxed),
                "threads that make slow pipelines while nothing is requested (VICTORY_PIPELINE_SLOW_WORKERS)"
            );
        }
        running
    })
}

/// What a pipeline thread does: takes anything of [`Kind`], or only the slow
/// ones ([`slow_extras`]).
#[derive(Clone, Copy)]
enum Role {
    Kind(Kind),
    Slow,
}

/// The builder of the pipeline worker threads: translating a shader and making
/// its pipeline share the thread's stack, and a deep one overflows the 1 MiB
/// default of a Windows thread, which ends the process. 8 MiB is only
/// reserved (Rust's `stack_size` passes `STACK_SIZE_PARAM_IS_A_RESERVATION`);
/// pages are committed as the stack grows. `VICTORY_WORKER_STACK_MB` changes
/// it, 0 leaves the size to Rust.
fn worker_builder() -> std::thread::Builder {
    let mb = std::env::var("VICTORY_WORKER_STACK_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(8).min(1024);
    let builder = std::thread::Builder::new();
    if mb == 0 { builder } else { builder.stack_size(mb << 20) }
}

/// Starts pipeline thread `i` of `role` (also to replace one that ended, [`reap`]).
fn spawn_role(i: usize, role: Role) -> std::io::Result<()> {
    let name = match role {
        Role::Kind(_) => format!("victory-pipelines-{i}"),
        Role::Slow => format!("victory-pipelines-slow-{i}"),
    };
    worker_builder().name(name).spawn(move || match role {
        Role::Kind(kind) => worker_loop(i, kind),
        Role::Slow => slow_loop(i),
    })?;
    Ok(())
}

fn worker_loop(i: usize, kind: Kind) {
    // Below the title's own threads (loading, recording),
    // and the streaming one, which is below normal itself
    // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before);
    // a step higher while the picture waits for the workers
    // ([`boosted`]).
    worker_power();
    let lowest_asked = std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
    // (Asked of the system for every pipeline: a waiter raises the priority of
    // the thread making its pipeline from outside, [`raise`].)
    let set_priority = |lowest: bool| {
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows::Win32::System::Threading::*;
            let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
            let _ = SetThreadPriority(GetCurrentThread(), priority);
        }
    };
    loop {
        let p = next(kind, i);
        set_priority(kind != Kind::Screens && lowest_asked && !boosted());
        BUSY.fetch_add(1, Ordering::Relaxed);
        make_noted(&p, i, Role::Kind(kind));
        finish_compile(&p);
        BUSY.fetch_sub(1, Ordering::Relaxed);
        if p.was_slow.swap(false, Ordering::Relaxed) {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            queue.slow_now -= 1;
            AVAILABLE.notify_all();
        }
        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
            drained();
        } else {
            super::library::save(false);
        }
        p.worker_done.store(true, Ordering::Release);
    }
}

fn slow_loop(i: usize) {
    worker_power();
    let lowest = std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
    loop {
        let p = next_slow();
        // SAFETY: a plain call on our own thread.
        unsafe {
            use windows::Win32::System::Threading::*;
            let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
            let _ = SetThreadPriority(GetCurrentThread(), priority);
        }
        make_noted(&p, i, Role::Slow);
        finish_compile(&p);
        // As the workers do: "(N being made)" comes back to zero
        // and the cache is saved.
        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
            drained();
        } else {
            super::library::save(false);
        }
        p.worker_done.store(true, Ordering::Release);
    }
}

/// VICTORY_PIPELINE_WORKER_ECOQOS=1: opt compilation workers out of
/// Windows execution-speed throttling (VODKA aa9281b). Their existing
/// priority and starvation policy remain unchanged during gameplay.
fn worker_power() {
    if !crate::asked_for!("VICTORY_PIPELINE_WORKER_ECOQOS") {
        return;
    }
    // SAFETY: the synchronous query targets only our own thread and the
    // initialized state lives through the call.
    unsafe {
        use windows::Win32::System::Threading::*;
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, (&raw const state).cast(), size_of_val(&state) as u32);
    }
}

/// A pipeline being made by a thread, for [`reap`].
struct Making {
    pipeline: Arc<Pending>,
    /// The thread's id (Windows).
    thread: u32,
    since: Instant,
    /// Which thread of its role, to start it again.
    index: usize,
    role: Role,
}

/// Pipelines the pipeline threads are making now, with `VICTORY_PIPELINE_RESCUE=1`.
static NOW_MAKING: Mutex<Vec<Making>> = Mutex::new(Vec::new());

/// Pipelines being made again on a thread of their own ([`rescue`]), for [`reap`].
static RESCUING: Mutex<Vec<Making>> = Mutex::new(Vec::new());

/// Makes `p` on this pipeline thread; with the rescue on, noted in [`NOW_MAKING`]
/// while it is made, so that [`reap`] finds the pipeline if this thread ends
/// inside the build (the entry is left behind then, on purpose).
fn make_noted(p: &Arc<Pending>, index: usize, role: Role) {
    // SAFETY: a plain query of this thread.
    let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    // A thread the title waits for may stand on this pipeline ([`Standing`]).
    p.maker.store(thread, Ordering::SeqCst);
    if p.waiters.load(Ordering::SeqCst) != 0 {
        raise(thread);
    }
    make_rescued(p, thread, index, role);
    p.maker.store(0, Ordering::SeqCst);
}

fn make_rescued(p: &Arc<Pending>, thread: u32, index: usize, role: Role) {
    if !rescues() {
        p.make();
        return;
    }
    NOW_MAKING.lock().unwrap_or_else(|e| e.into_inner()).push(Making { pipeline: p.clone(), thread, since: Instant::now(), index, role });
    p.make();
    let mut now = NOW_MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = now.iter().position(|m| m.thread == thread) {
        now.swap_remove(at);
    }
}

/// Whether thread `id` has ended (one that cannot be opened is taken as ended).
fn ended(id: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeThread, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: OpenThread takes plain values; the handle is closed below and
    // `code` outlives the call.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
        if handle.is_null() {
            return true;
        }
        let mut code = 0u32;
        let ok = GetExitCodeThread(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code != STILL_ACTIVE as u32
    }
}

/// Whether a pipeline whose thread ended is made again ([`rescue`]) and
/// callers stop waiting for what cannot be made: `VICTORY_PIPELINE_RESCUE=1`
/// (off unless exactly 1, read once). Off, the layer behaves as before: the
/// panic of a build is caught ([`Pending::make_with`], a pure fix), but a
/// thread that ends without unwinding (a stack overflow in vkd3d-proton under
/// Wine; on Windows it ends the process) leaves its pipeline "being made".
/// Ported from DoubleGhosty 5e7faabe; compiled, not run in the game.
fn rescues() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_RESCUE").is_some_and(|v| v == "1"))
}

/// The stack of the thread that makes a pipeline again after its worker ended:
/// reserved only, its pages committed as they are used.
const RESCUE_STACK: usize = 4 << 30;

/// Pipelines whose thread ended while making them: made once more on a thread
/// with [`RESCUE_STACK`] ([`rescue`]), and the thread started again. A pipeline
/// whose second making ends its thread too is given up ([`give_up`]): its draws
/// and dispatches go without it and no one waits for it. Called by the callers
/// that wait ([`Pending::wait_made`], [`wait`]); never by a title thread's own
/// compile. With the rescue off it does nothing.
fn reap() {
    if !rescues() {
        return;
    }
    let dead: Vec<Making> = {
        let mut now = NOW_MAKING.lock().unwrap_or_else(|e| e.into_inner());
        let (dead, alive) = std::mem::take(&mut *now).into_iter().partition(|m| ended(m.thread));
        *now = alive;
        dead
    };
    for m in dead {
        let p = &m.pipeline;
        finish_compile(p);
        if p.was_slow.load(Ordering::Relaxed) {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            queue.slow_now = queue.slow_now.saturating_sub(1);
        }
        let _ = BUSY.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(1)));
        if WAITING.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |w| Some(w.saturating_sub(1))) == Ok(1) {
            drained();
        }
        let again = p.made.get().is_none() && !p.rescued.swap(true, Ordering::AcqRel) && rescue(p.clone());
        tracing::warn!(
            pipeline = %hashes(p),
            key = %p.key,
            thread = m.thread,
            after_ms = m.since.elapsed().as_millis() as u64,
            again,
            id = "E-GPU-PIPELINE-MAKE-WORKER-ENDED",
            "a pipeline thread ended while making a pipeline: made again on a thread with a larger stack if `again`; the thread is started again"
        );
        if !again && p.made.get().is_none() {
            give_up(p);
        }
        if let Err(e) = spawn_role(m.index, m.role) {
            tracing::warn!(error = %e, id = "E-GPU-PIPELINE-MAKE-PIPELINE-WORKER", "no pipeline worker");
        }
    }
    let gone: Vec<Making> = {
        let mut rescuing = RESCUING.lock().unwrap_or_else(|e| e.into_inner());
        let (gone, alive) = std::mem::take(&mut *rescuing).into_iter().partition(|m| m.pipeline.made.get().is_some() || ended(m.thread));
        *rescuing = alive;
        gone
    };
    for m in gone {
        if m.pipeline.made.get().is_none() {
            tracing::warn!(
                pipeline = %hashes(&m.pipeline),
                key = %m.pipeline.key,
                after_ms = m.since.elapsed().as_millis() as u64,
                id = "E-GPU-PIPELINE-MAKE-RESCUE-ENDED",
                "making a pipeline ended its thread again, with a stack of 4 GiB: its draws and dispatches go without it"
            );
            give_up(&m.pipeline);
        }
    }
}

/// Makes `p` again on a thread with [`RESCUE_STACK`]; whether that thread started.
fn rescue(p: Arc<Pending>) -> bool {
    rescue_with(p, |p| HostPipeline::new(&p.shaders, p.graphics.as_deref()))
}

fn rescue_with(p: Arc<Pending>, build: impl FnOnce(&Pending) -> Option<HostPipeline> + Send + 'static) -> bool {
    let (tell, told) = std::sync::mpsc::channel();
    let pipeline = p.clone();
    let started = std::thread::Builder::new().name("victory-pipeline-rescue".to_owned()).stack_size(RESCUE_STACK).spawn(move || {
        // SAFETY: a plain query of this thread.
        let _ = tell.send(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() });
        let made = catch_unwind(AssertUnwindSafe(|| build(&pipeline))).unwrap_or(None);
        super::packed_provenance::build(pipeline.packed_provenance, &pipeline.key, made.as_ref(), "live-rescue-result");
        count_made(made.as_ref());
        let _ = pipeline.made.set(made);
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    });
    if started.is_err() {
        return false;
    }
    let Ok(thread) = told.recv() else { return false };
    RESCUING.lock().unwrap_or_else(|e| e.into_inner()).push(Making { pipeline: p, thread, since: Instant::now(), index: 0, role: Role::Slow });
    true
}

/// `p` is not made: its draws and dispatches go without it and no one waits for it.
fn give_up(p: &Pending) {
    super::packed_provenance::build(p.packed_provenance, &p.key, None, "live-give-up");
    p.failed.store(true, Ordering::Release);
    let (lock, done) = &DONE;
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    done.notify_all();
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_keys_are_full_unique_and_bounded() {
        let a = concat!("0123456789abcdef", "0123456789abcdef");
        let b = concat!("fedcba9876543210", "fedcba9876543210");
        assert_eq!(critical_keys(&format!("{a}, {b},{a}")), Some(vec![a, b]));
        assert!(critical_keys("0123456789abcdef").is_none());
        assert!(critical_keys("0123456789abcdef0123456789abcdeg").is_none());
        let too_many = (0..17).map(|n| format!("{n:032x}")).collect::<Vec<_>>().join(",");
        assert!(critical_keys(&too_many).is_none());
    }

    #[test]
    fn graphics_seed_keys_are_bounded_full_ordered_and_deduplicated() {
        let a = concat!("0123456789abcdef", "0123456789abcdef");
        let b = concat!("fedcba9876543210", "fedcba9876543210");
        let keys = format!("{a}\n{b}\n{a}");
        let parsed = graphics_seed_keys(&keys).unwrap();
        assert_eq!(parsed.iter().map(|(key, _)| *key).collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(parsed[0].1, [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        assert!(graphics_seed_keys("0123456789abcdef").is_none());
        assert!(graphics_seed_keys("0123456789abcdef0123456789abcdeG").is_none());
        let too_many = (0..=GRAPHICS_SEED_CAP).map(|n| format!("{n:032x}")).collect::<Vec<_>>().join("\n");
        assert!(graphics_seed_keys(&too_many).is_none());
    }

    #[test]
    fn graphics_seed_needs_the_same_ordered_interned_objects() {
        let a = Arc::new(1);
        let b = Arc::new(2);
        assert!(same_seed_shaders(&[a.clone(), b.clone()], &[a.clone(), b.clone()]));
        assert!(!same_seed_shaders(&[a.clone(), b.clone()], &[b.clone(), a.clone()]));
        assert!(!same_seed_shaders(&[a.clone(), b.clone()], &[Arc::new(1), b]));
        assert!(!same_seed_shaders(&[a], &[]));
    }

    #[test]
    fn primed_slot_retains_exact_object_and_never_rebuilds_or_evicts() {
        let shared = Arc::new(42);
        let a = Made::Primed(shared.clone());
        let b = Made::Primed(shared.clone());
        assert!(a.is_set());
        assert!(a.ready_probe(true));
        assert!(!a.reloadable());
        let lease = a.get().flatten().unwrap();
        assert!(std::ptr::eq(lease.as_ref(), shared.as_ref()));
        assert!(std::ptr::eq(b.get().flatten().unwrap().as_ref(), shared.as_ref()));
        assert!(a.take_idle(|| true, || panic!("primed reset")).is_none());
        assert_eq!(a.set(Some(43)), Err(Some(43)));
        drop(a);
        assert_eq!(*b.get().flatten().unwrap(), 42);
    }

    /// Actual persisted graphics pipelines, not synthetic COM placeholders.
    /// This deliberately needs the player's private, already warmed cache,
    /// in a fresh test process with the same translator switches. Nothing is
    /// stored, no command list is recorded or submitted, and only the exact
    /// name loaded by the driver counts as a successful fixture.
    #[test]
    #[ignore = "isolated real-driver PSO memory probe, explicit cache and segment paths required"]
    fn private_loaded_pso_idle_reclaim() {
        use super::super::{known::Kept, library::{self, memory_probe as probe}};
        use windows::core::{Interface, IUnknown};
        use std::collections::HashSet;
        use std::path::PathBuf;

        assert_eq!(std::env::var("VICTORY_PSO_RECLAIM_PROBE").as_deref(), Ok("1"));
        assert_eq!(std::env::var("VICTORY_PSO_INTERN").as_deref(), Ok("1"));
        assert!(idle_after() > 0);
        assert!(!std::env::var("VICTORY_ADAPTER").unwrap_or_default().is_empty());
        let cache = PathBuf::from(std::env::var_os("VICTORY_PSO_RECLAIM_CACHE").unwrap());
        let paths: Vec<_> = std::env::split_paths(&std::env::var_os("VICTORY_PSO_RECLAIM_FILES").unwrap()).collect();
        let book = Kept::open(&cache.join("pipelines")).expect("actual pipeline book");
        library::use_pipeline_cache(cache.join("pipelines"));
        // The preload receipt is keyed by the current driver, not the exe
        // path. Filter names by this receipt, then still require a real load
        // from one of the explicitly supplied immutable segments.
        let mut fingerprint = blake3::Hasher::new();
        fingerprint.update(b"lib2-verified");
        fingerprint.update(&super::super::known::driver().to_le_bytes());
        let stored_file = cache.join("pipelines").join(format!("stored-{}.bin", &fingerprint.finalize().to_hex()[..16]));
        let stored_bytes = std::fs::read(stored_file).expect("driver-specific durable receipt");
        let (names16, tail) = stored_bytes.as_chunks::<16>();
        assert!(tail.is_empty());
        let stored: HashSet<_> = names16.iter().map(|name| name.iter().map(|b| format!("{b:02x}")).collect::<String>()).collect();
        let max_attempts = std::env::var("VICTORY_PSO_RECLAIM_ATTEMPTS").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(512).clamp(16, 4096);
        let offset = std::env::var("VICTORY_PSO_RECLAIM_OFFSET").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        // Translate in memory. Never open the player's shader cache for
        // writes, or alter the translator fingerprint for a test hook.
        assert!(!crate::shader_cache::there());
        super::super::host::sampler_tail_unbounded();

        probe::with_loaded_probe(&paths, || {
            let mut cohort = Vec::new();
            let mut names = HashSet::new();
            let mut roots = Vec::new();
            let mut attempts = 0;
            let mut parsed = 0;
            let mut eligible = 0;
            let mut named = 0;
            let mut stored_count = 0;
            let mut loaded_count = 0;
            for n in offset..book.count() {
                if cohort.len() == 64 || attempts == max_attempts { break; }
                if !library::cheap_known(&book.key(n)) { continue; }
                attempts += 1;
                let Some((shaders, graphics)) = book.parse(n) else { continue; };
                parsed += 1;
                let p = Arc::new(Pending::new(shaders, graphics));
                if !p.made.reloadable() || p.left_out.is_some() || !library::cheap_known(&p.key) { continue; }
                eligible += 1;
                let Some(name) = library::name_only(|| { let _ = HostPipeline::new(&p.shaders, p.graphics.as_deref()); }) else { continue; };
                named += 1;
                if !stored.contains(&name) { continue; }
                stored_count += 1;
                if names.contains(&name) { continue; }
                let began = Instant::now();
                let (made, loaded) = probe::exact_load(&name, || HostPipeline::new(&p.shaders, p.graphics.as_deref()));
                loaded_count += usize::from(loaded);
                let Some(made) = made.filter(|_| loaded && began.elapsed() <= Duration::from_millis(20)) else { continue; };
                roots.push(made.root.clone());
                names.insert(name.clone());
                cohort.push((p, name));
                // Prepare the metadata and warm the driver before measuring
                // simultaneous live owners. The PSO itself is not retained.
                drop(made);
            }
            println!("PSO probe: {} qualified exact names from {attempts} known entries, parsed={parsed}, eligible={eligible}, named={named}, stored={stored_count}, loaded={loaded_count}", cohort.len());
            assert!(cohort.len() >= 16, "insufficient exact persisted PSOs; no memory conclusion");
            std::thread::sleep(Duration::from_secs(2));
            let baseline = probe::report("PSO metadata and mappings, no cohort owners");
            let mut identities = HashSet::new();
            let mut elapsed_ms = 0u64;
            for (p, name) in &cohort {
                let began = Instant::now();
                p.make_with(|| {
                    let (made, loaded) = probe::exact_load(name, || HostPipeline::new(&p.shaders, p.graphics.as_deref()));
                    let ms = began.elapsed().as_millis() as u64;
                    assert!(loaded, "not an actual library load");
                    p.compile_ms.store(ms, Ordering::Relaxed);
                    made
                });
                let lease = p.made.get().flatten().expect("actual published graphics pipeline");
                assert!(lease.loaded, "real driver library provenance must survive publication");
                let unknown: IUnknown = lease.pso.cast().unwrap();
                assert!(identities.insert(unknown.as_raw() as usize), "duplicate live PSO identity");
                drop(unknown);
                let ms = p.compile_ms.load(Ordering::Relaxed);
                assert!(ms <= 20, "not a cheap eligible reload");
                elapsed_ms += ms;
                // Deterministic aging in this test only; no GPU work in flight.
                p.last_used.store(1, Ordering::Release);
                p.worker_done.store(true, Ordering::Release);
                let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                assert!(detach_idle(&mut queue, p, idle_after().saturating_add(1), idle_after()).is_none(), "live CPU lease must prevent detach");
            }
            std::thread::sleep(Duration::from_secs(2));
            let held = probe::report("PSO cohort simultaneously live");
            let mut retired = Vec::new();
            {
                let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                for (p, _) in &cohort {
                    retired.push(detach_idle(&mut queue, p, idle_after().saturating_add(1), idle_after()).expect("eligible generation detached"));
                    assert!(!p.made.is_set());
                }
            }
            drop(retired);
            probe::report("PSO cohort released");
            std::thread::sleep(Duration::from_secs(10));
            let after = probe::report("PSO cohort released and settled");
            println!("PSO probe: n={} load_ms={elapsed_ms} private_live_delta={} private_released_delta={}", cohort.len(), held.0 as i128 - baseline.0 as i128, held.0 as i128 - after.0 as i128);
            // Production keeps a pipeline after its first reload. Prove the
            // exact name can be loaded again, without a compilation fallback.
            for (p, name) in &cohort {
                p.make_with(|| {
                    let (made, loaded) = probe::exact_load(name, || HostPipeline::new(&p.shaders, p.graphics.as_deref()));
                    assert!(loaded, "reload must come from immutable segment");
                    made
                });
                assert!(p.made.get().flatten().is_some());
                assert!(p.evicted.load(Ordering::Acquire));
            }
            probe::report("PSO cohort loaded again");
            drop(cohort);
            drop(roots);
        });
    }

    #[test]
    fn readiness_probes_match_for_both_slot_types_and_all_states() {
        for reloadable in [false, true] {
            for value in [None, Some(42u32)] {
                let slot = Made::new(reloadable);
                assert!(!slot.ready_probe(false));
                assert!(!slot.ready_probe(true));
                slot.set(value).unwrap();
                assert!(slot.ready_probe(false));
                assert!(slot.ready_probe(true));
                assert_eq!(slot.get().flatten().as_deref().copied(), value);
            }
        }
    }

    #[test]
    fn idle_slot_keeps_readers_and_refusals_and_can_be_remade() {
        let slot = Made::<u32>::new(true);
        assert!(!slot.is_set());
        assert!(slot.take_idle(|| true, || panic!("empty reset")).is_none());
        slot.set(Some(42)).unwrap();
        let reader = slot.get().flatten().unwrap();
        assert!(slot.take_idle(|| true, || panic!("live reader reset")).is_none());
        assert_eq!(*reader, 42);
        drop(reader);
        assert!(slot.take_idle(|| false, || panic!("ineligible reset")).is_none());
        let mut reset = false;
        let retired = slot.take_idle(|| true, || reset = true).unwrap();
        assert!(reset);
        assert!(!slot.is_set());
        slot.set(Some(43)).unwrap();
        assert_eq!(*retired, 42);
        assert_eq!(*slot.get().flatten().unwrap(), 43);

        let refused = Made::<u32>::new(true);
        refused.set(None).unwrap();
        assert!(matches!(refused.get(), Some(None)));
        assert!(refused.take_idle(|| true, || panic!("refusal reset")).is_none());
        assert!(refused.set(Some(1)).is_err());
    }

    #[test]
    fn permanent_slot_borrows_without_a_reloadable_owner() {
        let slot = Made::<u32>::new(false);
        assert!(!slot.reloadable());
        slot.set(Some(42)).unwrap();
        assert!(matches!(slot.get(), Some(Some(Lease::Permanent(&42)))));
        assert!(slot.take_idle(|| true, || panic!("permanent reset")).is_none());
        assert!(slot.set(Some(43)).is_err());
    }

    #[test]
    fn idle_generation_needs_worker_completion_and_no_waiter() {
        let p = Pending::new(Vec::new(), None);
        p.last_used.store(100, Ordering::Relaxed);
        assert!(!idle_eligible(&p, 200, 100));
        p.worker_done.store(true, Ordering::Release);
        assert!(!idle_eligible(&p, 199, 100));
        assert!(idle_eligible(&p, 200, 100));
        p.evicted.store(true, Ordering::Release);
        assert!(!idle_eligible(&p, 10_000, 100));
        p.evicted.store(false, Ordering::Release);
        {
            let _guard = InMake::new(&p.in_make);
            assert!(!idle_eligible(&p, 200, 100));
        }
        assert!(idle_eligible(&p, 200, 100));
        p.rescued.store(true, Ordering::Release);
        assert!(!idle_eligible(&p, 200, 100));
        p.rescued.store(false, Ordering::Release);
        p.failed.store(true, Ordering::Release);
        assert!(!idle_eligible(&p, 200, 100));
    }

    #[test]
    fn idle_reset_removes_promoted_aliases_only() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        let q = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        queue.early.extend([p.clone(), q.clone()]);
        queue.requested.push_back(p.clone());
        queue.slow.push_back(p.clone());
        queue.remove_aliases(&p);
        assert!(queue.requested.is_empty());
        assert!(queue.slow.is_empty());
        assert_eq!(queue.early.len(), 1);
        assert!(Arc::ptr_eq(&queue.early[0], &q));
    }

    #[test]
    fn only_disabled_builder_pipelines_are_left_out() {
        let shader = super::super::shader("compute", b"synthetic builder pipeline");
        let mut disabled = Pending::new(vec![shader.clone()], None);
        disabled.exclude_disabled_builder(false);
        let disabled = Arc::new(disabled);
        assert_eq!(state(&disabled), "left out");
        early(&disabled);
        bound_ahead(&disabled);
        assert!(ready(&disabled).is_none());
        assert_eq!(disabled.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        let mut enabled = Pending::new(vec![shader], None);
        enabled.exclude_disabled_builder(true);
        assert_eq!(state(&enabled), "never queued");
    }

    #[test]
    fn parallel_graphics_waits_keep_the_same_deadline() {
        let began = Instant::now();
        let budget = Duration::from_millis(500);
        let later = began + Duration::from_millis(20);
        let mut first = (u64::MAX, None);
        assert_eq!(deadline_left(&mut first, 7, began, budget), budget);
        // The first waiter keeps waiting: it must not reserve the second one's time.
        let left = deadline_left(&mut first, 7, later, budget);
        assert_eq!(left, Duration::from_millis(480));
        assert_eq!(later + left, began + budget);
        assert_eq!(deadline_left(&mut first, 7, later, budget), left);
        // Phase setup or a held condvar mutex uses time from the same instant.
        let resumed = later + Duration::from_millis(100);
        let rest = left.saturating_sub(resumed.saturating_duration_since(later));
        assert_eq!(rest, Duration::from_millis(380));
        assert_eq!(resumed + rest, began + budget);
        let resumed = later + budget;
        assert_eq!(left.saturating_sub(resumed.saturating_duration_since(later)), Duration::ZERO);
        assert_eq!(deadline_left(&mut first, 7, began + budget, budget), Duration::ZERO);
        assert_eq!(deadline_left(&mut first, 7, began + budget + budget, budget), Duration::ZERO);
    }

    #[test]
    fn a_new_frame_renews_the_deadline_and_a_late_old_frame_cannot() {
        let began = Instant::now();
        let budget = Duration::from_millis(500);
        let next = began + Duration::from_secs(1);
        let mut first = (u64::MAX, None);
        assert_eq!(deadline_left(&mut first, 7, began, budget), budget);
        assert_eq!(deadline_left(&mut first, 8, next, budget), budget);
        assert_eq!(deadline_left(&mut first, 7, next + Duration::from_millis(10), budget), Duration::ZERO);
        assert_eq!(deadline_left(&mut first, 8, next + Duration::from_millis(20), budget), Duration::from_millis(480));
        assert_eq!(first, (8, Some(next)));
    }

    #[test]
    fn cold_graphics_waits_use_their_shorter_budget_from_the_same_start() {
        let began = Instant::now();
        let budget = Duration::from_millis(500);
        let cold = Duration::from_millis(40);
        let mut first = (u64::MAX, None);
        assert_eq!(deadline_left(&mut first, 7, began, budget), budget);
        assert_eq!(deadline_left(&mut first, 7, began + Duration::from_millis(20), cold), Duration::from_millis(20));
        assert_eq!(deadline_left(&mut first, 7, began + cold, cold), Duration::ZERO);
        assert_eq!(deadline_left(&mut first, 7, began + cold, budget), budget - cold);
        // A cold wait that comes first must not reduce another pipeline's budget.
        assert_eq!(deadline_left(&mut first, 8, began, cold), cold);
        assert_eq!(deadline_left(&mut first, 8, began + cold, budget), budget - cold);
    }

    #[test]
    fn a_large_graphics_budget_does_not_overflow_the_clock() {
        let began = Instant::now();
        let mut first = (u64::MAX, None);
        assert_eq!(deadline_left(&mut first, 0, began, Duration::MAX), Duration::MAX);
        assert_eq!(deadline_left(&mut first, 0, began + Duration::from_secs(1), Duration::MAX), Duration::MAX - Duration::from_secs(1));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count_for(None, 1, false), 2);
        assert_eq!(worker_count_for(None, 24, false), 16);
        assert_eq!(worker_count_for(None, 64, false), 16);
        assert_eq!(worker_count_for(Some(0), 24, false), 1);
        assert_eq!(worker_count_for(Some(20), 24, false), 20);
        assert_eq!(worker_count_for(None, 8, true), 6);
        assert_eq!(worker_count_for(None, 16, true), 8);
        assert_eq!(worker_count_for(None, 24, true), 8);
        assert_eq!(worker_count_for(Some(12), 8, true), 12);
    }

    /// A build that panics completes its entry as refused, wakes the waiters and
    /// leaves the worker running (DoubleGhosty 744c09ba).
    #[test]
    fn a_panicking_pipeline_is_refused_and_the_worker_continues() {
        let bad = Arc::new(Pending::new(Vec::new(), None));
        let good = Arc::new(Pending::new(Vec::new(), None));
        let (failed, next) = (bad.clone(), good.clone());
        let worker = std::thread::spawn(move || {
            failed.make_with(|| panic!("synthetic pipeline build panic"));
            next.make_with(|| None);
        });
        worker.join().expect("the pipeline worker should survive");
        assert!(matches!(bad.made.get(), Some(None)));
        assert!(matches!(good.made.get(), Some(None)));
        bad.make_with(|| panic!("the refused pipeline should stay complete"));
    }

    /// A second caller waits for the thread making a pipeline, and is released
    /// when it is given up or made by the rescue.
    #[test]
    fn a_waiting_caller_is_released_when_the_pipeline_is_given_up_or_made() {
        for gives_up in [true, false] {
            let p = Arc::new(Pending::new(Vec::new(), None));
            // A maker that never came back: it holds the claim.
            assert!(!p.building.swap(true, Ordering::AcqRel));
            let (tell, told) = std::sync::mpsc::channel();
            let q = p.clone();
            std::thread::spawn(move || {
                q.make_with(|| panic!("the second caller must not make it too"));
                let _ = tell.send(q.made.get().is_some());
            });
            assert!(told.recv_timeout(Duration::from_millis(300)).is_err(), "the second caller waits");
            if gives_up {
                give_up(&p);
                assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(false));
            } else {
                assert!(rescue_with(p.clone(), |_| None));
                assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(true));
            }
        }
    }

    /// A dispatch waits for a worker to make its compute pipeline, past the frame's
    /// budget, without making it on the calling thread.
    #[test]
    fn a_compute_wait_is_for_the_worker_and_ends_when_it_is_made() {
        let mut p = Pending::new(Vec::new(), None);
        p.compute = true;
        let p = Arc::new(p);
        let q = p.clone();
        let waiter = std::thread::spawn(move || wait_for_worker(&q, Instant::now() + WORKER_WAIT_CAP, false));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiter.is_finished());
        let _ = p.made.set(None);
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        waiter.join().unwrap();
    }

    /// A cold requested compute pass must wake the already-started extra
    /// workers while it is pending, not only after its ten-second deadline.
    /// Both callers must still receive a worker's terminal answer.
    #[test]
    fn pending_compute_wait_signals_starvation_and_recovers_both_callers() {
        let mut pending = Pending::new(Vec::new(), None);
        pending.compute = true;
        let pending = Arc::new(pending);
        let old_signal = STARVED_AT.load(Ordering::Relaxed);
        let (began_tx, began_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let mut waiters = Vec::new();
        for _ in 0..2 {
            let p = pending.clone();
            let began_tx = began_tx.clone();
            let done_tx = done_tx.clone();
            waiters.push(std::thread::spawn(move || {
                let began = Instant::now();
                began_tx.send(()).unwrap();
                wait_for_worker(&p, began + Duration::from_secs(6), false);
                done_tx.send((began.elapsed(), worker_outcome(&p))).unwrap();
            }));
        }
        for _ in 0..2 {
            began_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        let until = Instant::now() + Duration::from_secs(3);
        while STARVED_AT.load(Ordering::Relaxed) == old_signal && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_ne!(STARVED_AT.load(Ordering::Relaxed), old_signal, "a pending compute wait must wake extra workers");
        assert_eq!(worker_outcome(&pending), WorkerOutcome::Pending);
        assert!(done_rx.try_recv().is_err(), "the callers must not return before the worker's answer");

        // The worker reports a refused shader; the waiters are released by
        // the production completion and notification path, not by timeout.
        pending.make_with(|| None);
        for _ in 0..2 {
            let (elapsed, outcome) = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(elapsed < Duration::from_secs(6));
            assert_eq!(outcome, WorkerOutcome::Refused);
        }
        for waiter in waiters {
            waiter.join().unwrap();
        }
    }

    #[test]
    fn one_time_scene_waits_share_an_absolute_deadline() {
        let began = Instant::now();
        let mut first = SceneFrameDeadlines { newest: 0, started: VecDeque::new() };
        let deadline = scene_deadline_from(&mut first, 7, began);
        assert_eq!(deadline, began + WORKER_WAIT_CAP);
        assert_eq!(scene_deadline_from(&mut first, 7, began + Duration::from_secs(2)), deadline);
        // Descheduling a thread past the expiry cannot renew the same frame.
        let late = began + Duration::from_secs(12);
        assert!(scene_deadline_from(&mut first, 7, late) < late);
        assert_eq!(scene_deadline_from(&mut first, 8, late), late + WORKER_WAIT_CAP);
        // A late list of the older frame keeps the first absolute deadline,
        // rather than being discarded when frame 8's list got here first.
        assert_eq!(scene_deadline_from(&mut first, 7, late), deadline);
        assert_eq!(scene_deadline_from(&mut first, 6, late), late + WORKER_WAIT_CAP);
        // Ancient frames cannot create an unbounded series of renewed waits.
        assert_eq!(scene_deadline_from(&mut first, 1100, late), late + WORKER_WAIT_CAP);
        assert_eq!(scene_deadline_from(&mut first, 7, late), late);
    }

    #[test]
    fn a_scene_draw_dropped_at_the_shared_deadline_waits_on_its_own_next_time() {
        let p = Pending::new(Vec::new(), None);
        let now = Instant::now();
        // The frame's shared deadline already ended.
        assert_eq!(scene_wait_deadline(&p, now, || now), now);
        // Its draw is dropped there, the pipeline still being made.
        wait_for_worker(&p, now, true);
        assert!(p.dropped_once.load(Ordering::Relaxed));
        assert_eq!(scene_wait_deadline(&p, now, || now), now + WORKER_WAIT_CAP);
    }

    #[test]
    fn a_refused_scene_pipeline_is_not_marked_dropped() {
        let p = Pending::new(Vec::new(), None);
        let _ = p.made.set(None);
        wait_for_worker(&p, Instant::now(), true);
        assert!(!p.dropped_once.load(Ordering::Relaxed));
    }

    #[test]
    fn scene_compute_producers_take_the_shared_scene_budget_first() {
        let mut p = Pending::new(Vec::new(), None);
        p.compute = true;
        p.scene_input = true;
        assert_eq!(worker_wait_kind(&p, true, true, false), WorkerWait::Scene);
        assert_eq!(worker_wait_kind(&p, false, true, false), WorkerWait::Compute);
        assert_eq!(worker_wait_kind(&p, false, false, false), WorkerWait::Budget);
    }

    #[test]
    fn depth_only_wait_does_not_reclassify_colour_geometry() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT;
        let g = GraphicsState { depth_format: DXGI_FORMAT_D32_FLOAT, ..Default::default() };
        let mut p = Pending::new(Vec::new(), Some(Box::new(g)));
        assert_eq!(worker_wait_kind(&p, false, false, true), WorkerWait::Scene);
        assert_eq!(worker_wait_kind(&p, false, false, false), WorkerWait::Budget);
        p.graphics.as_mut().unwrap().targets.NumRenderTargets = 1;
        assert_eq!(worker_wait_kind(&p, false, false, true), WorkerWait::Budget);
    }

    #[test]
    fn an_unlisted_bake_pixel_still_gets_the_scene_wait_from_its_geometry() {
        let shader = |stage, hash: &str| {
            Arc::new(Shader {
                stage,
                hash: hash.to_owned(),
                container: Vec::new().into(),
                ambient: None,
                identified: OnceLock::new(),
                program: None,
                stock: OnceLock::new(),
                translated: OnceLock::new(),
                builder: OnceLock::new(),
                code: Mutex::new(None),
                reload: Mutex::new(()),
                worker_compiled: AtomicBool::new(false),
            })
        };
        // Deliberately non-hex synthetic fixture names: no title hashes in Git.
        let geometry_hash = "geometry-fixture";
        let shaders = vec![
            shader("vertex", geometry_hash),
            shader("pixel", "pixel-fixture"),
        ];
        let scene = scene_inputs_from_lists(vec!["unrelated-scene"], vec![geometry_hash, geometry_hash]);
        assert_eq!(scene.len(), 2);
        assert!(matches_scene_input(&shaders, &scene, &["other-pixel"]));
        // The pixel is NOT in the bake list. Without the shared geometry
        // fact this same one-time compositor would use the graphics budget.
        assert!(!matches_scene_input(
            &shaders,
            &["unrelated-scene"],
            &["other-pixel"]
        ));
        let mut p = Pending::new(Vec::new(), None);
        p.scene_input = matches_scene_input(&shaders, &scene, &[]);
        assert_eq!(worker_wait_kind(&p, true, false, false), WorkerWait::Scene);
        // The longer scene wait still requires the explicit opt-in.
        assert_eq!(worker_wait_kind(&p, false, false, false), WorkerWait::Budget);
    }

    #[test]
    fn refused_scene_pipeline_is_not_reported_as_made() {
        let mut p = Pending::new(Vec::new(), None);
        p.scene_input = true;
        assert_eq!(worker_outcome(&p), WorkerOutcome::Pending);
        assert!(p.made.set(None).is_ok());
        // A completed refusal was previously counted as `made=yes` and
        // silently bypassed the scene wait warning, losing a one-shot draw.
        assert_eq!(worker_outcome(&p), WorkerOutcome::Refused);
        assert!(!p.made.get().is_some_and(|m| m.is_some()));

        let p = Pending::new(Vec::new(), None);
        p.failed.store(true, Ordering::Release);
        assert_eq!(worker_outcome(&p), WorkerOutcome::Failed);
    }

    /// Opening-scene table producers get their worker's answer even when
    /// their normal graphics wait would share a frame budget with materials.
    #[test]
    fn a_one_time_scene_draw_waits_for_its_worker() {
        let mut pending = Pending::new(Vec::new(), None);
        pending.scene_input = true;
        // The synthetic pipeline is in a worker's hands: start must not
        // compile an empty pipeline or claim it a second time.
        pending.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(pending);
        let q = p.clone();
        let waiter = std::thread::spawn(move || ready_with_scene_wait(&q, || true).is_none());
        let started = Instant::now();
        while p.asked_ms.load(Ordering::Relaxed) == 0 && started.elapsed() < Duration::from_secs(2) {
            std::thread::yield_now();
        }
        assert_ne!(p.asked_ms.load(Ordering::Relaxed), 0);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!waiter.is_finished());
        let _ = p.made.set(None);
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        assert!(waiter.join().unwrap());
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    /// A pipeline left out on purpose (a ray-tracing resolve without the structure builder)
    /// is never queued, so never made: it is counted as left out, and named so, not as
    /// "being made" (some 630 indirect dispatches a frame were, in every gameplay frame).
    #[test]
    fn pipelines_left_out_are_counted_and_never_queued() {
        let mut p = Pending::new(Vec::new(), None);
        p.left_out = Some("shades ray-tracing hits without BVH, left out");
        let p = Arc::new(p);
        let before = LEFT_OUT.load(Ordering::Relaxed);
        assert!(ready(&p).is_none());
        assert!(ready(&p).is_none());
        assert!(!now(&p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert!(p.made.get().is_none());
        assert_eq!(DispatchDropState::observe(Some(&p)), DispatchDropState::LeftOut);
        assert_eq!(DispatchDropState::observe(None), DispatchDropState::Null);
        assert!(LEFT_OUT.load(Ordering::Relaxed) >= before + 2);
        #[cfg(feature = "diagnostics")]
        assert_eq!(
            missing(&p).as_deref(),
            Some("left out: shades ray-tracing hits without BVH, left out")
        );
    }

    #[test]
    fn missing_dispatch_states_do_not_treat_unready_work_as_intentional() {
        let mut p = Pending::new(Vec::new(), None);
        assert_eq!(DispatchDropState::observe(Some(&p)), DispatchDropState::NeverQueued);
        p.evicted.store(true, Ordering::Relaxed);
        assert_eq!(DispatchDropState::observe(Some(&p)), DispatchDropState::Idle);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(DispatchDropState::observe(Some(&p)), DispatchDropState::Making);
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        assert_eq!(DispatchDropState::observe(Some(&p)), DispatchDropState::Queued);
        p.left_out = Some("synthetic policy");
        assert_eq!(DispatchDropState::observe(Some(&p)), DispatchDropState::LeftOut);
    }

    #[test]
    fn inline_pipeline_key_preserves_text_identity() {
        for input in [b"".as_slice(), b"synthetic pipeline", &[0xff; 64]] {
            let digest = blake3::hash(input);
            let key = InlineKey::new(digest);
            assert_eq!(&*key, &digest.to_hex()[..32]);
            assert_eq!(key.to_string(), digest.to_hex()[..32]);
        }
        assert_eq!(std::mem::size_of::<InlineKey>(), 32);
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = InlineKey::new(blake3::hash(b"pending-pipeline-test"));
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &earlier));
        assert!(queue.pop(false, 1, EarlyWork::All).is_none());
    }

    #[test]
    fn early_graphics_avoids_a_shared_cold_shader_without_crossing_priorities() {
        let shared = super::super::shader("mesh", b"synthetic shared mesh shader");
        let independent = super::super::shader("mesh", b"synthetic independent mesh shader");
        let of = |s: &Arc<Shader>| Arc::new(Pending::new(vec![s.clone()], None));
        let a = of(&shared);
        let b = of(&shared);
        let c = of(&independent);
        let mut queue = Queue::new();
        for p in [&a, &b, &c] {
            queue.push_as(p, EARLY, false);
        }
        let first = queue.pop(false, 1, EarlyWork::All).unwrap();
        assert!(Arc::ptr_eq(&first, &a));
        queue.begin_compile(&first);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &c));
        // A requested draw must never be delayed by the heuristic.
        queue.push_as(&b, REQUESTED, false);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &b));
        // A failed/abandoned build clears its claim, without claiming success.
        queue.finish_compile(&first);
        assert!(queue.compiling.is_empty());
        assert!(!shared.worker_compiled.load(Ordering::Relaxed));

        let d = of(&shared);
        let e = of(&independent);
        let f = of(&shared);
        d.first_use.store(1, Ordering::Relaxed);
        e.first_use.store(2, Ordering::Relaxed);
        f.first_use.store(1, Ordering::Relaxed);
        for p in [&d, &e, &f] {
            queue.push_as(p, EARLY, false);
        }
        let first = queue.pop(false, 1, EarlyWork::All).unwrap();
        assert!(Arc::ptr_eq(&first, &d));
        queue.begin_compile(&first);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &f));
    }

    #[test]
    fn compile_hints_are_bounded_and_do_not_own_pipelines() {
        let shader = super::super::shader("mesh", b"synthetic bounded compile hint");
        let mut queue = Queue::new();
        let jobs: Vec<_> = (0..COMPILE_HINT_LIMIT + 1)
            .map(|_| Arc::new(Pending::new(vec![shader.clone()], None))).collect();
        for p in &jobs {
            queue.begin_compile(p);
        }
        assert_eq!(queue.compiling.len(), COMPILE_HINT_LIMIT);
        assert_eq!(Arc::strong_count(&jobs[0]), 1);
        drop(jobs);
        assert!(queue.compiling.iter().all(|hint| hint.owner.upgrade().is_none()));
        let p = Arc::new(Pending::new(vec![shader], None));
        queue.begin_compile(&p);
        assert_eq!(queue.compiling.len(), 1);
        assert_eq!(queue.compiling[0].owner.as_ptr(), Arc::as_ptr(&p));
        queue.finish_compile(&p);
        assert!(queue.compiling.is_empty());
    }

    #[test]
    fn in_play_reserved_workers_take_requested_work_without_draining_early_queue() {
        let early = Arc::new(Pending::new(Vec::new(), None));
        let slow = Arc::new(Pending::new(Vec::new(), None));
        let learned = Arc::new(Pending::new(Vec::new(), None));
        let learned_slow = Arc::new(Pending::new(Vec::new(), None));
        learned.first_use.store(42, Ordering::Relaxed);
        learned_slow.first_use.store(u64::MAX - 1, Ordering::Relaxed);
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&slow, EARLY, true), Some(true));
        assert_eq!(queue.push_as(&learned, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&learned_slow, EARLY, true), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::Learned).unwrap(), &learned));
        assert!(Arc::ptr_eq(&queue.take_slow(EarlyWork::Learned).unwrap(), &learned_slow));
        assert!(queue.take_slow(EarlyWork::Learned).is_none());
        assert!(queue.pop(false, 1, EarlyWork::Learned).is_none());
        assert_eq!(queue.push_as(&early, REQUESTED, false), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::Learned).unwrap(), &early));
        assert!(queue.pop(false, 1, EarlyWork::Learned).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &slow));
        assert!(small_play_backlog(63, Some(64)));
        assert!(!small_play_backlog(64, Some(64)));
        assert!(!small_play_backlog(64, None));
        assert!(!small_play_backlog(1, Some(0)));
    }

    #[test]
    fn memory_pressure_reserves_demand_workers_even_with_a_large_early_backlog() {
        let known = Arc::new(Pending::new(Vec::new(), None));
        known.first_use.store(42, Ordering::Relaxed);
        let slow = Arc::new(Pending::new(Vec::new(), None));
        let demanded = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&known, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&slow, EARLY, true), Some(true));
        assert_eq!(queue.push_as(&demanded, REQUESTED, false), Some(true));
        let limited = early_work(true, false, false, false);
        assert!(limited == EarlyWork::None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, limited).unwrap(), &demanded));
        assert!(queue.pop(false, 1, limited).is_none());
        assert!(queue.take_slow(limited).is_none());
        // The first two ordinary workers can still drain early work. No
        // request is cancelled and a recovered worker can resume the queue.
        assert!(early_work(true, false, true, false) == EarlyWork::All);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, early_work(true, true, false, true)).unwrap(), &known));
        assert!(Arc::ptr_eq(&queue.take_slow(early_work(true, true, false, false)).unwrap(), &slow));
        assert!(early_work(false, false, false, false) == EarlyWork::All);
    }

    #[test]
    fn severe_physical_floor_defers_only_early_work_and_recovers() {
        let gib = 1u64 << 30;
        assert!(pressure_early_work(Some(0), false, false, true, false) == EarlyWork::All);
        assert!(pressure_early_work(None, true, false, true, false) == EarlyWork::All);
        assert!(pressure_early_work(Some(gib - 1), true, true, false, false) == EarlyWork::None);
        assert!(pressure_early_work(Some(gib), true, false, true, false) == EarlyWork::All);
        let queued = Arc::new(Pending::new(Vec::new(), None));
        let deferred = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&queued, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&deferred, EARLY, true), Some(true));
        let severe = pressure_early_work(Some(gib - 1), true, false, true, false);
        assert!(severe == EarlyWork::None);
        assert!(queue.pop(false, 1, severe).is_none());
        assert!(queue.take_slow(severe).is_none());
        // Promotion while below the floor must run the exact queued object.
        assert_eq!(queue.push_as(&queued, REQUESTED, false), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, severe).unwrap(), &queued));
        let recovered = pressure_early_work(Some(gib), true, false, true, false);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, recovered).unwrap(), &deferred));
    }

    #[test]
    fn completed_requested_head_does_not_drop_a_new_material_wait() {
        let refused = Arc::new(Pending::new(Vec::new(), None));
        let young = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&refused, REQUESTED, false), Some(true));
        refused.queued_ms.store(1, Ordering::Relaxed);
        assert_eq!(queue.push_as(&young, REQUESTED, false), Some(true));
        young.queued_ms.store(9_900, Ordering::Relaxed);
        let now = 10_000;
        let budget = Duration::from_millis(500);

        // In a cold queue the old head would correctly stop a first wait.
        assert_eq!(queue.front_ms(), 1);
        assert_eq!(skip_wait(false, since(queue.front_ms(), now), Some(Duration::ZERO), budget), Some(Skip::Behind));

        // A one-shot synchronous make (`now` or `made_here`) can finish with
        // a refusal while its queue entry remains until a worker takes it.
        refused.make_with(|| None);
        assert_eq!(worker_outcome(&refused), WorkerOutcome::Refused);
        assert_eq!(queue.front_ms(), 9_900, "a finished head is not a worker backlog");
        assert_eq!(skip_wait(false, since(queue.front_ms(), now), Some(Duration::ZERO), budget), None);

        // The completed entry is still consumed normally for accounting,
        // and the new material is still there for a worker to make.
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &refused));
        let next = queue.pop(false, 1, EarlyWork::All).unwrap();
        assert!(Arc::ptr_eq(&next, &young));
        assert_eq!(worker_outcome(&next), WorkerOutcome::Pending);
        assert_eq!(queue.front_ms(), 0);
    }

    /// The early list is made in the order the last run first drew with its
    /// pipelines, not the order the title creates them: those of the first
    /// world frame go before those of the menus' loading that were created
    /// first. Within a frame the compute programs go first; a slow one goes
    /// when its time comes; those with no time known come last, as queued.
    #[test]
    fn the_early_list_is_made_in_the_order_it_was_first_drawn() {
        let of = |at: Option<(u32, u32)>, compute| {
            let mut p = Pending::new(Vec::new(), None);
            p.compute = compute;
            p.first_use = AtomicU64::new(at.map_or(u64::MAX, |(f, ms)| u64::from(f) << 32 | u64::from(ms)));
            Arc::new(p)
        };
        // Created in this order; first drawn in the order of the names.
        let unknown = of(None, false);
        let late = of(Some((900, 5)), false);
        let geometry = of(Some((40, 1)), false);
        let light = of(Some((40, 9)), true);
        let slow_first = of(Some((3, 0)), false);
        let slow_late = of(Some((500, 0)), false);
        let unknown_too = of(None, true);
        let mut queue = Queue::new();
        for (p, slow) in [
            (&unknown, false),
            (&late, false),
            (&geometry, false),
            (&light, false),
            (&slow_first, true),
            (&slow_late, true),
            (&unknown_too, false),
        ] {
            assert_eq!(queue.push_as(p, EARLY, slow), Some(true));
        }
        let order = [&slow_first, &light, &geometry, &slow_late, &late, &unknown, &unknown_too];
        for p in order {
            let made = queue.pop(false, 8, EarlyWork::All).unwrap();
            assert!(Arc::ptr_eq(&made, p));
            if made.was_slow.load(Ordering::Relaxed) {
                queue.slow_now -= 1;
            }
        }
        assert!(queue.pop(false, 8, EarlyWork::All).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &long));
        assert!(queue.pop(false, 1, EarlyWork::All).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1, EarlyWork::All).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &longer));
        assert!(queue.pop(false, 1, EarlyWork::All).is_none());
    }

    /// An extra thread takes a slow pipeline only while nothing is requested
    /// and no pass over the screen waits, skips one promoted since, and
    /// leaves the workers' slow count alone; the extras are capped at the
    /// processors left.
    #[test]
    fn extra_threads_take_slow_ones_only_when_nothing_is_asked_for() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, promoted, longer, asked) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &promoted, &longer] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&asked, REQUESTED, false), Some(true));
        assert!(queue.take_slow(EarlyWork::All).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 0, EarlyWork::All).unwrap(), &asked));
        let screen = {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = true;
            Arc::new(p)
        };
        if screens_first() {
            assert_eq!(queue.push(&screen, REQUESTED), Some(true));
            assert!(queue.take_slow(EarlyWork::All).is_none());
            assert!(Arc::ptr_eq(&queue.pop(true, 0, EarlyWork::All).unwrap(), &screen));
        }
        let compute = {
            let mut p = Pending::new(Vec::new(), None);
            p.compute = true;
            Arc::new(p)
        };
        assert_eq!(queue.push(&compute, REQUESTED), Some(true));
        assert!(queue.take_slow(EarlyWork::All).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 0, EarlyWork::All).unwrap(), &compute));
        assert!(Arc::ptr_eq(&queue.take_slow(EarlyWork::All).unwrap(), &long));
        assert_eq!(long.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(!long.was_slow.load(Ordering::Relaxed));
        assert_eq!(queue.slow_now, 0);
        // A draw asked for this one meanwhile, and a worker has it.
        assert_eq!(queue.push_as(&promoted, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 0, EarlyWork::All).unwrap(), &promoted));
        assert!(Arc::ptr_eq(&queue.take_slow(EarlyWork::All).unwrap(), &longer));
        assert!(queue.take_slow(EarlyWork::All).is_none());
        assert_eq!(queue.slow_now, 0);
        assert_eq!(extras_for(12, 16, 32), 12);
        assert_eq!(extras_for(20, 16, 32), 12);
        assert_eq!(extras_for(4, 16, 8), 0);
        assert_eq!(extras_for(0, 2, 32), 0);
    }

    /// A wait is given up before it begins only when it cannot end within
    /// the budget: the pipeline was first asked for longer ago than that, or
    /// no worker has it and the front of the line has stood that long.
    #[test]
    fn a_wait_that_cannot_end_in_the_budget_is_not_begun() {
        let budget = Duration::from_millis(500);
        let (young, old) = (Some(Duration::from_millis(20)), Some(Duration::from_millis(501)));
        // A first use on a warm cache: the front is young, the wait is kept.
        assert_eq!(skip_wait(false, young, Some(Duration::ZERO), budget), None);
        assert_eq!(skip_wait(false, None, None, budget), None);
        // In a worker's hands and asked for within the budget: kept, whatever the line.
        assert_eq!(skip_wait(true, old, young, budget), None);
        assert_eq!(skip_wait(true, old, Some(budget), budget), None);
        // Asked for longer ago than the budget: not begun, in hand or not.
        assert_eq!(skip_wait(true, young, old, budget), Some(Skip::Old));
        assert_eq!(skip_wait(false, None, old, budget), Some(Skip::Old));
        // No worker has it and the front has stood a budget: not begun, a first use too.
        assert_eq!(skip_wait(false, old, Some(Duration::ZERO), budget), Some(Skip::Behind));
        assert_eq!(skip_wait(false, old, None, budget), Some(Skip::Behind));
        // A time never noted is "just now", not "long ago".
        assert_eq!(since(0, 10_000), None);
        assert_eq!(since(1, 601), Some(Duration::from_millis(600)));
        assert_eq!(since(700, 601), Some(Duration::ZERO));
        assert_eq!(skip_wait(true, None, since(0, 10_000), budget), None);
    }

    /// The front of the requested line is the oldest entry no worker took.
    #[test]
    fn the_front_of_the_line_is_the_oldest_requested_one() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (early, first, second) = (new(), new(), new());
        let mut queue = Queue::new();
        assert_eq!(queue.front_ms(), 0);
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert_eq!(queue.front_ms(), 0);
        assert_eq!(queue.push_as(&first, REQUESTED, false), Some(true));
        first.queued_ms.store(7, Ordering::Relaxed);
        assert_eq!(queue.push_as(&second, REQUESTED, false), Some(true));
        second.queued_ms.store(9, Ordering::Relaxed);
        assert_eq!(queue.front_ms(), 7);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &first));
        assert_eq!(queue.front_ms(), 9);
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &second));
        assert_eq!(queue.front_ms(), 0);
        assert_eq!(early.queued_ms.load(Ordering::Relaxed), 0);
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1, EarlyWork::All).unwrap(), &screen));
        assert!(queue.pop(true, 1, EarlyWork::All).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &world));
    }

    /// A frame's compute programs (its lights, probes, air) go before the
    /// material draws' pipelines asked for earlier, but after the passes over
    /// the screen.
    #[test]
    fn requested_compute_programs_go_before_material_draws() {
        let of = |screen, compute| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            p.compute = compute;
            Arc::new(p)
        };
        let (draw, compute, screen) = (of(false, false), of(false, true), of(true, false));
        let mut queue = Queue::new();
        for p in [&draw, &compute, &screen] {
            assert_eq!(queue.push(p, REQUESTED), Some(true));
        }
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &screen));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &compute));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &draw));
        // One made early and asked for later is not made twice.
        let later = of(false, true);
        assert_eq!(queue.push(&later, EARLY), Some(true));
        assert_eq!(queue.push(&later, REQUESTED), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1, EarlyWork::All).unwrap(), &later));
        assert!(queue.pop(false, 1, EarlyWork::All).is_none());
    }

    #[test]
    fn slow_pipelines_leave_two_workers_for_the_rest() {
        assert_eq!(slow_limit_for(8, None, false), 6);
        assert_eq!(slow_limit_for(16, None, false), 14);
        // What it was: a quarter of 8.
        assert_eq!(slow_limit_for(8, Some(6), false), 2);
        assert_eq!(slow_limit_for(2, None, false), 1);
        assert_eq!(slow_limit_for(1, Some(5), false), 1);
        assert_eq!(slow_limit_for(8, None, true), usize::MAX);
    }

    #[test]
    fn extra_workers_fill_the_processors_the_others_leave_but_two() {
        assert_eq!(extra_workers(8, 16), 6);
        assert_eq!(extra_workers(8, 12), 2);
        assert_eq!(extra_workers(8, 10), 0);
        assert_eq!(extra_workers(2, 4), 0);
        assert_eq!(extra_workers(8, 32), 6);
    }

    #[test]
    fn the_picture_waits_for_the_workers_for_three_seconds_after_a_wait_in_vain() {
        assert!(!starved_between(0, 5));
        // Noted at 10,000 ms (stored plus one).
        assert!(starved_between(10_001, 10_000));
        assert!(starved_between(10_001, 12_999));
        assert!(!starved_between(10_001, 13_000));
    }

    /// A pipeline left out on purpose is never queued, so its host pipeline
    /// stays unmade for good: the drop log must say so, not "being made"
    /// (591 indirect draws a frame were counted under that label).
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn a_pipeline_left_out_is_not_reported_as_being_made() {
        let shader = |name: &[u8]| {
            Arc::new(Shader {
                stage: "compute",
                hash: "0".repeat(16),
                container: name.to_vec().into(),
                ambient: None,
                identified: OnceLock::new(),
                program: None,
                stock: OnceLock::new(),
                translated: OnceLock::new(),
                builder: OnceLock::new(),
                code: Mutex::new(None),
                reload: Mutex::new(()),
                worker_compiled: AtomicBool::new(false),
            })
        };
        // (the default: `VICTORY_BVH_BUILDER` and `VICTORY_RT_RESOLVE` unset; the pass is
        // named by the title's facts, so there is nothing to look at without them)
        let Some(name) = crate::pipeline::known::names().first() else { return };
        let resolve = Pending::new(vec![shader(name)], None);
        let why = missing(&resolve).expect("no host pipeline");
        assert!(why.starts_with("left out: "), "{why}");
        let other = Pending::new(vec![shader(b"..Other_Pass..")], None);
        assert_eq!(missing(&other).as_deref(), Some("being made"));
    }
}
