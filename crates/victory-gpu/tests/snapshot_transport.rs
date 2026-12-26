//! Standalone synthetic VSP1 transport experiment. No title data or runtime
//! dependencies. Run explicitly with --ignored --nocapture on the target GPU.
#![cfg(all(windows, feature = "diagnostics"))]
#![allow(clippy::undocumented_unsafe_blocks)]

use std::{mem::ManuallyDrop, time::Instant};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob, Fxc::D3DCompile};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{*, Common::*};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, s};

const TILE: usize = 4096;
const HEADER: usize = 32;
const CELLS: usize = TILE / 32;
const TAGS: usize = CELLS / 4;
const SLOT: usize = HEADER + TILE;
const MAGIC: u32 = 0x3150_5356;

// Each group owns a disjoint worst-case slot. A bounded 128-cell inclusive
// scan gives packed offsets; no atomics or cross-group ordering. Keep the
// source immutable and write only the chosen wire length to system memory.
const PACK: &str = r#"
#ifdef LOCAL_PACK
#define RS "SRV(t0), UAV(u0), UAV(u1), RootConstants(num32BitConstants=1, b0)"
RWByteAddressBuffer control : register(u1);
cbuffer Limit : register(b0) { uint capacity; };
groupshared uint packet_offset;
#else
#define RS "SRV(t0), UAV(u0)"
#endif
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
groupshared uint lengths[128];
groupshared uint tags[128];
[RootSignature(RS)]
[numthreads(128,1,1)]
void main(uint3 g : SV_GroupID, uint i : SV_GroupIndex) {
    uint from = g.x * 4096 + i * 32;
    uint to = g.x * 4128;
    uint4 a = src.Load4(from), b = src.Load4(from + 16);
    uint tag = all(a == a.x) && all(b == a.x) ? (a.x == 0 ? 0 : 1) : 2;
    uint n = tag == 0 ? 0 : (tag == 1 ? 4 : 32);
    tags[i] = tag;
    lengths[i] = n;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for (uint step = 1; step < 128; step <<= 1) {
        // Keep even a speculatively evaluated address inside the array.
        uint add = lengths[max(i,step)-step];
        add = i >= step ? add : 0;
        GroupMemoryBarrierWithGroupSync();
        lengths[i] += add;
        GroupMemoryBarrierWithGroupSync();
    }
    uint total = lengths[127];
    bool packed = 32 + total < 4096;
#ifdef LOCAL_PACK
    uint size = packed ? 64 + total : 4128;
    if (i == 0) {
        uint offset;
        control.InterlockedAdd(0, size, offset);
        // Capacity is at most 8192*4128, so even the sum of all worst-case
        // reservations cannot wrap. Never issue an out-of-bounds store.
        if (offset > capacity || size > capacity - min(offset, capacity)) {
            uint old;
            control.InterlockedOr(4, 1, old);
            packet_offset = 0xffffffff;
        } else {
            packet_offset = offset;
            control.Store2(8 + 8*g.x, uint2(offset, size));
        }
    }
    GroupMemoryBarrierWithGroupSync();
    to = packet_offset;
    if (to == 0xffffffff) return;
#endif
    if (i == 0) {
        dst.Store4(to, uint4(0x31505356, packed ? 1 : 0, 4096, packed ? 128 : 0));
        dst.Store4(to+16, uint4(packed ? 32 : 0, packed ? total : 4096, 0, 0));
    }
    if (packed) {
        // One dword holds 16 tags; eight lanes write the tag plane.
        if (i < 8) {
            uint bits = 0;
            [unroll] for (uint j = 0; j < 16; ++j) bits |= tags[16*i+j] << (2*j);
            dst.Store(to+32+4*i, bits);
        }
        uint at = to + 64 + lengths[i] - n;
        if (tag == 1) dst.Store(at, a.x);
        if (tag == 2) { dst.Store4(at, a); dst.Store4(at+16, b); }
    } else {
        dst.Store4(to+32+i*32, a);
        dst.Store4(to+48+i*32, b);
    }
}
"#;

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Strict decoder for the initial aligned full-tile subset. Returns physical
/// bytes consumed, including header and tag plane. No read of unused slots.
fn decode(packet: &[u8], out: &mut [u8]) -> Option<usize> {
    if out.len() != TILE || word(packet, 0)? != MAGIC || word(packet, 8)? != TILE as u32
        || word(packet, 24)? != 0 || word(packet, 28)? != 0 { return None; }
    let (mode, cells, tags, payload) = (word(packet, 4)?, word(packet, 12)? as usize,
        word(packet, 16)? as usize, word(packet, 20)? as usize);
    if mode == 0 {
        if cells != 0 || tags != 0 || payload != TILE { return None; }
        out.copy_from_slice(packet.get(HEADER..SLOT)?);
        return Some(SLOT);
    }
    if mode != 1 || cells != CELLS || tags != TAGS || payload % 4 != 0
        || payload >= TILE - TAGS { return None; }
    let tag_plane = packet.get(HEADER..HEADER+TAGS)?;
    let end = HEADER + TAGS + payload;
    let data = packet.get(HEADER+TAGS..end)?;
    let mut at = 0usize;
    for (i, cell) in out.as_chunks_mut::<32>().0.iter_mut().enumerate() {
        match (tag_plane[i/4] >> (2*(i%4))) & 3 {
            0 => cell.fill(0),
            1 => {
                let v = data.get(at..at+4)?;
                if v == [0, 0, 0, 0] { return None; }
                for w in cell.as_chunks_mut::<4>().0 { w.copy_from_slice(v); }
                at += 4;
            }
            2 => { cell.copy_from_slice(data.get(at..at+32)?); at += 32; }
            _ => return None,
        }
    }
    (at == payload).then_some(end)
}

