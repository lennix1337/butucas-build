//! Explicit capture-only qualification through a fresh dynamic table binding.
//!
//! The selected table uses the ordinary dynamic constructor and refresh, even
//! when the production shader would use mutable mirrored title slots. This
//! deliberately changes the binding variant, not the resource byte semantics.
//! The diagnostic gather reads the actual dynamic descriptor table at the
//! command position, including a CBV repointed by submission card steps.
//! It never executes the title shader and never writes a title UAV. Refused
//! captures are still suppressed. This is not an uninstrumented timing run.
use std::cell::RefCell;
use std::io::Read;
#[cfg(feature = "diagnostics")]
use std::io::Write;
use std::path::PathBuf;
#[cfg(feature = "diagnostics")]
use std::sync::{Arc, Mutex};
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering},
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::HostList;
#[cfg(feature = "diagnostics")]
use crate::host::{Host, host, transition};
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use victory_shader::{RootType, native::ResourceType};

#[cfg(feature = "diagnostics")]
const MAX_ATTEMPTS: u32 = 4;
#[cfg(feature = "diagnostics")]
static LIVE: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "diagnostics")]
static NEXT: AtomicU32 = AtomicU32::new(1);

/// Capacity is charged only for an admissible recording. A discarded,
/// never-reserved recording releases it; actual run reservations remain
/// pinned conservatively even after a shared-fence rescue.
#[cfg(feature = "diagnostics")]
struct Permit<'a>(&'a AtomicU32);

#[cfg(feature = "diagnostics")]
impl<'a> Permit<'a> {
    fn acquire(live: &'a AtomicU32) -> Option<Self> {
        live.fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
            (n < MAX_ATTEMPTS).then_some(n + 1)
        }).ok()?;
        Some(Self(live))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
#[cfg(feature = "diagnostics")]
const MAX_BYTES: u32 = 16 << 20;
#[cfg(feature = "diagnostics")]
const HEADER: u32 = 32;
#[cfg(feature = "diagnostics")]
const MAGIC: u32 = 0x5644_4331;
#[cfg(feature = "diagnostics")]
const MAX_PINNED_SOURCE_BYTES: u64 = 64 << 20;

struct Config {
    #[cfg(feature = "diagnostics")]
    directory: PathBuf,
    #[cfg(feature = "diagnostics")]
    go: Option<Mutex<GoGate>>,
    #[cfg(feature = "diagnostics")]
    producer: Option<ProducerConfig>,
    original: Vec<u8>,
}

#[cfg(feature = "diagnostics")]
struct ProducerConfig {
    original: Vec<u8>,
    state: Mutex<ProducerState>,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct ProducerState {
    anchor: Option<Input>,
    proof: Option<u64>,
    attempts: u32,
    bytes: u32,
    last: Option<std::time::Instant>,
    pending: Option<u32>,
}

#[cfg(feature = "diagnostics")]
static PRODUCER_LIVE: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "diagnostics")]
static PRODUCER_NEXT: AtomicU32 = AtomicU32::new(1);

// Numeric range is a cheap diagnostic prefilter only. Actual evidence
// always checks the retained live allocation under ProducerState's lock.
#[cfg(feature = "diagnostics")]
static ANCHOR_ADDRESS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static ANCHOR_BYTES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(feature = "diagnostics")]
fn producer_config() -> Option<&'static ProducerConfig> {
    match mode() {
        Mode::Armed(c) => c.producer.as_ref(),
        _ => None,
    }
}

/// Called before skip/missing pipeline gates, for both command routes.
/// Unlike begin_producer this records the request even without a host PSO.
pub(super) fn producer_requested(pipeline: This, indirect: bool) -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(c) = producer_config()
        && crate::pipeline::decal_capture_target(pipeline, Some(&c.original)).0 {
        static DIRECT: AtomicU32 = AtomicU32::new(0);
        static INDIRECT: AtomicU32 = AtomicU32::new(0);
        let n = (if indirect { &INDIRECT } else { &DIRECT }).fetch_add(1, Ordering::Relaxed);
        if n < 4 || n.is_power_of_two() {
            tracing::info!(id = "E-GPU-DECAL-PRODUCER-SEEN", indirect, count=n+1,
                "exact private producer requested before pipeline admission");
        }
        return true;
    }
    let _ = (pipeline, indirect);
    false
}

pub(super) fn producer_outcome(exact: bool, reason: &'static str) {
    if exact {
        #[cfg(feature = "diagnostics")]
        {
            // Bound distinct reasons independently: an early repeated
            // missing PSO must not hide a later held/merged/bind failure.
            static COUNTS: Mutex<Vec<(&'static str,u32)>> = Mutex::new(Vec::new());
            let mut counts = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
            let n = if let Some((_, n)) = counts.iter_mut().find(|(r,_)| *r == reason) {
                *n = n.saturating_add(1); *n
            } else if counts.len() < 32 {
                counts.push((reason,1)); 1
            } else { return };
            if n <= 4 || n.is_power_of_two() {
                tracing::info!(id = "E-GPU-DECAL-PRODUCER-OUTCOME", reason, count=n,
                    "exact producer request did not establish a post-state receipt");
            }
        }
        let _ = reason;
    }
}

/// Observe a normal compute binding, not a second descriptor lookup. A
/// recorded command plus matching refresh is still only a possible writer,
/// never proof that its GPU stores changed the heap.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Observation { anchor: Option<Input>, full: bool, partial: bool }
#[cfg(feature = "diagnostics")]
thread_local! { static OBSERVATION: RefCell<Option<Observation>> = const { RefCell::new(None) }; }

pub(super) struct Observe;
impl Drop for Observe {
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        OBSERVATION.with(|o| { o.borrow_mut().take(); });
    }
}

pub(super) fn observe() -> Option<Observe> {
    #[cfg(feature = "diagnostics")]
    if ANCHOR_ADDRESS.load(Ordering::Relaxed) != 0 {
        OBSERVATION.with(|o| { *o.borrow_mut() = Some(Observation::default()); });
        return Some(Observe);
    }
    None
}

pub(super) fn observe_uav(shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, len: u64) {
    #[cfg(feature = "diagnostics")]
    {
        let at = ANCHOR_ADDRESS.load(Ordering::Relaxed);
        let n = u64::from(ANCHOR_BYTES.load(Ordering::Relaxed));
        if at == 0 || len == 0 || !address.checked_add(len).is_some_and(|end| end > at)
            || !at.checked_add(n).is_some_and(|end| end > address) { return; }
        OBSERVATION.with(|o| {
            let mut o = o.borrow_mut();
            let Some(o) = o.as_mut() else { return };
            let Some(c) = producer_config() else { return };
            let s = c.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(a) = s.anchor.as_ref() else { return };
            if !a.live() || shadow.is_dead() || shadow.id()!=a.shadow
                || shadow.buffer.as_raw()!=a.resource.as_raw()
                || !a.live.as_ref().is_some_and(|w| w.ptr_eq(&std::sync::Arc::downgrade(shadow)))
                || !address.checked_add(len).is_some_and(|end| end > a.address)
                || !a.address.checked_add(u64::from(a.bytes)).is_some_and(|end| end > address)
                || shadow.offset_in(address).is_none() || shadow.offset_in(a.address).is_none()
                || shadow.offset(a.address)!=a.offset || shadow.left(address)<len { return; }
            if let Some(old) = o.anchor.as_ref() {
                if !old.same_live(a) { return; }
            } else {
                o.anchor = Some(a.clone());
            }
            if address==a.address && len==u64::from(a.bytes) { o.full=true; }
            else { o.partial=true; }
        });
    }
    let _ = (shadow, address, len);
}

impl Observe {
    pub(super) fn recorded(self, p: &HostPipeline, indirect: bool) {
        #[cfg(feature = "diagnostics")]
        if let Some(o) = OBSERVATION.with(|o| o.borrow_mut().take())
            && (o.full || o.partial) {
            let still_live = producer_config().is_some_and(|c| {
                let s = c.state.lock().unwrap_or_else(|e| e.into_inner());
                s.anchor.as_ref().zip(o.anchor.as_ref()).is_some_and(|(a,b)| a.same_live(b))
            });
            if !still_live { return; }
            static SEEN: Mutex<Vec<(String,bool,bool,bool)>> = Mutex::new(Vec::new());
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len()<64 && !seen.iter().any(|v| v.0.as_str()==p.name.as_ref() && v.1==indirect && v.2==o.full && v.3==o.partial) {
                seen.push((p.name.to_string(),indirect,o.full,o.partial));
                tracing::info!(id = "E-GPU-DECAL-PRODUCER-CANDIDATE", pipeline=%p.name,
                    indirect, full=o.full, partial=o.partial,
                    "recorded normal command declared store-capable UAV refresh on same live heap; not proof of mutation or GPU execution");
            }
        }
        let _ = (p,indirect);
    }
}

/// A late-world diagnostic must not spend its bounded capture slots during
/// initial heap creation. Poll only at selected dispatches, at most ten
/// times per second, and latch a successful explicit trigger for this run.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct GoGate {
    checked: Option<std::time::Instant>,
    started: bool,
}

