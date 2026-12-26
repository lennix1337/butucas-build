//! Host-memory admission for speculative texture work and reusable upload storage.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

/// WDDM eviction hints for allocations with their own physical storage.
/// Sampled textures retain NORMAL. Never use MAXIMUM (not guaranteed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Critical,
    Elevated,
    Low,
}

impl Priority {
    const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Self::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Self::Elevated => D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32),
            Self::Low => D3D12_RESIDENCY_PRIORITY_LOW,
        }
    }
}

fn priority_requested(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// `VICTORY_RESIDENCY_PRIORITY=1` opts into creation-time WDDM hints.
/// Default off; read once, since disabling cannot undo existing hints.
fn priority_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = priority_requested(std::env::var_os("VICTORY_RESIDENCY_PRIORITY").as_deref());
        if on {
            tracing::info!("tiered WDDM residency priorities enabled (VICTORY_RESIDENCY_PRIORITY)");
        }
        on
    })
}

pub(crate) const fn for_texture_flags(flags: u32) -> Option<Priority> {
    if flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) as u32 != 0 {
        Some(Priority::Critical)
    } else if flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 as u32 != 0 {
        Some(Priority::Elevated)
    } else {
        None
    }
}

/// A physical buffer pool heap, not a placed resource cut from it.
pub(crate) fn for_buffer_heap_properties(properties: &D3D12_HEAP_PROPERTIES) -> Option<Priority> {
    match properties.Type {
        D3D12_HEAP_TYPE_DEFAULT => Some(Priority::Critical),
        D3D12_HEAP_TYPE_GPU_UPLOAD => Some(Priority::Elevated),
        D3D12_HEAP_TYPE_CUSTOM if properties.MemoryPoolPreference == D3D12_MEMORY_POOL_L0 => Some(Priority::Low),
        _ => None,
    }
}

/// Only call on a resource returned by successful CreateCommittedResource,
/// never on a reserved resource or one placed in an explicit heap.
pub(crate) fn set_committed(device: &ID3D12Device, resource: &ID3D12Resource, priority: Priority) {
    set_priority(device, resource, priority);
}

/// Only call on a newly created physical heap, before its use by the GPU.
pub(crate) fn set_heap(device: &ID3D12Device, heap: &ID3D12Heap, priority: Priority) {
    set_priority(device, heap, priority);
}

fn set_priority(device: &ID3D12Device, object: &impl Interface, priority: Priority) {
    if priority_enabled() && let Err(e) = apply_priority(device, object, priority) {
        static SAID: OnceLock<()> = OnceLock::new();
        SAID.get_or_init(|| {
            tracing::debug!(error = %e, ?priority, "WDDM residency priority hint refused (said once); retaining allocation");
        });
    }
}

fn apply_priority(device: &ID3D12Device, object: &impl Interface, priority: Priority) -> windows::core::Result<()> {
    let device = device.cast::<ID3D12Device1>()?;
    let pageable = Some(object.cast::<ID3D12Pageable>()?);
    let raw = priority.raw();
    // SAFETY: one live pageable owned by this device (a committed resource
    // or explicit heap at the call sites), and one matching priority entry.
    unsafe { device.SetResidencyPriority(1, &raw const pageable, &raw const raw) }
}

fn memory_status() -> Option<MEMORYSTATUSEX> {
    // SAFETY: the API initializes the fields of a correctly sized structure.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is initialized with its exact size and writable for the call.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
}

/// The PC's free physical memory and the commit left, in bytes.
pub(crate) fn free_and_commit_left() -> Option<(u64, u64)> {
    memory_status().map(|s| (s.ullAvailPhys, s.ullAvailPageFile))
}

pub(crate) fn total_physical_ram() -> Option<u64> {
    memory_status().map(|status| status.ullTotalPhys)
}

// The texture sweep may run for seconds inside a single submitted frame.
static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

fn sample_commit(now: u64) -> u64 {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(status.ullAvailPageFile, Ordering::Relaxed);
    }
    AVAILABLE_COMMIT.load(Ordering::Relaxed)
}

fn has_upload_reserve(commit: u64, bake: bool) -> bool {
    // Keep a protective floor against Rust/game OOM aborts without starving
    // bindless world textures or one-shot ped decoration bakes when steady-state
    // commit headroom sits in the 1-4 GiB range on 32 GiB hosts.
    commit >= if bake { 256 * MIB } else { 512 * MIB }
}