/// Independent CPU size oracle. Ties deliberately use RAW.
fn wire_size(tile: &[u8]) -> usize {
    assert_eq!(tile.len(), TILE);
    let payload: usize = tile.as_chunks::<32>().0.iter().map(|c| {
        if c.iter().all(|&b| b == 0) { 0 }
        else if c.as_chunks::<4>().0.iter().all(|w| w == &c[..4]) { 4 }
        else { 32 }
    }).sum();
    HEADER + TILE.min(TAGS + payload)
}

fn fixture(kind: usize, tiles: usize) -> Vec<u8> {
    let mut data = vec![0; tiles*TILE];
    let mut rng = 0x8ef9_54c1u32;
    for (i, tile) in data.as_chunks_mut::<TILE>().0.iter_mut().enumerate() {
        for (j, cell) in tile.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            let mode = if kind == 3 { match i % 4 { 0 => 0, 1 => 1, 2 => 2, _ => (i+j)%3 } }
                else if kind == 4 { if j == 0 { 0 } else { 2 } } else { kind };
            let repeated = (1 + i as u32 * 128 + j as u32).to_le_bytes();
            for w in cell.as_chunks_mut::<4>().0 {
                rng ^= rng << 13; rng ^= rng >> 17; rng ^= rng << 5;
                *w = match mode { 0 => [0;4], 1 => repeated, _ => rng.to_le_bytes() };
            }
        }
    }
    data
}

#[test]
fn vsp1_cpu_contract() {
    for (kind, n) in [(0,64), (1,576), (2,SLOT), (4,SLOT)] {
        assert_eq!(wire_size(&fixture(kind,1)), n);
    }
    let mut raw = vec![0u8; SLOT];
    for (i,v) in [MAGIC,0,TILE as u32,0,0,TILE as u32,0,0].into_iter().enumerate() {
        raw[i*4..i*4+4].copy_from_slice(&v.to_le_bytes());
    }
    raw[HEADER..].copy_from_slice(&fixture(2,1));
    let mut out = vec![0u8;TILE];
    assert_eq!(decode(&raw,&mut out),Some(SLOT));
    assert_eq!(out,raw[HEADER..]);
    assert!(decode(&raw[..SLOT-1],&mut out).is_none());
    let mut zero = vec![0u8;64];
    for (i,v) in [MAGIC,1,TILE as u32,CELLS as u32,TAGS as u32,0,0,0].into_iter().enumerate() {
        zero[i*4..i*4+4].copy_from_slice(&v.to_le_bytes());
    }
    assert_eq!(decode(&zero,&mut out),Some(64));
    assert!(out.iter().all(|&b| b==0));
    zero[HEADER]=3;
    assert!(decode(&zero,&mut out).is_none());
}