#[cfg(feature = "diagnostics")]
impl GoGate {
    fn poll(&mut self, now: std::time::Instant, present: impl FnOnce() -> bool) -> bool {
        if !self.started
            && self.checked.is_none_or(|last| now.saturating_duration_since(last) >= std::time::Duration::from_millis(100))
        {
            self.checked = Some(now);
            self.started = present();
        }
        self.started
    }
}

// An invalid requested configuration still suppresses admitted patches.
enum Mode {
    Disabled,
    Refused,
    Armed(Box<Config>),
}

fn mode() -> &'static Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    MODE.get_or_init(|| {
        let Some(directory) = std::env::var_os("VICTORY_DECAL_CAPTURE_ONLY") else { return Mode::Disabled };
        if directory.is_empty() || directory == "0" { return Mode::Disabled; }
        let config = (|| {
            let directory = std::fs::canonicalize(PathBuf::from(directory)).ok()?;
            victory_core::ensure_outside_repo(&directory).ok()?;
            if !directory.is_dir() { return None; }
            let original = PathBuf::from(std::env::var_os("VICTORY_DECAL_QUALIFY_CONTAINER")?);
            victory_core::ensure_outside_repo(&original).ok()?;
            // No unbounded external input allocation.
            if std::fs::metadata(&original).ok()?.len() > 1 << 20 { return None; }
            let mut bytes = Vec::new();
            std::fs::File::open(original).ok()?.take((1 << 20) + 1).read_to_end(&mut bytes).ok()?;
            let original = bytes;
            if original.is_empty() || original.len() > 1 << 20 { return None; }
            #[cfg(feature = "diagnostics")]
            let producer = if let Some(path) = std::env::var_os("VICTORY_DECAL_PRODUCER_CONTAINER") {
                let path = std::fs::canonicalize(PathBuf::from(path)).ok()?;
                victory_core::ensure_outside_repo(&path).ok()?;
                let mut bytes = Vec::new();
                std::fs::File::open(path).ok()?.take((1 << 20) + 1).read_to_end(&mut bytes).ok()?;
                if bytes.is_empty() || bytes.len() > 1 << 20 || bytes == original { return None; }
                Some(ProducerConfig { original: bytes, state: Mutex::new(ProducerState::default()) })
            } else { None };
            Some(Config {
                #[cfg(feature = "diagnostics")]
                directory,
                #[cfg(feature = "diagnostics")]
                go: std::env::var_os("VICTORY_DECAL_CAPTURE_WAIT_GO")
                    .is_some_and(|v| v == "1")
                    .then(|| Mutex::new(GoGate::default())),
                #[cfg(feature = "diagnostics")]
                producer,
                original,
            })
        })();
        match config {
            Some(c) => {
                tracing::warn!(id = "E-GPU-DECAL-CAPTURE-ARMED", "capture-only decal diagnostic armed; fresh dynamic binding variant, admitted title dispatches suppressed even if capture refused");
                #[cfg(feature = "diagnostics")]
                if c.producer.is_some() {
                    tracing::warn!(id = "E-GPU-DECAL-PRODUCER-ARMED", "selected captures require a completed matching nonfree producer post-state; ordinary producer dispatch unchanged");
                }
                Mode::Armed(Box::new(c))
            }
            None => {
                tracing::warn!(id = "E-GPU-DECAL-CAPTURE-CONFIG", "invalid private capture directory or external original; admitted decal dispatches suppressed, no captures");
                Mode::Refused
            }
        }
    })
}

/// The existing diagnostic fence hooks also service this independent probe.
#[cfg(feature = "diagnostics")]
pub(crate) fn enabled() -> bool {
    matches!(mode(), Mode::Armed(_))
}

pub(super) fn target(pipeline: This) -> (bool, bool) {
    match mode() {
        Mode::Disabled => (false, false),
        Mode::Refused => crate::pipeline::decal_capture_target(pipeline, None),
        Mode::Armed(c) => crate::pipeline::decal_capture_target(pipeline, Some(&c.original)),
    }
}

pub(super) fn suppressed(reason: &'static str) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    if count < 16 || count.is_power_of_two() {
        tracing::info!(
            id = "E-GPU-DECAL-CAPTURE-SUPPRESSED",
            count = count + 1,
            reason,
            "selected title dispatch not executed"
        );
    }
}

/// An actual retained raw descriptor and its original view extent. The GPU
/// gather verifies the descriptor's byte dimensions independently.
#[derive(Clone)]
pub(crate) struct Input {
    pub(crate) address: u64,
    pub(crate) bytes: u32,
    pub(crate) shadow: u64,
    pub(crate) resource: ID3D12Resource,
    pub(crate) offset: u64,
    live: Option<std::sync::Weak<crate::shadow::Shadow>>,
}

#[cfg(feature = "diagnostics")]
impl Input {
    fn live(&self) -> bool {
        self.live.as_ref().and_then(std::sync::Weak::upgrade).is_some_and(|s| {
            !s.is_dead() && !s.arena_backed() && s.id() == self.shadow
                && s.buffer.as_raw() == self.resource.as_raw()
                && s.offset_in(self.address).is_some() && s.offset(self.address) == self.offset
                && s.left(self.address) >= u64::from(self.bytes)
        })
    }

    fn same_live(&self, other: &Self) -> bool {
        self.address == other.address && self.bytes == other.bytes && self.shadow == other.shadow
            && self.offset == other.offset && self.resource.as_raw() == other.resource.as_raw()
            && self.live.as_ref().zip(other.live.as_ref()).is_some_and(|(a,b)| a.ptr_eq(b))
            && self.live() && other.live()
    }
}

struct Binding {
    producer: bool,
    heap: Option<ID3D12DescriptorHeap>,
    first: Option<u32>,
    inputs: [Option<Input>; 3],
    cbv: Option<(u64, u32)>,
    cbv_resource: Option<ID3D12Resource>,
    promoted: bool,
    root_source: Option<(ID3D12Resource, u64)>,
    root_bound: bool,
    actual_table: Option<u32>,
    raw_active: bool,
    raw_result: Option<Input>,
    raw_refreshed: bool,
    bad: bool,
}

impl Binding {
    fn new(producer: bool, promoted: bool) -> Self {
        Self { producer, heap: None, first: None, inputs: [None, None, None],
            cbv: None, cbv_resource: None, promoted, root_source: None, root_bound: false,
            actual_table: None, raw_active: false, raw_result: None, raw_refreshed: false, bad: false }
    }
}

thread_local! { static ACTIVE: RefCell<Option<Binding>> = const { RefCell::new(None) }; }

pub(super) struct Active;
impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.with(|a| {
            a.borrow_mut().take();
        });
    }
}

