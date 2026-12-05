use super::{Pool, upload_class};

/// Each child has fresh switch caches and no device; changing this process's environment would
/// race the device tests. Run in both builds to keep full tracing restricted to diagnostics.
#[test]
fn dred_light_is_explicit_in_each_build() {
    const CASE: &str = "VICTORY_DRED_TEST_CASE";
    if let Ok(case) = std::env::var(CASE) {
        let diagnostics = cfg!(feature = "diagnostics");
        let expected = match case.as_str() {
            "unset" => (false, false, false, true),
            "0" => (false, false, false, false),
            "light" => (false, true, false, true),
            "faults" => (false, false, diagnostics, true),
            "1" | "LIGHT" => (diagnostics, false, false, true),
            _ => panic!("unknown DRED test case {case}"),
        };
        assert_eq!(
            (super::dred_on(), super::dred_light(), super::dred_faults(), super::dred_page_faults()),
            expected,
            "DRED={case} with diagnostics={diagnostics}",
        );
        assert_eq!(super::dred_any(), expected.0 || expected.1 || expected.2);
        return;
    }
    for case in ["unset", "0", "light", "faults", "1", "LIGHT"] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "host::tests::dred_light_is_explicit_in_each_build", "--nocapture"]);
        child.env(CASE, case).env_remove("VICTORY_D3D12_DRED");
        if case != "unset" {
            child.env("VICTORY_D3D12_DRED", case);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "DRED={case}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Four classes to an octave, 64 KiB the least, 16 MiB the most, and
/// never more than a fifth over the ask.
#[test]
fn upload_classes_are_quarter_octaves() {
    assert_eq!(upload_class(0), Some(64 << 10));
    assert_eq!(upload_class(1), Some(64 << 10));
    assert_eq!(upload_class(64 << 10), Some(64 << 10));
    assert_eq!(upload_class((64 << 10) + 1), Some(80 << 10));
    assert_eq!(upload_class(100 << 10), Some(112 << 10));
    assert_eq!(upload_class(128 << 10), Some(128 << 10));
    assert_eq!(upload_class(5 << 20), Some(5 << 20));
    assert_eq!(upload_class((5 << 20) + 1), Some(6 << 20));
    assert_eq!(upload_class(16 << 20), Some(16 << 20));
    assert_eq!(upload_class((16 << 20) + 1), None);
    let mut last = 0;
    for size in (1..=(16u64 << 20)).step_by(4099) {
        let class = upload_class(size).unwrap();
        assert!(class >= size && class >= last);
        assert!(class <= (size * 5).div_ceil(4).max(64 << 10), "{size} -> {class}");
        assert_eq!(upload_class(class), Some(class), "a class is its own class");
        last = class;
    }
}

/// Takes pop the last given of their kind and class; a give past the
/// limit drops the oldest of any bucket; what is too big comes back.
#[test]
fn the_pool_takes_gives_and_evicts() {
    let mut pool = Pool::new();
    assert!(pool.give(false, 10, 'a', 100).is_empty());
    assert!(pool.give(false, 10, 'b', 100).is_empty());
    assert!(pool.give(true, 10, 's', 100).is_empty());
    assert_eq!(pool.bytes, 30);
    assert_eq!(pool.take(true, 20), None);
    assert_eq!(pool.take(false, 10), Some('b'));
    assert_eq!(pool.take(true, 10), Some('s'));
    assert_eq!(pool.take(true, 10), None);
    assert_eq!(pool.bytes, 10);
    assert_eq!(pool.give(false, 200, 'z', 100), vec!['z']);
    // 'a' is the oldest; 'c' (20) and 'd' (20) fit beside it up to 100.
    assert!(pool.give(false, 20, 'c', 100).is_empty());
    assert!(pool.give(true, 40, 'd', 100).is_empty());
    assert_eq!(pool.bytes, 70);
    // 40 more passes 100: the oldest ('a') goes, and then it fits.
    assert_eq!(pool.give(false, 40, 'e', 100), vec!['a']);
    assert_eq!(pool.bytes, 100);
    assert_eq!(pool.take(false, 10), None);
    // 20 more: 'c', the oldest now, goes.
    assert_eq!(pool.give(true, 20, 'f', 100), vec!['c']);
    let mut rest = pool.drain();
    rest.sort();
    assert_eq!(rest, vec!['d', 'e', 'f']);
    assert_eq!(pool.bytes, 0);
}

/// The classes read-back asks fall in (`VICTORY_READBACK_POOL`),
/// constructed sizes: a one-row copy at the 256-byte pitch (the 80- and
/// 16-byte rows of the exposure metering), the whole mip chain of a
/// 256x256 R32F texture, and one past the largest class.
#[test]
fn read_back_asks_fall_in_upload_classes() {
    assert_eq!(upload_class(256), Some(64 << 10));
    // 256x256 R32F with 9 levels, rows at 256-byte pitches and each
    // level placed at a 512-byte offset, as the copyable footprints are.
    let chain = (0..9u32).fold(0u64, |at, mip| {
        let side = 256u64 >> mip;
        at.next_multiple_of(512) + (side * 4).next_multiple_of(256) * side
    });
    assert_eq!(chain, 360_192);
    assert_eq!(upload_class(chain), Some(384 << 10));
    assert_eq!(upload_class((16 << 20) + 1), None);
}

/// Only a buffer made in a class and named by nothing else is kept.
#[test]
fn only_a_class_buffer_held_once_is_kept() {
    assert_eq!(super::keep_read_back(64 << 10, 1), Some(64 << 10));
    assert_eq!(super::keep_read_back(384 << 10, 1), Some(384 << 10));
    // the exact size of an unpooled ask
    assert_eq!(super::keep_read_back(256, 1), None);
    assert_eq!(super::keep_read_back(349_440, 1), None);
    // past the largest class
    assert_eq!(super::keep_read_back((16 << 20) + (4 << 20), 1), None);
    // still named by a list or a descriptor
    assert_eq!(super::keep_read_back(64 << 10, 2), None);
}

/// Under the read-back limit, 600 gives of 64 KiB keep at most 32 MiB,
/// drop the oldest first, and a take returns the last one given.
#[test]
fn the_read_back_pool_is_bounded() {
    let most = super::SPARE_READBACKS_MOST;
    let class = 64u64 << 10;
    let mut pool: Pool<u32> = Pool::new();
    let mut dropped = Vec::new();
    for i in 0..600u32 {
        dropped.extend(pool.give(false, class, i, most));
        assert!(pool.bytes <= most);
    }
    let kept = (most / class) as u32;
    assert_eq!(pool.bytes, most);
    assert_eq!(dropped, (0..600 - kept).collect::<Vec<_>>());
    assert_eq!(pool.take(false, class), Some(599));
    assert_eq!(pool.take(false, 384 << 10), None);
    assert_eq!(pool.bytes, most - class);
}

/// A host read of title memory stops a submission when flights' shaders
/// may write a byte of it, and only then (constructed ranges, the
/// switch's own answer is not asked here).
#[test]
fn a_host_read_waits_only_for_flights_writing_its_bytes() {
    let written = [(0x1000usize, 0x2000usize), (0x5000, 0x5100)];
    let stops = |from: usize, to: usize| super::read_stops(&written, super::ReadOf::Host(from, to), false);
    assert_eq!(stops(0x1800, 0x1900), Some(super::WHY_READ));
    assert_eq!(stops(0x0f00, 0x1001), Some(super::WHY_READ));
    assert_eq!(stops(0x50ff, 0x6000), Some(super::WHY_READ));
    // next to a written range, before, between and after
    assert_eq!(stops(0x0f00, 0x1000), None);
    assert_eq!(stops(0x2000, 0x5000), None);
    assert_eq!(stops(0x5100, 0x6000), None);
    // an empty range reads nothing
    assert_eq!(stops(0x1800, 0x1800), None);
    // nothing written: nothing to wait for
    assert_eq!(super::read_stops(&[], super::ReadOf::Host(0x1000, 0x2000), false), None);
}

/// A list of ours is found by its name, with the debug layer's note or not.
#[cfg(feature = "diagnostics")]
#[test]
fn a_list_is_found_by_the_number_in_its_name() {
    assert_eq!(super::list_number("victory host list 7"), Some(7));
    assert_eq!(super::list_number("victory host list 158 (debug layer indirect)"), Some(158));
    assert_eq!(super::list_number("victory host list 7x"), None);
    assert_eq!(super::list_number("victory host list 7 x"), None);
    assert_eq!(super::list_number("another list 7"), None);
    assert_eq!(super::list_number(""), None);
}

/// What is there of a range some of whose pages are not: those bytes,
/// counted, and zeros for the rest, whatever the buffer held.
#[test]
fn what_is_there_is_read_and_the_rest_is_zeros() {
    use windows_sys::Win32::System::Memory::*;
    const SIZE: usize = 0x8_0000;
    // SAFETY: a reservation of ours; only committed pages are written.
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!at.is_null());
        // 0-0x1_1000 and 0x3_0000-0x4_0000 are there.
        for (from, len) in [(0, 0x1_1000), (0x3_0000, 0x1_0000)] {
            assert!(!VirtualAlloc(at.add(from).cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null());
            at.add(from).write_bytes(0x5a, len);
        }
        // From an address inside a page, as textures are packed.
        let mut out = vec![0x77u8; SIZE - 0x300];
        assert_eq!(super::read_there(at.add(0x300), &mut out), 0x1_1000 - 0x300 + 0x1_0000);
        for (i, &b) in out.iter().enumerate() {
            let from = i + 0x300;
            let there = from < 0x1_1000 || (0x3_0000..0x4_0000).contains(&from);
            assert_eq!(b, if there { 0x5a } else { 0 }, "byte {from:#x}");
        }
        // All there: one read.
        let mut out = vec![0x77u8; 0x1_0000];
        assert_eq!(super::read_there(at.add(0x1000), &mut out), 0x1_0000);
        assert!(out.iter().all(|&b| b == 0x5a));
        // Nothing there.
        let mut out = vec![0x77u8; 0x1_0000];
        assert_eq!(super::read_there(at.add(0x5_0000), &mut out), 0);
        assert!(out.iter().all(|&b| b == 0));
        assert_ne!(VirtualFree(at.cast(), 0, MEM_RELEASE), 0);
    }
}