fn buffer(device: &ID3D12Device, heap: D3D12_HEAP_PROPERTIES, state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS, bytes: usize) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC { Dimension:D3D12_RESOURCE_DIMENSION_BUFFER, Width:bytes as u64,
        Height:1, DepthOrArraySize:1, MipLevels:1, SampleDesc:DXGI_SAMPLE_DESC {Count:1,Quality:0},
        Layout:D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags:flags, ..Default::default() };
    let mut r = None;
    // SAFETY: plain committed resource creation; no aliasing.
    unsafe { device.CreateCommittedResource(&heap,D3D12_HEAP_FLAG_NONE,&desc,state,None,&mut r).unwrap(); }
    r.unwrap()
}

fn mapped(r: &ID3D12Resource) -> *mut u8 {
    let mut data = std::ptr::null_mut();
    unsafe { r.Map(0,None,Some(&mut data)).unwrap(); }
    assert!(!data.is_null());
    data.cast()
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER { Type:D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous:D3D12_RESOURCE_BARRIER_0 { Transition:ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource:unsafe { std::mem::transmute_copy(r) }, Subresource:D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            StateBefore:before, StateAfter:after }) }, ..Default::default() }
}

fn pipeline(device: &ID3D12Device) -> (ID3D12RootSignature, ID3D12PipelineState) {
    pipeline_for(device, PACK)
}

fn pipeline_for(device: &ID3D12Device, source: &str) -> (ID3D12RootSignature, ID3D12PipelineState) {
    let (mut code,mut errors):(Option<ID3DBlob>,Option<ID3DBlob>)=(None,None);
    unsafe {
        let result=D3DCompile(source.as_ptr().cast(),source.len(),None,None,None,s!("main"),s!("cs_5_1"),1<<20,0,&mut code,Some(&mut errors));
        if let Err(e)=result {
            let message=errors.as_ref().map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(),b.GetBufferSize())).into_owned());
            panic!("VSP1 shader compile: {e}: {message:?}");
        }
        let code=code.unwrap();
        let bytes=std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(),code.GetBufferSize());
        let root:ID3D12RootSignature=device.CreateRootSignature(0,bytes).unwrap();
        let pso=device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature:std::mem::transmute_copy(&root), CS:D3D12_SHADER_BYTECODE {pShaderBytecode:bytes.as_ptr().cast(),BytecodeLength:bytes.len()}, ..Default::default() }).unwrap();
        (root,pso)
    }
}

/// Serialize every run in this standalone rig. All resources stay alive
/// until the fence, and no mapped output is read while the GPU can write it.
struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
    event: windows::Win32::Foundation::HANDLE,
    query: ID3D12QueryHeap,
    stamps: ID3D12Resource,
    ticks: *mut u8,
    frequency: u64,
}

