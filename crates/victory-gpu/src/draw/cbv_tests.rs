//! Submission-time CBV snapshots through the real State::tables path.
//!
//! These fixtures bypass State::prepare and shader translation, but consume
//! the exact dynamic descriptor returned by tables and let Host::execute
//! perform the recorded Fill/Copy/Run steps. No fixture fills scratch itself.

use super::{State, TablePlan};
use crate::host::{Host, HostList, host, transition};
use crate::object::{IUNKNOWN, S_OK, This, slot};
use std::ffi::{CStr, c_void};
use std::sync::Mutex;
use victory_shader::{ResourceType, RootType, UsedResource};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, PCSTR, s};

const SIZE: usize = 256;
const A: [u32; 4] = [1, 11, 111, 1111];
const B: [u32; 4] = [7, 77, 777, 7777];
const SENTINEL: u32 = 0xdead_c0de;
const SOURCE: &str = r#"
#define RS "DescriptorTable(CBV(b0, numDescriptors=1)), RootConstants(num32BitConstants=1, b1), UAV(u0)"
cbuffer Input : register(b0) { uint4 value; };
cbuffer Output : register(b1) { uint at; };
RWByteAddressBuffer observed : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() { observed.Store4(at, value); }
"#;

type Notes = Mutex<Vec<String>>;
static NOTES: Notes = Mutex::new(Vec::new());

unsafe extern "system" fn debug_note(
    category: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut c_void,
) {
    if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
        return;
    }
    let text = if description.0.is_null() {
        "<no description>".into()
    } else {
        // SAFETY: D3D12 owns the terminated message through the callback.
        unsafe { CStr::from_ptr(description.0.cast()) }.to_string_lossy().into_owned()
    };
    // SAFETY: registration always passes the static NOTES mutex.
    let notes = unsafe { &*context.cast::<Notes>() };
    notes.lock().unwrap_or_else(|e| e.into_inner())
        .push(format!("severity={} id={} category={}: {text}", severity.0, id.0, category.0));
}

struct DebugCapture {
    queue: ID3D12InfoQueue1,
    cookie: Option<u32>,
}

impl DebugCapture {
    fn new(host: &Host) -> Self {
        let queue: ID3D12InfoQueue1 = host.device.cast().expect("D3D12 debug callback support");
        NOTES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let mut cookie = 0;
        // SAFETY: SDK callback ABI; static context survives an unregister
        // failure. No message filter may hide a warning or error.
        unsafe {
            queue.RegisterMessageCallback(
                Some(debug_note), D3D12_MESSAGE_CALLBACK_IGNORE_FILTERS,
                std::ptr::from_ref(&NOTES).cast_mut().cast(), &mut cookie,
            )
        }.expect("register the D3D12 debug callback");
        Self { queue, cookie: Some(cookie) }
    }

    fn finish(mut self) {
        // SAFETY: our registration; no notes lock is held while unregistering.
        unsafe { self.queue.UnregisterMessageCallback(self.cookie.take().unwrap()) }
            .expect("unregister the D3D12 debug callback");
        let notes = std::mem::take(&mut *NOTES.lock().unwrap_or_else(|e| e.into_inner()));
        for note in &notes {
            eprintln!("CBV snapshot debug: {note}");
        }
        assert!(notes.is_empty(), "D3D12 warnings/errors: {notes:#?}");
    }
}

impl Drop for DebugCapture {
    fn drop(&mut self) {
        if let Some(cookie) = self.cookie.take() {
            // SAFETY: our live registration, with static callback context.
            if let Err(error) = unsafe { self.queue.UnregisterMessageCallback(cookie) } {
                if std::thread::panicking() {
                    eprintln!("unregister the D3D12 debug callback: {error}");
                } else {
                    panic!("unregister the D3D12 debug callback: {error}");
                }
            }
        }
    }
}

struct Title(*mut u8);

