//! What this card lets a descriptor heap be: the binding tier, the size the driver reports as the largest
//! shader-visible view heap, and whether heaps of 1.0, 1.25, 2 and 4 million descriptors are really made
//! (the title's own view heap is 1,245,184 slots; the layer's host heap is capped at what is reported).
//!
//!     cargo run --release -p victory-gpu --example heap_limits
#![allow(clippy::undocumented_unsafe_blocks)]
use std::time::Instant;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;

fn main() -> windows::core::Result<()> {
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
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&mut o as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS).cast(), size_of_val(&o) as u32)?;
        println!("resource binding tier {:?}", o.ResourceBindingTier);
        let mut o19 = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
        match device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS19, (&mut o19 as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS19).cast(), size_of_val(&o19) as u32) {
            Ok(()) => println!(
                "options19: max view descriptor heap {} , max sampler heap {}, max sampler heap (visible) {}",
                o19.MaxViewDescriptorHeapSize, o19.MaxSamplerDescriptorHeapSize, o19.MaxSamplerDescriptorHeapSizeWithStaticSamplers
            ),
            Err(e) => println!("options19 not answered: {e}"),
        }
        for (n, visible) in [
            (1_000_000u32, true),
            (1_048_576, true),
            (1_245_184, true),
            (2_000_000, true),
            (4_000_000, true),
            (1_245_184, false),
            (8_000_000, false),
        ] {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: n,
                Flags: if visible { D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE } else { D3D12_DESCRIPTOR_HEAP_FLAG_NONE },
                NodeMask: 0,
            };
            let t = Instant::now();
            let made: windows::core::Result<ID3D12DescriptorHeap> = device.CreateDescriptorHeap(&desc);
            println!(
                "heap of {n:>9} descriptors, {}: {} ({:.2} ms)",
                if visible { "shader visible" } else { "cpu only      " },
                match &made { Ok(_) => "made".to_string(), Err(e) => format!("refused {e}") },
                t.elapsed().as_secs_f64() * 1e3
            );
        }
    }
    Ok(())
}