impl Rig {
    fn new() -> Self {
        unsafe {
            // Explicit NVIDIA adapter; never silently qualify WARP or iGPU.
            let factory:IDXGIFactory4=CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let adapter=(0..).map_while(|i| factory.EnumAdapters1(i).ok()).find(|a| {
                let d=a.GetDesc1().unwrap(); d.VendorId==0x10de && d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
            }).expect("NVIDIA hardware adapter required");
            let desc=adapter.GetDesc1().unwrap();
            println!("adapter: {}",String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'));
            let mut device:Option<ID3D12Device>=None;
            D3D12CreateDevice(&adapter,D3D_FEATURE_LEVEL_12_0,&mut device).unwrap();
            let device=device.unwrap();
            let queue:ID3D12CommandQueue=device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {Type:D3D12_COMMAND_LIST_TYPE_DIRECT,..Default::default()}).unwrap();
            let allocator:ID3D12CommandAllocator=device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list:ID3D12GraphicsCommandList=device.CreateCommandList(0,D3D12_COMMAND_LIST_TYPE_DIRECT,&allocator,None).unwrap();
            list.Close().unwrap();
            let mut query=None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {Type:D3D12_QUERY_HEAP_TYPE_TIMESTAMP,Count:2,NodeMask:0},&mut query).unwrap();
            let stamps=buffer(&device,D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_READBACK,..Default::default()},D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_FLAG_NONE,16);
            let ticks=mapped(&stamps);
            let frequency=queue.GetTimestampFrequency().unwrap();
            let fence=device.CreateFence(0,D3D12_FENCE_FLAG_NONE).unwrap();
            let event=CreateEventW(None,false,false,None).unwrap();
            Self {device,queue,allocator,list,fence,value:0,event,query:query.unwrap(),stamps,ticks,frequency}
        }
    }
    fn run(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> (f64,f64) {
        unsafe {
            self.allocator.Reset().unwrap(); self.list.Reset(&self.allocator,None).unwrap();
            self.list.EndQuery(&self.query,D3D12_QUERY_TYPE_TIMESTAMP,0);
            record(&self.list);
            self.list.EndQuery(&self.query,D3D12_QUERY_TYPE_TIMESTAMP,1);
            self.list.ResolveQueryData(&self.query,D3D12_QUERY_TYPE_TIMESTAMP,0,2,&self.stamps,0);
            self.list.Close().unwrap();
            let start=Instant::now();
            self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
            self.value+=1;
            self.queue.Signal(&self.fence,self.value).unwrap();
            self.fence.SetEventOnCompletion(self.value,self.event).unwrap();
            if WaitForSingleObject(self.event,30_000)!=WAIT_OBJECT_0 {
                // Do not unwind and release buffers still in flight.
                eprintln!("transport fence wait failed or timed out");
                std::process::abort();
            }
            self.device.GetDeviceRemovedReason().unwrap();
            assert!(self.fence.GetCompletedValue()>=self.value);
            let cpu=start.elapsed().as_secs_f64()*1000.0;
            let a=self.ticks.cast::<u64>().read_unaligned();
            let b=self.ticks.add(8).cast::<u64>().read_unaligned();
            assert!(b>=a);
            ((b-a) as f64*1000.0/self.frequency as f64,cpu)
        }
    }
}
impl Drop for Rig { fn drop(&mut self) { unsafe { let _=CloseHandle(self.event); } } }

fn median(v: &mut [f64]) -> f64 { v.sort_by(f64::total_cmp); v[v.len()/2] }