/// Only this exact ABI and ordinary or explicitly resolved promoted CBVs
/// are supported. Other modes are refused, not silently disabled.
pub(super) fn begin(exact: bool, list: &HostList, p: &HostPipeline) -> Option<Active> {
    if !exact || !matches!(mode(), Mode::Armed(_)) {
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if let Mode::Armed(config) = mode()
        && let Some(go) = &config.go
        && !go.lock().unwrap_or_else(|e| e.into_inner()).poll(std::time::Instant::now(), || config.directory.join("go").is_file())
    {
        // The caller still suppresses the selected title dispatch. No binding
        // or permit has been acquired, and no GPU work is recorded here.
        suppressed("waiting for private capture go file");
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if LIVE.load(Ordering::Acquire) >= MAX_ATTEMPTS {
        suppressed("capture capacity exhausted");
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(config) = producer_config() {
        let mut state = config.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.anchor.as_ref().is_some_and(|a| !a.live()) {
            state.anchor = None;
            state.proof = None;
            ANCHOR_ADDRESS.store(0, Ordering::Relaxed);
            ANCHOR_BYTES.store(0, Ordering::Relaxed);
        }
        if state.anchor.is_some() && state.proof.is_none() {
            suppressed("waiting for positive private producer receipt");
            return None;
        }
    }
    let promoted =
        matches!(p.stages.as_slice(), [s] if matches!(s.table_cbvs.as_slice(), [(1,24,_,_)]));
    let valid = cfg!(feature = "diagnostics")
        && list.engine == crate::host::two_queues::Engine::Direct
        && !crate::host::two_queues::on()
        && !super::null_gpu(false)
        && !super::native::on()
        && !victory_shader::emit::constants_raw()
        && victory_shader::emit::raw_views() == 0
        && victory_shader::emit::index_tables() == 0
        && p.compute
        && matches!(p.stages.as_slice(), [s] if (s.table_cbvs.is_empty() || promoted) && s.root_cbvs.is_empty()
            && s.root_uavs.is_empty() && s.translated().threads == Some([128,1,1]) && abi(&s.translated().used));
    if !valid {
        suppressed("unsupported selected binding ABI or queue mode");
        return None;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        assert!(a.is_none(), "nested decal capture binding");
        *a = Some(Binding::new(false, promoted));
    });
    Some(Active)
}

/// A post-state observation records the command actually emitted, not
/// a guessed group count from an indirect maximum or argument address.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) enum ProducerCommand {
    Direct { requested: [u32;3], groups: [u32;3], counted: bool },
    Indirect { max: u32, stride: u32, counted: bool },
}

#[cfg(feature = "diagnostics")]
impl ProducerCommand {
    fn valid(self) -> bool {
        match self {
            Self::Direct { groups, .. } => groups[0] > 0 && groups[0] <= 1024 && groups[1..] == [1,1],
            Self::Indirect { max, stride, .. } => max > 0 && max <= 1024 && stride >= 12 && stride % 4 == 0,
        }
    }
    fn groups(self) -> [u32;3] {
        match self { Self::Direct { groups, .. } => groups, Self::Indirect { .. } => [0;3] }
    }
    // VDPROD02 records route, count flag, requested dimensions, emitted
    // groups, indirect maximum and stride. Indirect groups are UNKNOWN,
    // not zero dispatches: only the command's position is established.
    fn words(self) -> [u32;10] {
        match self {
            Self::Direct { requested: [x,y,z], groups: [a,b,c], counted } => [0, u32::from(counted), x,y,z,a,b,c,0,0],
            Self::Indirect { max,stride,counted } => [1,u32::from(counted),0,0,0,0,0,0,max,stride],
        }
    }
}

pub(super) fn producer_recorded(exact: bool, command: ProducerCommand) {
    #[cfg(feature = "diagnostics")]
    if exact {
        static DIRECT: AtomicU32 = AtomicU32::new(0);
        static INDIRECT: AtomicU32 = AtomicU32::new(0);
        let indirect = matches!(command, ProducerCommand::Indirect { .. });
        let n = (if indirect { &INDIRECT } else { &DIRECT }).fetch_add(1, Ordering::Relaxed);
        if n < 4 || n.is_power_of_two() {
            tracing::info!(id = "E-GPU-DECAL-PRODUCER-RECORDED", indirect, count=n+1,
                command_words=?command.words(), "exact producer command recorded normally; indirect execution count and actual stores unknown");
        }
    }
    let _ = (exact, command);
}

/// Exact request identity was established before the pipeline gates.
/// The producer is never suppressed, and no ordinary binding is replaced.
#[cfg(feature = "diagnostics")]
pub(super) fn begin_producer(list: &HostList, p: &HostPipeline, exact: bool,
    command: ProducerCommand) -> Option<Active> {
    if !exact { return None; }
    let config = producer_config()?;
    let state = config.state.lock().unwrap_or_else(|e| e.into_inner());
    if !state.anchor.as_ref().is_some_and(Input::live) || state.proof.is_some() || state.pending.is_some()
        || state.attempts >= MAX_ATTEMPTS || state.bytes >= MAX_BYTES
        || state.last.is_some_and(|last| last.elapsed() < std::time::Duration::from_secs(10)) {
        return None;
    }
    drop(state);
    if !command.valid()
        || list.engine != crate::host::two_queues::Engine::Direct || crate::host::two_queues::on()
        || super::null_gpu(false) || super::native::on() || victory_shader::emit::constants_raw()
        || victory_shader::emit::raw_views() != 0 || victory_shader::emit::index_tables() != 0
        || !p.compute || !matches!(p.stages.as_slice(), [s] if s.table_cbvs.is_empty()
            && s.translated().threads == Some([1024,1,1]) && s.translated().stores
            && producer_abi(&s.translated().used)) {
        producer_refused("unsupported producer dispatch or binding ABI");
        return None;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        assert!(a.is_none(), "nested producer capture binding");
        *a = Some(Binding::new(true, false));
    });
    Some(Active)
}

#[cfg(not(feature = "diagnostics"))]
pub(super) fn begin_producer(_: &HostList, _: &HostPipeline, _: bool, _: ProducerCommand) -> Option<Active> { None }

#[cfg(feature = "diagnostics")]
fn producer_abi(used: &[victory_shader::UsedResource]) -> bool {
    [(8, ResourceType::Srv, 52), (24, ResourceType::Uav, 1), (64, ResourceType::Cbv, 0)]
        .into_iter().all(|(off, kind, stride)| used.iter().filter(|u| u.root == RootType::Table
            && u.slot == 1 && u.table_offset_dwords == off && u.kind == kind && u.stride == stride).count() == 1)
}

#[cfg(feature = "diagnostics")]
fn producer_refused(why: &'static str) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    if n < 16 || n.is_power_of_two() {
        tracing::info!(id = "E-GPU-DECAL-PRODUCER-REFUSED", why, count = n+1, "producer diagnostic refused; normal dispatch path unchanged");
    }
}

/// The replay implements full groups only. Even an apparently full counted
/// dispatch can carry a different root word, so refuse that ABI for now.
pub(super) fn dispatch_shape(groups: [u32; 3], counted: bool) -> Result<(), &'static str> {
    if counted {
        return Err("counted-thread dispatch ABI unsupported");
    }
    if groups != [1, 1, 1] {
        return Err("unsupported dispatch group count");
    }
    Ok(())
}

fn abi(used: &[victory_shader::UsedResource]) -> bool {
    used.len() == 4
        && [
            (0, ResourceType::Uav, 1),
            (8, ResourceType::Uav, 12),
            (16, ResourceType::Uav, 8),
            (24, ResourceType::Cbv, 0),
        ]
        .into_iter()
        .all(|(off, kind, stride)| {
            used.iter()
                .filter(|u| {
                    u.root == RootType::Table
                        && u.slot == 1
                        && u.table_offset_dwords == off
                        && u.kind == kind
                        && u.stride == stride
                })
                .count()
                == 1
        })
}

pub(super) fn tracking(slot: u8, k: u32) -> bool {
    slot == 1 && !matches!(mode(), Mode::Disabled) && ACTIVE.with(|a| a.borrow().as_ref().is_some_and(|b| {
        if b.producer { k == 3 || k == 8 } else { k < 4 }
    }))
}

/// A producer uses only the ordinary newly allocated dynamic table. A
/// reused table (even one needing some new slots) is not a fresh receipt.
pub(super) fn producer_table(slot: u8, fresh: bool) {
    if slot != 1 || fresh { return; }
    ACTIVE.with(|a| {
        if let Some(b) = a.borrow_mut().as_mut().filter(|b| b.producer) { b.bad = true; }
    });
}

/// The normal scratch CBV can be repointed at submission by card_steps.
/// The producer's independent pin must cover the actual resource. Require
/// an explicit stage-zero configuration for deferred scratch; direct/card
/// fills have no deferred slot rewrite and use the normal descriptor pin.
pub(super) fn producer_deferred_cbv(slot: u8, k: u32) {
    if slot != 1 || k != 8 { return; }
    ACTIVE.with(|a| {
        if let Some(b) = a.borrow_mut().as_mut().filter(|b| b.producer) {
            static STAGE_ZERO: OnceLock<bool> = OnceLock::new();
            if !*STAGE_ZERO.get_or_init(|| std::env::var_os("VICTORY_CARD_STEPS").is_some_and(|v| v == "0")) {
                b.bad = true;
            }
        }
    });
}

/// Scope the metadata to this exact normal make/listed-write operation.
/// A cache hit without actual creation metadata is intentionally refused.
pub(super) fn start_raw(slot: u8, k: u32) {
    if !tracking(slot, k) {
        return;
    }
    ACTIVE.with(|a| {
        if let Some(b) = a.borrow_mut().as_mut() {
            if (b.producer && k != 3) || (!b.producer && k >= 3) { return; }
            b.raw_active = true;
            b.raw_result = None;
            b.raw_refreshed = false;
        }
    });
}

pub(super) fn take_raw() -> Option<Input> {
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let b = a.as_mut()?;
        b.raw_active = false;
        let result = b.raw_result.take();
        result.filter(|_| b.raw_refreshed)
    })
}

/// Called only at actual raw UAV creation, with the exact host descriptor
/// first element/count and the Shadow used by CreateUnorderedAccessView.
pub(crate) fn built_raw(shadow: &crate::shadow::Shadow, address: u64, first: u64, count: u32) {
    if matches!(mode(), Mode::Disabled) {
        return;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(b) = a.as_mut().filter(|b| b.raw_active) else {
            return;
        };
        if b.raw_result.is_some() {
            b.bad = true;
            return;
        }
        let Some(offset) = first.checked_mul(4) else {
            return;
        };
        let Some(bytes) = count.checked_mul(4).filter(|&n| n > 0) else {
            return;
        };
        if shadow.is_dead()
            || shadow.arena_backed()
            || shadow.offset_in(address).is_none()
            || shadow.left(address) < u64::from(bytes)
            || shadow.offset(address) != offset
            || !offset.is_multiple_of(16)
            || offset
                .checked_add(u64::from(bytes))
                .is_none_or(|end| end > shadow.width())
        {
            return;
        }
        b.raw_result = Some(Input {
            address,
            bytes,
            shadow: shadow.id(),
            resource: shadow.buffer.clone(),
            offset,
            live: None,
        });
    });
}

/// Observe the *same* Shadow used by normal readable_now, not a second
/// independently resolved view that could race a new mapping.
pub(super) fn refreshed(shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, len: u64) {
    if matches!(mode(), Mode::Disabled) {
        return;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(b) = a.as_mut().filter(|b| b.raw_active) else {
            return;
        };
        b.raw_refreshed = b.raw_result.as_ref().is_some_and(|r| {
            r.shadow == shadow.id()
                && r.resource.as_raw() == shadow.buffer.as_raw()
                && r.address == address
                && u64::from(r.bytes) == len
                && shadow.offset_in(address).is_some()
                && r.offset == shadow.offset(address)
        });
        if b.raw_refreshed && let Some(r) = b.raw_result.as_mut() {
            r.live = Some(std::sync::Arc::downgrade(shadow));
        }
    });
}