/// Views the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`) are
/// placeholders to the host: their bytes are read from their pages,
/// beside memory read as before and memory that is not there (zeros),
/// and they count as committed.
#[test]
fn views_in_the_books_alone_are_read_from_their_pages() {
    use crate::watch::test_books::{IN_BOOKS, books};
    use windows_sys::Win32::System::Memory::*;
    const K: usize = 64 << 10;
    books();
    let (pages, more) = (vec![0x22u8; K], vec![0x33u8; K]);
    // SAFETY: a reservation of ours, of which the first block is
    // committed and written; the second and the fourth are views in the
    // books, the third is not there.
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), 4 * K, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!at.is_null());
        assert!(!VirtualAlloc(at.cast(), K, MEM_COMMIT, PAGE_READWRITE).is_null());
        at.write_bytes(0x11, K);
        let views = [(at as usize + K, K, pages.as_ptr() as usize), (at as usize + 3 * K, K, more.as_ptr() as usize)];
        IN_BOOKS.lock().unwrap().extend(views);
        let expected = |from: usize| match from / K {
            0 => 0x11,
            1 => 0x22,
            3 => 0x33,
            _ => 0,
        };
        // All there, from inside a page into the view in the books.
        let mut out = vec![0xeeu8; 2 * K - 0x300];
        assert!(super::read_into(at.add(0x300), &mut out));
        assert!(out.iter().enumerate().all(|(i, &b)| b == expected(i + 0x300)));
        // Over the block that is not there: no whole read; the copy has
        // zeros there and the bytes around it, the views' from the pages.
        let mut out = vec![0xeeu8; 4 * K];
        assert!(!super::read_into(at, &mut out));
        let mut out = vec![0xeeu8; 4 * K - 54];
        super::copy_mapped(out.as_mut_ptr(), at.add(27), 4 * K - 54, false);
        for (i, &b) in out.iter().enumerate() {
            assert_eq!(b, expected(i + 27), "byte {:#x}", i + 27);
        }
        let mut out = vec![0xeeu8; 4 * K];
        assert_eq!(super::read_there(at, &mut out), 3 * K);
        assert!(out.iter().enumerate().all(|(i, &b)| b == expected(i)));
        // Committed, as far as the title goes; the hole is not.
        assert!(crate::texture::committed(at, 2 * K));
        assert!(crate::texture::committed(at.add(K + 5), K - 5));
        assert!(!crate::texture::committed(at, 3 * K));
        assert!(crate::texture::committed(at.add(3 * K), K));
        IN_BOOKS.lock().unwrap().retain(|view| !views.contains(view));
        assert_ne!(VirtualFree(at.cast(), 0, MEM_RELEASE), 0);
    }
}