impl Title {
    fn new() -> Self {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
        };
        // SAFETY: a private mapping retained until all fixture work completes.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE | 0x20_0000, PAGE_READWRITE)
        };
        assert!(!base.is_null(), "allocate title memory with write watch");
        let title = Self(base.cast());
        // Deliberately 16-byte, not 256-byte aligned, as a console CBV may be.
        // SAFETY: disjoint 256-byte regions inside the mapping.
        unsafe {
            std::ptr::write_bytes(title.a(), 0xa5, SIZE);
            std::ptr::write_bytes(title.b(), 0x5a, SIZE);
            std::ptr::copy_nonoverlapping(A.as_ptr().cast::<u8>(), title.a(), 16);
            std::ptr::copy_nonoverlapping(B.as_ptr().cast::<u8>(), title.b(), 16);
        }
        title
    }

    fn a(&self) -> *mut u8 {
        self.0.wrapping_add(16)
    }

    fn b(&self) -> *mut u8 {
        self.0.wrapping_add(512)
    }

    fn changed(&self) {
        // SAFETY: Host::execute has completed; both mapped ranges are live.
        unsafe {
            assert_eq!(
                std::slice::from_raw_parts(self.a(), SIZE),
                std::slice::from_raw_parts(self.b(), SIZE),
                "the deferred write copied every title byte",
            );
            assert_eq!(self.b().cast::<[u32; 4]>().read(), B, "the source stayed intact");
        }
    }
}

impl Drop for Title {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        // SAFETY: this private mapping has no outstanding GPU/CPU work.
        assert_ne!(unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) }, 0);
    }
}

struct TableHeap(This);

impl TableHeap {
    fn new(title: &Title) -> Self {
        // The public device ABI reads the optional placement after HeapDesc.
        // Supplying all 32 bytes avoids reading beyond a short description.
        #[repr(C)]
        struct Extended {
            desc: [u32; 4],
            placement: [u64; 2],
        }
        let desc = Extended { desc: [0, 16, 1, 0], placement: [0, 0] };
        let mut pointer = std::ptr::null();
        assert_eq!(
            crate::descriptor::create_heap(
                std::ptr::null(), std::ptr::from_ref(&desc.desc).cast(), &IUNKNOWN, &mut pointer,
            ),
            S_OK,
        );
        let heap = Self(pointer);
        let address = title.a() as u64;
        let cbv = [address as u32, (address >> 32) as u32, SIZE as u32, 0];
        // Distinct handles with identical CBVs form the cache-miss control.
        crate::descriptor::create_cbv(std::ptr::null(), &cbv, heap.handle(0));
        crate::descriptor::create_cbv(std::ptr::null(), &cbv, heap.handle(1));
        heap
    }

    fn handle(&self, index: u32) -> u64 {
        crate::descriptor::heap(self.0).handle(index).unwrap()
    }

    fn host(&self) -> &crate::descriptor::host::HostHeap {
        crate::descriptor::heap(self.0).host().expect("a real shader-visible host heap")
    }
}

impl Drop for TableHeap {
    fn drop(&mut self) {
        assert_eq!(slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0), 0);
    }
}

struct Consumer {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    output: ID3D12Resource,
    data: *mut u32,
}

impl Consumer {
    fn new(host: &Host) -> Self {
        let code = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1")).unwrap();
        // SAFETY: code owns its embedded signature through creation; the
        // description only borrows the retained root signature.
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len(),
                },
                ..Default::default()
            }).unwrap();
            (root, pso)
        };
        let (output, data) = host.shared_buffer(64).expect("mapped GPU-writable output");
        // SAFETY: idle mapping, 16 aligned dwords.
        unsafe { std::slice::from_raw_parts_mut(data.cast::<u32>(), 16).fill(SENTINEL) };
        Self { root, pso, output, data: data.cast() }
    }

    fn begin(&self, list: &HostList) {
        // SAFETY: retained output, initially COMMON or explicitly restored.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&self.output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
        }
    }

    fn consume(&self, list: &HostList, state: &mut State, plan: &TablePlan, heap: &TableHeap, at: u32) -> u32 {
        let made = state.tables(list, plan, true);
        assert_eq!(made.len(), 1, "the production CBV table was made");
        let (root, bytes) = made[0];
        assert_eq!(root, 0);
        assert_ne!(bytes, u32::MAX, "dynamic slots are available");
        assert!(bytes.is_multiple_of(32));
        let index = bytes / 32;
        // SAFETY: use the exact descriptor returned by production tables().
        // All resources, signatures, slots and mappings outlive execution.
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap.host().heap.clone())]);
            list.list.SetComputeRootSignature(&self.root);
            list.list.SetPipelineState(&self.pso);
            list.list.SetComputeRootDescriptorTable(0, heap.host().gpu_handle(index));
            list.list.SetComputeRoot32BitConstant(1, at, 0);
            list.list.SetComputeRootUnorderedAccessView(2, self.output.GetGPUVirtualAddress());
            list.list.Dispatch(1, 1, 1);
        }
        index
    }

    fn end(&self, list: &HostList) {
        // SAFETY: this follows every consumer in this list. It cannot repair
        // the source/snapshot cache, which only concerns title and scratch.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&self.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
            ]);
        }
    }

    fn read(&self) -> [u32; 16] {
        // SAFETY: called only after Host::execute has waited for the fence.
        unsafe { self.data.cast::<[u32; 16]>().read_volatile() }
    }
}

