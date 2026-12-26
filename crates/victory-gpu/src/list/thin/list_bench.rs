//! What the list threads pay for a frame's lists beside their descriptor tables (those are
//! `crate::draw::tables_bench`), and what the title's threads pay to write them down: the real path,
//! from the thin methods the title calls through [`Recording::run`], the look at the submission and
//! the host list given back, with a recorded street frame's mix of calls (`docs/findings.md` and the
//! listing of a recorded frame: per presented frame about 208 lists and 8,700 draws and dispatches,
//! most of them indirect). Pipelines are compiled here and their binding tables given as a
//! translation would give them ([`crate::pipeline::bench_support`]); nothing of the title. No shader
//! runs and nothing is sent.
//!
//! Each op of the stream is timed by the thread's time-stamp counter inside `translate`, so the
//! report says which call takes what. The frame's total is the list threads' own cycles
//! (`QueryThreadCycleTime`).
//!
//! The test executable allocates with the player's allocator (mimalloc, `lib.rs`); a
//! `diagnostics` build of it does not.
//!
//! `python scripts/lab/listbench.py <test exe>` with `LISTBENCH_TEST=lists`. `LISTBENCH_THREADS`
//! (6), `LISTBENCH_FRAMES` (30) or `LISTBENCH_SECS` (for a stack sampler), `LISTBENCH_OPS=0`
//! leaves the per-op timers out, `LISTBENCH_STILL=1` records a title that says nothing new after a
//! list's first work, `LISTBENCH_CALLS=1` counts every host command instead
//! (`calls.rs`).
//!
//! The clamp's path weighs more here than in the game: the bench's argument copies are not on the
//! card, so every indirect execution is clamped (about 1,080 passes a frame), where the recorded
//! street frame of 22/12 clamps half of its executions in about 200 passes.

#![allow(clippy::undocumented_unsafe_blocks)]

mod calls;

use super::super::{Barrier, boxed, detach, recycle};
use super::*;
use crate::object::{IUNKNOWN, S_OK};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::s;

const OPS: usize = 64;
static TIMING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TIMES: RefCell<[(u64, u64); OPS]> = const { RefCell::new([(0, 0); OPS]) };
}

fn ticks() -> u64 {
    // SAFETY: reads the processor's time-stamp counter.
    unsafe { std::arch::x86_64::_rdtsc() }
}

/// The time of one op of the stream, added to this thread's count when it goes.
pub(super) struct Timed {
    op: usize,
    from: u64,
}

impl Timed {
    pub(super) fn new(op: u64) -> Option<Timed> {
        TIMING.load(Relaxed).then(|| Timed { op: (op as usize).min(OPS - 1), from: ticks() })
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        let spent = ticks() - self.from;
        TIMES.with_borrow_mut(|t| {
            t[self.op].0 += spent;
            t[self.op].1 += 1;
        });
    }
}

fn op_name(op: usize) -> String {
    let after = |n: u64| Plain::END as usize + n as usize;
    let plain = [
        "topology", "stencil_ref", "depth_bounds", "compute_table", "graphics_table", "compute_constant",
        "graphics_constant", "compute_view", "graphics_view", "set_pipeline", "draw", "draw_indexed", "dispatch",
        "dispatch_x", "dispatch_mesh", "dispatch_mesh_x", "copy_buffer", "copy_resource", "copy_resource_x",
        "copy_memory", "resolve", "resolve_queries", "execute_indirect", "write32", "write64", "wait_value",
        "wait_value64", "sync",
    ];
    if op < plain.len() {
        return plain[op].into();
    }
    let extra = [
        "reset", "close", "upload", "barrier", "barrier_groups", "viewports", "scissors", "blend_factor", "heaps",
        "compute_constants", "graphics_constants", "index_buffer", "vertex_buffers", "targets", "clear_rtv",
        "clear_dsv", "copy_texture", "external",
    ];
    extra.get(op.wrapping_sub(after(0))).map_or_else(|| format!("op {op}"), |s| (*s).into())
}