#[test]
#[ignore = "explicit NVIDIA D3D12 hardware experiment"]
fn snapshot_transport() {
    let tiles=std::env::var("VICTORY_SNAPSHOT_TEST_TILES").ok().map(|s| s.parse::<usize>().expect("tile count")).unwrap_or(4096);
    assert!((1..=8192).contains(&tiles)); // 32 MiB source bound, 8192 groups.
    let bytes=tiles*TILE;
    let mut rig=Rig::new();
    let shared=D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_CUSTOM,CPUPageProperty:D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,MemoryPoolPreference:D3D12_MEMORY_POOL_L0,..Default::default()};
    let source=buffer(&rig.device,D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,..Default::default()},D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_NONE,bytes);
    let upload=buffer(&rig.device,D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_UPLOAD,..Default::default()},D3D12_RESOURCE_STATE_GENERIC_READ,D3D12_RESOURCE_FLAG_NONE,bytes);
    let raw=buffer(&rig.device,shared,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,bytes);
    let packed=buffer(&rig.device,shared,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,tiles*SLOT);
    let (up,raw_ptr,packed_ptr)=(mapped(&upload),mapped(&raw),mapped(&packed));
    let (root,pso)=pipeline(&rig.device);
    let raw_copy=|l:&ID3D12GraphicsCommandList| unsafe {
        l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_SOURCE),transition(&raw,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST)]);
        l.CopyBufferRegion(&raw,0,&source,0,bytes as u64);
        l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COPY_SOURCE,D3D12_RESOURCE_STATE_COMMON),transition(&raw,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COMMON)]);
    };
    let pack=|l:&ID3D12GraphicsCommandList| unsafe {
        l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),transition(&packed,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        l.SetComputeRootSignature(&root); l.SetPipelineState(&pso);
        l.SetComputeRootShaderResourceView(0,source.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(1,packed.GetGPUVirtualAddress());
        l.Dispatch(tiles as u32,1,1);
        // The transition orders all UAV writes before the fence/CPU read.
        l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,D3D12_RESOURCE_STATE_COMMON),transition(&packed,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,D3D12_RESOURCE_STATE_COMMON)]);
    };
    for (kind,name) in ["zero","repeat","dense","mixed","tie-raw"].into_iter().enumerate() {
        let expected=fixture(kind,tiles);
        unsafe { std::ptr::copy_nonoverlapping(expected.as_ptr(),up,bytes); }
        // One immutable DEFAULT source for both measured paths.
        rig.run(|l| unsafe {
            l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST)]);
            l.CopyBufferRegion(&source,0,&upload,0,bytes as u64);
            l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COMMON)]);
        });
        unsafe { std::ptr::write_bytes(raw_ptr,0xcd,bytes); std::ptr::write_bytes(packed_ptr,0xcd,tiles*SLOT); }
        rig.run(raw_copy); rig.run(pack);
        let raw_bytes=unsafe { std::slice::from_raw_parts(raw_ptr,bytes) };
        assert!(raw_bytes==expected.as_slice(),"raw COPY {name}");
        let mut decoded=vec![0u8;bytes];
        let unpack=|decoded:&mut [u8], verify:bool| {
            let mut total=0; let mut raws=0;
            for (i,(dst,src)) in decoded.as_chunks_mut::<TILE>().0.iter_mut().zip(expected.as_chunks::<TILE>().0).enumerate() {
                // Read only this header and then validated actual wire bytes,
                // except the explicit sentinel check in the first validation.
                let p=unsafe { packed_ptr.add(i*SLOT) };
                let header=unsafe { std::slice::from_raw_parts(p,HEADER) };
                let size=if word(header,4)==Some(0) { SLOT } else {
                    HEADER+word(header,16).unwrap() as usize+word(header,20).unwrap() as usize
                };
                assert!((HEADER..=SLOT).contains(&size));
                let packet=unsafe { std::slice::from_raw_parts(p,size) };
                let n=decode(packet,dst).expect("valid VSP1 packet");
                assert_eq!(n,size);
                if verify {
                    assert_eq!(n,wire_size(src),"size oracle {name} tile {i}");
                    assert!(unsafe { std::slice::from_raw_parts(p.add(n),SLOT-n) }.iter().all(|&b| b==0xcd),"unused slot modified");
                }
                total+=n; raws+=usize::from(word(packet,4)==Some(0));
            }
            (total,raws)
        };
        let (total,raws)=unpack(&mut decoded,true);
        assert!(decoded==expected,"decoded {name}");
        for _ in 0..3 { rig.run(raw_copy); rig.run(pack); }
        let (mut a,mut b,mut aw,mut bw,mut decode_ms,mut raw_read_ms)=(Vec::new(),Vec::new(),Vec::new(),Vec::new(),Vec::new(),Vec::new());
        let mut cpu_raw=vec![0u8;bytes];
        for i in 0..11 {
            let (r,p)=if i%2==0 { (rig.run(raw_copy),rig.run(pack)) } else { let p=rig.run(pack); (rig.run(raw_copy),p) };
            a.push(r.0); aw.push(r.1); b.push(p.0); bw.push(p.1);
            // CPU materialization cost, without the independent size oracle
            // or comparison against the fixture inside the timer.
            let read_raw=|out:&mut [u8]| { out.copy_from_slice(unsafe { std::slice::from_raw_parts(raw_ptr,bytes) }); };
            let read_packed=|out:&mut [u8]| { assert_eq!(unpack(out,false),(total,raws)); };
            let measure=|f:&dyn Fn(&mut [u8]), out:&mut [u8]| { let now=Instant::now(); f(out); now.elapsed().as_secs_f64()*1000.0 };
            if i%2==0 {
                raw_read_ms.push(measure(&read_raw,&mut cpu_raw)); decode_ms.push(measure(&read_packed,&mut decoded));
            } else {
                decode_ms.push(measure(&read_packed,&mut decoded)); raw_read_ms.push(measure(&read_raw,&mut cpu_raw));
            }
            assert!(cpu_raw==expected && decoded==expected,"timed iteration {name} {i}");
        }
        println!("{name}: tiles={tiles} raw_bytes={bytes} packet_bytes={total} raw_packets={raws} slot_capacity={} gpu_copy_ms={:.3} gpu_pack_ms={:.3} copy_fence_ms={:.3} pack_fence_ms={:.3} cpu_raw_read_ms={:.3} cpu_decode_ms={:.3}",tiles*SLOT,median(&mut a),median(&mut b),median(&mut aw),median(&mut bw),median(&mut raw_read_ms),median(&mut decode_ms));
    }
}

