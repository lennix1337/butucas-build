//! Isolated real-driver ownership probes. No title execution, cache mutation
//! or GPU submission. Keep file views alive beyond COM release to distinguish
//! the driver's private allocation from mapped file pages. The library-only
//! probe uses a separate device; the loaded-PSO probe uses the normal host.
use super::*;
use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_12_0, Dxgi::*};

struct LoadProbe {
    segments: Vec<Segment>,
    expected: Option<String>,
    loaded: bool,
}

thread_local! {
    static LOAD_PROBE: std::cell::RefCell<Option<LoadProbe>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn load_only(
    name: &str,
    load: &impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
) -> Option<windows::core::Result<ID3D12PipelineState>> {
    LOAD_PROBE.with_borrow_mut(|probe| {
        let probe = probe.as_mut()?;
        if probe.expected.as_deref() != Some(name) {
            return Some(Err(windows::core::Error::empty()));
        }
        let wide = HSTRING::from(name);
        for segment in &probe.segments {
            if let Ok(pso) = load(&segment.library, PCWSTR(wide.as_ptr())) {
                probe.loaded = true;
                return Some(Ok(pso));
            }
        }
        Some(Err(windows::core::Error::empty()))
    })
}

/// Keep immutable mappings and their libraries alive across the entire
/// cohort. No global Library, persistence worker, or store is used here.
pub(in crate::pipeline) fn with_loaded_probe<T>(
    paths: &[PathBuf],
    run: impl FnOnce() -> T,
) -> T {
    assert!((1..=16).contains(&paths.len()));
    let device = crate::host::host().expect("hardware host").device.cast::<ID3D12Device1>().unwrap();
    let mut total = 0usize;
    let segments = paths.iter().map(|path| {
        let mapped = Mapped::open_immutable(path).expect("immutable segment");
        total = total.checked_add(mapped.len).unwrap();
        assert!(total <= 2 << 30, "bounded probe mapping");
        // SAFETY: Segment owns the mapped blob after the COM library field.
        let library = unsafe { device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(mapped.bytes()) }.unwrap().cast().unwrap();
        Segment { library, _blob: Blob::Mapped(mapped) }
    }).collect();
    LOAD_PROBE.with_borrow_mut(|slot| {
        assert!(slot.is_none());
        *slot = Some(LoadProbe { segments, expected: None, loaded: false });
    });
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { LOAD_PROBE.with_borrow_mut(|slot| { slot.take(); }); }
    }
    let _reset = Reset;
    run()
}

pub(in crate::pipeline) fn exact_load<T>(name: &str, run: impl FnOnce() -> T) -> (T, bool) {
    LOAD_PROBE.with_borrow_mut(|slot| {
        let probe = slot.as_mut().unwrap();
        probe.expected = Some(name.to_owned());
        probe.loaded = false;
    });
    let value = run();
    let loaded = LOAD_PROBE.with_borrow_mut(|slot| {
        let probe = slot.as_mut().unwrap();
        probe.expected = None;
        probe.loaded
    });
    (value, loaded)
}

fn sample() -> (u64, u64) {
    use windows_sys::Win32::System::{ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX}, Threading::GetCurrentProcess};
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: our process and a correctly sized writable structure.
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), c.cb) }, 0);
    (c.PrivateUsage as u64, c.WorkingSetSize as u64)
}

pub(in crate::pipeline) fn report(label: &str) -> (u64, u64) {
    let (private, ws) = sample();
    println!("library ownership: {label}: private={private} working_set={ws}");
    (private, ws)
}

#[test]
#[ignore = "isolated driver probe; explicit VICTORY_LIBRARY_PROBE_FILES and VICTORY_LIBRARY_PROBE_ADAPTER required"]
fn immutable_library_release_real_driver() {
    let paths = std::env::var_os("VICTORY_LIBRARY_PROBE_FILES").expect("explicit file list");
    let paths: Vec<_> = std::env::split_paths(&paths).collect();
    assert!((1..=4).contains(&paths.len()));
    let asked = std::env::var("VICTORY_LIBRARY_PROBE_ADAPTER").expect("exact adapter name");
    assert!(!asked.is_empty());
    // SAFETY: plain DXGI enumeration and isolated D3D12 device creation.
    let device: ID3D12Device1 = unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let candidates: Vec<_> = (0..64).map_while(|i| factory.EnumAdapters1(i).ok()).filter(|a| {
            a.GetDesc1().is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
                && String::from_utf16_lossy(&d.Description).trim_end_matches('\0') == asked)
        }).collect();
        assert_eq!(candidates.len(), 1, "exactly one hardware adapter required");
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&candidates[0], D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
        device.unwrap().cast().unwrap()
    };
    report("device");
    let mut total = 0usize;
    let maps: Vec<_> = paths.iter().map(|path| {
        let file = Mapped::open_immutable(path).expect("immutable mapped segment");
        assert!(file.len <= 256 << 20);
        total = total.checked_add(file.len).unwrap();
        assert!(total <= 512 << 20);
        file
    }).collect();
    println!("library ownership: {} segments, {total} mapped bytes", maps.len());
    report("mapped");
    let mut prior = None;
    for round in 0..2 {
        let before = report("before creation");
        let began = std::time::Instant::now();
        let libraries: Vec<ID3D12PipelineLibrary> = maps.iter().map(|map| {
            // SAFETY: immutable mapped bytes outlive every COM library.
            unsafe { device.CreatePipelineLibrary(map.bytes()) }.expect("driver accepts exact persisted segment")
        }).collect();
        let create_ms = began.elapsed().as_secs_f64() * 1e3;
        // SAFETY: plain queries on live objects, without stores.
        let sizes: Vec<_> = libraries.iter().map(|l| unsafe { l.GetSerializedSize() }).collect();
        assert!(sizes.iter().all(|&n| n > 0));
        if let Some(prior) = &prior { assert_eq!(&sizes, prior); }
        prior = Some(sizes);
        report("created");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let held = report("created settled");
        let began = std::time::Instant::now();
        drop(libraries);
        let release_ms = began.elapsed().as_secs_f64() * 1e3;
        report("released");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let after = report("released settled, views still live");
        println!("library ownership: round={round} create_ms={create_ms:.2} release_ms={release_ms:.2} private_create_delta={} private_release_delta={}",
            held.0 as i128 - before.0 as i128, held.0 as i128 - after.0 as i128);
    }
    drop(maps);
    report("unmapped");
    println!("library ownership: existing PSO load and execution not tested");
}