/// Lists a presented frame, and draws and dispatches a list.
const LISTS: usize = 208;
const WORK: usize = 42;
/// Tables a list names (the title writes each once, two constant buffers in it).
const TABLES: usize = 32;
/// Frames whose tables lie apart.
const RING: usize = 3;
/// Distinct constants a list names.
const CONSTANTS: u64 = 18;
const COMPUTE_PIPELINES: usize = 24;
const GRAPHICS_PIPELINES: usize = 48;

fn pick(list: usize, step: usize, entry: u32) -> u64 {
    let mut x = (list as u64) << 40 ^ (step as u64) << 20 ^ u64::from(entry) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x.wrapping_mul(0x94D0_49BB_1331_11EB) >> 8
}

const COMPUTE_RS: &str = "RootConstants(num32BitConstants=8, b0), SRV(t0), SRV(t1), SRV(t2), SRV(t3), UAV(u0)";
const GRAPHICS_RS: &str = "RootConstants(num32BitConstants=8, b0), SRV(t0), SRV(t1), SRV(t2), SRV(t3), UAV(u1), \
    RootConstants(num32BitConstants=8, b1), SRV(t4), SRV(t5), SRV(t6), SRV(t7)";

fn compiled(source: &str, entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Vec<u8> {
    crate::host::compile(source, entry, target).expect("a bench shader")
}

fn compute_pipeline(device: &ID3D12Device, n: usize) -> This {
    let source = format!(
        "#define RS \"{COMPUTE_RS}\"\ncbuffer C : register(b0) {{ uint k[8]; }};\nByteAddressBuffer a : register(t0);\n\
         RWByteAddressBuffer o : register(u0);\n[RootSignature(RS)] [numthreads(1,1,1)] void main() {{ o.Store({}, a.Load(k[0]) + {n}); }}",
        n * 4
    );
    let code = compiled(&source, s!("main"), s!("cs_5_1"));
    // SAFETY: the code owns the signature and lives through creation.
    let (root, pso) = unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
        let pso = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
            .unwrap();
        (root, pso)
    };
    let binds = crate::pipeline::bench_support::Binds {
        stage: "compute",
        user_data: (0, 8),
        table_slot: 0,
        constants_slot: 1,
        table_cbvs: vec![(0, 1), (8, 2)],
        memory: Some([3, 4, 5]),
        stores: n.is_multiple_of(2),
    };
    crate::pipeline::bench_support::pipeline(n, &[binds], pso, root)
}

fn graphics_pipeline(device: &ID3D12Device, n: usize) -> This {
    let vertex = format!(
        "#define RS \"{GRAPHICS_RS}\"\ncbuffer C : register(b0) {{ uint k[8]; }};\nByteAddressBuffer a : register(t0);\n\
         [RootSignature(RS)] float4 main(uint i : SV_VertexID) : SV_Position {{ return float4(a.Load(k[0] + i * 4), {n}, 0, 1); }}"
    );
    let code = compiled(&vertex, s!("main"), s!("vs_5_1"));
    // SAFETY: the code owns the signature and lives through creation.
    let (root, pso) = unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
        let pso = device
            .CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            })
            .unwrap();
        (root, pso)
    };
    let stage = |stage, param: u32, cbv: u32, memory, stores| crate::pipeline::bench_support::Binds {
        stage,
        user_data: (param, 8),
        table_slot: 0,
        constants_slot: 1,
        table_cbvs: vec![(0, cbv), (8, cbv + 1)],
        memory: Some(memory),
        stores,
    };
    let stages = [stage("vertex", 0, 1, [3, 4, 5], false), stage("pixel", 6, 7, [9, 10, 5], false)];
    crate::pipeline::bench_support::pipeline(1000 + n, &stages, pso, root)
}

