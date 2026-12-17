//! Native NVIDIA Reflex low latency for the direct NGX device. Independent
//! of Streamline/FG and NGX feature 15; no second NGX initialization.
//!
//! A certified input serial admits one actual driver sleep. It does not
//! prove the time of simulation start/end, render submit or present.
//! Markers are emitted only at independently certified real boundaries,
//! never filled in at Present. The driver's marker-based optimization
//! remains disabled until a complete physical frame chain is qualified.

// The SDK-less build deliberately exposes refusal stubs, with the pure
// ledger retained for CPU tests.
#![cfg_attr(not(nvapi), allow(dead_code))]

use std::sync::OnceLock;

const ENV: &str = "VICTORY_NATIVE_REFLEX";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    On,
    Boost,
}

fn mode(value: Option<&str>) -> Result<Option<Mode>, String> {
    match value {
        None | Some("" | "0" | "off") => Ok(None),
        Some("on" | "1") => Ok(Some(Mode::On)),
        Some("boost") => Ok(Some(Mode::Boost)),
        Some(_) => Err("VICTORY_NATIVE_REFLEX must be off, on, or boost".into()),
    }
}

fn configured() -> &'static Result<Option<Mode>, String> {
    static MODE: OnceLock<Result<Option<Mode>, String>> = OnceLock::new();
    MODE.get_or_init(|| match std::env::var(ENV) {
        Ok(value) => mode(Some(&value)),
        Err(std::env::VarError::NotPresent) => mode(None),
        Err(_) => Err("invalid native Reflex environment value".into()),
    })
}

pub fn requested() -> bool {
    !matches!(configured(), Ok(None))
}

pub const fn built_in() -> bool {
    cfg!(nvapi)
}

/// Actual driver response, not merely the launcher's requested mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriverStatus {
    pub low_latency: bool,
    pub game_sleep: bool,
    pub sleep_interval_us: u32,
}

/// Public NV_LATENCY_MARKER_TYPE values from nvapi.h. The order of these
/// values is not the order of the actual frame stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Stage {
    SimulationStart = 0,
    SimulationEnd = 1,
    RenderStart = 2,
    RenderEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
    InputSample = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    serial: u64,
    phase0: u64,
}

impl Key {
    fn new(serial: u64, phase0: u64) -> Option<Self> {
        (serial != u64::MAX && phase0 != 0).then_some(Self { serial, phase0 })
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    key: Key,
    id: u64,
    slept: bool,
    input_seen: bool,
    marker: Option<Stage>,
}

impl Entry {
    fn permits(&self, next: Stage) -> bool {
        if !self.slept {
            return false;
        }
        match (self.marker, next) {
            (None, Stage::SimulationStart) => !self.input_seen,
            (Some(Stage::SimulationStart), Stage::InputSample) => self.input_seen,
            (Some(Stage::InputSample), Stage::SimulationEnd) => true,
            (Some(Stage::SimulationEnd), Stage::RenderStart) => true,
            (Some(Stage::RenderStart), Stage::RenderEnd) => true,
            (Some(Stage::RenderEnd), Stage::PresentStart) => true,
            (Some(Stage::PresentStart), Stage::PresentEnd) => true,
            _ => false,
        }
    }
}

// At most the sixteen entries of the certified title serial ring. Frame
// IDs are allocated monotonically, never recycled on reset or discard.
#[derive(Default)]
struct Ledger {
    entries: [Option<Entry>; 16],
    last_serial: Option<u64>,
    last_id: u64,
    sleeping: Option<Key>,
    mode_set: bool,
    stopped: bool,
    sleep_count: u64,
    input_count: u64,
    marker_count: u64,
    abandon_count: u64,
    expired_count: u64,
    max_sleep_us: u64,
}

impl Ledger {
    fn reserve(&mut self, key: Key) -> Option<u64> {
        if self.stopped
            || self.sleeping.is_some()
            || self.last_serial.is_some_and(|n| key.serial <= n)
        {
            return None;
        }
        let id = self.last_id.checked_add(1)?;
        let slot = (key.serial & 15) as usize;
        if self.entries[slot].take().is_some() {
            self.expired_count += 1;
        }
        self.entries[slot] = Some(Entry {
            key,
            id,
            slept: false,
            input_seen: false,
            marker: None,
        });
        self.last_serial = Some(key.serial);
        self.last_id = id;
        self.sleeping = Some(key);
        Some(id)
    }

