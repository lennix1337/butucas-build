//! What the driver's background compile is, and what
//! `ID3D12Device6::SetBackgroundProcessingMode` does to it: processor time of
//! its threads and the card time of the same dispatches, for pipelines made
//! while it was allowed, disabled, and disabled and then allowed again.
//!
//!     cargo run --profile quick -p victory-gpu --example background_compile_probe
//!
//! `PROBE_PIPELINES` (default 48) heavy compute programs a set, each made
//! different by a number of the run, so no cache of the driver holds them.
//! `PROBE_WAIT` (default 30) seconds to watch the threads after each step.
//! `PROBE_CONFINE=<mask>` also makes a set with the driver's threads held to
//! those logical processors. `PROBE_PLAIN=1`: no mode is ever said; one set is
//! made and watched, to see when the driver begins by itself.
#![allow(clippy::undocumented_unsafe_blocks)]
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, s};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading as th;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

/// The handles of the process's threads whose name holds `part`.
fn threads_named(part: &str) -> Vec<*mut std::ffi::c_void> {
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let own = th::GetCurrentProcessId();
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..std::mem::zeroed() };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == own {
                let thread = th::OpenThread(th::THREAD_QUERY_INFORMATION | th::THREAD_SET_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut name = std::ptr::null_mut();
                    let mut keep = false;
                    if th::GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                        keep = String::from_utf16_lossy(std::slice::from_raw_parts(name, len)).contains(part);
                        windows_sys::Win32::Foundation::LocalFree(name.cast());
                    }
                    if keep {
                        found.push(thread.cast());
                    } else {
                        windows_sys::Win32::Foundation::CloseHandle(thread);
                    }
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        windows_sys::Win32::Foundation::CloseHandle(snapshot);
    }
    found
}

/// Cycles of the driver's background threads so far, and how many there are.
fn background() -> (u64, usize) {
    let threads = threads_named("D3D Background");
    let mut sum = 0;
    for &t in &threads {
        let mut n = 0;
        unsafe {
            QueryThreadCycleTime(t, &mut n);
            windows_sys::Win32::Foundation::CloseHandle(t.cast());
        }
        sum += n;
    }
    (sum, threads.len())
}

fn cycles_per_ms() -> f64 {
    let (began, from) = (Instant::now(), unsafe { std::arch::x86_64::_rdtsc() });
    std::thread::sleep(Duration::from_millis(200));
    (unsafe { std::arch::x86_64::_rdtsc() } - from) as f64 / (began.elapsed().as_secs_f64() * 1000.0)
}

/// A program that costs the quick compiler's code something: values the same
/// in every turn, branches on them, and many reads of one buffer.
fn source(salt: u64, k: u32) -> String {
    format!(
        "#define RS \"UAV(u0), RootConstants(num32BitConstants=4, b0)\"\n\
         RWByteAddressBuffer o : register(u0);\n\
         cbuffer c : register(b0) {{ uint4 p; }};\n\
         [RootSignature(RS)] [numthreads(64, 1, 1)]\n\
         void main(uint3 id : SV_DispatchThreadID) {{\n\
           float4 a = float4(id.x, {salt_lo}u, {k}u, p.x) * 1e-3;\n\
           float4 s = 0;\n\
           [loop] for (uint i = 0; i < 48 + p.y; i++) {{\n\
             uint4 w = o.Load4((id.x * 16 + i * 64) & 0xfff0);\n\
             float4 v = asfloat((w & 0x007fffff) | 0x3f800000);\n\
             float g = dot(a.xyz, normalize(v.xyz + {k}.5));\n\
             float h = dot(a.xyz, normalize(v.xyz + {k}.5)) * sqrt(abs(a.w) + 1) + {salt_hi}.0e-9;\n\
             if ((w.x & 3) == (p.z & 3)) s += sin(v * g) * h; else s += cos(v * h) * g;\n\
             s += v * sqrt(abs(a.w) + 1) * pow(abs(a.x) + 1.5, 2.2) + exp2(frac(v * a.y));\n\
             a = frac(a * 1.0137 + s * 1e-4);\n\
             [unroll] for (uint j = 0; j < 24; j++) {{ float4 t = sin(a * (j + 1.{k}) + s.yzwx); s += t * t.wzyx * rsqrt(abs(t) + 1); a = frac(a + t * 0.01); }}\n\
           }}\n\
           o.Store4(id.x * 16 & 0xfff0, asuint(s + a));\n\
         }}\n",
        salt_lo = salt & 0x3fff_ffff,
        salt_hi = (salt >> 32) & 0xffff,
    )
}