struct Title {
    heap: This,
    constants: u64,
    /// A second argument buffer, one that shaders can write, for some 7 % of the executions.
    written: This,
    args: This,
    from: This,
    to: This,
    indices: u64,
    draw: This,
    indexed: This,
    dispatch: This,
    compute: Vec<This>,
    graphics: Vec<This>,
    lists: Vec<This>,
    /// `LISTBENCH_STILL=1`: after the first work of a list the title says nothing new (no
    /// pipeline, table or constants, no barrier or copy), so what a draw costs is what our
    /// recording does again for slots that did not change.
    still: bool,
}

// SAFETY: the pointers are made before the threads start and only read by them.
unsafe impl Sync for Title {}

impl Title {
    fn new(device: &ID3D12Device) -> Title {
        crate::native_r2::prepare();
        let all = victory_core::title::number("r2.heap_bytes").expect("the embedded title facts") as usize;
        let (at, below) = crate::native_r2::block(all + (16 << 20))
            .expect("the card's memory (VICTORY_NATIVE_R2=1, a card with GPU upload heaps)");
        crate::native_r2::block_holds();
        crate::native_r2::block_placed();
        #[repr(C)]
        struct Extended {
            desc: [u32; 4],
            placement: [u64; 2],
        }
        let slots = (RING * LISTS * TABLES * 2 + 1024) as u32;
        let desc = Extended { desc: [0, slots, 1, 0], placement: [0, 0] };
        let mut heap = std::ptr::null();
        assert_eq!(
            crate::descriptor::create_heap(std::ptr::null(), std::ptr::from_ref(&desc.desc).cast(), &IUNKNOWN, &mut heap),
            S_OK,
        );
        let args = crate::resource::test_buffer(1 << 16);
        let written = crate::resource::test_buffer_of(1 << 16, 0x4);
        let from = crate::resource::test_buffer(1 << 16);
        let to = crate::resource::test_buffer(1 << 16);
        let index = crate::resource::test_buffer(1 << 16);
        let indices = crate::resource::buffer_bytes(index).expect("a buffer").0 as u64;
        Title {
            written,
            heap,
            constants: (at + below) as u64,
            args,
            from,
            to,
            indices,
            draw: crate::signature::test_signature(0, 16),
            indexed: crate::signature::test_signature(1, 20),
            dispatch: crate::signature::test_signature(2, 12),
            compute: (0..COMPUTE_PIPELINES).map(|n| compute_pipeline(device, n)).collect(),
            graphics: (0..GRAPHICS_PIPELINES).map(|n| graphics_pipeline(device, n)).collect(),
            lists: (0..LISTS).map(|_| Box::into_raw(boxed(0, std::ptr::null(), true)).cast_const().cast()).collect(),
            still: std::env::var_os("LISTBENCH_STILL").is_some_and(|v| v == "1"),
        }
    }

    fn handle(&self, frame: usize, list: usize, table: usize) -> u64 {
        self.slot(((frame % RING) * LISTS + list) * TABLES * 2 + table * 2)
    }

    fn slot(&self, slot: usize) -> u64 {
        crate::descriptor::heap(self.heap).handle(slot as u32).expect("a slot")
    }

    /// The tables of `frame`, as the title's threads write them (not timed).
    fn write(&self, frame: usize) {
        for list in 0..LISTS {
            for table in 0..TABLES {
                let first = ((frame % RING) * LISTS + list) * TABLES * 2 + table * 2;
                for k in 0..2u64 {
                    let which = list as u64 * CONSTANTS + pick(list, table, k as u32) % CONSTANTS;
                    let address = self.constants + (frame % RING) as u64 * 0x100_0000 + which * 512;
                    let cbv = [address as u32, (address >> 32) as u32, 256, 0];
                    crate::descriptor::create_cbv(std::ptr::null(), &cbv, self.slot(first + k as usize));
                }
            }
        }
    }

