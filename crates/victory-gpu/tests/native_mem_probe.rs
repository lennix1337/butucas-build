//! Probe for the native-memory design (phase 1): what the CPU pays to write the
//! title's patterns into CPU-visible card memory (a `GPU_UPLOAD` heap), and
//! what to read from it, against cached PC memory and write-combined PC memory.
//!
//! Run by hand, outside the title, on the real adapter:
//! `cargo test -p victory-gpu --profile quick --test native_mem_probe -- --ignored --nocapture`
//!
//! It allocates a 1 GiB `GPU_UPLOAD` heap inside a hole below 2^40 (the address
//! space is closed around the call, as `wc_in_vram_probe` does) and a few hundred
//! MiB of the other two kinds, and leaves the card alone otherwise. Each pattern
//! is timed five times; the median is printed.
#![cfg(windows)]
#![allow(clippy::too_many_lines, clippy::cast_precision_loss, clippy::undocumented_unsafe_blocks)]

use std::arch::x86_64::*;
use std::hint::black_box;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;
use windows_sys::Win32::System::Memory as mem;
use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

const TIB: usize = 1 << 40;
const GIB: usize = 1 << 30;
const MIB: usize = 1 << 20;
const GRAIN: usize = 64 << 10;
/// The title's constant chunk (128 KiB in the street save).
const CHUNK: usize = 128 << 10;
/// R2's size in the street save: 216 chunks.
const R2: usize = 216 * CHUNK;

#[derive(Default)]
struct Reserved {
    bases: Vec<usize>,
    bytes: usize,
}

impl Reserved {
    fn run(&mut self, base: usize, size: usize) {
        if size < GRAIN {
            return;
        }
        // SAFETY: reserves address space only, at an address we ask for.
        let got = unsafe { mem::VirtualAlloc(base as *const _, size, mem::MEM_RESERVE, mem::PAGE_NOACCESS) };
        if !got.is_null() {
            self.bases.push(got as usize);
            self.bytes += size;
        } else if size > GRAIN {
            let half = (size / 2) / GRAIN * GRAIN;
            self.run(base, half);
            self.run(base + half, size - half);
        }
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        for &b in &self.bases {
            // SAFETY: each base is a reservation of ours, released whole.
            unsafe { mem::VirtualFree(b as *mut _, 0, mem::MEM_RELEASE) };
        }
    }
}

fn free_regions(lo: usize, hi: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = lo;
    while at < hi {
        // SAFETY: a query of the address space; `info` is written.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { mem::VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        let end = (base + info.RegionSize).min(hi);
        if info.State == mem::MEM_FREE {
            let b = base.max(at).div_ceil(GRAIN) * GRAIN;
            let e = end / GRAIN * GRAIN;
            if e > b {
                out.push((b, e - b));
            }
        }
        if end <= at {
            break;
        }
        at = end;
    }
    out
}

fn device() -> Option<(IDXGIAdapter1, ID3D12Device)> {
    // SAFETY: plain DXGI enumeration and device creation on the first hardware adapter.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            return None;
        }
        let name = String::from_utf16_lossy(&desc.Description);
        eprintln!("adapter: {} (dedicated video memory {} MiB)", name.trim_end_matches('\0'), desc.DedicatedVideoMemory / MIB);
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
        Some((adapter, device?))
    }
}

fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

/// A GPU_UPLOAD heap of `size`, a placed buffer over all of it, mapped.
fn mapped_heap(device: &ID3D12Device, size: u64) -> Result<((ID3D12Heap, ID3D12Resource), usize), String> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation and mapping of a heap's buffer.
    unsafe {
        device.CreateHeap(&desc, &mut heap).map_err(|e| format!("heap: {e}"))?;
        let heap = heap.ok_or("no heap")?;
        let mut buffer: Option<ID3D12Resource> = None;
        device
            .CreatePlacedResource(&heap, 0, &buffer_desc(size), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
            .map_err(|e| format!("placed: {e}"))?;
        let b = buffer.ok_or("no buffer")?;
        let mut data = std::ptr::null_mut();
        b.Map(0, None, Some(&mut data)).map_err(|e| format!("map: {e}"))?;
        Ok(((heap, b), data as usize))
    }
}

