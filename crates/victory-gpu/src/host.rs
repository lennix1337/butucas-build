//! The host GPU: one D3D12 device and direct queue (decision 0007), and a
//! window to present on.
//!
//! shortcut: every submission is waited for, so CPU and GPU never overlap
//! (unless `VICTORY_LATE_WAIT=1`, see [`late`]);
//! overlap them with per-submission fences once more than clears run.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

mod rebar;

/// Resource states without the console's own bits (compression hints from
/// bit 25 up), which the host rejects.
pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

/// A console state as a host texture state: PC bits only, and none of the
/// buffer-only ones the console allows on textures (vertex, constant and
/// index buffer, stream out, indirect arguments, as in "generic read").
pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

/// Render target views live only until their command is recorded, so a
/// ring of host descriptors is enough.
const RTV_RING: u32 = 1024;

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The last value signalled on `fence`, behind the submission lock.
    submitted: Mutex<u64>,
    event: HANDLE,
    rtvs: ID3D12DescriptorHeap,
    rtv_size: u32,
    /// A ring of depth views, used as `rtvs`.
    dsvs: ID3D12DescriptorHeap,
    dsv_size: u32,
    next_dsv: AtomicU32,
    /// With `VICTORY_D3D12_DEBUG` set (diagnostics builds): the debug
    /// layer's messages.
    messages: Option<ID3D12InfoQueue>,
    next_rtv: AtomicU32,
    presenter: Mutex<Option<Presenter>>,
    /// The adapter the device is on, for its memory budget
    /// ([`Host::video_memory`]); `None` if the system does not name it.
    adapter: Option<IDXGIAdapter3>,
    /// 1-descriptor shader-visible fallback heaps bound when a command list
    /// omits a view or sampler heap while using directly-indexed root signatures.
    fallback_view: OnceLock<Option<ID3D12DescriptorHeap>>,
    fallback_sampler: OnceLock<Option<ID3D12DescriptorHeap>>,
}

// SAFETY: D3D12 devices, queues, fences and descriptor heaps are
// free-threaded; the event handle is only waited on under `submitted`.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

/// Host objects the title let go of while a submission may still use them
/// (a texture its descriptors name, a descriptor slot's old resource), by
/// the submission count they wait for. The title's descriptor writes and
/// releases reach the host at once, from its own threads, while the host
/// runs a submission: freeing there is a GPU page fault on the freed
/// texture (a device hang).
mod early_clean;
mod retirement;
mod resource_keep;
mod fetch_cache;
mod snapshot_probe;
#[cfg(test)]
mod snapshot_protocol;
pub(crate) mod idle_scratch;
mod probes;
mod keep_policy;
mod retire_queue;
mod flight_trail;
mod removal_log;
mod card_clock;
mod counters;
mod lists;
#[cfg(feature = "diagnostics")]
mod list_timing;
mod texture_states;
mod diag_notes;
pub(crate) mod packed_draw_proof;
pub(crate) mod workload_receipt;
mod memory_pools;
mod list_scratch;
mod card_order;
mod list_keep;
mod deferred_work;
mod deferred_reuse;
mod card_work;
mod card_before;
mod late_switches;
mod line;
mod blocked;
mod joins;
mod early_signals;
mod behind_card;
mod settle;
mod late_helper;
mod relay;
pub(crate) mod subpage;
mod submit;
mod device;
mod split_stats;
mod copy_mapped;
mod meter_window;
pub(crate) mod mesh_compute;
mod pace_thread;
pub(crate) use self::probes::*;
pub(crate) use self::keep_policy::*;
pub(crate) use self::retire_queue::*;
pub(crate) use self::flight_trail::*;
pub(crate) use self::removal_log::*;
use self::card_clock::*;
pub(crate) use self::counters::*;
pub use self::counters::{on_failure, on_quit};
pub(crate) use self::lists::*;
#[cfg(feature = "diagnostics")]
pub(crate) use self::list_timing::*;
pub(crate) use self::texture_states::*;
pub(crate) use self::diag_notes::*;
pub(crate) use self::memory_pools::*;
use self::list_scratch::*;
use self::deferred_work::*;
pub(crate) use self::card_work::*;
pub(crate) use self::late_switches::*;
use self::line::*;
pub(crate) use self::blocked::*;
pub(crate) use self::joins::*;
pub(crate) use self::early_signals::*;
pub(crate) use self::settle::*;
use self::late_helper::*;
use self::relay::*;
pub(crate) use self::device::*;
pub(crate) use self::split_stats::*;
pub(crate) use self::copy_mapped::*;
pub(crate) use self::meter_window::*;