    /// One list, as the title's thread records it: calls of the thin methods.
    fn record(&self, frame: usize, n: usize) {
        let this = self.lists[n];
        let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
        let mut compute = pick(n, 0, 0) % 100 < 55;
        let pipeline_of = |compute: bool, at: u64| {
            if compute { self.compute[at as usize % COMPUTE_PIPELINES] } else { self.graphics[at as usize % GRAPHICS_PIPELINES] }
        };
        let base = pick(n, 1, 0);
        list_reset(this, allocator, pipeline_of(compute, base));
        let heaps_given = [self.heap];
        heaps(this, 1, heaps_given.as_ptr());
        topology(this, 4);
        let mut table = 0usize;
        for w in 0..WORK {
            let said = !self.still || w == 0;
            let r = |e: u32| pick(n, w + 2, e);
            if !said {
            } else if r(1) % 100 < 12 {
                compute = !compute;
                set_pipeline(this, pipeline_of(compute, base + r(2) % 6));
            } else if r(1) % 100 < 36 {
                set_pipeline(this, pipeline_of(compute, base + r(2) % 6));
            }
            if r(3) % 100 < 65 {
                table = r(4) as usize % TABLES;
            }
            let handle = self.handle(frame, n, table);
            let values = [(r(5) % 64) as u32, w as u32, 0, 1];
            if !said {
            } else if compute {
                compute_table(this, 0, handle);
                if r(6) % 100 < 80 {
                    compute_constants(this, 1, 4, values.as_ptr(), 0);
                }
            } else {
                graphics_table(this, 0, handle);
                if r(6) % 100 < 80 {
                    graphics_constants(this, 1, 4, values.as_ptr(), 0);
                }
            }
            if !said {
            } else if r(7) % 100 < 14 {
                // A UAV barrier of all memory, as the title's legacy barriers are.
                let barrier_of = Barrier { kind: 2, flags: 0, first: std::ptr::null(), second: 0, last: 0 };
                barrier(this, 1, &barrier_of);
            } else if r(7) % 100 < 22 {
                front(this).put(BARRIER_GROUPS, &[1, u64::from(r(8) % 2 == 0)]);
            }
            if said && r(9) % 100 < 12 {
                copy_buffer_region(this, self.to, (r(10) % 1024) * 16, self.from, (r(11) % 1024) * 16, 16);
            }
            let offset = (r(12) % 2048) * 16;
            let args = if r(15) % 100 < 7 { self.written } else { self.args };
            if compute {
                if r(13) % 100 < 30 {
                    execute_indirect(this, self.dispatch, 1, args, offset, std::ptr::null(), 0);
                } else {
                    dispatch(this, 8, 8, 1);
                }
            } else {
                match r(13) % 100 {
                    0..80 => execute_indirect(this, self.draw, 1, args, offset, std::ptr::null(), 0),
                    80..86 => execute_indirect(this, self.indexed, 1, args, offset, std::ptr::null(), 0),
                    86..92 => {
                        let view = crate::draw::IndexView { address: self.indices + (r(14) % 64) * 256, size: 4096, format: 57 };
                        index_buffer(this, &view);
                        draw_indexed(this, 36, 1, 0, 0, 0);
                    }
                    _ => draw(this, 3, 1, 0, 0),
                }
            }
        }
        list_close(this);
    }
}

fn cycles() -> u64 {
    crate::flight::dispatch::read().map_or(0, |r| r.cycles)
}