// Only called from the actual table construction branches, after success.
// Slots that were reused without a complete tap are refused at finish.
fn note(slot: u8, k: u32, heap: &ID3D12DescriptorHeap, first: u32, f: impl FnOnce(&mut Binding)) {
    if !tracking(slot, k) {
        return;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(b) = a.as_mut() else { return };
        if b.first.is_some_and(|old| old != first)
            || b.heap
                .as_ref()
                .is_some_and(|old| old.as_raw() != heap.as_raw())
        {
            b.bad = true;
            return;
        }
        b.first = Some(first);
        if b.heap.is_none() {
            b.heap = Some(heap.clone());
        }
        f(b);
    });
}

pub(super) fn uav(slot: u8, k: u32, heap: &ID3D12DescriptorHeap, first: u32, input: Option<Input>) {
    note(slot, k, heap, first, |b| {
        let k = if b.producer && k == 3 { 0 } else { k };
        if k >= 3 || b.inputs[k as usize].is_some() {
            b.bad = true;
        } else {
            b.inputs[k as usize] = input;
        }
    });
}

/// Normal CBV creation completed, with logical bytes before host padding.
/// The descriptor may be repointed at submit: the gather reads the slot,
/// not this recording-time resource address.
#[allow(clippy::too_many_arguments)] // exact logical extent and actual host binding
pub(super) fn cbv(
    slot: u8,
    k: u32,
    heap: &ID3D12DescriptorHeap,
    first: u32,
    address: u64,
    size: u32,
    buffer: &ID3D12Resource,
    gpu: u64,
) {
    if !tracking(slot, k) {
        return;
    }
    // SAFETY: `buffer` is a live COM ID3D12Resource reference.
    let base = unsafe { buffer.GetGPUVirtualAddress() };
    // SAFETY: `buffer` is a live COM ID3D12Resource reference.
    let width = unsafe { buffer.GetDesc() }.Width;
    let valid = (36..=65536).contains(&size)
        && size.is_multiple_of(4)
        && gpu.is_multiple_of(256)
        && gpu
            .checked_sub(base)
            .and_then(|off| off.checked_add(u64::from(size).next_multiple_of(256)))
            .is_some_and(|end| end <= width);
    note(slot, k, heap, first, |b| {
        if k != (if b.producer { 8 } else { 3 }) || !valid || b.cbv.is_some() || b.promoted {
            b.bad = true;
        } else {
            b.cbv = Some((address, size));
            if b.producer { b.cbv_resource = Some(buffer.clone()); }
        }
    });
}

/// Exact source chosen by the normal promoted-root direct/card-fill path.
/// Memo-only or address-only scratch answers are deliberately not accepted.
pub(super) fn root_source(
    slot: u8,
    off: u32,
    address: u64,
    size: u32,
    buffer: &ID3D12Resource,
    gpu: u64,
) {
    if slot != 1 || off != 24 || !tracking(1, 3) {
        return;
    }
    // SAFETY: `buffer` is a live COM ID3D12Resource reference.
    let base = unsafe { buffer.GetGPUVirtualAddress() };
    // SAFETY: `buffer` is a live COM ID3D12Resource reference.
    let width = unsafe { buffer.GetDesc() }.Width;
    let valid = (36..=65536).contains(&size)
        && size.is_multiple_of(4)
        && gpu.is_multiple_of(16)
        && gpu
            .checked_sub(base)
            .and_then(|n| n.checked_add(u64::from(size)))
            .is_some_and(|end| end <= width);
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(b) = a.as_mut() else { return };
        if !b.promoted || !valid || b.cbv.is_some() {
            b.bad = true;
            return;
        }
        b.cbv = Some((address, size));
        b.root_source = Some((buffer.clone(), gpu));
    });
}

/// Called before dedupe can elide the actual root SRV write.
pub(super) fn root_bound(slot: u8, off: u32, gpu: u64) {
    if slot != 1 || off != 24 || !tracking(1, 3) {
        return;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(b) = a.as_mut() else { return };
        b.root_bound = b.promoted && b.root_source.as_ref().is_some_and(|(_, v)| *v == gpu);
        if !b.root_bound {
            b.bad = true;
        }
    });
}

/// The table word that the translated program actually receives, not the
/// original title handle. Reject any mismatch or multiple distinct words.
pub(super) fn user_data(t: &crate::pipeline::Translated, values: &[u32]) {
    if matches!(mode(), Mode::Disabled) {
        return;
    }
    ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let Some(b) = a.as_mut() else { return };
        for u in t
            .host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table && u.slot == 1)
        {
            let Some(&word) = values.get(u.index as usize) else {
                b.bad = true;
                continue;
            };
            if b.actual_table.is_some_and(|old| old != word) {
                b.bad = true;
            }
            b.actual_table = Some(word);
        }
    });
}

#[cfg(feature = "diagnostics")]
const GATHER: &str = r#"
#ifdef PROMOTED
#define RS "DescriptorTable(UAV(u0, numDescriptors=3, flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE)), RootConstants(num32BitConstants=4,b0), UAV(u3), SRV(t0)"
ByteAddressBuffer root_data : register(t0);
#else
#define RS "DescriptorTable(UAV(u0, numDescriptors=3, flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE), CBV(b1, flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE)), RootConstants(num32BitConstants=4,b0), UAV(u3)"
cbuffer Constants : register(b1) { uint4 data[4096]; };
#endif
cbuffer Sizes : register(b0) { uint4 sizes; };
RWByteAddressBuffer heap : register(u0);
RWByteAddressBuffer status : register(u1);
RWByteAddressBuffer reloc : register(u2);
RWByteAddressBuffer output : register(u3);
[RootSignature(RS)]
[numthreads(128,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint a,b,c;
    heap.GetDimensions(a); status.GetDimensions(b); reloc.GetDimensions(c);
    bool ok = a==sizes.x && b==sizes.y && c==sizes.z;
    if (id.x==0) {
        output.Store4(0, uint4(ok ? 0x56444331u : 0u,a,b,c));
        output.Store4(16, uint4(sizes.w,0u,0u,0u));
    }
    if (!ok) return;
    uint i=id.x*4u;
    uint value;
    if (i<sizes.x) value=heap.Load(i);
    else if (i<sizes.x+sizes.y) value=status.Load(i-sizes.x);
    else if (i<sizes.x+sizes.y+sizes.z) value=reloc.Load(i-sizes.x-sizes.y);
    else {
        uint j=i-sizes.x-sizes.y-sizes.z;
        if (j>=sizes.w) return;
#ifdef PROMOTED
        value=root_data.Load(j);
#else
        value=data[j/16u][(j/4u)%4u];
#endif
    }
    output.Store(32u+i,value);
}
"#;

// Observe only the already bound raw heap and table CBV, immediately AFTER
// the normal dispatch. Explicit sparse descriptor ranges preserve the
// original table offsets; no source descriptor is copied or reconstructed.
#[cfg(feature = "diagnostics")]
const PRODUCER_GATHER: &str = r#"
#define RS "DescriptorTable(UAV(u0, offset=3, flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE), CBV(b1, offset=8, flags=DESCRIPTORS_VOLATILE|DATA_VOLATILE)), RootConstants(num32BitConstants=4,b0), UAV(u1)"
cbuffer Sizes : register(b0) { uint4 sizes; };
cbuffer Constants : register(b1) { uint4 data[4096]; };
RWByteAddressBuffer heap : register(u0);
RWByteAddressBuffer output : register(u1);
[RootSignature(RS)]
[numthreads(128,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint a; heap.GetDimensions(a);
    bool ok = a==sizes.x;
    if (id.x==0) {
        output.Store4(0,uint4(ok ? 0x56444332u : 0u,a,sizes.y,0u));
        output.Store4(16,uint4(0u,0u,0u,0u));
    }
    if (!ok) return;
    uint i=id.x*4u;
    uint value;
    if (i<sizes.x) value=heap.Load(i);
    else {
        uint j=i-sizes.x;
        if (j>=sizes.y) return;
        value=data[j/16u][(j/4u)%4u];
    }
    output.Store(32u+i,value);
}
"#;

#[cfg(feature = "diagnostics")]
struct Pass {
    device: usize,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
#[cfg(feature = "diagnostics")]
fn pass(host: &Host, promoted: bool) -> Option<&'static Pass> {
    gather_pass(host, promoted, false)
}

#[cfg(feature = "diagnostics")]
fn gather_pass(host: &Host, promoted: bool, producer: bool) -> Option<&'static Pass> {
    static TABLE: OnceLock<Option<Pass>> = OnceLock::new();
    static ROOT: OnceLock<Option<Pass>> = OnceLock::new();
    static PRODUCER: OnceLock<Option<Pass>> = OnceLock::new();
    let slot = if producer { &PRODUCER } else if promoted { &ROOT } else { &TABLE };
    slot.get_or_init(|| {
        let source = if producer { PRODUCER_GATHER.to_owned() } else if promoted {
            format!("#define PROMOTED 1\n{GATHER}")
        } else {
            GATHER.to_owned()
        };
        let code = crate::host::compile(
            &source,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .ok()?;
        // SAFETY: `host.device` is live, `code` is valid compiled bytecode, and `root` stays alive across `CreateComputePipelineState` while `transmute_copy` fills `ManuallyDrop<Option<_>>`.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            Some(Pass {
                device: host.device.as_raw() as usize,
                root,
                pso,
            })
        }
    })
    .as_ref()
    .filter(|p| p.device == host.device.as_raw() as usize)
}