    fn entry(&mut self, key: Key) -> Option<&mut Entry> {
        self.entries[(key.serial & 15) as usize]
            .as_mut()
            .filter(|e| e.key == key)
    }

    fn finish_sleep(&mut self, key: Key) -> bool {
        if self.sleeping != Some(key) {
            return false;
        }
        self.sleeping = None;
        if self.stopped {
            return false;
        }
        let Some(entry) = self.entry(key) else {
            return false;
        };
        entry.slept = true;
        self.sleep_count += 1;
        true
    }

    fn abandon(&mut self, key: Key) {
        let slot = (key.serial & 15) as usize;
        if self.entries[slot].is_some_and(|e| e.key == key) {
            self.entries[slot] = None;
            self.abandon_count += 1;
        }
        // Do not clear an outstanding actual Sleep call or permit replay
        // of that serial, even if the caller has invalidated its receipt.
    }
}

#[cfg(nvapi)]
mod abi;

#[cfg(nvapi)]
mod sdk {
    use super::abi::*;
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Graphics::Direct3D12::ID3D12Device;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
    };
    use windows::core::Interface;

    struct Native {
        device: ID3D12Device,
        boost: bool,
        ledger: Mutex<Ledger>,
        stopped: AtomicBool,
    }

    static READY: OnceLock<Result<Native, String>> = OnceLock::new();

    fn conflict() -> bool {
        crate::streamline::native_ngx_owner_conflict()
            || crate::streamline::reflex_marking()
            || crate::streamline::framegen_live()
            || crate::fg::wanted()
            || crate::xess::asked()
    }