fn setup() -> (&'static Host, DebugCapture, TablePlan) {
    assert_eq!(std::env::var("VICTORY_D3D12_DEBUG").as_deref(), Ok("1"));
    assert!(std::env::var_os("VICTORY_AB").is_none(), "no live flag changes in a correctness gate");
    assert!(!crate::switch::on("VICTORY_D3D12_WARP"), "run this gate on hardware");
    assert!(!crate::port_cbv::in_place_on() && !crate::port_cbv::card_on(), "set VICTORY_PORT_CBV=0");
    #[cfg(feature = "diagnostics")]
    assert!(crate::host::made_host().is_none(), "run this gate alone in a new process");
    assert!(super::cbv_snapshots());
    let host = host().expect("a hardware host GPU is required; no skip");
    assert_eq!(host.log_messages(), None, "device setup must have no debug errors");
    let debug = DebugCapture::new(host);
    // SAFETY: live device and adapter, with the SDK's description layout.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        let description = adapter.GetDesc1().unwrap();
        assert_eq!(description.VendorId, 0x10de, "this gate requires NVIDIA hardware");
        assert_eq!(description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0, "software adapter");
        let end = description.Description.iter().position(|&c| c == 0).unwrap_or(description.Description.len());
        eprintln!("CBV snapshot adapter {:04x}:{:04x} {}",
            description.VendorId, description.DeviceId, String::from_utf16_lossy(&description.Description[..end]));
    }
    let plan = TablePlan::new_with_root_cbvs(&[UsedResource {
        kind: ResourceType::Cbv, root: RootType::Table, table_offset_dwords: 0,
        lower_bound: 0, stride: 0, dwords: 4, user_data: 0, slot: 0,
    }], &[], &[], &[]);
    (host, debug, plan)
}

fn expected(second: [u32; 4]) -> [u32; 16] {
    let mut words = [SENTINEL; 16];
    words[..4].copy_from_slice(&A);
    words[4..8].copy_from_slice(&second);
    words
}

#[derive(Clone, Copy, Debug)]
enum Write {
    None,
    Copy,
    Run,
}

fn ordered(host: &Host, plan: &TablePlan, write: Write, other_handle: bool) -> [u32; 16] {
    let title = Title::new();
    let heap = TableHeap::new(&title);
    let consumer = Consumer::new(host);
    let list = host.new_list().unwrap();
    let mut state = State::default();
    state.set_heaps(&[heap.0]);
    state.set_table(true, 0, heap.handle(0));
    consumer.begin(&list);
    let first = consumer.consume(&list, &mut state, plan, &heap, 0);
    match write {
        Write::None => {
            // A readiness change without a title-memory writer is not a new snapshot.
            list.changed_something();
        }
        Write::Copy => list.defer_copy(title.a(), title.b(), SIZE),
        Write::Run => {
            let (dst, src) = (title.a() as usize, title.b() as usize);
            // This is the same deferred writer used by CopyMemoryToMemoryX.
            list.defer(dst, SIZE, None, move || {
                // SAFETY: the fixture retains both disjoint title ranges.
                unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, SIZE) };
            });
        }
    }
    if other_handle {
        state.set_table(true, 0, heap.handle(1));
    }
    let second = consumer.consume(&list, &mut state, plan, &heap, 16);
    consumer.end(&list);
    list.close();
    host.execute(&[&list]);
    if !matches!(write, Write::None) {
        title.changed();
    }
    let result = consumer.read();
    eprintln!("CBV ordered {write:?} other_handle={other_handle} slots={first}/{second} output={result:?}");
    if matches!(write, Write::None) && !other_handle {
        assert_eq!(first, second, "an unchanged table remains reusable");
    }
    state.tables_done();
    result
}

