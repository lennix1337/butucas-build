//! `VICTORY_MESH_COMPUTE` (off unset, read once): the host side of the mesh programs whose work a compute pass does
//! (`victory_shader::emit`, `MeshCompute`). `auto`: the translator's rule picks them, by what makes a program exact in
//! that form and worth it; `<hash>,<hash>,..`: those named (`docs/findings-geo-all-2026-12-24.md`).
//!
//! Where the bytes are: one buffer in card memory, made with the first converted pipeline, holds the rows (one a draw of a
//! run: each group's place), a counter a run and the outputs. The card alone writes and reads it: the compute pass
//! writes, the mesh program reads. No byte crosses the bus.
//!
//! A run is the converted draws between two pieces of other work of a host list, with the other draws between them
//! whose programs write no buffer. A barrier or sync of the title's is such work whether or not the list records
//! anything for it. Their dispatches go in a list of their own in front of theirs
//! ([`super::rec::Rec::cut`], `crate::draw::mesh_compute`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

/// Rows of a run, one a draw; the last is the empty row, all ones, that no dispatch writes a place into.
pub(crate) const ROWS: u32 = 1024;
const ROW: u64 = victory_shader::emit::MESH_ROW_ENTRIES as u64 * 4;
const COUNTERS: u64 = ROW * ROWS as u64;
/// Runs of one host list before their counters come round again (a run past a full counter runs its mesh body).
const RUNS: u32 = 256;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_MESH_COMPUTE")
            .is_ok_and(|v| victory_shader::emit::mesh_compute_asked(&v))
    })
}

pub(crate) struct Buffer {
    /// Held for as long as the process: lists name its address.
    _buffer: ID3D12Resource,
    va: u64,
    reset_root: ID3D12RootSignature,
    reset: ID3D12PipelineState,
}

// SAFETY: free-threaded D3D12 objects, set once.
unsafe impl Send for Buffer {}
// SAFETY: as above.
unsafe impl Sync for Buffer {}

const RESET: &str = r#"
RWByteAddressBuffer counters : register(u0);
RWByteAddressBuffer empty : register(u1);
[RootSignature("UAV(u0), UAV(u1)")] [numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    if (i < 256) counters.Store(i * 16, 0);
    empty.Store(i * 4, 0xffffffff);
}
"#;

fn make() -> windows::core::Result<Buffer> {
    let host = super::host().ok_or_else(windows::core::Error::empty)?;
    let cap = u64::from(victory_shader::emit::mesh_compute_cap());
    // rows, the counters, the outputs as a run's view sees them (4 KiB past its counter, itself up to 4 KiB into
    // the counters) and a group's part past them for the groups with no place
    let size = COUNTERS + 2 * u64::from(victory_shader::emit::MESH_OUT_BASE) + cap + u64::from(victory_shader::emit::MESH_GROUP_MOST);
    let buffer = host.uav_buffer(size).ok_or_else(windows::core::Error::empty)?;
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointer is ours.
    unsafe {
        D3DCompile(RESET.as_ptr().cast(), RESET.len(), s!("mesh compute reset"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, None)?;
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes, alive through the calls.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let reset_root: ID3D12RootSignature = host.device.CreateRootSignature(0, bytes)?;
        let reset: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&reset_root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })?;
        let va = buffer.GetGPUVirtualAddress();
        tracing::info!(mib = size >> 20, id = "E-GPU-MESH-COMPUTE-BUFFER", "the buffer of the mesh work done in compute passes");
        Ok(Buffer { _buffer: buffer, va, reset_root, reset })
    }
}

/// The buffer and what clears it; `None` if it could not be made (said once).
pub(crate) fn buffer() -> Option<&'static Buffer> {
    static BUFFER: OnceLock<Option<Buffer>> = OnceLock::new();
    BUFFER
        .get_or_init(|| {
            make()
                .map_err(|e| tracing::warn!(error = %e, id = "E-GPU-MESH-COMPUTE-BUFFER-REFUSED", "no buffer for the mesh work in compute passes: it runs as without VICTORY_MESH_COMPUTE"))
                .ok()
        })
        .as_ref()
}

/// Every write of an unordered view before, seen by what comes after.
pub(super) fn uav_wait(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    // SAFETY: an open list; a barrier that names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// A root argument of a converted draw, as its bind set it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Bound {
    Table(u64),
    Cbv(u64),
    Srv(u64),
    Uav(u64),
    Constants(Vec<u32>),
}

/// What the runs of a host list have, and what the compute list of the open one was given.
#[derive(Default)]
pub(crate) struct Runs {
    /// Runs opened since the list's reset.
    runs: u32,
    /// Rows taken in the open run.
    rows: u32,
    /// The compute list's heaps, root signature, pipeline and root arguments (0, `None`: not set).
    heaps: [usize; 2],
    root: usize,
    pipeline: usize,
    set: Vec<Option<Bound>>,
}

/// Addresses of a converted draw.
pub(crate) struct Places {
    /// The run's view of the buffer (its counter first).
    pub(crate) out: u64,
    pub(crate) row: u64,
}

impl Buffer {
    /// Opens a run on its compute list: the wait for what reads the buffer still, and with the list's first run the
    /// counters and the empty row cleared.
    pub(crate) fn open(&self, runs: &mut Runs, list: &ID3D12GraphicsCommandList) {
        uav_wait(list);
        if runs.runs == 0 {
            // SAFETY: an open list; our pipeline and buffer, which the process keeps.
            unsafe {
                list.SetComputeRootSignature(&self.reset_root);
                list.SetPipelineState(&self.reset);
                list.SetComputeRootUnorderedAccessView(0, self.va + COUNTERS);
                list.SetComputeRootUnorderedAccessView(1, self.va + u64::from(ROWS - 1) * ROW);
                list.Dispatch((victory_shader::emit::MESH_ROW_ENTRIES).div_ceil(64), 1, 1);
            }
            uav_wait(list);
        }
        *runs = Runs { runs: runs.runs + 1, ..Default::default() };
        STATS.runs.fetch_add(1, Relaxed);
    }