    fn start(mode: Mode) -> Result<Native, String> {
        if !crate::dlss::built_in() || !crate::dlss::ngx_asked() {
            return Err("native Reflex requires native NGX (VICTORY_DLSS=ngx)".into());
        }
        let asked = crate::streamline::Asked::from_env()?;
        if asked.any() || asked.present_hook || asked.reflex.is_some() || asked.rr || conflict() {
            return Err("native Reflex cannot share FG/Streamline/XeSS latency ownership".into());
        }
        let host = crate::host::host().ok_or("native Reflex needs the actual host D3D12 device")?;
        // SAFETY: query the adapter matching the exact host device LUID.
        let adapter = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .map_err(|e| e.to_string())?
        };
        if unsafe { adapter.GetDesc1() }
            .map_err(|e| e.to_string())?
            .VendorId
            != 0x10de
        {
            return Err("native Reflex requires an NVIDIA host adapter".into());
        }
        // SAFETY: SDK-owned initialization, retained for process lifetime.
        let code = unsafe { NvAPI_Initialize() };
        if code != OK {
            return Err(format!("NvAPI_Initialize: {}", error(code)));
        }
        tracing::info!(
            boost = mode == Mode::Boost,
            "native Reflex: NVAPI initialized on host device; awaiting certified pre-input boundary (driver mode not yet enabled)"
        );
        Ok(Native {
            device: host.device.clone(),
            boost: mode == Mode::Boost,
            ledger: Mutex::new(Ledger::default()),
            stopped: AtomicBool::new(false),
        })
    }

    pub(super) fn startup(mode: Mode) -> Result<bool, String> {
        READY
            .get_or_init(|| start(mode))
            .as_ref()
            .map(|_| true)
            .map_err(Clone::clone)
    }

    fn ready() -> Option<&'static Native> {
        READY
            .get()?
            .as_ref()
            .ok()
            .filter(|r| !r.stopped.load(Ordering::Acquire))
    }

    pub(super) fn admitted() -> bool {
        ready().is_some()
    }

    pub(super) fn initialized() -> bool {
        READY.get().is_some_and(Result::is_ok)
    }

    impl Native {
        fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
            self.ledger.lock().unwrap_or_else(|e| e.into_inner())
        }
        fn set_mode(&self, enabled: bool) -> Result<(), String> {
            let mut params = SetSleepMode::new(enabled, self.boost);
            // SAFETY: official SDK ABI and the live host device.
            let code = unsafe { NvAPI_D3D_SetSleepMode(self.device.as_raw(), &mut params) };
            if code == OK { Ok(()) } else { Err(error(code)) }
        }
        fn status(&self) -> Result<DriverStatus, String> {
            let mut params = SleepStatus::new();
            // SAFETY: official SDK ABI and the live host device.
            let code = unsafe { NvAPI_D3D_GetSleepStatus(self.device.as_raw(), &mut params) };
            if code != OK {
                return Err(error(code));
            }
            Ok(DriverStatus {
                low_latency: params.low_latency != 0,
                game_sleep: params.game_sleep != 0,
                sleep_interval_us: params.sleep_interval_us,
            })
        }
        fn disable(&self, ledger: &mut Ledger, why: &str) {
            self.stopped.store(true, Ordering::Release);
            ledger.stopped = true;
            // Never race a mode change with an outstanding driver Sleep.
            // The thread returning from Sleep completes deferred disable.
            if ledger.sleeping.is_none() && ledger.mode_set {
                if let Err(e) = self.set_mode(false) {
                    tracing::error!(id = "E-GPU-NATIVE-REFLEX-DISABLE", %e, "native Reflex: disabling driver mode failed");
                }
                ledger.mode_set = false;
            }
            tracing::warn!(id = "E-GPU-NATIVE-REFLEX-STOP", %why, "native Reflex: no further sleep or markers");
        }
        fn marker(&self, entry: Entry, stage: Stage) -> Result<(), String> {
            let mut params = LatencyMarker::new(entry.id, stage as i32);
            // SAFETY: public struct, actual stable monotonically issued ID.
            let code = unsafe { NvAPI_D3D_SetLatencyMarker(self.device.as_raw(), &mut params) };
            if code == OK { Ok(()) } else { Err(error(code)) }
        }
    }

    pub(super) fn begin(key: Key) -> bool {
        let Some(native) = ready() else { return false };
        if conflict() {
            native.disable(
                &mut native.ledger(),
                "another latency or presentation owner became active",
            );
            return false;
        }
        {
            let mut ledger = native.ledger();
            let Some(_id) = ledger.reserve(key) else {
                return false;
            };
            if !ledger.mode_set {
                if let Err(e) = native.set_mode(true) {
                    ledger.sleeping = None;
                    native.disable(&mut ledger, &format!("NvAPI_D3D_SetSleepMode: {e}"));
                    return false;
                }
                ledger.mode_set = true;
                match native.status() {
                    Ok(s) => tracing::info!(
                        ?s,
                        "native Reflex: actual driver status after SetSleepMode, before first Sleep"
                    ),
                    Err(e) => tracing::warn!(%e, "native Reflex: driver status not yet available"),
                }
            }
        }
        // Do not hold any ledger lock across Sleep. The real rendering
        // thread must be free to release the driver's pacing dependency.
        let started = std::time::Instant::now();
        // SAFETY: live NVIDIA host device, one Sleep per admitted serial.
        let code = unsafe { NvAPI_D3D_Sleep(native.device.as_raw()) };
        let us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        let mut ledger = native.ledger();
        if code != OK || ledger.stopped {
            ledger.sleeping = None;
            let why = if code == OK {
                "stop requested during Sleep".to_owned()
            } else {
                format!("NvAPI_D3D_Sleep: {}", error(code))
            };
            native.disable(&mut ledger, &why);
            return false;
        }
        if !ledger.finish_sleep(key) {
            return false;
        }
        ledger.max_sleep_us = ledger.max_sleep_us.max(us);
        // Sleep is a driver call, not an interruptible host timer. Refuse
        // further pacing if it has already introduced a >50 ms wait.
        // This bounds repeated exposure, not the duration of the call itself.
        if us > 50_000 {
            native.disable(&mut ledger, &format!("driver sleep took {us} us (>50 ms)"));
            return false;
        }
        // Actual driver status, sampled only at the first/periodic receipt.
        // Control-panel overrides can differ from the requested mode.
        if ledger.sleep_count == 1 || ledger.sleep_count % 300 == 0 {
            match native.status() {
                Ok(s) => tracing::info!(
                    ?s,
                    sleeps = ledger.sleep_count,
                    exact_inputs = ledger.input_count,
                    actual_markers = ledger.marker_count,
                    abandoned = ledger.abandon_count,
                    expired_without_complete_chain = ledger.expired_count,
                    max_sleep_us = ledger.max_sleep_us,
                    "native Reflex: driver latency status"
                ),
                Err(e) => tracing::warn!(%e, "native Reflex: driver status query failed"),
            }
        }
        true
    }

    pub(super) fn input_sampled(key: Key) -> bool {
        let Some(native) = ready() else { return false };
        let mut ledger = native.ledger();
        if ledger.stopped {
            return false;
        }
        let Some(entry) = ledger.entry(key) else {
            return false;
        };
        if !entry.slept || entry.input_seen {
            return false;
        }
        entry.input_seen = true;
        let entry = *entry;
        ledger.input_count += 1;
        // No SIM_START has been invented at the keyboard hook. If the
        // true simulation boundary is unknown, retain only the receipt.
        if entry.permits(Stage::InputSample) {
            if let Err(e) = native.marker(entry, Stage::InputSample) {
                native.disable(&mut ledger, &format!("NvAPI_D3D_SetLatencyMarker: {e}"));
                return false;
            }
            if let Some(entry) = ledger.entry(key) {
                entry.marker = Some(Stage::InputSample);
            }
            ledger.marker_count += 1;
        }
        true
    }

    pub(super) fn mark(key: Key, stage: Stage) -> bool {
        // Input marker is tied to the actual successful input receipt.
        if stage == Stage::InputSample {
            return false;
        }
        let Some(native) = ready() else { return false };
        let mut ledger = native.ledger();
        if ledger.stopped {
            return false;
        }
        let Some(entry) = ledger.entry(key).copied() else {
            return false;
        };
        if !entry.permits(stage) {
            return false;
        }
        if let Err(e) = native.marker(entry, stage) {
            native.disable(&mut ledger, &format!("NvAPI_D3D_SetLatencyMarker: {e}"));
            return false;
        }
        ledger.marker_count += 1;
        if stage == Stage::PresentEnd {
            ledger.entries[(key.serial & 15) as usize] = None;
        } else if let Some(entry) = ledger.entry(key) {
            entry.marker = Some(stage);
        }
        true
    }

    pub(super) fn abandon(key: Key) {
        if let Some(native) = ready() {
            native.ledger().abandon(key);
        }
    }

    pub(super) fn has_sampled(key: Key) -> bool {
        let Some(native) = ready() else { return false };
        native.ledger().entry(key).is_some_and(|e| e.slept && e.input_seen)
    }

    pub(super) fn stop(why: &str) {
        if let Some(native) = ready() {
            native.disable(&mut native.ledger(), why);
        }
    }

    pub(super) fn driver_status() -> Option<DriverStatus> {
        let native = ready()?;
        // Don't block a driver Sleep or report a fake enabled state.
        let ledger = native.ledger.try_lock().ok()?;
        if ledger.sleeping.is_some() || !ledger.mode_set {
            return None;
        }
        native.status().ok()
    }

    #[cfg(all(test, feature = "diagnostics"))]
    #[test]
    #[ignore = "isolated NVAPI device API probe; no title or present; VICTORY_NATIVE_REFLEX=on and VICTORY_DLSS=ngx; run alone"]
    fn native_reflex_d3d12_smoke() {
        assert_eq!(configured(), &Ok(Some(Mode::On)));
        // A stuck driver call cannot strand this separate diagnostic process.
        let (done, wait) = std::sync::mpsc::channel();
        let watchdog = std::thread::spawn(move || {
            if wait
                .recv_timeout(std::time::Duration::from_secs(15))
                .is_err()
            {
                eprintln!("native Reflex synthetic device probe timed out");
                std::process::abort();
            }
        });
        assert!(super::startup_from_env().expect("NVAPI startup"));
        let native = ready().expect("initialized NVAPI on the host D3D12 device");
        // This is an isolated API availability probe, not a simulation
        // or gameplay frame. Never publish a fake serial or latency marker.
        let enabled = native.set_mode(true);
        let before = native.status();
        let started = std::time::Instant::now();
        let slept = if enabled.is_ok() {
            // SAFETY: live host device, one isolated diagnostic Sleep.
            let code = unsafe { NvAPI_D3D_Sleep(native.device.as_raw()) };
            if code == OK { Ok(()) } else { Err(error(code)) }
        } else {
            Err("mode was not accepted".to_owned())
        };
        let sleep_us = started.elapsed().as_micros();
        let after = native.status();
        // Disable even on a failed status/Sleep. No frame receipt was made.
        let disabled = native.set_mode(false);
        done.send(()).expect("watchdog alive");
        watchdog.join().expect("watchdog ended");
        println!(
            "synthetic NVAPI probe: enable={enabled:?} status_before={before:?} sleep={slept:?} sleep_us={sleep_us} status_after={after:?} disable={disabled:?}; no gameplay markers or FPS evidence"
        );
        enabled.expect("SetSleepMode");
        slept.expect("Sleep");
        let status = after.expect("GetSleepStatus");
        disabled.expect("disable SleepMode");
        assert!(
            status.low_latency,
            "driver did not confirm low latency mode"
        );
        let ledger = native.ledger();
        assert_eq!(ledger.sleep_count, 0);
        assert_eq!(ledger.input_count, 0);
        assert_eq!(ledger.marker_count, 0);
    }
}