#[test]
#[ignore = "isolated diagnostics process: VICTORY_D3D12_DEBUG=1 VICTORY_PORT_CBV=0 no AB; test-threads=1"]
fn same_cbv_table_reads_the_copy_between_consumers() {
    let (host, debug, plan) = setup();
    let unchanged = ordered(host, &plan, Write::None, false);
    let other = ordered(host, &plan, Write::Copy, true);
    let same = ordered(host, &plan, Write::Copy, false);
    debug.finish();
    assert_eq!(unchanged, expected(A), "no write keeps the first snapshot");
    assert_eq!(other, expected(B), "cache-miss control observes the ordered copy");
    assert_eq!(same, expected(B), "the same descriptor must observe the ordered copy too");
}

#[test]
#[ignore = "isolated diagnostics process: VICTORY_D3D12_DEBUG=1 VICTORY_PORT_CBV=0 no AB; test-threads=1"]
fn same_cbv_table_reads_the_deferred_writer_between_consumers() {
    let (host, debug, plan) = setup();
    let other = ordered(host, &plan, Write::Run, true);
    let same = ordered(host, &plan, Write::Run, false);
    debug.finish();
    assert_eq!(other, expected(B), "cache-miss control observes the ordered writer");
    assert_eq!(same, expected(B), "the same descriptor must observe the ordered writer too");
}

#[test]
#[ignore = "isolated diagnostics process: VICTORY_D3D12_DEBUG=1 VICTORY_PORT_CBV=0 no AB; test-threads=1"]
fn same_cbv_table_is_resnapshotted_on_the_next_host_part() {
    let (host, debug, plan) = setup();
    let title = Title::new();
    let heap = TableHeap::new(&title);
    let consumer = Consumer::new(host);
    let mut state = State::default();
    state.set_heaps(&[heap.0]);
    state.set_table(true, 0, heap.handle(0));

    let first = host.new_list().unwrap();
    consumer.begin(&first);
    let before = consumer.consume(&first, &mut state, &plan, &heap, 0);
    consumer.end(&first);
    first.close();
    host.execute(&[&first]);
    assert_eq!(&consumer.read()[..4], &A, "the first part completed with A");

    // A different submitted list writes between the parts. The next part
    // has no writer of its own: a per-list counter beginning at zero would
    // mistake its generation for the first part's.
    let copied = host.new_list().unwrap();
    copied.defer_copy(title.a(), title.b(), SIZE);
    copied.close();
    host.execute(&[&copied]);
    title.changed();

    let next = host.new_list().unwrap();
    // This is the exact State hook invoked by list::cut/value_written after
    // replacing HostList; the fixture does not emulate the title wait API.
    state.replay(&next);
    consumer.begin(&next);
    let after = consumer.consume(&next, &mut state, &plan, &heap, 16);
    consumer.end(&next);
    next.close();
    host.execute(&[&next]);
    title.changed();
    let result = consumer.read();
    eprintln!("CBV cut slots={before}/{after} output={result:?}");
    state.tables_done();
    debug.finish();
    assert_eq!(result, expected(B), "the new host part must fill its own snapshot");
}

// Tables kept in place (VICTORY_TABLES_INPLACE). Isolated process:
// VICTORY_D3D12_DEBUG=1 VICTORY_TABLES_INPLACE=1 VICTORY_CARD_BUFFERS_MIN_KB=64, test-threads=1.

/// A shader-visible title heap of `slots` slots whose slot `s` holds a constant buffer view of
/// `SIZE` bytes at `base + s * SIZE` (on 256 bytes: the ones that can be kept in place on a
/// host without raw twins).
fn constants_heap(base: *mut u8, slots: u32) -> TableHeap {
    #[repr(C)]
    struct Extended {
        desc: [u32; 4],
        placement: [u64; 2],
    }
    let desc = Extended { desc: [0, slots, 1, 0], placement: [0, 0] };
    let mut pointer = std::ptr::null();
    assert_eq!(
        crate::descriptor::create_heap(std::ptr::null(), std::ptr::from_ref(&desc.desc).cast(), &IUNKNOWN, &mut pointer),
        S_OK,
    );
    let heap = TableHeap(pointer);
    for s in 0..slots {
        let address = base.wrapping_add(s as usize * SIZE) as u64;
        let cbv = [address as u32, (address >> 32) as u32, SIZE as u32, 0];
        crate::descriptor::create_cbv(std::ptr::null(), &cbv, heap.handle(s));
    }
    heap
}