#[test]
#[ignore = "a measurement, a process of its own with the player's switches: scripts/lab/listbench.py"]
fn list_cost_of_a_frames_lists() {
    let number = |key: &str, other: usize| std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(other);
    let host = crate::host::host().expect("a hardware host GPU is required");
    crate::descriptor::host::probe_view_limit();
    let threads = number("LISTBENCH_THREADS", 6);
    let frames = number("LISTBENCH_FRAMES", 30);
    let secs = number("LISTBENCH_SECS", 0);
    let count_calls = number("LISTBENCH_CALLS", 0) != 0;
    let ops = number("LISTBENCH_OPS", 1) != 0 && !count_calls;
    let title = Title::new(&host.device);
    let (clock, from) = (std::time::Instant::now(), ticks());
    std::thread::sleep(std::time::Duration::from_millis(200));
    let a_ms = (ticks() - from) as f64 / (clock.elapsed().as_secs_f64() * 1e3);
    let mut trash = vec![1u8; number("LISTBENCH_TRASH_MB", 192) << 20];
    let recordings: std::sync::Mutex<Vec<Arc<Recording>>> = std::sync::Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let spent = AtomicU64::new(0);
    let totals: std::sync::Mutex<[(u64, u64); OPS]> = std::sync::Mutex::new([(0, 0); OPS]);
    let (start, done) = (std::sync::Barrier::new(threads + 1), std::sync::Barrier::new(threads + 1));
    let finished = AtomicBool::new(false);
    let began = std::time::Instant::now();
    // (translation, submission look, title, line) thread ms a frame
    let mut results: Vec<[f64; 4]> = Vec::new();
    std::thread::scope(|scope| {
        for i in 0..threads {
            let (recordings, next, spent, totals, start, done, finished) = (&recordings, &next, &spent, &totals, &start, &done, &finished);
            std::thread::Builder::new()
                .name(format!("victory-list-{i}"))
                .spawn_scoped(scope, move || {
                    crate::cores::keep_many_on_fast_cores("victory-list");
                    crate::queue::no_drain_here();
                    loop {
                        start.wait();
                        if finished.load(Relaxed) {
                            break;
                        }
                        let started = cycles();
                        loop {
                            let n = next.fetch_add(1, Relaxed);
                            let Some(recording) = recordings.lock().unwrap().get(n).cloned() else { break };
                            recording.run();
                        }
                        spent.fetch_add(cycles() - started, Relaxed);
                        let mut all = totals.lock().unwrap();
                        TIMES.with_borrow_mut(|t| {
                            for (sum, one) in all.iter_mut().zip(t.iter_mut()) {
                                sum.0 += one.0;
                                sum.1 += one.1;
                                *one = (0, 0);
                            }
                        });
                        drop(all);
                        done.wait();
                    }
                })
                .unwrap();
        }
        let phase = || {
            next.store(0, Relaxed);
            spent.store(0, Relaxed);
            start.wait();
            done.wait();
            spent.load(Relaxed) as f64 / a_ms
        };
        let mut frame = 0;
        let mut counted = 0u64;
        // Host commands of the translation, the look and the giving back, from frame 6 on.
        let mut counting: Option<calls::Calls> = None;
        let mut commands: [Vec<u64>; 3] = Default::default();
        let tally = |counting: &Option<calls::Calls>, into: &mut Vec<u64>| {
            if let Some(c) = counting {
                let now = c.take();
                into.resize(now.len(), 0);
                into.iter_mut().zip(now).for_each(|(sum, one)| *sum += one);
            }
        };
        loop {
            if (secs != 0 && began.elapsed().as_secs() as usize >= secs) || (secs == 0 && frame >= frames) {
                finished.store(true, Relaxed);
                start.wait();
                break;
            }
            title.write(frame);
            trash.iter_mut().step_by(64).for_each(|b| *b = b.wrapping_add(1));
            let drawn = crate::draw::drawn() + crate::draw::dispatched();
            crate::draw::take_dropped();
            let started = cycles();
            for n in 0..LISTS {
                title.record(frame, n);
            }
            let title_ms = (cycles() - started) as f64 / a_ms;
            *recordings.lock().unwrap() =
                title.lists.iter().map(|&l| front(l).recording.clone().expect("a recording")).collect();
            held(&READY).entries.clear();
            if frame == 6 {
                totals.lock().unwrap().fill((0, 0));
                counted = 0;
                TIMING.store(ops, Relaxed);
                if count_calls {
                    let c = calls::Calls::on(&host.device);
                    c.take();
                    counting = Some(c);
                }
            }
            let translating = phase();
            tally(&counting, &mut commands[0]);
            let mut queries = Vec::new();
            for &l in &title.lists {
                drop(submitted_recordings(&[l], &mut queries, 0));
            }
            held(&READY).entries.clear();
            let looking = phase();
            tally(&counting, &mut commands[1]);
            let started = cycles();
            for recording in recordings.lock().unwrap().drain(..) {
                assert!(recording.done(), "translated and looked at");
                let (taken, order) = detach(&[recording.back()]);
                recycle(taken, &order);
            }
            let line_ms = (cycles() - started) as f64 / a_ms;
            tally(&counting, &mut commands[2]);
            if frame >= 6 {
                results.push([translating, looking, title_ms, line_ms]);
                counted += 1;
            }
            if frame < 3 {
                eprintln!(
                    "frame {frame}: translate {translating:.2} ms, look {looking:.2} ms, title {title_ms:.2} ms, give back {line_ms:.2} ms; {} drawn or dispatched, {} dropped",
                    crate::draw::drawn() + crate::draw::dispatched() - drawn,
                    crate::draw::take_dropped()
                );
            }
            frame += 1;
        }
        let median = |i: usize| {
            let mut v: Vec<f64> = results.iter().map(|r| r[i]).collect();
            v.sort_by(f64::total_cmp);
            (v[v.len() / 4], v[v.len() / 2], v[v.len() * 3 / 4])
        };
        let (a, b, c, d) = (median(0), median(1), median(2), median(3));
        // The frame least disturbed by what else the PC does.
        let best = results.iter().map(|r| r[0]).fold(f64::INFINITY, f64::min);
        eprintln!(
            "LISTS {} frames, {threads} threads, thread ms a frame (quartiles): translate {:.2} ({:.2} to {:.2}), look {:.2}, title {:.2} ({:.2} to {:.2}), give back {:.2}, best translate {best:.2}",
            results.len(), a.1, a.0, a.2, b.1, c.1, c.0, c.2, d.1
        );
        if counting.is_some() {
            let each = |phase: usize, i: usize| commands[phase].get(i).map_or(0.0, |&n| n as f64 / counted as f64);
            let mut rows: Vec<usize> = (0..commands[0].len()).filter(|&i| (0..3).any(|p| each(p, i) > 0.0)).collect();
            rows.sort_by(|&a, &b| each(0, b).total_cmp(&each(0, a)));
            eprintln!("{:<36} {:>11} {:>8} {:>10}", "host command, a frame", "translation", "look", "give back");
            for i in rows {
                eprintln!("{:<36} {:>11.0} {:>8.0} {:>10.0}", calls::Calls::name(i), each(0, i), each(1, i), each(2, i));
            }
        }
        drop(counting);
        if ops {
            let all = totals.lock().unwrap();
            let mut rows: Vec<(usize, u64, u64)> = all.iter().enumerate().filter(|(_, t)| t.1 > 0).map(|(i, t)| (i, t.0, t.1)).collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1));
            let sum: u64 = rows.iter().map(|r| r.1).sum();
            eprintln!("{:<20} {:>9} {:>9} {:>9}", "op", "a frame", "ms", "ns each");
            for (op, t, n) in rows {
                eprintln!(
                    "{:<20} {:>9.0} {:>9.2} {:>9.0}",
                    op_name(op),
                    n as f64 / counted as f64,
                    t as f64 / a_ms / counted as f64,
                    t as f64 / a_ms * 1e6 / n as f64
                );
            }
            eprintln!("{:<20} {:>9} {:>9.2}", "all ops", "", sum as f64 / a_ms / counted as f64);
        }
    });
    std::hint::black_box(&trash);
}