/// Control layout: total bytes, overflow flag, then (offset,length) per tile.
/// Tile order is fixed by metadata, not by the atomic allocation order.
/// Validate the whole control plane before recording any payload DMA.
fn compact_ranges(control: &[u8], tiles: usize, capacity: usize) -> Option<(usize, Vec<(usize, usize)>)> {
    if tiles == 0 || control.len() != 8usize.checked_add(tiles.checked_mul(8)?)?
        || word(control,4)? != 0 { return None; }
    let total = word(control,0)? as usize;
    if total < tiles.checked_mul(HEADER+TAGS)? || total > capacity || !total.is_multiple_of(4) {
        return None;
    }
    let mut ranges = Vec::with_capacity(tiles);
    for i in 0..tiles {
        let offset = word(control,8+8*i)? as usize;
        let len = word(control,12+8*i)? as usize;
        if !offset.is_multiple_of(4) || !len.is_multiple_of(4) || !(HEADER+TAGS..=SLOT).contains(&len)
            || offset.checked_add(len)? > total { return None; }
        ranges.push((offset,len));
    }
    let mut ordered = ranges.clone();
    ordered.sort_unstable();
    let mut at = 0usize;
    for (offset,len) in ordered {
        if offset != at { return None; } // both holes and overlaps are invalid
        at = at.checked_add(len)?;
    }
    (at == total).then_some((total,ranges))
}

#[test]
fn vsp1_compact_control_contract() {
    let control = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|v| v.to_le_bytes()).collect() };
    let good = control(&[640,0,576,64,0,576]);
    assert_eq!(compact_ranges(&good,2,2*SLOT),Some((640,vec![(576,64),(0,576)])));
    for bad in [
        [640,1,576,64,0,576], // overflow
        [640,0,572,64,0,576], // overlap
        [644,0,580,64,0,576], // hole
        [640,0,576,64,0,572], // incomplete coverage
        [640,0,576,64,0,0],   // missing tile
        [640,0,577,64,0,576], // unaligned/out of bounds
        [640,0,576,63,0,576], // unaligned length
        [u32::MAX,0,576,64,0,576],
    ] { assert!(compact_ranges(&control(&bad),2,2*SLOT).is_none(),"{bad:?}"); }
    assert!(compact_ranges(&good[..good.len()-1],2,2*SLOT).is_none());
    assert!(compact_ranges(&good,2,639).is_none());
}