fn big_title(bytes: usize) -> *mut u8 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    // SAFETY: a private mapping kept until the end of the process.
    let base = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_COMMIT | MEM_RESERVE | 0x20_0000, PAGE_READWRITE) };
    assert!(!base.is_null(), "allocate title memory with write watch");
    base.cast()
}

fn inplace_setup() -> &'static Host {
    assert!(crate::port_cbv::inplace_on(), "set VICTORY_TABLES_INPLACE=1");
    assert!(std::env::var_os("VICTORY_AB").is_none(), "no live flag changes");
    let host = host().expect("a hardware host GPU is required; no skip");
    // (As the title's boot does before its first view heap.)
    crate::descriptor::host::probe_view_limit();
    host
}

fn plan_of(constants: u32, views: u32) -> TablePlan {
    let used: Vec<UsedResource> = (0..constants + views)
        .map(|j| UsedResource {
            kind: if j < constants { ResourceType::Cbv } else { ResourceType::Srv },
            root: RootType::Table, table_offset_dwords: j * 8,
            lower_bound: j, stride: if j < constants { 0 } else { 16 }, dwords: 4, user_data: 0, slot: 0,
        })
        .collect();
    TablePlan::new_with_root_cbvs(&used, &[], &[], &[])
}

#[test]
#[ignore = "isolated process: VICTORY_D3D12_DEBUG=1 VICTORY_TABLES_INPLACE=1 VICTORY_CARD_BUFFERS_MIN_KB=64; test-threads=1"]
fn table_kept_in_place_reads_the_bytes_of_its_slot() {
    let host = inplace_setup();
    let debug = DebugCapture::new(host);
    let title = big_title(1 << 20);
    // SAFETY: the mapping above, 16 bytes in each of two constants.
    unsafe {
        std::ptr::copy_nonoverlapping(A.as_ptr().cast::<u8>(), title, 16);
        std::ptr::copy_nonoverlapping(B.as_ptr().cast::<u8>(), title.add(SIZE), 16);
    }
    let heap = constants_heap(title, 2);
    let consumer = Consumer::new(host);
    let list = host.new_list().unwrap();
    let plan = plan_of(1, 0);
    let mut state = State::default();
    state.set_heaps(&[heap.0]);
    consumer.begin(&list);
    for (s, at) in [(0u32, 0u32), (1, 16)] {
        state.set_table(true, 0, heap.handle(s));
        let made = state.tables(&list, &plan, true);
        assert!(made.is_empty(), "the table is the title's own, not made afresh: {} made; {:?}", made.len(), crate::port_cbv::inplace_line(1.0));
        // SAFETY: the title's own slot, as the host root signature of a draw binds it.
        unsafe {
            list.list.SetDescriptorHeaps(&[Some(heap.host().heap.clone())]);
            list.list.SetComputeRootSignature(&consumer.root);
            list.list.SetPipelineState(&consumer.pso);
            list.list.SetComputeRootDescriptorTable(0, heap.host().gpu_handle(s));
            list.list.SetComputeRoot32BitConstant(1, at, 0);
            list.list.SetComputeRootUnorderedAccessView(2, consumer.output.GetGPUVirtualAddress());
            list.list.Dispatch(1, 1, 1);
        }
    }
    consumer.end(&list);
    list.close();
    host.execute(&[&list]);
    let result = consumer.read();
    eprintln!("in place output={result:?} {:?}", crate::port_cbv::inplace_line(1.0));
    state.tables_done();
    debug.finish();
    let mut want = [SENTINEL; 16];
    want[..4].copy_from_slice(&A);
    want[4..8].copy_from_slice(&B);
    assert_eq!(result, want, "each draw read the bytes of its own constant buffer");
}