    /// The places of the next draw of the open run: with a row of its own if `dispatch` and one is left, else the
    /// empty row, with which the mesh program does the work itself.
    pub(crate) fn places(&self, runs: &mut Runs, dispatch: bool) -> (Places, bool) {
        let own = dispatch && runs.rows < ROWS - 1;
        let row = if own { runs.rows } else { ROWS - 1 };
        runs.rows += u32::from(own);
        STATS.draws[usize::from(!own)].fetch_add(1, Relaxed);
        let k = u64::from(runs.runs.wrapping_sub(1) % RUNS);
        (Places { out: self.va + COUNTERS + 16 * k, row: self.va + u64::from(row) * ROW }, own)
    }
}

impl Runs {
    /// Sets on the run's compute list what differs from what it has.
    ///
    /// # Safety
    /// An open compute-capable list, and live heaps, root signature and pipeline; `arguments` as the root
    /// signature declares them, with addresses and handles the list's work may read.
    pub(crate) unsafe fn bind<'a>(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        heaps: &[Option<ID3D12DescriptorHeap>; 2],
        root: &ID3D12RootSignature,
        pipeline: &ID3D12PipelineState,
        out: (u32, u64),
        arguments: impl Iterator<Item = (u32, &'a Bound)>,
    ) {
        use windows::core::Interface;
        let raw = |h: &Option<ID3D12DescriptorHeap>| h.as_ref().map_or(0, |h| h.as_raw() as usize);
        let now = [raw(&heaps[0]), raw(&heaps[1])];
        // SAFETY: the caller's.
        unsafe {
            if self.heaps != now {
                let given: Vec<_> = heaps.iter().filter(|h| h.is_some()).cloned().collect();
                list.SetDescriptorHeaps(&given);
                self.heaps = now;
                self.root = 0;
            }
            if self.root != root.as_raw() as usize {
                list.SetComputeRootSignature(root);
                self.root = root.as_raw() as usize;
                self.set.clear();
                list.SetComputeRootUnorderedAccessView(out.0, out.1);
            }
            if self.pipeline != pipeline.as_raw() as usize {
                list.SetPipelineState(pipeline);
                self.pipeline = pipeline.as_raw() as usize;
            }
            for (at, argument) in arguments {
                if self.set.len() <= at as usize {
                    self.set.resize(at as usize + 1, None);
                }
                if self.set[at as usize].as_ref() == Some(argument) {
                    continue;
                }
                match argument {
                    Bound::Table(ptr) => list.SetComputeRootDescriptorTable(at, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: *ptr }),
                    Bound::Cbv(a) => list.SetComputeRootConstantBufferView(at, *a),
                    Bound::Srv(a) => list.SetComputeRootShaderResourceView(at, *a),
                    Bound::Uav(a) => list.SetComputeRootUnorderedAccessView(at, *a),
                    Bound::Constants(values) => list.SetComputeRoot32BitConstants(at, values.len() as u32, values.as_ptr().cast(), 0),
                }
                self.set[at as usize] = Some(argument.clone());
            }
        }
    }
}

struct Stats {
    /// Draws whose work a dispatch did, and draws of a converted pipeline left to the mesh program.
    draws: [AtomicU64; 2],
    runs: AtomicU64,
    /// Draws that are not converted and stayed in a run.
    stayed: AtomicU64,
    /// Batched argument clamps recorded ahead of an open run.
    moved: AtomicU64,
    /// Open runs ended by a barrier or sync of the title's that recorded nothing.
    silent: AtomicU64,
    /// Thread time of the list threads in the converted draws' part, nanoseconds.
    ns: AtomicU64,
}

static STATS: Stats = Stats {
    draws: [AtomicU64::new(0), AtomicU64::new(0)],
    runs: AtomicU64::new(0),
    stayed: AtomicU64::new(0),
    moved: AtomicU64::new(0),
    silent: AtomicU64::new(0),
    ns: AtomicU64::new(0),
};

pub(crate) fn stayed() {
    STATS.stayed.fetch_add(1, Relaxed);
}

pub(crate) fn clamp_moved() {
    STATS.moved.fetch_add(1, Relaxed);
}

pub(crate) fn silent_end() {
    STATS.silent.fetch_add(1, Relaxed);
}

pub(crate) fn took(ns: u64) {
    STATS.ns.fetch_add(ns, Relaxed);
}

/// Beside the frame-rate line.
pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let take = |a: &AtomicU64| a.swap(0, Relaxed) as f64 / frames.max(1.0);
    let (dispatched, body, runs, ms) = (take(&STATS.draws[0]), take(&STATS.draws[1]), take(&STATS.runs), take(&STATS.ns) / 1e6);
    let (stayed, moved, silent) = (take(&STATS.stayed), take(&STATS.moved), take(&STATS.silent));
    tracing::info!(
        "mesh work in compute passes a frame (VICTORY_MESH_COMPUTE): {dispatched:.0} draws dispatched, {body:.0} left to the mesh program, {runs:.0} runs ({silent:.0} ended by a title barrier that records nothing), {stayed:.0} other draws inside them, {moved:.0} argument clamps ahead of one, {ms:.2} thread ms"
    );
}