/// A committed buffer in an UPLOAD heap (write-combined PC memory), mapped.
fn mapped_upload(device: &ID3D12Device, size: u64) -> Result<(ID3D12Resource, usize), String> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation and mapping.
    unsafe {
        device
            .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &buffer_desc(size), D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
            .map_err(|e| format!("create: {e}"))?;
        let b = buffer.ok_or("no buffer")?;
        let mut data = std::ptr::null_mut();
        b.Map(0, None, Some(&mut data)).map_err(|e| format!("map: {e}"))?;
        Ok((b, data as usize))
    }
}

#[derive(Clone, Copy)]
struct Mem {
    name: &'static str,
    base: usize,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// Five timed runs of `f`, the median in seconds.
fn timed(mut f: impl FnMut()) -> f64 {
    f();
    let v = (0..5)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64()
        })
        .collect();
    median(v)
}

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// The title's bump: chunks of 128 KiB written top-down with records of `rec`
/// bytes, `total` bytes in all, by the CRT's memcpy.
fn bump_memcpy(m: Mem, rec: usize, total: usize, src: &[u8]) {
    let chunks = total / CHUNK;
    for c in 0..chunks {
        let base = m.base + (c % (R2 / CHUNK)) * CHUNK;
        let mut off = CHUNK;
        while off >= rec {
            off -= rec;
            // SAFETY: inside the mapped region (R2 bytes at most); `src` holds `rec` bytes.
            unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), (base + off) as *mut u8, rec) };
        }
    }
}

/// The same with explicit 32-byte stores (the title's 0x80-byte copy is four of them).
#[target_feature(enable = "avx")]
unsafe fn bump_ymm(m: Mem, rec: usize, total: usize, src: &[u8]) {
    let chunks = total / CHUNK;
    for c in 0..chunks {
        let base = m.base + (c % (R2 / CHUNK)) * CHUNK;
        let mut off = CHUNK;
        while off >= rec {
            off -= rec;
            let mut i = 0;
            while i < rec {
                // SAFETY: inside the mapped region; `src` holds `rec` bytes.
                unsafe {
                    let v = _mm256_loadu_si256(src.as_ptr().add(i).cast());
                    _mm256_storeu_si256((base + off + i) as *mut __m256i, v);
                }
                i += 32;
            }
        }
    }
}

fn zero() -> __m128i {
    // SAFETY: SSE2 is part of x86_64.
    unsafe { _mm_setzero_si128() }
}

fn xor(a: __m128i, b: __m128i) -> __m128i {
    // SAFETY: SSE2 is part of x86_64.
    unsafe { _mm_xor_si128(a, b) }
}

fn gbs(bytes: usize, s: f64) -> f64 {
    bytes as f64 / s / 1e9
}