fn compile(text: &str) -> Vec<u8> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    unsafe {
        let r = D3DCompile(text.as_ptr().cast(), text.len(), s!("probe"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors));
        if r.is_err() {
            let e = errors.expect("errors");
            panic!("{}", String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())));
        }
        let c = code.expect("code");
        std::slice::from_raw_parts(c.GetBufferPointer().cast::<u8>(), c.GetBufferSize()).to_vec()
    }
}

fn buffer(device: &ID3D12Device, bytes: u64, kind: D3D12_HEAP_TYPE, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r).expect("a buffer") };
    r.expect("a buffer")
}

struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
    out: ID3D12Resource,
    stamps: ID3D12QueryHeap,
    read: ID3D12Resource,
    frequency: f64,
}

impl Card {
    /// Card milliseconds of one dispatch of each pipeline of `set`, the list
    /// recorded now (a list keeps the code its pipelines had when recorded):
    /// the least of five runs of each, added up.
    fn time(&mut self, set: &[(ID3D12RootSignature, ID3D12PipelineState)]) -> f64 {
        let mut total = 0.0;
        for (root, pipeline) in set {
            let mut least = f64::MAX;
            for _ in 0..5 {
                unsafe {
                    self.allocator.Reset().expect("reset");
                    self.list.Reset(&self.allocator, pipeline).expect("reset");
                    self.list.SetComputeRootSignature(root);
                    self.list.SetComputeRootUnorderedAccessView(0, self.out.GetGPUVirtualAddress());
                    let p = [3u32, 16, 1, 0];
                    self.list.SetComputeRoot32BitConstants(1, 4, p.as_ptr().cast(), 0);
                    self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    self.list.Dispatch(1024, 1, 1);
                    self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    self.list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.read, 0);
                    self.list.Close().expect("close");
                    self.queue.ExecuteCommandLists(&[Some(self.list.cast().expect("a list"))]);
                    self.value += 1;
                    self.queue.Signal(&self.fence, self.value).expect("signal");
                    while self.fence.GetCompletedValue() < self.value {
                        std::hint::spin_loop();
                    }
                    let mut at = std::ptr::null_mut();
                    self.read.Map(0, None, Some(&mut at)).expect("map");
                    let ticks = std::slice::from_raw_parts(at.cast::<u64>(), 2);
                    least = least.min((ticks[1] - ticks[0]) as f64 / self.frequency * 1000.0);
                    self.read.Unmap(0, None);
                }
            }
            total += least;
        }
        total
    }

    fn make(&self, salt: u64, n: u32) -> (Vec<(ID3D12RootSignature, ID3D12PipelineState)>, f64) {
        let codes: Vec<Vec<u8>> = (0..n).map(|k| compile(&source(salt, k))).collect();
        let began = Instant::now();
        let set = codes
            .iter()
            .map(|code| unsafe {
                let root: ID3D12RootSignature = self.device.CreateRootSignature(0, code).expect("a root signature");
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let pipeline: ID3D12PipelineState = self.device.CreateComputePipelineState(&desc).expect("a pipeline");
                drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
                (root, pipeline)
            })
            .collect();
        (set, began.elapsed().as_secs_f64() * 1000.0)
    }
}

/// Processor milliseconds of the whole process so far.
fn process(per_ms: f64) -> f64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryProcessCycleTime(process: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut n = 0;
    unsafe { QueryProcessCycleTime(th::GetCurrentProcess().cast(), &mut n) };
    n as f64 / per_ms
}

/// Samples the driver's threads and the whole process once a second for
/// `seconds`, and says when the threads took what: the driver starts its
/// recompile some seconds after the pipelines were made.
fn watch(per_ms: f64, seconds: u64) -> f64 {
    let (first, _) = background();
    let (mut last, mut whole) = (first, process(per_ms));
    let mut line = String::new();
    for second in 1..=seconds {
        std::thread::sleep(Duration::from_secs(1));
        let (now, threads) = background();
        let all = process(per_ms);
        let took = now.saturating_sub(last) as f64 / per_ms;
        if took >= 1.0 || all - whole >= 50.0 {
            line.push_str(&format!(" {second}s:{took:.0}/{:.0}({threads})", all - whole));
        }
        (last, whole) = (now, all);
    }
    let sum = last.saturating_sub(first) as f64 / per_ms;
    println!("    watched {seconds} s; second:background ms/process ms(threads):{}", if line.is_empty() { " nothing".into() } else { line });
    sum
}