/// Lets the runtime's background shader work (the driver compiling shaders
/// again on the "D3D Background Thread"s) run, or stops it. It can change
/// while the title runs (`VICTORY_AB=..,VICTORY_D3D12_BACKGROUND_OFF`).
/// Whether the runtime took it.
#[cfg(windows)]
pub(crate) fn background_work(device: &ID3D12Device, allowed: bool) -> bool {
    let Ok(device6) = device.cast::<ID3D12Device6>() else {
        return false;
    };
    let mode = if allowed {
        D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED
    } else {
        D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK
    };
    // SAFETY: a call on a live device, with no event or cancel token.
    unsafe { device6.SetBackgroundProcessingMode(mode, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, None) }.is_ok()
}

/// Waits until the driver has nothing left to compile behind, at most `limit`; `tell` hears the seconds of processor it
/// took so far, about once a second. For a process whose own work is over: what it still spends is the driver's.
///
/// The driver hands out a pipeline's quickly compiled code first and compiles it again behind, on its own threads,
/// without one draw being needed: the recorded street frame costs the card 21.9 ms with 1,425 pipelines just made and 21.1
/// some 100 s later, and the better code is kept on disk for the next process of the same path. A process that ends
/// before takes that work with it. Its threads are raised from idle priority meanwhile ([`hurry_driver`]): a busy
/// machine would otherwise give them nothing, which reads as quiet here. (Direct3D's own word for it, `COMMIT_RESULTS` with an event, is signalled after 1.4 s
/// and says nothing of those threads: 22/12, `docs/findings-driver-tiers-2026-12-22.md`.)
#[cfg(windows)]
pub(crate) fn wait_driver_quiet(limit: std::time::Duration, mut tell: impl FnMut(f64)) -> bool {
    use std::time::{Duration, Instant};
    /// A window of this long with less than a tenth of one processor is quiet; two in a row end the wait.
    const WINDOW: Duration = Duration::from_millis(1500);
    let (began, first) = (Instant::now(), process_seconds());
    let (mut last, mut quiet) = (first, 0);
    while quiet < 2 {
        if began.elapsed() >= limit {
            return false;
        }
        hurry_driver();
        std::thread::sleep(WINDOW);
        let now = process_seconds();
        quiet = if now - last < WINDOW.as_secs_f64() * 0.1 { quiet + 1 } else { 0 };
        last = now;
        tell(now - first);
    }
    true
}

/// Raises the threads the driver compiles a pipeline again on, better ("D3D Background Thread"), from their idle
/// priority to the process's own, and says the processor seconds they have used. At idle priority a busy machine gives
/// them half a processor instead of 3.7 (22/12) or nothing: the work stands, and by processor time it reads as finished.
#[cfg(windows)]
pub(crate) fn hurry_driver() -> f64 {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetThreadDescription, OpenThread, SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_LIMITED_INFORMATION,
    };
    let mut used = 0.0;
    // SAFETY: a snapshot of our own, walked with a sized entry; every handle is closed here; a name is the system's,
    // ended by a zero, and freed as it asks; four places for the times.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if all == INVALID_HANDLE_VALUE {
            return used;
        }
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(all, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == GetCurrentProcessId() {
                let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut name = std::ptr::null_mut();
                    if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                        let length = (0..).take_while(|&i| *name.add(i) != 0).count();
                        if String::from_utf16_lossy(std::slice::from_raw_parts(name, length)).starts_with("D3D Background Thread") {
                            SetThreadPriority(thread, THREAD_PRIORITY_NORMAL);
                            let mut t = [windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
                            let [made, ended, kernel, user] = &mut t;
                            if windows_sys::Win32::System::Threading::GetThreadTimes(thread, made, ended, kernel, user) != 0 {
                                used += [kernel, user].iter().map(|f| (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) as f64 / 1e7).sum::<f64>();
                            }
                        }
                        LocalFree(name.cast());
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(all, &mut entry) != 0;
        }
        CloseHandle(all);
    }
    used
}