fn patterns(m: Mem, src: &[u8]) {
    eprintln!("--- {} (base {:#x}) ---", m.name, m.base);
    // Touch the whole area once (cached memory commits on the first write).
    // SAFETY: R2 bytes of the region are mapped and writable.
    unsafe { std::ptr::write_bytes(m.base as *mut u8, 0, R2) };

    // P1: the bump with the CRT's copy.
    for rec in [16usize, 32, 64, 128, 256, 480] {
        let total = 24 * MIB;
        let s = timed(|| bump_memcpy(m, rec, total, src));
        let n = (total / CHUNK) * (CHUNK / rec);
        eprintln!("P1 bump memcpy rec {rec:>3} B: {:>7.2} GB/s, {:>7.1} ns a record", gbs(total, s), s * 1e9 / n as f64);
    }
    // P1b: the same with ymm stores for the sizes that are a multiple of 32.
    for rec in [32usize, 128, 256, 480] {
        if rec % 32 != 0 {
            continue;
        }
        let total = 24 * MIB;
        // SAFETY: AVX is checked by the caller.
        let s = timed(|| unsafe { bump_ymm(m, rec, total, src) });
        let n = (total / CHUNK) * (CHUNK / rec);
        eprintln!("P1b bump ymm   rec {rec:>3} B: {:>7.2} GB/s, {:>7.1} ns a record", gbs(total, s), s * 1e9 / n as f64);
    }
    // P1c: records of a size that is not a multiple of 16 (an allocation of 0x18 bytes, nodes).
    {
        let total = 8 * MIB;
        let rec = 24;
        let s = timed(|| bump_memcpy(m, rec, total, src));
        let n = (total / CHUNK) * (CHUNK / rec);
        eprintln!("P1c bump memcpy rec  24 B: {:>7.2} GB/s, {:>7.1} ns a record", gbs(total, s), s * 1e9 / n as f64);
    }
    // P2: descriptor records, 32 bytes, as two 16-byte stores.
    {
        let n = 62_000;
        let s = timed(|| {
            let mut off = 0usize;
            for _ in 0..n {
                // SAFETY: inside the region; 32-byte records bumped within 2 MB.
                unsafe {
                    let p = (m.base + off) as *mut __m128i;
                    let v = _mm_loadu_si128(src.as_ptr().cast());
                    _mm_storeu_si128(p, v);
                    _mm_storeu_si128(p.add(1), v);
                }
                off = (off + 32) % (2 * MIB);
            }
        });
        eprintln!("P2 descriptor 32 B, 62k records: {:.3} ms ({:.1} ns a record)", s * 1e3, s * 1e9 / n as f64);
    }
    // P3: scattered 8-byte stores.
    {
        let n = 1_000_000;
        let s = timed(|| {
            let mut x = 88172645463325252u64;
            for i in 0..n {
                let off = (xorshift(&mut x) as usize % R2) & !7;
                // SAFETY: inside the region.
                unsafe { ((m.base + off) as *mut u64).write_volatile(i as u64) };
            }
        });
        eprintln!("P3 scattered 8 B stores: {:.1} ns a store", s * 1e9 / n as f64);
    }
    // P4: read-modify-write of a u32, scattered.
    {
        let n = 100_000;
        let s = timed(|| {
            let mut x = 88172645463325252u64;
            for _ in 0..n {
                let off = (xorshift(&mut x) as usize % R2) & !3;
                // SAFETY: inside the region.
                unsafe {
                    let p = (m.base + off) as *mut u32;
                    p.write_volatile(p.read_volatile() | 1);
                }
            }
        });
        eprintln!("P4 RMW u32 scattered: {:.1} ns an op", s * 1e9 / n as f64);
    }
    // P5: reads. A node of 24 bytes (3 loads), a line of 64 bytes (4 SSE loads), a streaming line.
    {
        let n = 100_000;
        let s = timed(|| {
            let mut x = 88172645463325252u64;
            let mut acc = 0u64;
            for _ in 0..n {
                let off = (xorshift(&mut x) as usize % (R2 - 64)) & !63;
                // SAFETY: inside the region.
                unsafe {
                    let p = (m.base + off) as *const u64;
                    acc = acc.wrapping_add(p.read_volatile());
                }
            }
            black_box(acc);
        });
        eprintln!("P5a read 8 B scattered: {:.1} ns", s * 1e9 / n as f64);
        let s = timed(|| {
            let mut x = 88172645463325252u64;
            let mut acc = 0u64;
            for _ in 0..n {
                let off = (xorshift(&mut x) as usize % (R2 - 64)) & !63;
                // SAFETY: inside the region.
                unsafe {
                    let p = (m.base + off) as *const u64;
                    acc = acc.wrapping_add(p.read_volatile()).wrapping_add(p.add(1).read_volatile()).wrapping_add(p.add(2).read_volatile());
                }
            }
            black_box(acc);
        });
        eprintln!("P5b read 24 B node (3 loads) scattered: {:.1} ns", s * 1e9 / n as f64);
        let s = timed(|| {
            let mut x = 88172645463325252u64;
            let mut acc = zero();
            for _ in 0..n {
                let off = (xorshift(&mut x) as usize % (R2 - 64)) & !63;
                // SAFETY: inside the region.
                unsafe {
                    let p = (m.base + off) as *const __m128i;
                    acc = xor(acc, _mm_loadu_si128(p));
                    acc = xor(acc, _mm_loadu_si128(p.add(1)));
                    acc = xor(acc, _mm_loadu_si128(p.add(2)));
                    acc = xor(acc, _mm_loadu_si128(p.add(3)));
                }
            }
            black_box(acc);
        });
        eprintln!("P5c read 64 B line (4 SSE loads) scattered: {:.1} ns", s * 1e9 / n as f64);
        let s = timed(|| {
            let mut x = 88172645463325252u64;
            let mut acc = zero();
            for _ in 0..n {
                let off = (xorshift(&mut x) as usize % (R2 - 64)) & !63;
                // SAFETY: inside the region; aligned to 64.
                unsafe {
                    let p = (m.base + off) as *const __m128i;
                    acc = xor(acc, _mm_stream_load_si128(p));
                    acc = xor(acc, _mm_stream_load_si128(p.add(1)));
                    acc = xor(acc, _mm_stream_load_si128(p.add(2)));
                    acc = xor(acc, _mm_stream_load_si128(p.add(3)));
                }
            }
            black_box(acc);
        });
        eprintln!("P5d read 64 B line (movntdqa) scattered: {:.1} ns", s * 1e9 / n as f64);
        // Sequential: 8-byte loads over 4 MiB, and movntdqa over 4 MiB.
        let len = 4 * MIB;
        let s = timed(|| {
            let mut acc = 0u64;
            let mut i = 0;
            while i < len {
                // SAFETY: inside the region.
                acc = acc.wrapping_add(unsafe { ((m.base + i) as *const u64).read_volatile() });
                i += 8;
            }
            black_box(acc);
        });
        eprintln!("P5e read sequential 8 B loads: {:.3} GB/s", gbs(len, s));
        let s = timed(|| {
            let mut acc = zero();
            let mut i = 0;
            while i < len {
                // SAFETY: inside the region, aligned to 16.
                acc = xor(acc, unsafe { _mm_stream_load_si128((m.base + i) as *const __m128i) });
                i += 16;
            }
            black_box(acc);
        });
        eprintln!("P5f read sequential movntdqa 16 B: {:.3} GB/s", gbs(len, s));
        let s = timed(|| {
            let mut acc = zero();
            let mut i = 0;
            while i < len {
                // SAFETY: inside the region, aligned to 64.
                unsafe {
                    let p = (m.base + i) as *const __m128i;
                    acc = xor(acc, _mm_stream_load_si128(p));
                    acc = xor(acc, _mm_stream_load_si128(p.add(1)));
                    acc = xor(acc, _mm_stream_load_si128(p.add(2)));
                    acc = xor(acc, _mm_stream_load_si128(p.add(3)));
                }
                i += 64;
            }
            black_box(acc);
        });
        eprintln!("P5g read sequential movntdqa 4 x 16 B: {:.3} GB/s", gbs(len, s));
    }
    // P6: a node of 24 bytes written and read back at once (the allocator's tail node).
    {
        let n = 100_000;
        let s = timed(|| {
            let mut acc = 0u64;
            for i in 0..n {
                let off = (i * 192) % (R2 - 64);
                // SAFETY: inside the region.
                unsafe {
                    let p = (m.base + off) as *mut u64;
                    p.write_volatile(i as u64);
                    p.add(1).write_volatile(1);
                    p.add(2).write_volatile(2);
                    acc = acc.wrapping_add(p.read_volatile()).wrapping_add(p.add(2).read_volatile());
                }
            }
            black_box(acc);
        });
        eprintln!("P6 write 24 B node then read it back: {:.1} ns", s * 1e9 / n as f64);
    }
    // P7: threads, each its own chunks, 160-byte records.
    for t in [1usize, 2, 4, 6] {
        let per = 24 * MIB / t;
        let s = timed(|| {
            std::thread::scope(|sc| {
                for k in 0..t {
                    let m2 = Mem { name: m.name, base: m.base + k * (R2 / t / CHUNK * CHUNK) };
                    sc.spawn(move || bump_memcpy(m2, 160, per.min(R2 / t), src));
                }
            });
        });
        eprintln!("P7 {t} threads, bump 160 B: {:.2} GB/s aggregate", gbs(per.min(R2 / t) * t, s));
    }
}