fn main() -> windows::core::Result<()> {
    let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let pipelines = number("PROBE_PIPELINES", 48) as u32;
    let seconds = number("PROBE_WAIT", 30);
    let salt = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let per_ms = cycles_per_ms();
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut device: Option<ID3D12Device> = None;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            let name = String::from_utf16_lossy(&adapter.GetDesc1()?.Description);
            if name.contains("NVIDIA") {
                println!("adapter {}", name.trim_end_matches('\0'));
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
                break;
            }
        }
        let device = device.expect("an NVIDIA adapter");
        let six: ID3D12Device6 = device.cast()?;
        // Nothing said of the mode: when does the driver begin by itself?
        let plain = std::env::var_os("PROBE_PLAIN").is_some();
        let set = |mode: D3D12_BACKGROUND_PROCESSING_MODE| {
            let mut further = windows::core::BOOL(0);
            six.SetBackgroundProcessingMode(mode, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, Some(&mut further))
        };
        for (name, mode) in [
            ("ALLOW_INTRUSIVE_MEASUREMENTS", D3D12_BACKGROUND_PROCESSING_MODE_ALLOW_INTRUSIVE_MEASUREMENTS),
            ("DISABLE_BACKGROUND_WORK", D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK),
            ("DISABLE_PROFILING_BY_SYSTEM", D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_PROFILING_BY_SYSTEM),
            ("ALLOWED", D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED),
        ] {
            if !plain {
                println!("SetBackgroundProcessingMode({name}): {:?}", set(mode).map_err(|e| e.code()));
            }
        }
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        let mut stamps: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut stamps)?;
        let mut card = Card {
            fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
            out: buffer(&device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
            read: buffer(&device, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST),
            frequency: queue.GetTimestampFrequency()? as f64,
            stamps: stamps.expect("a query heap"),
            value: 0,
            device,
            queue,
            allocator,
            list,
        };

        if plain {
            println!("\n{pipelines} pipelines made, no mode ever said, watched {seconds} s");
            let (set_, ms) = card.make(salt, pipelines);
            println!("  made in {ms:.0} ms");
            let took = watch(per_ms, seconds);
            println!("  background threads took {took:.0} ms; card {:.3} ms", card.time(&set_));
            return Ok(());
        }

        println!("\nA. {pipelines} pipelines made while allowed (the driver's default)");
        set(D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED)?;
        let (first, ms) = card.make(salt, pipelines);
        println!("  made in {ms:.0} ms; card at once {:.3} ms", card.time(&first));
        let took = watch(per_ms, seconds);
        println!("  background threads took {took:.0} ms; card {:.3} ms", card.time(&first));

        println!("B. {pipelines} pipelines made while disabled, then allowed again");
        set(D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK)?;
        let (held, ms) = card.make(salt ^ 0x5555_5555_5555, pipelines);
        println!("  made in {ms:.0} ms; card at once {:.3} ms", card.time(&held));
        let took = watch(per_ms, seconds);
        println!("  disabled: background threads took {took:.0} ms; card {:.3} ms", card.time(&held));
        set(D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED)?;
        let took = watch(per_ms, seconds);
        println!("  allowed again: background threads took {took:.0} ms; card {:.3} ms", card.time(&held));

        println!("C. {pipelines} pipelines made while allowed, disabled once the threads work");
        let (third, ms) = card.make(salt ^ 0x3333_3333_3333, pipelines);
        println!("  made in {ms:.0} ms; card at once {:.3} ms", card.time(&third));
        let (mut last, began) = (background().0, Instant::now());
        while began.elapsed() < Duration::from_secs(seconds) {
            std::thread::sleep(Duration::from_millis(500));
            let now = background().0;
            if now.saturating_sub(last) as f64 / per_ms > 50.0 {
                break;
            }
            last = now;
        }
        println!("  working after {:.1} s: disabled now", began.elapsed().as_secs_f64());
        set(D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK)?;
        let took = watch(per_ms, seconds);
        println!("  disabled: background threads took {took:.0} ms after that; card {:.3} ms", card.time(&third));
        set(D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED)?;
        let took = watch(per_ms, seconds);
        println!("  allowed again: background threads took {took:.0} ms; card {:.3} ms", card.time(&third));
        println!("  the first set again (code already made): {:.3} ms", card.time(&first));

        if let Some(mask) = std::env::var("PROBE_CONFINE").ok().and_then(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
            println!("D. {pipelines} pipelines with the driver's threads held to processors {mask:#x}");
            let mut held_to = 0;
            for t in threads_named("D3D Background") {
                held_to += usize::from(th::SetThreadAffinityMask(t.cast(), mask) != 0);
                windows_sys::Win32::Foundation::CloseHandle(t.cast());
            }
            let (fourth, _) = card.make(salt ^ 0x7777_7777_7777, pipelines);
            let took = watch(per_ms, seconds);
            println!("  {held_to} threads held: {took:.0} ms of processor; card {:.3} ms", card.time(&fourth));
        }
    }
    Ok(())
}