#[cfg(feature = "diagnostics")]
fn enhanced(host: &Host, list: &HostList) -> Option<ID3D12GraphicsCommandList7> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: `host.device` is live and `&raw mut options` matches `D3D12_FEATURE_D3D12_OPTIONS12` in type and size.
    unsafe {
        host.device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
            .ok()?;
    }
    if !options.EnhancedBarriersSupported.as_bool() {
        return None;
    }
    let raw: &ID3D12GraphicsCommandList = &list.list;
    raw.cast().ok()
}

// The existing place.rs wait_for_all enhanced barrier pattern; no guessed
// legacy transition on a title resource. Only the private UAV is transitioned.
#[cfg(feature = "diagnostics")]
unsafe fn ordered(list: &ID3D12GraphicsCommandList7) {
    let all = [D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    }];
    // SAFETY: `all` stays alive across `Barrier` and matches `NumBarriers == 1`; caller verified enhanced barrier support.
    unsafe {
        list.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pGlobalBarriers: all.as_ptr(),
            },
        }]);
    }
}

impl Active {
    /// True only when a diagnostic command was recorded; the caller must
    /// invalidate its compute root/PSO caches in that case. False never means
    /// the selected title shader may run.
    #[cfg(feature = "diagnostics")]
    pub(super) fn capture(self, list: &HostList, groups: [u32; 3], state: &super::State) -> bool {
        let binding = ACTIVE.with(|a| a.borrow_mut().take());
        let Some(b) = binding else { return false };
        match record(list, b, groups, state) {
            Ok(()) => true,
            Err(why) => {
                static REFUSED: AtomicU32 = AtomicU32::new(0);
                let n = REFUSED.fetch_add(1, Ordering::Relaxed);
                if n < 16 || n.is_power_of_two() {
                    tracing::warn!(id = "E-GPU-DECAL-CAPTURE-REFUSED", why, count = n + 1, "no complete ordered decal capture");
                }
                false
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn capture_producer(self, list: &HostList, command: ProducerCommand, state: &super::State) -> bool {
        let Some(b) = ACTIVE.with(|a| a.borrow_mut().take()) else { return false };
        match record_producer(list, b, command, state) {
            Ok(()) => true,
            Err(why) => { producer_refused(why); false }
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(super) fn capture_producer(self, _: &HostList, _: ProducerCommand, _: &super::State) -> bool { false }

    #[cfg(not(feature = "diagnostics"))]
    pub(super) fn capture(self, _: &HostList, _: [u32; 3], _: &super::State) -> bool {
        false
    }
}

#[cfg(feature = "diagnostics")]
fn record(
    list: &HostList,
    b: Binding,
    groups: [u32; 3],
    state: &super::State,
) -> Result<(), &'static str> {
    dispatch_shape(groups, false)?;
    if b.bad {
        return Err("ambiguous normal binding metadata");
    }
    let [a, s, r] = b.inputs;
    let a = a.ok_or("heap UAV raw materialization or exact refresh unproven")?;
    let s = s.ok_or("status UAV raw materialization or exact refresh unproven")?;
    let r = r.ok_or("relocation UAV raw materialization or exact refresh unproven")?;
    let Some((cbv_address, cbv_len)) = b.cbv else {
        return Err("incomplete normal CBV table binding");
    };
    if b.promoted != b.root_bound || b.promoted != b.root_source.is_some() {
        return Err("promoted CBV source or final binding unproven");
    }
    let first = b.first.ok_or("no normal dynamic table")?;
    if first.checked_mul(32) != b.actual_table {
        return Err("normal user-data word differs from captured table");
    }
    let heap = b.heap.ok_or("no bound heap")?;
    if !state.host_heaps_set || state.host_heaps != state.heaps {
        return Err("actual host heaps not bound");
    }
    let mut bound = state
        .host_heaps
        .iter()
        .filter(|&&h| h != 0)
        .map(|&h| crate::descriptor::heap(h as This))
        .filter(|h| !h.samplers());
    let actual = bound
        .next()
        .and_then(|h| h.host())
        .ok_or("no actual bound view heap")?;
    if bound.next().is_some()
        || actual.heap.as_raw() != heap.as_raw()
        || first < actual.count()
        || first
            .checked_add(if b.promoted { 3 } else { 4 })
            // SAFETY: `heap` is a live cloned ID3D12DescriptorHeap bound on `list`.
            .is_none_or(|end| end > unsafe { heap.GetDesc() }.NumDescriptors)
    {
        return Err("not the actual exclusive dynamic table");
    }
    let inputs = [a, s, r];
    let sizes = [inputs[0].bytes, inputs[1].bytes, inputs[2].bytes, cbv_len];
    let total = sizes
        .into_iter()
        .try_fold(HEADER, u32::checked_add)
        .filter(|&n| n <= MAX_BYTES)
        .ok_or("full view byte budget exceeded")?;
    if sizes[1] < 12 || sizes[2] < 8 || sizes[2] % 8 != 0 {
        return Err("status or relocation view is incomplete");
    }
    let ranges = [
        (inputs[0].address, u64::from(sizes[0])),
        (inputs[1].address, u64::from(sizes[1])),
        (inputs[2].address, u64::from(sizes[2])),
        (cbv_address, u64::from(cbv_len)),
    ];
    for (i, &(at, len)) in ranges.iter().enumerate() {
        let end = at.checked_add(len).ok_or("view address overflow")?;
        for &(other, n) in &ranges[..i] {
            if at < other.checked_add(n).ok_or("view address overflow")? && other < end {
                return Err("aliased title view ranges");
            }
        }
    }
    // Same backing may have disjoint subviews; reject rather than reason
    // about hidden aliases in this first diagnostic.
    if inputs.iter().enumerate().any(|(i, v)| {
        inputs[..i]
            .iter()
            .any(|u| u.resource.as_raw() == v.resource.as_raw())
    }) {
        return Err("shared UAV backing");
    }
    if b.root_source
        .as_ref()
        .is_some_and(|(root, _)| inputs.iter().any(|v| v.resource.as_raw() == root.as_raw()))
    {
        return Err("shared promoted CBV backing");
    }
    // The diagnostic pins these COM backings until process exit even if a
    // shared retirement fence is rescued. Cap whole backing sizes as well.
    let pinned = inputs
        .iter()
        // SAFETY: each `v.resource` is a live ID3D12Resource.
        .map(|v| unsafe { v.resource.GetDesc() }.Width)
        .chain(
            b.root_source
                .iter()
                // SAFETY: `r` is a live ID3D12Resource.
                .map(|(r, _)| unsafe { r.GetDesc() }.Width),
        )
        .try_fold(0u64, u64::checked_add)
        .ok_or("source backing size overflow")?;
    if pinned > MAX_PINNED_SOURCE_BYTES {
        return Err("source backing pin budget exceeded");
    }
    // In producer mode the first exact selected bind only establishes the
    // allocation anchor, without wasting a full all-free GPU snapshot.
    // A later matching completed producer post-state enables one sample.
    let proof = if let Some(config) = producer_config() {
        let mut s = config.state.lock().unwrap_or_else(|e| e.into_inner());
        if !inputs[0].live() { return Err("selected heap lifetime unproven"); }
        if !s.anchor.as_ref().is_some_and(|a| a.same_live(&inputs[0])) {
            s.anchor = Some(inputs[0].clone());
            s.proof = None;
            ANCHOR_BYTES.store(inputs[0].bytes, Ordering::Relaxed);
            ANCHOR_ADDRESS.store(inputs[0].address, Ordering::Relaxed);
            return Err("selected allocation anchor established; waiting for producer");
        }
        Some(s.proof.take().ok_or("no matching completed producer receipt")?)
    } else { None };
    let permit = Permit::acquire(&LIVE).ok_or("capture capacity exhausted")?;
    let host = host().ok_or("no host")?;
    let pass = pass(host, b.promoted).ok_or("diagnostic gather PSO unavailable")?;
    let enhanced = enhanced(host, list).ok_or("enhanced ordered barrier unavailable")?;
    let output = host
        .uav_buffer(u64::from(total))
        .ok_or("no diagnostic UAV")?;
    let back = host
        .read_back_buffer(u64::from(total))
        .ok_or("no diagnostic readback")?;
    // SAFETY: `host.device` is a live ID3D12Device creating an unshared fence.
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
        .map_err(|_| "no private completion fence")?;
    let (serial, ordinal) = list.indirect_trace_ordinal();
    // SAFETY: `host.device` is live; plain descriptor increment size query.
    let step = unsafe {
        host.device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
    };
    // SAFETY: `heap` is the live shader-visible view heap bound on `list`.
    let start = unsafe { heap.GetGPUDescriptorHandleForHeapStart() };
    let ptr = start
        .ptr
        .checked_add(u64::from(first) * u64::from(step))
        .ok_or("host descriptor offset overflow")?;
    let attempt = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| "capture identity exhausted")?;
    // All fallible admission and allocation precedes any GPU commands.
    // Dynamic slots and their late-bound CBV follow normal list ownership.
    list.keep(&heap);
    for v in &inputs {
        list.keep_resource(&v.resource);
    }
    if let Some((resource, _)) = &b.root_source {
        list.keep_resource(resource);
    }
    list.keep_resource(&output);
    list.keep_resource(&back);
    // SAFETY: `heap`, inputs, `root_source`, `output`, and `back` are retained on `list` above; `pass` is `'static`, `enhanced` supports enhanced barriers, `ptr` is in bounds of `heap`, `sizes` is live across the constants call, and `total >= HEADER` fits `output`/`back`.
    unsafe {
        ordered(&enhanced);
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        list.list.SetPipelineState(&pass.pso);
        list.list.SetComputeRootSignature(&pass.root);
        list.list
            .SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr });
        list.list
            .SetComputeRoot32BitConstants(1, 4, sizes.as_ptr().cast(), 0);
        list.list
            .SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
        if let Some((_, gpu)) = &b.root_source {
            list.list.SetComputeRootShaderResourceView(3, *gpu);
        }
        list.list
            .Dispatch(((total - HEADER) / 4).div_ceil(128), 1, 1);
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list
            .CopyBufferRegion(&back, 0, &output, 0, u64::from(total));
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        ordered(&enhanced);
    }
    let snapshot = Arc::new(Snapshot {
        attempt,
        _permit: permit,
        serial,
        ordinal,
        groups,
        sizes,
        total,
        inputs: inputs.into(),
        kind: SnapshotKind::Selected { proof },
        cbv_address,
        first,
        back,
        _output: output,
        _heap: heap,
        root_source: b.root_source,
        _producer_cbv: None,
        fence,
        receipt: Mutex::new(Receipt::Recorded),
    });
    list.keep_decal_capture(snapshot);
    Ok(())
}

#[cfg(feature = "diagnostics")]
fn record_producer(list: &HostList, b: Binding, command: ProducerCommand, state: &super::State) -> Result<(), &'static str> {
    if !command.valid() { return Err("unsupported actual producer command dimensions"); }
    let config = producer_config().ok_or("producer capture not configured")?;
    if !b.producer || b.bad || b.promoted || b.root_source.is_some() {
        return Err("ambiguous producer binding or nonfresh table");
    }
    let [Some(input), None, None] = b.inputs else { return Err("producer raw heap materialization/refresh unproven") };
    let (cbv_address, cbv_len) = b.cbv.ok_or("producer table CBV not materialized")?;
    let cbv = b.cbv_resource.ok_or("producer CBV backing unproven")?;
    let first = b.first.ok_or("producer dynamic table absent")?;
    if first.checked_mul(32) != b.actual_table { return Err("producer user-data table mismatch"); }
    let heap = b.heap.ok_or("producer heap absent")?;
    if !state.host_heaps_set || state.host_heaps != state.heaps { return Err("producer host heaps unbound"); }
    let mut bound = state.host_heaps.iter().filter(|&&h| h != 0)
        .map(|&h| crate::descriptor::heap(h as This)).filter(|h| !h.samplers());
    let actual = bound.next().and_then(|h| h.host()).ok_or("producer actual heap absent")?;
    if bound.next().is_some() || actual.heap.as_raw() != heap.as_raw() || first < actual.count()
        // SAFETY: `heap` is a live cloned ID3D12DescriptorHeap bound on `list`.
        || first.checked_add(9).is_none_or(|end| end > unsafe { heap.GetDesc() }.NumDescriptors) {
        return Err("producer table not exclusive dynamic range");
    }
    let end = input.address.checked_add(u64::from(input.bytes)).ok_or("producer heap extent overflow")?;
    let cbv_end = cbv_address.checked_add(u64::from(cbv_len)).ok_or("producer CBV extent overflow")?;
    if (input.address < cbv_end && cbv_address < end) || input.resource.as_raw() == cbv.as_raw() {
        return Err("producer heap/CBV alias");
    }
    let sizes = [input.bytes, cbv_len, 0, 0];
    let total = sizes.into_iter().try_fold(HEADER, u32::checked_add)
        .filter(|&n| n <= MAX_BYTES).ok_or("producer full view byte budget exceeded")?;
    // SAFETY: `input.resource` and `cbv` are live ID3D12Resource references.
    if unsafe { input.resource.GetDesc() }.Width.checked_add(unsafe { cbv.GetDesc() }.Width)
        .is_none_or(|n| n > MAX_PINNED_SOURCE_BYTES) { return Err("producer source backing pin budget exceeded"); }
    // Reserve the entire diagnostic budget before allocating any private
    // buffers. Failed allocation attempts count too: a repeatedly refused
    // or mismatched heap must not cause an unbounded allocation loop.
    let attempt = PRODUCER_NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| "producer identity exhausted")?;
    {
        let mut s = config.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.anchor.as_ref().is_some_and(|a| a.same_live(&input)) { return Err("producer heap is not the selected live allocation"); }
        if s.pending.is_some() || s.proof.is_some() || s.attempts >= MAX_ATTEMPTS
            || s.last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10)) {
            return Err("producer sample already pending or rate limited");
        }
        s.bytes = s.bytes.checked_add(total).filter(|&n| n <= MAX_BYTES).ok_or("producer cumulative byte cap exceeded")?;
        s.attempts += 1;
        s.last = Some(std::time::Instant::now());
        s.pending = Some(attempt);
    }
    let mut pending_guard = ProducerDone(Some(attempt));
    let permit = Permit::acquire(&PRODUCER_LIVE).ok_or("producer capacity exhausted")?;
    let host = host().ok_or("no host")?;
    let pass = gather_pass(host, false, true).ok_or("producer diagnostic gather PSO unavailable")?;
    let enhanced = enhanced(host, list).ok_or("producer ordered barrier unavailable")?;
    let output = host.uav_buffer(u64::from(total)).ok_or("no producer diagnostic UAV")?;
    let back = host.read_back_buffer(u64::from(total)).ok_or("no producer readback")?;
    // SAFETY: `host.device` is a live ID3D12Device creating an unshared fence.
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
        .map_err(|_| "no producer private fence")?;
    // SAFETY: `host.device` is live; plain descriptor increment size query.
    let step = unsafe { host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    // SAFETY: `heap` is the live shader-visible view heap bound on `list`.
    let ptr = unsafe { heap.GetGPUDescriptorHandleForHeapStart() }.ptr.checked_add(u64::from(first)*u64::from(step))
        .ok_or("producer host descriptor offset overflow")?;
    let (serial, ordinal) = list.indirect_trace_ordinal();
    list.keep(&heap);
    list.keep_resource(&input.resource);
    list.keep_resource(&cbv);
    list.keep_resource(&output);
    list.keep_resource(&back);
    // No title writes and no extra title dispatch. The producer's original
    // Dispatch was already recorded; the gather observes this position.
    // SAFETY: `heap`, `input.resource`, `cbv`, `output`, and `back` are retained on `list` above; `pass` is `'static`, `enhanced` supports enhanced barriers, `ptr` is in bounds of `heap`, `sizes` is live across the constants call, and `total >= HEADER` fits `output`/`back`.
    unsafe {
        ordered(&enhanced);
        list.list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.list.SetPipelineState(&pass.pso);
        list.list.SetComputeRootSignature(&pass.root);
        list.list.SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr });
        list.list.SetComputeRoot32BitConstants(1, 4, sizes.as_ptr().cast(), 0);
        list.list.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
        list.list.Dispatch(((total-HEADER)/4).div_ceil(128), 1, 1);
        list.list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyBufferRegion(&back, 0, &output, 0, u64::from(total));
        list.list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        ordered(&enhanced);
    }
    list.keep_decal_capture(Arc::new(Snapshot {
        attempt, _permit: permit, serial, ordinal, groups: command.groups(), sizes, total,
        inputs: vec![input], kind: SnapshotKind::Producer(command), cbv_address, first,
        back, _output: output, _heap: heap, root_source: None, _producer_cbv: Some(cbv), fence,
        receipt: Mutex::new(Receipt::Recorded),
    }));
    pending_guard.0 = None;
    Ok(())
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum SnapshotKind { Selected { proof: Option<u64> }, Producer(ProducerCommand) }