#[test]
#[ignore = "opens the real adapter and reserves the process's address space; run by hand"]
fn native_memory_costs() {
    let Some((adapter, device)) = device() else {
        eprintln!("no hardware adapter; skipped");
        return;
    };
    // (1) what the driver offers.
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options).cast(), size_of_val(&options) as u32).is_ok() };
    eprintln!("OPTIONS16 queried: {ok}; GPUUploadHeapSupported: {}", options.GPUUploadHeapSupported.as_bool());
    let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
    // SAFETY: writes `arch`.
    let ok = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE1, (&raw mut arch).cast(), size_of_val(&arch) as u32).is_ok() };
    eprintln!("ARCHITECTURE1 queried: {ok}; UMA {}, CacheCoherentUMA {}", arch.UMA.as_bool(), arch.CacheCoherentUMA.as_bool());
    if let Ok(a3) = adapter.cast::<IDXGIAdapter3>() {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: a query; `info` is written.
        if unsafe { a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.is_ok() {
            eprintln!("local budget {} MiB, in use {} MiB", info.Budget as usize / MIB, info.CurrentUsage as usize / MIB);
        }
    }
    if !options.GPUUploadHeapSupported.as_bool() {
        eprintln!("verdict: no GPU upload heap on this device");
        return;
    }
    // (2) how much CPU-visible card memory the driver gives: heaps of 256 MiB up to 3 GiB, nothing reserved.
    {
        let mut held = Vec::new();
        let mut first_fail = None;
        for i in 0..12 {
            match mapped_heap(&device, (256 * MIB) as u64) {
                Ok(h) => held.push(h),
                Err(e) => {
                    first_fail = Some((i, e));
                    break;
                }
            }
        }
        let first = held.first().map(|h| h.1);
        eprintln!("GPU_UPLOAD heaps of 256 MiB made: {} ({} MiB){}; first mapped at {:#x?}", held.len(), held.len() * 256,
            first_fail.map_or(String::new(), |(i, e)| format!(", failed at {i}: {e}")), first);
    }

    // (3) the hole below 2^40.
    let mut sys: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: fills `sys`.
    unsafe { GetSystemInfo(&mut sys) };
    let top = sys.lpMaximumApplicationAddress as usize + 1;
    let mut reserved = Reserved::default();
    for (b, s) in free_regions(TIB, top) {
        reserved.run(b, s);
    }
    let hole_size = 2 * GIB;
    let below = free_regions(GRAIN, TIB);
    let hole_at = below
        .iter()
        .filter_map(|&(b, s)| {
            let a = b.div_ceil(GIB) * GIB;
            (a + hole_size <= b + s).then_some(a)
        })
        .next()
        .expect("a free 2 GiB hole below 1 TiB");
    let mut rooms = 0;
    for (b, s) in below {
        let (mut b, mut e) = (b, b + s);
        if b <= hole_at && hole_at < e {
            reserved.run(b, hole_at - b);
            reserved.run(hole_at + hole_size, e - (hole_at + hole_size));
            continue;
        }
        if rooms < 2 && e - b > 2 * 512 * MIB {
            b += 512 * MIB;
            rooms += 1;
        }
        e = e.max(b);
        reserved.run(b, e - b);
    }
    let vram = mapped_heap(&device, GIB as u64);
    drop(reserved);
    let (vram_keep, vram_ptr) = vram.expect("GPU_UPLOAD heap in the hole");
    eprintln!("GPU_UPLOAD heap of 1 GiB mapped at {vram_ptr:#x}; below 2^40: {}; inside the hole {hole_at:#x}+2GiB: {}", vram_ptr < TIB, vram_ptr >= hole_at && vram_ptr < hole_at + hole_size);

    // (4) the costs.
    let (up, up_ptr) = mapped_upload(&device, (R2 + MIB) as u64).expect("upload buffer");
    // SAFETY: allocates and commits R2 bytes.
    let cached = unsafe { mem::VirtualAlloc(std::ptr::null(), R2 + MIB, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) } as usize;
    assert!(cached != 0);
    let src: Vec<u8> = (0..4096u32).map(|i| (i * 31 + 7) as u8).collect();
    assert!(is_x86_feature_detected!("avx"));
    patterns(Mem { name: "cached PC memory (write-back)", base: cached }, &src);
    patterns(Mem { name: "UPLOAD heap (write-combined PC memory)", base: up_ptr }, &src);
    patterns(Mem { name: "GPU_UPLOAD heap (CPU-visible card memory, below 2^40)", base: vram_ptr }, &src);
    drop((up, vram_keep));
    // SAFETY: the allocation above, released whole.
    unsafe { mem::VirtualFree(cached as *mut _, 0, mem::MEM_RELEASE) };
}