/// Seconds of processor this process has used.
#[cfg(windows)]
fn process_seconds() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    let mut t = [FILETIME::default(); 4];
    let [made, ended, kernel, user] = &mut t;
    // SAFETY: this process's own handle and four places to write.
    if unsafe { windows::Win32::System::Threading::GetProcessTimes(windows::Win32::System::Threading::GetCurrentProcess(), made, ended, kernel, user) }.is_err() {
        return 0.0;
    }
    [t[2], t[3]].iter().map(|f| (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) as f64 / 1e7).sum()
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

/// The host GPU if it is made already.
#[cfg(feature = "diagnostics")]
pub(crate) fn made_host() -> Option<&'static Host> {
    HOST.get()?.as_ref()
}

/// The queue waits that stand for something the CPU signals (the card
/// stands there, doing nothing of ours), for `card_split`'s line. Only the
/// heaps' wait is stamped (see `card_split` for why not the others).
#[derive(Clone, Copy)]
pub(crate) enum WaitSite {
    /// The heaps' records under `HEAPS_ON_CARD`.
    Heaps,
}

/// `queue.Wait(fence, value)`; with `VICTORY_GPU_TIMING_LISTS` in a
/// diagnostics build, the card's clock is read just before and after it
/// (`card_split`). With the switch off it is the plain call.
///
/// # Safety
///
/// As `ID3D12CommandQueue::Wait`.
pub(crate) unsafe fn queue_wait(
    queue: &ID3D12CommandQueue,
    site: WaitSite,
    fence: &ID3D12Fence,
    value: u64,
) -> windows::core::Result<()> {
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the caller's.
        unsafe { card_split::wait(queue, site, fence, value) }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = site;
        // SAFETY: the caller's.
        unsafe { queue.Wait(fence, value) }
    }
}

impl Host {
    pub(crate) fn hudless_copy_completed(&self) -> u64 {
        // SAFETY: this is the live direct-queue submission fence.
        unsafe { self.fence.GetCompletedValue() }
    }
}

/// Whether lists may go to a compute queue (`VICTORY_ASYNC_COMPUTE`): a point
/// of the drawing queue does not hold those.
pub(crate) fn compute_queue_in_use() -> bool {
    async_compute::tracking()
}

/// The host GPU, created on first use; `None` without one (a run then
/// behaves as before: nothing executes).
pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => Some(host),
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-D3D12-DEVICE-COMMAND", "no host D3D12 device; command lists will not run");
            None
        }
    })
    .as_ref()
}