/// Retained in the existing Deferred recording until reset, even when a
/// repeated execution is refused. No readback slot is ever reused here.
#[cfg(feature = "diagnostics")]
pub(crate) struct Snapshot {
    attempt: u32,
    _permit: Permit<'static>,
    serial: u64,
    ordinal: u64,
    groups: [u32; 3],
    sizes: [u32; 4],
    total: u32,
    inputs: Vec<Input>,
    kind: SnapshotKind,
    cbv_address: u64,
    first: u32,
    back: ID3D12Resource,
    _output: ID3D12Resource,
    _heap: ID3D12DescriptorHeap,
    root_source: Option<(ID3D12Resource, u64)>,
    _producer_cbv: Option<ID3D12Resource>,
    fence: ID3D12Fence,
    receipt: Mutex<Receipt>,
}

#[cfg(feature = "diagnostics")]
fn producer_done(attempt: u32) {
    if let Some(config) = producer_config() {
        let mut s = config.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.pending == Some(attempt) { s.pending = None; }
    }
}

#[cfg(feature = "diagnostics")]
struct ProducerDone(Option<u32>);

#[cfg(feature = "diagnostics")]
impl Drop for ProducerDone {
    fn drop(&mut self) { if let Some(n) = self.0 { producer_done(n); } }
}