/// Explicit startup, before SR discovery/title threads. Admission means
/// the SDK initialized, not that the driver has accepted a low-latency mode.
pub fn startup_from_env() -> Result<bool, String> {
    let Some(mode) = configured()
        .as_ref()
        .map_err(Clone::clone)?
        .as_ref()
        .copied()
    else {
        return Ok(false);
    };
    #[cfg(nvapi)]
    {
        sdk::startup(mode)
    }
    #[cfg(not(nvapi))]
    {
        let _ = mode;
        Err("native Reflex requires a build with the official NVAPI SDK (VICTORY_NVAPI_SDK)".into())
    }
}

pub(crate) fn require_startup() -> Result<(), String> {
    #[cfg(nvapi)]
    let initialized = sdk::initialized();
    #[cfg(not(nvapi))]
    let initialized = false;
    if requested() && !initialized {
        return Err("explicit native Reflex startup must precede native SR".into());
    }
    Ok(())
}

pub fn admitted() -> bool {
    #[cfg(nvapi)]
    {
        sdk::admitted()
    }
    #[cfg(not(nvapi))]
    {
        false
    }
}

/// Actual driver Sleep at the certified title pre-input reader. The caller
/// must revalidate the same serial/phase0 after Sleep and after input was
/// read, and abandon on any race. No origin/time/order fallback.
pub fn begin(serial: u64, phase0: u64) -> bool {
    let Some(key) = Key::new(serial, phase0) else {
        return false;
    };
    #[cfg(nvapi)]
    {
        sdk::begin(key)
    }
    #[cfg(not(nvapi))]
    {
        let _ = key;
        false
    }
}