fn create() -> windows::core::Result<Host> {
    // SAFETY: plain D3D12 object creation with valid descriptions.
    unsafe {
        // The debug layer only in builds with diagnostics.
        let debug = cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_DEBUG");
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, id = "E-GPU-HOST-D3D12-DEBUG-LAYER", "no D3D12 debug layer"),
            }
            // GPU-based validation (`VICTORY_D3D12_GBV`): out-of-range
            // descriptor heap indices and the like become messages naming
            // the command instead of page faults. Without state tracking
            // (directly indexed textures are not transitioned).
            if crate::switch::on("VICTORY_D3D12_GBV")
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::info!("GPU-based validation on");
            }
        }
        // Diagnostics: device-removed data (the command that faulted, the
        // faulting address), read when the device is removed.
        if dred_any() || dred_page_faults() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                if dred_on() || dred_light() {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                if dred_light()
                    && let Ok(settings) = dred.cast::<ID3D12DeviceRemovedExtendedDataSettings1>()
                {
                    // Light keeps the operation counters without the optional marker contexts.
                    settings.SetBreadcrumbContextEnablement(D3D12_DRED_ENABLEMENT_FORCED_OFF);
                }
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                tracing::info!(
                    breadcrumbs = dred_on() || dred_light(),
                    markers = dred_on(),
                    "crash tracing on (device-removed data)"
                );
            } else if dred_any() {
                tracing::warn!(id = "E-GPU-HOST-CRASH-TRACING-ASKED-THERE", "crash tracing asked for and not there: no device-removed data settings");
            } else {
                tracing::info!("device-removed data not there: a removal will name its reason only");
            }
        }
        #[cfg(feature = "aftermath")]
        crate::aftermath::enable();
        let mut device: Option<ID3D12Device> = None;
        // Diagnostics: the software adapter, on which a shader's wild access
        // is an access violation in this process (a crash report with the
        // address and instruction) instead of a GPU fault and driver reset.
        if cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_WARP") {
            let adapter = warp_adapter()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
            tracing::info!("host device on the software adapter (WARP)");
        } else {
            // Tests: the fastest card, as the game runs on, not the first one
            // DXGI lists (an integrated GPU on a PC with two).
            #[cfg(test)]
            D3D12CreateDevice(test_adapter().as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device)?;
            #[cfg(not(test))]
            D3D12CreateDevice(chosen_adapter().and_then(|a| a.cast::<windows::core::IUnknown>().ok()).as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device)?;
            // Whether a GPU hang ends the run or freezes the PC (#1054).
            crate::tdr::log();
        }
        let device = device.ok_or_else(windows::core::Error::empty)?;
        #[cfg(feature = "aftermath")]
        crate::aftermath::initialize(&device);
        crate::pipeline::host::prime_static_samplers(&device);
        // Before anything is made with it (`VICTORY_RECORD`).
        #[cfg(feature = "diagnostics")]
        crate::replay::record::from_env(&device);
        // The card's time by command, live (`VICTORY_CARD_PASSES`): the same place, before any list is made.
        #[cfg(feature = "ab")]
        crate::replay::passes::from_env(&device);
        // `VICTORY_D3D12_BACKGROUND=0`: the runtime's background work (the
        // driver compiling shaders again on the "D3D Background Thread"s,
        // for minutes after pipelines were made or loaded) is switched off.
        // An experiment: while those threads ran, the same shot took
        // 1,000-1,200 ms a frame, and 830-950 ms from the moment they
        // stopped (run 54, 08:32:01 to 08:32:06). Left as it is by default:
        // whether the card is slower with the shaders it then keeps is not
        // known.
        if std::env::var_os("VICTORY_D3D12_BACKGROUND").is_some_and(|v| v == "0") {
            let ok = background_work(&device, false);
            tracing::info!(ok, "the host's background shader work is switched off (VICTORY_D3D12_BACKGROUND=0)");
        }
        // the widest wave the GPU runs: 32 (NVIDIA) gets console wave64 compute programs whose
        // cross-lane code stays in 32-lane halves translated for waves of 32
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
        {
            tracing::info!(min = o1.WaveLaneCountMin, max = o1.WaveLaneCountMax, "host wave lanes");
            victory_shader::emit::set_host_max_wave(o1.WaveLaneCountMax);
            // (RDNA has waves of 32 and 64, the vendor's older cards of 64 alone.)
            let amd = crate::indirect::amd(&device);
            victory_shader::emit::set_host_rdna(amd && o1.WaveLaneCountMin == 32 && o1.WaveLaneCountMax == 64);
        }
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        // Streamline is given the device (DLSS, `VICTORY_DLSS`); for frame
        // generation (`VICTORY_FRAMEGEN`) the direct queue is made through
        // its device proxy.
        let queue: ID3D12CommandQueue = match crate::streamline::device_made(&device) {
            Some(queue) => queue,
            None => device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?,
        };
        #[cfg(feature = "ab")]
        crate::replay::passes::queue(&queue, 'd');
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let rtvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let dsvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })?;
        let dsv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        victory_shader::emit::set_host_nvidia(
            adapter.as_ref().and_then(|a| a.GetDesc1().ok()).is_some_and(|d| d.VendorId == 0x10de),
        );
        if crate::asked_for!("VICTORY_REBAR_PROBE") {
            let visible = rebar::visible_bytes(device.GetAdapterLuid());
            tracing::info!(cpu_visible_local_bytes = ?visible, large_local_aperture = ?visible.map(|n| n > 512 << 20), "Vulkan aperture evidence for exact DXGI LUID (not D3D12 GPU_UPLOAD admission)");
        }
        command_memory::start(&device);
        tracing::info!("host D3D12 device ready");
        Ok(Host {
            device,
            queue,
            fence,
            submitted: Mutex::new(0),
            event,
            rtvs,
            rtv_size,
            dsvs,
            dsv_size,
            next_dsv: AtomicU32::new(0),
            messages,
            next_rtv: AtomicU32::new(0),
            presenter: Mutex::new(None),
            adapter,
            fallback_view: OnceLock::new(),
            fallback_sampler: OnceLock::new(),
        })
    }
}