/// Second experiment: encode to local VRAM, read back only the control
/// plane, validate it, then copy one contiguous payload. Both submissions
/// use the existing direct queue (no claim about concurrent copy engines).
/// The two-fence wall clock includes command recording and CPU validation.
#[test]
#[ignore = "explicit NVIDIA D3D12 hardware experiment, local pack + one DMA"]
fn snapshot_transport_local_dma() {
    let tiles=std::env::var("VICTORY_SNAPSHOT_TEST_TILES").ok().map(|s| s.parse::<usize>().expect("tile count")).unwrap_or(4096);
    assert!((1..=8192).contains(&tiles));
    let bytes=tiles*TILE;
    let capacity=tiles*SLOT;
    let control_bytes=8+8*tiles;
    assert!(capacity <= u32::MAX as usize);
    let mut rig=Rig::new();
    let local=D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_DEFAULT,..Default::default()};
    let shared=D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_CUSTOM,CPUPageProperty:D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,MemoryPoolPreference:D3D12_MEMORY_POOL_L0,..Default::default()};
    let upload_heap=D3D12_HEAP_PROPERTIES {Type:D3D12_HEAP_TYPE_UPLOAD,..Default::default()};
    let source=buffer(&rig.device,local,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_NONE,bytes);
    let upload=buffer(&rig.device,upload_heap,D3D12_RESOURCE_STATE_GENERIC_READ,D3D12_RESOURCE_FLAG_NONE,bytes);
    let zero=buffer(&rig.device,upload_heap,D3D12_RESOURCE_STATE_GENERIC_READ,D3D12_RESOURCE_FLAG_NONE,control_bytes);
    let control=buffer(&rig.device,local,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,control_bytes);
    let local_payload=buffer(&rig.device,local,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,capacity);
    let back_control=buffer(&rig.device,shared,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,control_bytes);
    let back_payload=buffer(&rig.device,shared,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,capacity);
    let raw=buffer(&rig.device,shared,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,bytes);
    let (up,meta_ptr,payload_ptr,raw_ptr)=(mapped(&upload),mapped(&back_control),mapped(&back_payload),mapped(&raw));
    // Every counter, flag and per-tile entry is reset, so a missing group
    // cannot accidentally inherit a valid entry from a previous run.
    unsafe { std::ptr::write_bytes(mapped(&zero),0,control_bytes); }
    let (root,pso)=pipeline_for(&rig.device,&format!("#define LOCAL_PACK 1\n{PACK}"));

    let encode=|l:&ID3D12GraphicsCommandList| unsafe {
        l.ResourceBarrier(&[transition(&control,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST)]);
        l.CopyBufferRegion(&control,0,&zero,0,control_bytes as u64);
        l.ResourceBarrier(&[
            transition(&control,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&source,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&local_payload,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ]);
        l.SetComputeRootSignature(&root);
        l.SetPipelineState(&pso);
        l.SetComputeRootShaderResourceView(0,source.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(1,local_payload.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(2,control.GetGPUVirtualAddress());
        l.SetComputeRoot32BitConstant(3,capacity as u32,0);
        l.Dispatch(tiles as u32,1,1);
        // Transitions order all UAV stores before control DMA and before
        // the next list reads the immutable payload. No live source reread.
        l.ResourceBarrier(&[
            transition(&control,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&local_payload,D3D12_RESOURCE_STATE_UNORDERED_ACCESS,D3D12_RESOURCE_STATE_COMMON),
            transition(&source,D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,D3D12_RESOURCE_STATE_COMMON),
            transition(&back_control,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        l.CopyBufferRegion(&back_control,0,&control,0,control_bytes as u64);
        l.ResourceBarrier(&[
            transition(&control,D3D12_RESOURCE_STATE_COPY_SOURCE,D3D12_RESOURCE_STATE_COMMON),
            transition(&back_control,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COMMON),
        ]);
    };
    let raw_copy=|l:&ID3D12GraphicsCommandList| unsafe {
        l.ResourceBarrier(&[
            transition(&source,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&raw,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        l.CopyBufferRegion(&raw,0,&source,0,bytes as u64);
        l.ResourceBarrier(&[
            transition(&source,D3D12_RESOURCE_STATE_COPY_SOURCE,D3D12_RESOURCE_STATE_COMMON),
            transition(&raw,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COMMON),
        ]);
    };
    for (kind,name) in ["zero","repeat","dense","mixed","tie-raw"].into_iter().enumerate() {
        let expected=fixture(kind,tiles);
        let expected_sizes:Vec<_>=expected.as_chunks::<TILE>().0.iter().map(|t| wire_size(t)).collect();
        let expected_total:usize=expected_sizes.iter().sum();
        let expected_raws=expected_sizes.iter().filter(|&&n| n==SLOT).count();
        unsafe { std::ptr::copy_nonoverlapping(expected.as_ptr(),up,bytes); }
        rig.run(|l| unsafe {
            l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST)]);
            l.CopyBufferRegion(&source,0,&upload,0,bytes as u64);
            l.ResourceBarrier(&[transition(&source,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COMMON)]);
        });
        let mut decoded=vec![0u8;bytes];
        let mut cpu_raw=vec![0u8;bytes];
        let run_raw=|rig:&mut Rig,out:&mut [u8]| -> [f64;4] {
            let wall=Instant::now();
            let (gpu,fence)=rig.run(raw_copy);
            let now=Instant::now();
            out.copy_from_slice(unsafe { std::slice::from_raw_parts(raw_ptr,bytes) });
            [gpu,fence,now.elapsed().as_secs_f64()*1000.0,wall.elapsed().as_secs_f64()*1000.0]
        };
        let run_local=|rig:&mut Rig,out:&mut [u8]| -> [f64;8] {
            let wall=Instant::now();
            let (gpu_encode,fence_encode)=rig.run(encode);
            let now=Instant::now();
            let meta=unsafe { std::slice::from_raw_parts(meta_ptr,control_bytes) };
            let (total,ranges)=compact_ranges(meta,tiles,capacity).expect("valid complete compact metadata before DMA");
            let validation=now.elapsed().as_secs_f64()*1000.0;
            // Exactly one payload transfer, no per-tile command recording.
            let (gpu_dma,fence_dma)=rig.run(|l| unsafe {
                l.ResourceBarrier(&[
                    transition(&local_payload,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(&back_payload,D3D12_RESOURCE_STATE_COMMON,D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                l.CopyBufferRegion(&back_payload,0,&local_payload,0,total as u64);
                l.ResourceBarrier(&[
                    transition(&local_payload,D3D12_RESOURCE_STATE_COPY_SOURCE,D3D12_RESOURCE_STATE_COMMON),
                    transition(&back_payload,D3D12_RESOURCE_STATE_COPY_DEST,D3D12_RESOURCE_STATE_COMMON),
                ]);
            });
            let two_fences=wall.elapsed().as_secs_f64()*1000.0;
            let now=Instant::now();
            let payload=unsafe { std::slice::from_raw_parts(payload_ptr,total) };
            let mut raws=0;
            for (dst,&(at,n)) in out.as_chunks_mut::<TILE>().0.iter_mut().zip(&ranges) {
                let packet=&payload[at..at+n];
                assert_eq!(decode(packet,dst),Some(n),"VSP1 exact packet length");
                raws+=usize::from(word(packet,4)==Some(0));
            }
            let decode_ms=now.elapsed().as_secs_f64()*1000.0;
            let end_to_end=wall.elapsed().as_secs_f64()*1000.0;
            // Independent size oracle and full byte check are outside timers.
            assert_eq!(total,expected_total,"total {name}");
            assert_eq!(raws,expected_raws,"raw packet count {name}");
            for (&(_,n),&want) in ranges.iter().zip(&expected_sizes) { assert_eq!(n,want,"tile size {name}"); }
            [gpu_encode,gpu_dma,fence_encode,fence_dma,validation,two_fences,decode_ms,end_to_end]
        };
        for _ in 0..3 {
            run_raw(&mut rig,&mut cpu_raw);
            run_local(&mut rig,&mut decoded);
            assert!(cpu_raw==expected && decoded==expected,"warmup {name}");
        }
        let mut raw_samples:[Vec<f64>;4]=std::array::from_fn(|_| Vec::new());
        let mut local_samples:[Vec<f64>;8]=std::array::from_fn(|_| Vec::new());
        for i in 0..11 {
            let (a,b)=if i%2==0 {
                (run_raw(&mut rig,&mut cpu_raw),run_local(&mut rig,&mut decoded))
            } else {
                let b=run_local(&mut rig,&mut decoded);
                (run_raw(&mut rig,&mut cpu_raw),b)
            };
            assert!(cpu_raw==expected && decoded==expected,"iteration {name} {i}");
            for (samples,n) in raw_samples.iter_mut().zip(a) { samples.push(n); }
            for (samples,n) in local_samples.iter_mut().zip(b) { samples.push(n); }
        }
        let [copy_gpu,copy_fence,raw_read,raw_wall]=raw_samples.each_mut().map(|v| median(v));
        let [encode_gpu,dma_gpu,encode_fence,dma_fence,validate,two_fences,decode_cpu,local_wall]=local_samples.each_mut().map(|v| median(v));
        println!("local-dma {name}: tiles={tiles} raw_bytes={bytes} packet_bytes={expected_total} control_bytes={control_bytes} raw_packets={expected_raws} local_capacity={capacity} gpu_copy_ms={copy_gpu:.3} copy_fence_ms={copy_fence:.3} cpu_raw_read_ms={raw_read:.3} raw_end_to_end_ms={raw_wall:.3} gpu_encode_meta_ms={encode_gpu:.3} gpu_dma_ms={dma_gpu:.3} encode_fence_ms={encode_fence:.3} dma_fence_ms={dma_fence:.3} cpu_validate_ms={validate:.3} two_fence_wall_ms={two_fences:.3} cpu_decode_ms={decode_cpu:.3} local_end_to_end_ms={local_wall:.3}");
    }
}