#[cfg(feature = "diagnostics")]
impl Drop for Snapshot {
    fn drop(&mut self) {
        // Actual reservations are pinned by the existing receipt path;
        // abandoned pre-submit recordings can release pending admission.
        if matches!(self.kind, SnapshotKind::Producer(_)) { producer_done(self.attempt); }
    }
}

/// A narrow, independent post-state predicate. Only the reciprocal first
/// and last boundary words of each block count; no title marker literals
/// or payload assumptions are embedded. It is not proof of mutation or
/// a relocation, nor does it replace the independent full replay oracle.
#[cfg(feature = "diagnostics")]
fn nonfree_layout(heap: &[u8], cbv: &[u8], selected: bool) -> bool {
    let word = |b: &[u8], i: usize| b.get(i..i.checked_add(4)?)
        .and_then(|w| <[u8;4]>::try_from(w).ok()).map(u32::from_le_bytes);
    let (Some(shift), Some(h), Some(end)) = (word(cbv, 12), word(cbv, 20), word(cbv, 28)) else { return false };
    if !matches!(shift, 2|4) || h != 8 || end % 4 != 0
        || end.checked_add(h).is_none_or(|n| n as usize != heap.len() || n > i32::MAX as u32)
        || (selected && (word(cbv,24) != Some(0) || word(cbv,16) != Some((2*h)>>shift))) {
        return false;
    }
    let mut cursor = 0u32;
    let mut allocated = false;
    for _ in 0..8192 {
        let Some(w) = word(heap, cursor as usize) else { return false };
        let size = w & 0x00ff_ffff;
        if size == 0 { return false; }
        let Some(footer) = size.checked_mul(1<<shift).and_then(|n| cursor.checked_add(h)?.checked_add(n)) else { return false };
        if footer > end || word(heap, footer as usize) != Some(w) { return false; }
        allocated |= w & (1<<31) != 0;
        if footer == end { return allocated; }
        let Some(next) = footer.checked_add(h) else { return false };
        if next >= end { return false; }
        cursor = next;
    }
    false
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Receipt {
    Recorded,
    Reserved,
    Issued(u64),
    Done,
    Revoked,
}

#[cfg(feature = "diagnostics")]
impl Receipt {
    fn reserve(&mut self) {
        *self = if *self == Self::Recorded {
            Self::Reserved
        } else {
            Self::Revoked
        };
    }
    fn issue(&mut self, submission: u64, ok: bool) {
        *self = if *self == Self::Reserved && ok && submission != 0 && submission != u64::MAX {
            Self::Issued(submission)
        } else {
            Self::Revoked
        };
    }
    fn complete(&mut self, value: u64) -> Option<u64> {
        match *self {
            Self::Issued(submission) if value == 1 => {
                *self = Self::Done;
                Some(submission)
            }
            Self::Done | Self::Revoked => None,
            _ => {
                *self = Self::Revoked;
                None
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
impl Snapshot {
    /// Reserve at actual run gather, including unsupported or duplicate runs.
    pub(crate) fn reserve(self: &Arc<Self>) {
        let mut receipt = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if *receipt == Receipt::Recorded {
            // Pin at run gathering, before the command can be sent. Never
            // release a reserved backing on the strength of a shared fence.
            static PINNED: Mutex<Vec<Arc<Snapshot>>> = Mutex::new(Vec::new());
            PINNED.lock().unwrap_or_else(|e| e.into_inner()).push(self.clone());
        }
        receipt.reserve();
    }

    /// Only called after actual ExecuteCommandLists on the direct queue.
    /// Neither a shared host fence nor a rescue can issue this private fence.
    pub(crate) fn issue(&self, queue: &ID3D12CommandQueue, submission: u64) {
        let mut receipt = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if *receipt != Receipt::Reserved {
            return;
        }
        // SAFETY: `queue` is a live direct command queue and `self.fence` is a live fence pinned with `self`.
        let ok = unsafe { queue.Signal(&self.fence, 1) }.is_ok();
        receipt.issue(submission, ok);
    }

    pub(crate) fn land(&self) {
        let mut receipt = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        let _producer_done = ProducerDone(matches!(self.kind, SnapshotKind::Producer(_)).then_some(self.attempt));
        if matches!(*receipt, Receipt::Done | Receipt::Revoked) {
            return;
        }
        // SAFETY: `self.fence` is a live ID3D12Fence owned by `self`.
        let value = unsafe { self.fence.GetCompletedValue() };
        let Some(submission) = receipt.complete(value) else {
            tracing::warn!(
                id = "E-GPU-DECAL-CAPTURE-FENCE",
                attempt = self.attempt,
                "no exact private completion receipt; no sample published"
            );
            return;
        };
        // Hold the receipt mutex across Map and publication, excluding a
        // competing re-reservation of the same recording.
        let mut p = std::ptr::null_mut();
        let len = self.total as usize;
        let read = D3D12_RANGE { Begin: 0, End: len };
        // SAFETY: fence completion value 1 guarantees GPU writes to `self.back` are done; `read` covers `self.total` bytes within the buffer and `self.receipt` serializes mapping.
        if unsafe { self.back.Map(0, Some(&read), Some(&mut p)) }.is_err() {
            tracing::warn!(
                id = "E-GPU-DECAL-CAPTURE-MAP",
                attempt = self.attempt,
                "readback map failed; no sample published"
            );
            return;
        }
        let result = if p.is_null() {
            Err("null readback")
        } else {
            // SAFETY: `Map` succeeded with non-null `p` for `0..len` bytes, GPU writes completed, and `self.receipt` is held until after `Unmap`.
            let bytes = unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) };
            self.publish(bytes, submission, self.fence.as_raw() as usize)
        };
        // SAFETY: pairs with the successful `Map(0, ...)` above; `bytes` is no longer borrowed and `End: 0` marks no CPU writes.
        unsafe {
            self.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        match result {
            Ok(()) => tracing::info!(
                id = "E-GPU-DECAL-CAPTURE-COMPLETE",
                attempt = self.attempt,
                bytes = len,
                "private full input snapshot published"
            ),
            Err(why) => tracing::warn!(
                id = "E-GPU-DECAL-CAPTURE-INVALID",
                attempt = self.attempt,
                why,
                "no complete snapshot published"
            ),
        }
    }

    fn publish(&self, bytes: &[u8], fence: u64, domain: usize) -> Result<(), &'static str> {
        let Mode::Armed(c) = mode() else {
            return Err("capture no longer armed");
        };
        if bytes.len() != self.total as usize || bytes.len() < HEADER as usize {
            return Err("invalid readback length");
        }
        let header: Vec<u32> = bytes[..HEADER as usize]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        if matches!(self.kind, SnapshotKind::Producer(_)) {
            return self.publish_producer(c, bytes, &header, fence, domain);
        }
        if header
            != [
                MAGIC,
                self.sizes[0],
                self.sizes[1],
                self.sizes[2],
                self.sizes[3],
                0,
                0,
                0,
            ]
        {
            return Err("GPU descriptor dimensions differ");
        }
        if let SnapshotKind::Selected { proof: Some(producer_submission) } = self.kind {
            let heap_end = HEADER as usize + self.sizes[0] as usize;
            let cbv_start = heap_end + self.sizes[1] as usize + self.sizes[2] as usize;
            let matching = producer_config().is_some_and(|config| config.state.lock().unwrap_or_else(|e| e.into_inner())
                .anchor.as_ref().is_some_and(|a| a.same_live(&self.inputs[0])));
            if fence <= producer_submission || !matching
                || !nonfree_layout(&bytes[HEADER as usize..heap_end], &bytes[cbv_start..], true) {
                return Err("selected post-producer sample no longer has verified live allocated state");
            }
        }
        let name = format!("decal-{}-{}", std::process::id(), self.attempt);
        let tmp = c.directory.join(format!("{name}.part"));
        let final_path = c.directory.join(format!("{name}.bin"));
        victory_core::ensure_outside_repo(&tmp).map_err(|_| "private output policy")?;
        victory_core::ensure_outside_repo(&final_path).map_err(|_| "private output policy")?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|_| "private output open failed")?;
        let result = (|| -> std::io::Result<()> {
            f.write_all(b"VDECAP03")?;
            f.write_all(blake3::hash(&c.original).as_bytes())?;
            for n in [
                self.serial,
                self.ordinal,
                fence,
                domain as u64,
                1,
                u64::from(self.first),
                self.cbv_address,
            ] {
                f.write_all(&n.to_le_bytes())?;
            }
            for n in self.groups.into_iter().chain(self.sizes) {
                f.write_all(&n.to_le_bytes())?;
            }
            for v in &self.inputs {
                for n in [
                    v.address,
                    v.shadow,
                    v.offset,
                    v.resource.as_raw() as usize as u64,
                ] {
                    f.write_all(&n.to_le_bytes())?;
                }
            }
            let (root, va) = self
                .root_source
                .as_ref()
                .map_or((0, 0), |(r, gpu)| (r.as_raw() as usize as u64, *gpu));
            f.write_all(&root.to_le_bytes())?;
            f.write_all(&va.to_le_bytes())?;
            f.write_all(&bytes[HEADER as usize..])?;
            f.sync_all()
        })();
        drop(f);
        // Publish only after the complete payload is flushed, without
        // replacing an existing capture (same-directory hard link).
        let result = result.and_then(|()| std::fs::hard_link(&tmp, &final_path));
        let _ = std::fs::remove_file(&tmp);
        result.map_err(|_| "private output write/publish failed")
    }

    fn publish_producer(&self, c: &Config, bytes: &[u8], header: &[u32], submission: u64, domain: usize) -> Result<(), &'static str> {
        let SnapshotKind::Producer(command) = self.kind else { return Err("not a producer snapshot") };
        let config = c.producer.as_ref().ok_or("producer capture no longer armed")?;
        if header != [0x5644_4332, self.sizes[0], self.sizes[1], 0, 0, 0, 0, 0] {
            return Err("producer GPU descriptor dimensions differ");
        }
        let heap_end = HEADER as usize + self.sizes[0] as usize;
        let input = self.inputs.first().ok_or("producer heap receipt absent")?;
        if !nonfree_layout(&bytes[HEADER as usize..heap_end], &bytes[heap_end..], false) {
            producer_refused("completed producer post-state not a verified nonfree heap; no selected admission");
            return Err("producer post-state all-free or layout unproved");
        }
        // Match the exact live allocation again after actual queue completion.
        // A raw numeric address, a stale COM identity, or a recycled shadow
        // cannot authorize another capture.
        {
            let s = config.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.pending != Some(self.attempt) || s.proof.is_some()
                || !s.anchor.as_ref().is_some_and(|a| a.same_live(input)) {
                return Err("producer receipt no longer matches live selected allocation");
            }
        }
        let name = format!("decal-producer-{}-{}", std::process::id(), self.attempt);
        let tmp = c.directory.join(format!("{name}.part"));
        let final_path = c.directory.join(format!("{name}.bin"));
        victory_core::ensure_outside_repo(&tmp).map_err(|_| "private output policy")?;
        victory_core::ensure_outside_repo(&final_path).map_err(|_| "private output policy")?;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)
            .map_err(|_| "private producer output open failed")?;
        let result = (|| -> std::io::Result<()> {
            f.write_all(b"VDPROD02")?;
            f.write_all(blake3::hash(&config.original).as_bytes())?;
            for n in [self.serial, self.ordinal, submission, domain as u64, 1, u64::from(self.first),
                self.cbv_address, input.address, input.shadow, input.offset, input.resource.as_raw() as usize as u64] {
                f.write_all(&n.to_le_bytes())?;
            }
            for n in command.words().into_iter().chain(self.sizes[..2].iter().copied()) { f.write_all(&n.to_le_bytes())?; }
            f.write_all(&bytes[HEADER as usize..])?;
            f.sync_all()
        })();
        drop(f);
        let result = result.and_then(|()| std::fs::hard_link(&tmp, &final_path));
        let _ = std::fs::remove_file(&tmp);
        result.map_err(|_| "private producer output write/publish failed")?;
        let mut s = config.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.pending != Some(self.attempt) || s.proof.is_some()
            || !s.anchor.as_ref().is_some_and(|a| a.same_live(input)) {
            return Err("private producer sample published but selected allocation no longer matches");
        }
        s.proof = Some(submission);
        tracing::info!(id = "E-GPU-DECAL-PRODUCER-POSITIVE", attempt = self.attempt,
            "completed producer post-state contains allocated blocks; one matching selected capture admitted");
        Ok(())
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::{GoGate, MAX_ATTEMPTS, Permit, ProducerCommand, Receipt, dispatch_shape, nonfree_layout};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn producer_command_metadata_distinguishes_counted_direct_and_unknown_indirect_groups() {
        let direct = ProducerCommand::Direct { requested: [1025,1,1], groups: [2,1,1], counted: true };
        assert!(direct.valid());
        assert_eq!(direct.words(), [0,1,1025,1,1,2,1,1,0,0]);
        let indirect = ProducerCommand::Indirect { max: 7, stride: 16, counted: true };
        assert!(indirect.valid());
        assert_eq!(indirect.words(), [1,1,0,0,0,0,0,0,7,16]);
        assert_eq!(indirect.groups(), [0;3]); // unknown, not actual execution dimensions
        assert!(!ProducerCommand::Indirect { max: 0, stride: 12, counted: false }.valid());
        assert!(!ProducerCommand::Indirect { max: 1025, stride: 12, counted: false }.valid());
        assert!(!ProducerCommand::Indirect { max: 1, stride: 10, counted: false }.valid());
        assert!(!ProducerCommand::Indirect { max: 1, stride: 13, counted: false }.valid());
        assert!(!ProducerCommand::Direct { requested: [1,2,1], groups: [1,2,1], counted: false }.valid());
    }

    #[test]
    fn producer_positive_gate_requires_complete_reciprocal_allocated_state() {
        // Generated layout only, no title payload or marker literals.
        let mut cbv = [0u8; 36];
        for (i, n) in [(3,4u32),(4,1),(5,8),(7,40)] {
            cbv[i*4..i*4+4].copy_from_slice(&n.to_le_bytes());
        }
        let mut heap = [0u8;48];
        for at in [0,40] { heap[at..at+4].copy_from_slice(&2u32.to_le_bytes()); }
        assert!(!nonfree_layout(&heap,&cbv,false));
        for at in [0,40] { heap[at..at+4].copy_from_slice(&(2u32 | 1<<31).to_le_bytes()); }
        assert!(nonfree_layout(&heap,&cbv,false));
        assert!(nonfree_layout(&heap,&cbv,true));
        heap[40] ^= 1;
        assert!(!nonfree_layout(&heap,&cbv,false));
        heap[40] ^= 1;
        assert!(!nonfree_layout(&heap[..44],&cbv,false));
        cbv[12] = 31;
        assert!(!nonfree_layout(&heap,&cbv,false));
    }

    #[test]
    fn go_gate_polls_at_bounded_rate_and_latches_without_consuming_slots() {
        use std::time::{Duration, Instant};
        let mut gate = GoGate::default();
        let now = Instant::now();
        assert!(!gate.poll(now, || false));
        assert!(!gate.poll(now + Duration::from_millis(99), || panic!("early poll")));
        assert!(gate.poll(now + Duration::from_millis(100), || true));
        assert!(gate.poll(now + Duration::from_secs(1), || panic!("latched gate polled")));
        assert!(!GoGate::default().poll(now, || false));
    }

    #[test]
    fn capture_permits_bound_live_recordings_and_recover_abandoned_capacity() {
        let live = AtomicU32::new(0);
        let mut permits = (0..MAX_ATTEMPTS).map(|_| Permit::acquire(&live).unwrap()).collect::<Vec<_>>();
        assert!(Permit::acquire(&live).is_none());
        drop(permits.pop());
        assert_eq!(live.load(Ordering::Relaxed), MAX_ATTEMPTS - 1);
        permits.push(Permit::acquire(&live).unwrap());
        assert!(Permit::acquire(&live).is_none());
        drop(permits);
        assert_eq!(live.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn capture_dispatch_requires_one_uncounted_full_group() {
        assert_eq!(dispatch_shape([1, 1, 1], false), Ok(()));
        assert!(dispatch_shape([1, 1, 1], true).is_err());
        assert!(dispatch_shape([128, 1, 1], true).is_err());
        assert!(dispatch_shape([2, 1, 1], false).is_err());
        assert!(dispatch_shape([0, 1, 1], false).is_err());
    }

    #[test]
    fn private_receipt_requires_actual_issue_and_exact_completion() {
        let mut r = Receipt::Recorded;
        assert_eq!(r.complete(1), None);
        assert_eq!(r, Receipt::Revoked);
        let mut r = Receipt::Recorded;
        r.reserve();
        assert_eq!(r.complete(1), None);
        assert_eq!(r, Receipt::Revoked);
        let mut r = Receipt::Recorded;
        r.reserve();
        r.issue(9, true);
        assert_eq!(r.complete(1), Some(9));
        assert_eq!(r.complete(1), None);
    }

    #[test]
    fn private_receipt_revokes_on_repeat_premature_or_removed() {
        for value in [0, 2, u64::MAX] {
            let mut r = Receipt::Recorded;
            r.reserve();
            r.issue(9, true);
            assert_eq!(r.complete(value), None);
            assert_eq!(r, Receipt::Revoked);
            assert_eq!(r.complete(1), None);
        }
        for (submission, ok) in [(0, true), (u64::MAX, true), (9, false)] {
            let mut r = Receipt::Recorded;
            r.reserve();
            r.issue(submission, ok);
            assert_eq!(r.complete(1), None);
        }
        let mut r = Receipt::Recorded;
        r.reserve();
        r.issue(9, true);
        r.reserve();
        assert_eq!(r.complete(1), None);
    }
}