fn has_growth_reserve(commit: u64, bake: bool) -> bool {
    // Growing a fresh 64 MiB upload block for speculative bindless prefetch
    // requires more headroom than reusing slices already committed inside the
    // staging pool.
    commit >= if bake { 256 * MIB } else { 1024 * MIB }
}

/// Leave commit for game allocations and submissions already in flight while
/// still letting bindless textures and one-shot material bakes upload.
pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_upload_reserve(sample_commit(now), bake)
}

/// Whether the staging allocator may commit a brand-new OS upload buffer
/// (reusing existing free ranges in already-committed pool blocks stays open
/// whenever `admit_texture_pass` is true).
pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_growth_reserve(sample_commit(now), bake)
}

/// Budgets of the card's own memory under this are those of cards of 8 and
/// 10 GB (an 8 GB card gets some 7,000-7,300 MB, a 12 GB card 10,700-11,200).
const SMALL_CARD: u64 = 10 * GIB;

/// Whether the card's memory budget `budget` (bytes, as
/// `crate::host::Host::video_memory` says it, so `VICTORY_CARD_BUDGET_MB`
/// counts) is a small card's, whose reserves are shares of the budget
/// rather than the fixed sizes measured on cards of 12 GB and more
/// (`crate::resource::targets_room_kept`). On by default; it changes
/// nothing at 10 GiB of budget and more. `VICTORY_SMALL_CARD=0`: never, the
/// fixed sizes everywhere, as before.
pub(crate) fn small_card(budget: u64) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    small_card_for(budget, *ON.get_or_init(|| std::env::var_os("VICTORY_SMALL_CARD").is_none_or(|v| v != "0")))
}

fn small_card_for(budget: u64, on: bool) -> bool {
    on && budget > 0 && budget < SMALL_CARD
}

pub(crate) fn limited_host_ram() -> bool {
    static LIMITED: OnceLock<bool> = OnceLock::new();
    *LIMITED.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys <= 32 * GIB))
}

/// Whether the PC has 16 GB of physical RAM or less (`<= 17 GiB`), where
/// large optional pools (`VICTORY_BUFFER_POOL`, `VICTORY_SPARE_CHUNKS_WIDE`,
/// `VICTORY_IDLE_LISTS_WIDE`) are scaled down automatically to prevent paging.
/// `VICTORY_SMALL_RAM=1` forces it on; `VICTORY_SMALL_RAM=0` forces it off.
pub(crate) fn small_host_ram() -> bool {
    static SMALL: OnceLock<bool> = OnceLock::new();
    *SMALL.get_or_init(|| match std::env::var_os("VICTORY_SMALL_RAM") {
        Some(v) if v == "1" => true,
        Some(v) if v == "0" => false,
        _ => memory_status().is_some_and(|s| s.ullTotalPhys <= 17 * GIB),
    })
}

fn next_pressure(was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < 5 * GIB || commit < 6 * GIB
    } else {
        physical <= 3 * GIB || commit <= 4 * GIB
    }
}

/// Called by the once-per-second submission sweep. A failed sample keeps the last good state.
pub(crate) fn refresh() {
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, status.ullAvailPageFile);
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    let was = pressured();
    // (`VICTORY_FORCE_PRESSURE=1`, ab builds: a run with the pressure's doings on a PC without it.)
    let forced = cfg!(feature = "ab") && crate::asked_for!("VICTORY_FORCE_PRESSURE");
    let pressure = next_pressure(was, physical, commit) || forced;
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            // Info: the layer answers it itself (the prefetch and the idle
            // storage are limited until it clears), and the cause is the PC's
            // other work; a stall it brings is the freeze report's to warn.
            tracing::info!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                id = "E-RESIDENCY-HOST-PRESSURE",
                "host memory pressure: limiting texture prefetch and idle upload storage"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

/// True when OS commit headroom is critically low (< 1.5 GiB) or an allocation
/// just failed with `E_OUTOFMEMORY`, requiring emergency throttling.
pub(crate) fn critical_commit() -> bool {
    let now = crate::host::coarse_ms();
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || sample_commit(now) < 1536 * MIB
}