impl Host {
    /// The driver's version, as the system counts it (0: not known).
    pub(crate) fn driver(&self) -> i64 {
        let adapter = self.adapter.as_ref();
        // SAFETY: a plain query.
        adapter.map_or(0, |a| unsafe { a.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or(0))
    }
}

/// The adapter the tests that run on a card make their device on: the
/// high-performance one (`EnumAdapterByGpuPreference`), `None` (the default
/// adapter) when DXGI has no such listing. A PC with an integrated GPU and a
/// discrete card lists the integrated one first, which `D3D12CreateDevice(None, ..)`
/// takes.
#[cfg(test)]
pub(crate) fn test_adapter() -> Option<windows::core::IUnknown> {
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory
            .EnumAdapterByGpuPreference::<IDXGIAdapter>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .ok()?
            .cast()
            .ok()
    }
}

/// `VICTORY_ADAPTER=<part of a card's name>`: the card the title runs on, the first whose name holds
/// that text (no difference of case). Unset, empty or held by no card: `None`, the system's first.
pub(crate) fn chosen_adapter() -> Option<windows::Win32::Graphics::Dxgi::IDXGIAdapter1> {
    let asked = std::env::var("VICTORY_ADAPTER").ok().filter(|a| !a.trim().is_empty())?.trim().to_lowercase();
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: windows::Win32::Graphics::Dxgi::IDXGIFactory1 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        (0..).map_while(|i| factory.EnumAdapters1(i).ok()).find(|a| {
            a.GetDesc1().is_ok_and(|d| String::from_utf16_lossy(&d.Description).to_lowercase().contains(&asked))
        })
    }
}

/// DXGI may return hardware for `EnumWarpAdapter` (notably under Proton).
/// Reject it before creating a device in diagnostics' software-only mode.
pub(crate) fn warp_adapter() -> windows::core::Result<IDXGIAdapter> {
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter()?;
        let desc = adapter.cast::<IDXGIAdapter1>()?.GetDesc1()?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
            tracing::warn!(
                vendor = format_args!("{:#x}", desc.VendorId),
                flags = format_args!("{:#x}", desc.Flags),
                id = "E-GPU-HOST-DXGI-DID-IDENTIFY-WARP",
                "DXGI did not identify the WARP adapter as software; refusing device"
            );
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
        Ok(adapter)
    }
}

#[cfg(test)]
mod tests;
mod budget_retry;

mod scratch_tier;
use scratch_tier::take_chunk;