/// Call only after a successful actual input receipt and revalidation.
pub fn input_sampled(serial: u64, phase0: u64) -> bool {
    let Some(key) = Key::new(serial, phase0) else {
        return false;
    };
    #[cfg(nvapi)]
    {
        sdk::input_sampled(key)
    }
    #[cfg(not(nvapi))]
    {
        let _ = key;
        false
    }
}

/// Read-only receipt query; does not emit markers or consume a sample.
pub fn has_sampled(serial: u64, phase0: u64) -> bool {
    let Some(key) = Key::new(serial, phase0) else { return false };
    #[cfg(nvapi)]
    { sdk::has_sampled(key) }
    #[cfg(not(nvapi))]
    { let _ = key; false }
}

/// Only at a separately proven physical stage of the same exact frame.
/// This must not be called from an approximate origin or title submit that
/// cannot establish actual host recording/render/present timing.
pub fn mark(serial: u64, phase0: u64, stage: Stage) -> bool {
    let Some(key) = Key::new(serial, phase0) else {
        return false;
    };
    #[cfg(nvapi)]
    {
        sdk::mark(key, stage)
    }
    #[cfg(not(nvapi))]
    {
        let _ = (key, stage);
        false
    }
}

pub fn abandon(serial: u64, phase0: u64) {
    let Some(key) = Key::new(serial, phase0) else {
        return;
    };
    #[cfg(nvapi)]
    {
        sdk::abandon(key);
    }
    #[cfg(not(nvapi))]
    {
        let _ = key;
    }
}