/// A soft per-frame admission limit. A single texture can cross it. The
/// queue retains unserved slots so they can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    if critical {
        bytes.min(16 << 20)
    } else if pressure || (limited && staging >= GIB) {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_is_opt_in_and_render_targets_outrank_uavs() {
        use std::ffi::OsStr;
        assert!(!priority_requested(None));
        for value in ["", "0", "false", "off", "true"] {
            assert!(!priority_requested(Some(OsStr::new(value))));
        }
        assert!(priority_requested(Some(OsStr::new("1"))));
        for flags in 0..8 {
            let expected = if flags & 3 != 0 {
                Some(Priority::Critical)
            } else if flags & 4 != 0 {
                Some(Priority::Elevated)
            } else {
                None
            };
            assert_eq!(for_texture_flags(flags), expected);
            assert_eq!(for_texture_flags(flags | 8), expected);
        }
        assert!(Priority::Elevated.raw().0 as u32 > D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32);
        assert!((Priority::Elevated.raw().0 as u32) < Priority::Critical.raw().0 as u32);
        assert_eq!(Priority::Critical.raw(), D3D12_RESIDENCY_PRIORITY_HIGH);
        assert!((Priority::Low.raw().0 as u32) < D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32);
    }

    #[test]
    fn physical_buffer_pool_priorities_preserve_unknown_classes() {
        let mut properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        assert_eq!(for_buffer_heap_properties(&properties), Some(Priority::Critical));
        properties.Type = D3D12_HEAP_TYPE_GPU_UPLOAD;
        assert_eq!(for_buffer_heap_properties(&properties), Some(Priority::Elevated));
        properties.Type = D3D12_HEAP_TYPE_CUSTOM;
        properties.MemoryPoolPreference = D3D12_MEMORY_POOL_L0;
        assert_eq!(for_buffer_heap_properties(&properties), Some(Priority::Low));
        properties.MemoryPoolPreference = D3D12_MEMORY_POOL_L1;
        assert_eq!(for_buffer_heap_properties(&properties), None);
        properties.Type = D3D12_HEAP_TYPE_UPLOAD;
        assert_eq!(for_buffer_heap_properties(&properties), None);
    }

    #[test]
    fn hardware_priority_accepts_real_heap_and_committed_resource() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1};
        let Some(adapter) = crate::host::test_adapter() else { return };
        let Ok(dxgi) = adapter.cast::<IDXGIAdapter1>() else { return };
        // SAFETY: plain DXGI queries and creation of test-owned allocations.
        unsafe {
            let Ok(desc) = dxgi.GetDesc1() else { return };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                return;
            }
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                return;
            }
            let device = device.unwrap();
            if device.cast::<ID3D12Device1>().is_err() {
                return;
            }
            let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let heap_desc = D3D12_HEAP_DESC {
                SizeInBytes: 64 << 10,
                Properties: properties,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            device.CreateHeap(&heap_desc, &mut heap).unwrap();
            let heap = heap.unwrap();
            let resource_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 64 << 10,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut resource: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&properties, D3D12_HEAP_FLAG_NONE, &resource_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource).unwrap();
            let resource = resource.unwrap();
            // Exercise the same API path as the enabled production switch,
            // without changing process-global environment or OnceLock state.
            apply_priority(&device, &heap, Priority::Critical).unwrap();
            apply_priority(&device, &resource, Priority::Elevated).unwrap();
            apply_priority(&device, &heap, Priority::Low).unwrap();
            eprintln!("WDDM residency priority API accepted all three hints on physical hardware allocations");
        }
    }

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(commit, true), bake);
            assert_eq!(has_upload_reserve(commit, false), lookahead);
            assert_eq!(has_growth_reserve(commit, false), growth);
        }
    }

    #[test]
    fn small_cards_are_those_of_8_and_10_gb() {
        // An 8 GB card's budget, a 12 GB card's (RTX 4070 SUPER: 10,952 to
        // 11,229 MB), and none known.
        assert!(small_card_for(7000 * MIB, true));
        assert!(small_card_for(9 * GIB, true));
        assert!(!small_card_for(10952 * MIB, true));
        assert!(!small_card_for(11229 * MIB, true));
        assert!(!small_card_for(0, true));
        assert!(!small_card_for(7000 * MIB, false));
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        assert!(next_pressure(false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(false, 4 * GIB, 5 * GIB));
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB - 1), 512 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 2 * GIB), 512 << 20);
        assert_eq!(prefetch_limit(0, true, true, false, 0), 0);
        assert_eq!(prefetch_limit(8 << 20, true, true, false, 0), 8 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, false, 0), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0), 16 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, false, 0), 192 << 20);
    }
}