/// The compare shader's parts, shared by [`CARD_COMPARE`] and [`CARD_COMPARE_RUNS`] so that
/// the hash both make is one text.
macro_rules! card_hash_decls {
    () => {
        r#"ByteAddressBuffer now : register(t0);
// 16 bytes per piece of the copy: the hash of its bytes when they were
// last sent up (or hashed whole, the first time).
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
groupshared uint4 parts[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
"#
    };
}
macro_rules! card_hash_body {
    () => {
        r#"    uint piece = first + id.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
    // Eight loads at once: one after the other, each waits for memory.
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    if (thread != 0u) return;
    h = parts[0];
    [loop]
    for (uint i = 1u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    if (compare != 0u) {
        // The flag, and above it 31 bits of the hash (`torn`).
        uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
        differs.Store(out_at + id.x * 4u, (folded << 1u) | (any(h != hashes.Load4(piece * 16u)) ? 1u : 0u));
        // With the copy-back on its own thread: the next compare of the
        // piece finds what is written from here on.
        if (compare == 2u) hashes.Store4(piece * 16u, h);
    } else {
        hashes.Store4(piece * 16u, h);
    }
}
"#
    };
}

/// The compare of a declared range of a copy in the card's memory with
/// its bytes from before, one group per 64 KiB piece (cut at multiples of
/// 64 KiB of title memory, as `Shadow::card_piece` cuts them): `differs`
/// gets a dword per piece, odd where a byte differs. The offsets are widened
/// to 16 bytes; buffers are multiples of 64 KiB, and a piece flagged for a
/// byte just outside the range costs a fetch that finds nothing.
///
/// A piece's 64 threads walk it side by side, each every 64th 16 bytes, and
/// one of them hashes their 64 hashes: 64 steps after one another. One thread
/// walked the piece before, 4,096 steps; the passes took 24.8 ms of a frame's
/// 82 on the card (capture replay1, 405 of them), most of it waiting for
/// those steps.
pub(crate) const CARD_COMPARE: &str = concat!(
    r#"
#define RS "RootConstants(num32BitConstants=6, b0), SRV(t0), UAV(u0), UAV(u1)"
cbuffer Span : register(b0) {
    uint first;    // the first piece
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint pieces;
    uint out_at;   // the first piece's dword in `differs`, in bytes
    uint compare;  // 0: the hashes are stored; else compared with those stored (2: and then stored)
};
"#,
    card_hash_decls!(),
    "void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {\n",
    card_hash_body!()
);

#[cfg(test)]
mod relay_tests;

pub(crate) mod aside;
pub(crate) mod awake;
#[cfg(feature = "ab")]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) mod burn;
pub(crate) mod card_steps;
mod gather;
mod beside;
mod group_pass;
mod stale_beside;
mod ask_line;
mod watch_lazy;
mod fills_early;
mod sweep_worker;
#[cfg(feature = "diagnostics")]
pub(crate) mod indirects;
#[cfg(feature = "diagnostics")]
mod indirect_trace;
#[cfg(feature = "diagnostics")]
mod marker_text;
mod font;
mod fps;
mod lean;
mod menu;
mod panel;
mod paged;
#[cfg(test)]
use paged::called;
use paged::{COMPUTE_PAGED, HOST_PAGED, enqueue_resident, paged_before, resident_async, resident_line};
mod place;
pub(crate) mod prep;
pub(crate) mod allocators;
mod command_memory;
pub(crate) mod rec;
pub(crate) mod front_ahead;
mod refresh;
mod ram_audit;
mod owners;
pub(crate) use self::owners::at_drop as memory_owners_at_drop;
mod read_backs;
use read_backs::read_backs;
mod resident;
pub(crate) use resident::{mapped, mapped_listed, not_resident, not_resident_listed, resident, resident_for_slots_only, resident_listed, waits_off_path};
use resident::{RESIDENT, uav_made_by, wait_resident, waits_line};
#[cfg(feature = "diagnostics")]
use resident::made_by;
mod present;
mod screen;
mod send;

/// With `VICTORY_FIRST_SEND_AHEAD=1`: makes the memory of the first world
/// send while the title loads (see `send::ahead`).
pub(crate) fn send_ahead() {
    send::ahead(false);
}

/// The warm heap pass has a real host heap but does not yet publish its
/// refreshes. Only the existing optional first-send reservation is started.
pub(crate) fn send_ahead_warm() {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("VICTORY_FIRST_SEND_WARM").is_some_and(|v| v == "1"))
        && send::own() && crate::shadow::cards()
    {
        send::ahead(true);
    }
}
mod summary;
mod plan_once;
mod upq;
mod mips_queue;
mod pieces_queue;
pub(crate) use upq::copies_arrive_fenced;
#[cfg(feature = "diagnostics")]
pub(crate) use refresh::refresh_frame;
use refresh::{Batch, ahead_of_writes, refresh_front, wide_fills, wide_textures};
#[cfg(feature = "diagnostics")]
use refresh::{FLUSHES, rstat};
mod placed_wait;
mod send_thread;
pub(crate) mod sets;
pub(crate) mod stall;
pub(crate) use send::{goes_as_words, own as send_own, words_under};
#[cfg(feature = "diagnostics")]
pub(crate) mod spans;
mod torn;
#[cfg(feature = "diagnostics")]
mod traffic;
pub(crate) mod async_compute;
pub(crate) mod two_queues;
pub(crate) mod upcheck;
pub(crate) mod stamps;
// (`ab` builds: the card's time of each phase of a comparison of shader sets; the lines of its own
// are a diagnostics build's.)
#[cfg(feature = "ab")]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) mod card_time;
#[cfg(feature = "diagnostics")]
pub(crate) mod card_split;
mod card_join;
mod inplace_notes;
mod late_line;
mod marks_plan;