pub fn stop(reason: &str) {
    #[cfg(nvapi)]
    {
        sdk::stop(reason);
    }
    #[cfg(not(nvapi))]
    {
        let _ = reason;
    }
}

pub fn driver_status() -> Option<DriverStatus> {
    #[cfg(nvapi)]
    {
        sdk::driver_status()
    }
    #[cfg(not(nvapi))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(serial: u64, phase0: u64) -> Key {
        Key::new(serial, phase0).unwrap()
    }

    #[test]
    fn sleep_ids_are_unique_and_discard_does_not_allow_replay() {
        let mut l = Ledger::default();
        let a = key(0, 7);
        let b = key(1, 8);
        assert_eq!(l.reserve(a), Some(1));
        assert_eq!(l.reserve(b), None);
        l.abandon(a);
        assert!(!l.finish_sleep(a)); // aborted receipt, still clears Sleep flight
        assert_eq!(l.reserve(a), None);
        assert_eq!(l.reserve(key(0, 99)), None);
        assert_eq!(l.reserve(b), Some(2));
        assert!(l.finish_sleep(b));
        assert_eq!(l.reserve(b), None);
        assert_eq!(l.reserve(key(17, 9)), Some(3)); // exact ring slot reuse
        assert!(l.entry(b).is_none());
        assert_eq!(l.abandon_count, 1);
        assert_eq!(l.expired_count, 1);
    }

    #[test]
    fn markers_never_synthesize_a_missing_boundary() {
        let mut l = Ledger::default();
        let a = key(5, 1);
        l.reserve(a).unwrap();
        assert!(!l.entry(a).unwrap().permits(Stage::SimulationStart));
        assert!(l.finish_sleep(a));
        let e = l.entry(a).unwrap();
        assert!(!e.permits(Stage::PresentStart));
        assert!(!e.permits(Stage::InputSample));
        assert!(e.permits(Stage::SimulationStart));
        e.input_seen = true;
        assert!(!e.permits(Stage::SimulationStart)); // cannot backdate after input
        assert!(!e.permits(Stage::SimulationEnd));
        assert!(!e.permits(Stage::InputSample));
        assert!(l.entry(key(5, 2)).is_none()); // same serial, wrong incarnation
    }

    #[test]
    fn exact_chain_requires_each_stage_in_order() {
        let mut l = Ledger::default();
        let a = key(6, 2);
        l.reserve(a).unwrap();
        l.finish_sleep(a);
        let e = l.entry(a).unwrap();
        assert!(e.permits(Stage::SimulationStart));
        e.marker = Some(Stage::SimulationStart);
        assert!(!e.permits(Stage::InputSample));
        e.input_seen = true;
        for stage in [
            Stage::InputSample,
            Stage::SimulationEnd,
            Stage::RenderStart,
            Stage::RenderEnd,
            Stage::PresentStart,
            Stage::PresentEnd,
        ] {
            assert!(e.permits(stage));
            e.marker = Some(stage);
            assert!(!e.permits(stage));
        }
    }

    #[test]
    fn native_mode_is_explicit_and_invalid_keys_are_refused() {
        assert_eq!(mode(None), Ok(None));
        assert_eq!(mode(Some("0")), Ok(None));
        assert_eq!(mode(Some("on")), Ok(Some(Mode::On)));
        assert_eq!(mode(Some("boost")), Ok(Some(Mode::Boost)));
        assert!(mode(Some("yes")).is_err());
        assert!(Key::new(0, 1).is_some());
        assert!(Key::new(0, 0).is_none());
        assert!(Key::new(u64::MAX, 1).is_none());
    }
}