/// The list thread's cost of one table with `K` constant buffers, made afresh against kept in
/// place, on the real `State::tables` (no shaders run). Two modes in one process through the veto
/// ([`super::set_inplace_veto`]).
#[test]
#[ignore = "isolated process: VICTORY_D3D12_DEBUG=1 VICTORY_TABLES_INPLACE=1 VICTORY_CARD_BUFFERS_MIN_KB=64; test-threads=1"]
fn a_write_over_a_constant_buffer_read_in_place_is_noticed() {
    let host = inplace_setup();
    let title = big_title(1 << 20);
    let heap = constants_heap(title, 2);
    let list = host.new_list().unwrap();
    let plan = plan_of(1, 0);
    let mut state = State::default();
    state.set_heaps(&[heap.0]);
    state.set_table(true, 0, heap.handle(0));
    assert!(state.tables(&list, &plan, true).is_empty(), "kept in place");
    assert!(!list.inplace_hazard());
    // A write to another constant: not the draw's.
    list.defer_copy(title.wrapping_add(SIZE), title.wrapping_add(4 * SIZE), 16);
    assert!(!list.inplace_hazard(), "another range");
    // A write over the one a draw reads in place, after it: the card would read the new bytes.
    list.defer_copy(title, title.wrapping_add(4 * SIZE), 16);
    assert!(list.inplace_hazard(), "the write is noticed");
    // A write before a draw: its table is made afresh, as the old way takes the bytes at their place.
    state.set_table(true, 0, heap.handle(1));
    assert_eq!(state.tables(&list, &plan, true).len(), 1, "made afresh after the write");
    state.tables_done();
    list.close();
}

#[test]
#[ignore = "a measurement, isolated process: VICTORY_TABLES_INPLACE=1 VICTORY_CARD_BUFFERS_MIN_KB=64; test-threads=1"]
fn tables_in_place_cost_of_a_table() {
    let host = inplace_setup();
    let title = big_title(64 << 20);
    const TABLES: u32 = 700;
    // Memory to read between rounds, so that what a round finds is cold, as a frame's is.
    let mut trash = vec![1u8; 96 << 20];
    // Buffers the tables' other entries view (a pool each table picks from, as draws share them).
    let pool = |n: u32| title.wrapping_add((48 << 20) + n as usize * 0x4000) as u64;
    for (constants, views) in [(1u32, 0u32), (3, 0), (2, 6), (2, 10)] {
        let width = constants + views;
        let heap = constants_heap(title, TABLES * width);
        let plan = plan_of(constants, views);
        let mut spent = [[0.0f64; 2]; 2];
        for round in 0..10u32 {
            let veto = round % 2 == 0;
            // The title writes the slots again, each time to other constants (a ring of its own).
            let shift = (round as usize % 6) * (TABLES * constants) as usize * SIZE;
            for t in 0..TABLES {
                for j in 0..width {
                    let s = t * width + j;
                    if j < constants {
                        let address = title.wrapping_add(shift + (t * constants + j) as usize * SIZE) as u64;
                        let cbv = [address as u32, (address >> 32) as u32, SIZE as u32, 0];
                        crate::descriptor::create_cbv(std::ptr::null(), &cbv, heap.handle(s));
                    } else {
                        let at = pool((t * 7 + j * 13) % 64);
                        let resource = [1, 0, 0, 0, 0x4000, 0, 1, 0x10001, 0, 1, 0, 1, 0, 0];
                        let desc = [0, 1, 0x1688, 0, 0, 0, 64, 16, 0, 0, at as u32, (at >> 32) as u32, 0, 0, 0, 0];
                        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, heap.handle(s));
                    }
                }
            }
            trash.iter_mut().step_by(64).for_each(|b| *b = b.wrapping_add(1));
            super::set_inplace_veto(veto);
            let list = host.new_list().unwrap();
            let mut state = State::default();
            state.set_heaps(&[heap.0]);
            let began = std::time::Instant::now();
            let mut afresh = 0;
            for t in 0..TABLES {
                state.set_table(true, 0, heap.handle(t * width));
                afresh += state.tables(&list, &plan, true).len();
            }
            let us = began.elapsed().as_secs_f64() * 1e6 / f64::from(TABLES);
            eprintln!("TABLES round {round} {:9} {constants}+{views}: {us:.2} us a table, {afresh} of {TABLES} made afresh", if veto { "afresh" } else { "in place" });
            if round >= 2 {
                spent[usize::from(!veto)][0] += us;
                spent[usize::from(!veto)][1] += 1.0;
            }
            state.tables_done();
            list.close();
        }
        super::set_inplace_veto(false);
        eprintln!(
            "TABLES MEAN {constants} constant buffers and {views} buffer views a table: afresh {:.2} us, in place {:.2} us",
            spent[0][0] / spent[0][1],
            spent[1][0] / spent[1][1],
        );
    }
    eprintln!("{:?}", crate::port_cbv::inplace_line(1.0));
}