/// Where the driver maps a GPU upload heap of the title's R2 to R4 size when the
/// address space is closed around `CreateHeap` but one hole below 4 GiB (the
/// title's graphics block lives there). Prints the address and the time the
/// closed space cost, and checks the mapping fell on the hole's start.
#[test]
#[ignore = "talks to the real adapter and closes the address space for seconds"]
fn native_r2_hole_below_4gib() {
    const HEAP: usize = 0xAE0_0000;
    const ROOM: usize = 32 * MIB;
    let Some((_adapter, device)) = device() else {
        eprintln!("no hardware adapter");
        return;
    };
    // SAFETY: fills `sys`.
    let top = {
        let mut sys: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        unsafe { GetSystemInfo(&mut sys) };
        sys.lpMaximumApplicationAddress as usize + 1
    };
    let low = free_regions(GRAIN, 4 * GIB);
    let rest = free_regions(4 * GIB, top);
    // The highest free run of the low 4 GiB that holds the heap, on its grain.
    let hole_at = low
        .iter()
        .rev()
        .find_map(|&(b, s)| {
            let end = (b + s) / GRAIN * GRAIN;
            (end >= HEAP && end - HEAP >= b).then_some(end - HEAP)
        })
        .expect("no hole below 4 GiB");
    eprintln!("hole {hole_at:#x}+{HEAP:#x}");
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let mut reserved = Reserved::default();
    let started = Instant::now();
    let mut rooms = 0;
    for (b, s) in rest {
        let (mut from, to) = (b, b + s);
        if rooms < 2 && to - from > 2 * ROOM {
            from += ROOM;
            rooms += 1;
        }
        reserved.run(from, to - from);
    }
    for (b, s) in low {
        let (from, to) = (b, b + s);
        if from <= hole_at && hole_at < to {
            reserved.run(from, hole_at - from);
            reserved.run(hole_at + HEAP, to - (hole_at + HEAP));
        } else {
            reserved.run(from, to - from);
        }
    }
    // SAFETY: plain creation of a heap.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    drop(reserved);
    eprintln!("closed {:.0} ms: {made:?}", started.elapsed().as_secs_f64() * 1e3);
    made.expect("heap");
    let heap = heap.expect("heap");
    let mut whole: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    // SAFETY: one buffer over the heap and its CPU pointer.
    unsafe {
        device
            .CreatePlacedResource(&heap, 0, &buffer_desc(HEAP as u64), D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
            .expect("placed");
        whole.as_ref().unwrap().Map(0, None, Some(&mut data)).expect("map");
    }
    eprintln!("mapped at {:#x} (hole {hole_at:#x})", data as usize);
    assert_eq!(data as usize, hole_at, "the mapping missed the hole");
    drop(heap);
}

/// The split mapping of native R2 v2: one hole below 4 GiB holds, in this order, a GPU_UPLOAD heap for the part of R2 the
/// card reads (`K`), a gap of cached PC memory for what the CPU reads (`Y`, the descriptor tables), and a second
/// GPU_UPLOAD heap for R3 and R4. Each heap is made with the address space closed around its own hole only; the gap is
/// kept closed during both and given up after. Checks that both mappings fall on their holes, that the gap can then be
/// committed as ordinary cached memory, and prints what a scalar read costs in each (the tables are read, so they belong
/// in the gap).
#[test]
#[ignore = "talks to the real adapter and closes the address space for seconds, twice"]
fn native_r2_split_two_holes() {
    let mb = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(or) * MIB;
    let (k, y, h2) = (mb("K_MB", 16), mb("Y_MB", 12), mb("H2_MB", 154));
    let span = k + y + h2;
    const ROOM: usize = 32 * MIB;
    let Some((_adapter, device)) = device() else {
        eprintln!("no hardware adapter");
        return;
    };
    // SAFETY: fills `sys`.
    let top = {
        let mut sys: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        unsafe { GetSystemInfo(&mut sys) };
        sys.lpMaximumApplicationAddress as usize + 1
    };
    let span_at = {
        let low = free_regions(GRAIN, 4 * GIB);
        low.iter()
            .rev()
            .find_map(|&(b, s)| {
                let end = (b + s) / GRAIN * GRAIN;
                (end >= span && end - span >= b).then_some(end - span)
            })
            .expect("no hole below 4 GiB")
    };
    let holes = [(span_at, k), (span_at + k + y, h2)];
    eprintln!("span {span_at:#x}+{span:#x}: heap one {:#x}+{k:#x}, gap {:#x}+{y:#x}, heap two {:#x}+{h2:#x}", holes[0].0, span_at + k, holes[1].0);
    let mut kept: Vec<(ID3D12Heap, ID3D12Resource, usize)> = Vec::new();
    let mut order: Vec<usize> = (0..holes.len()).collect();
    if std::env::var_os("REV").is_some() {
        order.reverse();
    }
    for n in order {
        let (at, size) = holes[n];
        let low = free_regions(GRAIN, 4 * GIB);
        let rest = free_regions(4 * GIB, top);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size as u64,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let mut reserved = Reserved::default();
        let started = Instant::now();
        let mut rooms = 0;
        // Rooms left open above 4 GiB must be smaller than the heap, or the driver may map it there.
        let room = ROOM.min(size / 2 / GRAIN * GRAIN);
        for (b, s) in rest {
            let (mut from, to) = (b, b + s);
            if rooms < 2 && to - from > 2 * room {
                from += room;
                rooms += 1;
            }
            reserved.run(from, to - from);
        }
        for (b, s) in low {
            let (from, to) = (b, b + s);
            if from <= at && at < to {
                reserved.run(from, at - from);
                reserved.run(at + size, to - (at + size));
            } else {
                reserved.run(from, to - from);
            }
        }
        // SAFETY: plain creation of a heap.
        let made = unsafe { device.CreateHeap(&desc, &mut heap) };
        drop(reserved);
        eprintln!("heap {n}: closed {:.0} ms: {made:?}", started.elapsed().as_secs_f64() * 1e3);
        made.expect("heap");
        let heap = heap.expect("heap");
        let mut whole: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: one buffer over the heap and its CPU pointer.
        unsafe {
            device
                .CreatePlacedResource(&heap, 0, &buffer_desc(size as u64), D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
                .expect("placed");
            whole.as_ref().unwrap().Map(0, None, Some(&mut data)).expect("map");
        }
        eprintln!("heap {n}: mapped at {:#x} (hole {at:#x})", data as usize);
        assert_eq!(data as usize, at, "the mapping of heap {n} missed its hole");
        kept.push((heap, whole.unwrap(), data as usize));
        kept.sort_by_key(|k| k.2);
    }
    // The gap between the two mappings is free again: ordinary cached memory.
    let gap = span_at + k;
    // SAFETY: commits address space in the gap, which nothing else owns.
    let got = unsafe { mem::VirtualAlloc(gap as *const _, y, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) };
    assert_eq!(got as usize, gap, "the gap could not be committed as cached memory");
    // Scalar reads in the gap (cached) and in heap one (card memory through the BAR), 100k each, 64 B apart.
    let scan = |base: usize, len: usize| {
        let began = Instant::now();
        let mut sum = 0u64;
        let n = 100_000usize;
        for i in 0..n {
            // SAFETY: inside a mapping of this test.
            sum = sum.wrapping_add(unsafe { ((base + (i * 64) % len) as *const u64).read_volatile() });
        }
        black_box(sum);
        began.elapsed().as_secs_f64() * 1e9 / n as f64
    };
    // SAFETY: zeroes the committed gap and heap one's mapping, both ours.
    unsafe {
        std::ptr::write_bytes(gap as *mut u8, 1, y);
        std::ptr::write_bytes(kept[0].2 as *mut u8, 1, k);
    }
    eprintln!("scalar read: gap (cached) {:.1} ns, heap one (card memory) {:.1} ns", scan(gap, y), scan(kept[0].2, k));
    // SAFETY: the commit above.
    unsafe { mem::VirtualFree(gap as *mut _, 0, mem::MEM_RELEASE) };
    drop(kept);
}