/// The stats lines of the stack's switches (R2, store marks, async compute), for the release frame-rate line.
/// A diagnostics build writes them from `Meter` instead.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn switch_lines(frames: f64) {
    subpage::log(frames);
    crate::native_r2::log(frames);
    crate::table_fill::log(frames);
    crate::copyback::log(frames);
    crate::video_planes::log(frames);
    crate::capacities::log();
    crate::title_tables::log(frames);
    if let Some(line) = crate::marks::line(frames) {
        tracing::info!(target: "victory_gpu::frames", "{line}");
    }
    if let Some(line) = crate::marks::census_line(frames) {
        tracing::info!(target: "victory_gpu::frames", "{line}");
    }
    async_compute::line(frames);
    crate::port_cbv::inplace_log(frames);
}
use late_line::late_line;
pub(crate) mod hot;
use card_join::{CARD_COMPARE_RUNS, CARD_DISPATCHES, card_passes, pass_join};
use marks_plan::{Unmarked, unmarked_writes};
#[cfg(feature = "diagnostics")]
pub(crate) use stamps::{timeline_ready, timeline_restart, timeline_stamps};

#[cfg(test)]
mod late_tests;

#[cfg(test)]
mod trail {
    /// The trail keeps the newest things, and the report made when the
    /// host device is removed says them and the pipeline library's state
    /// (no card is asked for any of it).
    #[test]
    fn the_removal_report_says_the_newest_things_done() {
        for n in 0..super::TRAIL_MOST + 5 {
            super::trail(|| format!("thing {n} done"));
        }
        let text = super::removal_context();
        assert!(text.contains("the submitting thread was"));
        assert!(text.contains("pipeline library: no call running"));
        assert!(text.contains(&format!("thing {} done", super::TRAIL_MOST + 4)));
        assert!(!text.contains("thing 4 done"), "the oldest entries are dropped");
    }
}

#[cfg(test)]
mod spare {
    use super::Spare;

    /// Kept things come back by size, the last given first, and nothing is
    /// kept past the limit.
    #[test]
    fn kept_things_come_back_by_size_within_the_limit() {
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.give(1, 4, 10), None);
        assert_eq!(spare.give(2, 1, 10), None);
        assert_eq!(spare.give(3, 4, 10), None);
        assert_eq!(spare.bytes, 9);
        // Past the limit: handed back, nothing changes.
        assert_eq!(spare.give(4, 4, 10), Some(4));
        assert_eq!(spare.bytes, 9);
        assert_eq!(spare.take(2), None, "no thing of that size");
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.take(4), Some(1));
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.take(1), Some(2));
        assert_eq!(spare.bytes, 0);
        assert!(spare.kept.is_empty());
    }
}

#[cfg(test)]
mod refresh_tests;
#[cfg(test)]
mod line_bench;

#[cfg(test)]
mod batch;  // Batch::texture_due lives here; `mod tests` is already taken at the top of this file

#[cfg(test)]
mod sparse_tests;

mod deferred_copy;