/// Zeros for a title destination that went meanwhile are no fault.
#[test]
fn zeros_where_nothing_is_are_lost() {
    use windows_sys::Win32::System::Memory::*;
    // SAFETY: a reservation of ours, its first page committed.
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE).is_null());
        at.write_bytes(7, 4096);
        super::zero(at, 4096);
        assert!(std::slice::from_raw_parts(at, 4096).iter().all(|&b| b == 0));
        super::zero(at.add(4096), 4096);
        VirtualFree(at.cast(), 0, MEM_RELEASE);
    }
}

#[test]
fn sparse_copies_preserve_islands_and_observe_remaps() {
    use windows_sys::Win32::System::Memory::*;
    const N: usize = 5 << 16;
    // SAFETY: we reserve a private region, commit selected pages inside it,
    // and only directly access the pages while they are writable.
    unsafe {
        let base = VirtualAlloc(std::ptr::null(), N, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!base.is_null());
        let mut expected = vec![0; N];
        for (offset, value) in [(0, 9), (2 << 16, 37), (N - 4096, 85)] {
            let at = base.add(offset);
            assert_eq!(VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE), at.cast());
            at.write_bytes(value, 4096);
            expected[offset..offset + 4096].fill(value);
        }
        for remap in [false, true] {
            if remap {
                let mut old = 0;
                assert_ne!(VirtualProtect(base.cast(), 4096, PAGE_NOACCESS, &mut old), 0);
                expected[..4096].fill(0);
                let at = base.add(1 << 16);
                assert_eq!(VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE), at.cast());
                at.write_bytes(0xc7, 4096);
                expected[1 << 16..(1 << 16) + 4096].fill(0xc7);
            }
            let mut out = vec![0xee; N];
            super::copy_mapped(out.as_mut_ptr().add(27), base.add(27), N - 54, false);
            assert_eq!(out[27..N - 27], expected[27..N - 27]);
            assert!(out[..27].iter().chain(&out[N - 27..]).all(|&v| v == 0xee));
        }
        assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
    }
}

use super::*;

#[test]
fn warp_adapter_accepts_only_software() {
    // This probes DXGI without creating a D3D12 device or running a title.
    // SAFETY: plain DXGI adapter queries.
    let raw = unsafe {
        let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
        else {
            return;
        };
        factory.EnumWarpAdapter::<IDXGIAdapter>()
    };
    let Ok(raw) = raw else { return };
    // SAFETY: EnumWarpAdapter returns a DXGI adapter, which implements
    // IDXGIAdapter1; `raw` owns that interface.
    let desc = unsafe { raw.cast::<IDXGIAdapter1>().unwrap().GetDesc1().unwrap() };
    eprintln!(
        "EnumWarpAdapter: vendor={:#x}, flags={:#x}",
        desc.VendorId, desc.Flags
    );
    assert_eq!(
        warp_adapter().is_ok(),
        desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
    );
}
