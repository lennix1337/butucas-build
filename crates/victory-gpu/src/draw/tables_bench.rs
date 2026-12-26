//! What a list thread pays for a frame's descriptor tables, on the real `State::tables`, with the
//! mix a recorded street frame binds (8,200 tables a frame of constant buffers, buffer views,
//! textures and unordered views; `docs/findings.md`, us5 and nc2) and nothing of the title.
//! No shader runs and nothing is sent: a list is translated, closed and reset.
//!
//! As in the game, each list has a new [`State`] (the submission takes the list's and drops it,
//! `list.rs` `detach`), and most asks for a constant repeat one the list made: a list names
//! `LISTBENCH_REPEAT` (18) distinct constants over and over, so that about 70 % of the asks are
//! answered by `VICTORY_CARD_FILL_ONCE` (`docs/tried.md` 4/12: 8,573 of 12,190 a frame). 0: every
//! constant its own, a copy an ask.
//!
//! The time told is the list threads' own cycles (`QueryThreadCycleTime`), so that another process
//! on the machine does not count, but its pressure on the caches does.
//!
//! With the player's `VICTORY_ROOT_CBV=1` the constants are root views, as the translator makes them
//! within its root budget (every constant of these shapes is within it), so no table is made afresh
//! for them; their address and card fill are the bind's work, which is not here. A table is then made
//! afresh only when it lies past the host heap's slots: `LISTBENCH_PAST` (73) of a hundred. 73 is the
//! part of the title's 16 MiB ring of tables that lies past slot 500,000 when the ring begins at the
//! start of R2, slot 360,448 (arithmetic from the sizes of the title's heap, not counted in a game).
//!
//! Run it with the player's switches in the environment: `python scripts/lab/listbench.py`.
//! `LISTBENCH_THREADS` (6), `LISTBENCH_FRAMES` (40) or `LISTBENCH_SECS` (for a stack sampler).
//! `LISTBENCH_WINDOWS` (0): raw views at the end of each table over a list's draws' own bytes, in the
//! card's memory, at addresses no frame near names, as the recorded street frame's per-draw constants
//! are (frame r1219b, tables past the host heap: 3.5 such records a table, 45 % of all records, 72, 32
//! or 17 dwords; 44 % of them the first of their list to name the window). 4 is that mix here: some
//! 33,000 such records a frame against the recording's 37,000.
//!
//! What it does not hold: draws and their bind (`State::bind`), pipelines, barriers, the driver's
//! work for draws, and the other threads of the title. The constants lie in the card's memory
//! (`VICTORY_NATIVE_R2=1`, the path of the player's level 2), the rest in title memory with a
//! write watch, copied to host buffers as the draws first name it.

use super::{STORES, State, TablePlan};
use crate::host::{HostList, host};
use crate::object::{IUNKNOWN, S_OK, This};
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use victory_shader::{ResourceType, RootType, UsedResource};

/// Lists a frame and tables a list.
const LISTS: usize = 228;
const TABLES: usize = 36;
/// The slots of the title's view heap.
const TITLE_SLOTS: u32 = 1_245_184;
/// Frames whose tables lie apart in the title's heap and constants (the title's rings).
const RING: usize = 3;
/// Frames before a per-draw window (`LISTBENCH_WINDOWS`) lies at the same address again, the bytes
/// from one window to the next, the windows a list's tables pick theirs from, and their sizes in dwords.
const WINDOW_RING: usize = 4;
const WINDOW_BYTES: u64 = 512;
const WINDOWS_A_LIST: u64 = 72;
const WINDOW_DWORDS: [u32; 3] = [72, 32, 17];
/// Where the windows lie in the card's memory: past the constants of [`RING`] frames.
const WINDOWS_AT: u64 = 0x800_0000;
/// Distinct buffers, textures and unordered buffers the frame's views name.
const BUFFERS: u64 = 3000;
const TEXTURES: usize = 192;
const WRITTEN: u64 = 256;
const BUFFER_BYTES: u64 = 0x4000;

/// Constant buffers, buffer views, textures, unordered views, unnamed slots after the constants,
/// and tables of the mix in a hundred.
struct Shape {
    constants: u32,
    buffers: u32,
    textures: u32,
    written: u32,
    unnamed: u32,
    share: u32,
}

const SHAPES: [Shape; 4] = [
    Shape { constants: 2, buffers: 5, textures: 2, written: 0, unnamed: 2, share: 45 },
    Shape { constants: 1, buffers: 4, textures: 3, written: 1, unnamed: 2, share: 35 },
    Shape { constants: 3, buffers: 8, textures: 2, written: 1, unnamed: 1, share: 15 },
    Shape { constants: 0, buffers: 4, textures: 4, written: 0, unnamed: 0, share: 5 },
];

impl Shape {
    fn slots(&self) -> u32 {
        self.constants + self.unnamed + self.buffers + self.textures + self.written
    }

    fn used(&self, windows: u32) -> Vec<UsedResource> {
        let mut used = Vec::new();
        let mut push = |kind: ResourceType, at: u32, stride: u32| {
            used.push(UsedResource {
                kind, root: RootType::Table, table_offset_dwords: at * 8, lower_bound: at,
                stride, dwords: 4, user_data: 0, slot: 0,
            });
        };
        let mut at = 0;
        for _ in 0..self.constants {
            push(ResourceType::Cbv, at, 0);
            at += 1;
        }
        at += self.unnamed;
        for _ in 0..self.buffers {
            push(ResourceType::Srv, at, 16);
            at += 1;
        }
        for _ in 0..self.textures {
            push(ResourceType::Srv, at, 0);
            at += 1;
        }
        for _ in 0..self.written {
            push(ResourceType::Uav, at, 16);
            at += 1;
        }
        for _ in 0..windows {
            push(ResourceType::Srv, at, 0);
            at += 1;
        }
        used
    }
}

/// A number of the frame's `list`, `table` and `entry`, the same every frame.
fn pick(list: usize, table: usize, entry: u32) -> u64 {
    let mut x = (list as u64) << 40 ^ (table as u64) << 20 ^ u64::from(entry) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x.wrapping_mul(0x94D0_49BB_1331_11EB) >> 8
}

fn shape_of(list: usize, table: usize) -> usize {
    let mut at = (pick(list, table, 77) % 100) as u32;
    for (i, shape) in SHAPES.iter().enumerate() {
        if at < shape.share {
            return i;
        }
        at -= shape.share;
    }
    0
}

struct Title {
    heap: This,
    /// First slot of each table, by ring frame, list, table.
    firsts: Vec<u32>,
    /// The first byte of the card's memory the title writes its constants to.
    constants: usize,
    memory: *mut u8,
    textures: Vec<usize>,
    /// Distinct constants a list names (0: every one its own).
    repeat: u64,
    /// Raw views at the end of each table over per-draw bytes, a new address each frame
    /// (`LISTBENCH_WINDOWS`, 0): the recorded frame makes 9,900 views a frame that the frame
    /// before did not name, one window of a draw's data each.
    windows: u32,
}

// SAFETY: the pointers are written before the threads that read them start, and not after.
unsafe impl Sync for Title {}

impl Title {
    fn handle(&self, slot: u32) -> u64 {
        crate::descriptor::heap(self.heap).handle(slot).unwrap()
    }

    /// The card's memory of the title's R2, as the title's loader has it made.
    fn card_memory() -> usize {
        crate::native_r2::prepare();
        let all = victory_core::title::number("r2.heap_bytes").expect("the embedded title facts") as usize;
        let (at, below) = crate::native_r2::block(all + (16 << 20))
            .expect("the card's memory (VICTORY_NATIVE_R2=1, a card with GPU upload heaps)");
        crate::native_r2::block_holds();
        crate::native_r2::block_placed();
        at + below
    }

    fn new() -> Title {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let constants = Self::card_memory();
        let bytes = ((BUFFERS + WRITTEN) * BUFFER_BYTES) as usize;
        // SAFETY: a private mapping kept until the end of the process.
        let memory: *mut u8 = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_COMMIT | MEM_RESERVE | 0x20_0000, PAGE_READWRITE) }.cast();
        assert!(!memory.is_null(), "title memory with a write watch");
        #[repr(C)]
        struct Extended {
            desc: [u32; 4],
            placement: [u64; 2],
        }
        let desc = Extended { desc: [0, TITLE_SLOTS, 1, 0], placement: [0, 0] };
        let mut heap = std::ptr::null();
        assert_eq!(
            crate::descriptor::create_heap(std::ptr::null(), std::ptr::from_ref(&desc.desc).cast(), &IUNKNOWN, &mut heap),
            S_OK,
        );
        // The tables within the host's slots lie from the heap's first, the others past them.
        let past = std::env::var("LISTBENCH_PAST").ok().and_then(|v| v.parse().ok()).unwrap_or(73u64);
        let host_slots = crate::descriptor::heap(heap).host().expect("a host view heap").count();
        let windows: u32 = std::env::var("LISTBENCH_WINDOWS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut firsts = Vec::new();
        let (mut within, mut beyond) = (64, host_slots);
        for _ in 0..RING {
            for list in 0..LISTS {
                for table in 0..TABLES {
                    let at = if pick(list, table, 88) % 100 < past { &mut beyond } else { &mut within };
                    firsts.push(*at);
                    *at += SHAPES[shape_of(list, table)].slots() + windows;
                }
            }
        }
        assert!(within <= host_slots && beyond <= TITLE_SLOTS, "the frame's tables fit their parts of the heap");
        let textures = (0..TEXTURES).map(|_| crate::resource::test_texture(64) as usize).collect();
        let repeat = std::env::var("LISTBENCH_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(18);
        eprintln!("host slots {host_slots}, {past} of a hundred tables past them, {repeat} distinct constants a list, {windows} windows a table");
        Title { heap, firsts, constants, memory, textures, repeat, windows }
    }

    /// The descriptors of frame `frame`, as the title's threads write them (not timed).
    fn write(&self, frame: usize) {
        let ring = frame % RING;
        let null = std::ptr::null();
        let mut constant = 0u64;
        for list in 0..LISTS {
            // A list's draws share their views: a window of each pool.
            let buffers = pick(list, 0, 1) % (BUFFERS - 64);
            let textures = pick(list, 0, 2) as usize % (TEXTURES - 24);
            for table in 0..TABLES {
                let shape = &SHAPES[shape_of(list, table)];
                let mut at = self.firsts[(ring * LISTS + list) * TABLES + table];
                for _ in 0..shape.constants {
                    // At a place of the frame's ring: one of the list's `repeat`, or its own.
                    let which = if self.repeat == 0 { constant } else { list as u64 * self.repeat + constant % self.repeat };
                    let address = self.constants as u64 + (ring as u64 * 0x200_0000) + which * 512;
                    constant += 1;
                    let cbv = [address as u32, (address >> 32) as u32, 256, 0];
                    crate::descriptor::create_cbv(null, &cbv, self.handle(at));
                    at += 1;
                }
                for k in 0..shape.unnamed {
                    self.buffer_view(buffers + pick(list, table, 100 + k) % 64, at);
                    at += 1;
                }
                for k in 0..shape.buffers {
                    self.buffer_view(buffers + pick(list, table % 9, 200 + k) % 64, at);
                    at += 1;
                }
                for k in 0..shape.textures {
                    let t = self.textures[textures + pick(list, table % 12, 300 + k) as usize % 24];
                    let desc: [u32; 10] = [28, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
                    crate::descriptor::create_srv(null, t as This, &desc, self.handle(at));
                    at += 1;
                }
                for k in 0..shape.written {
                    let n = pick(list, table, 400 + k) % WRITTEN;
                    let address = self.memory as u64 + (BUFFERS + n) * BUFFER_BYTES;
                    let resource = [1, 0, 0, 0, BUFFER_BYTES as u32, 0, 1, 0x10001, 0, 1, 0, 1, 4, 0];
                    let desc = [0, 1, 0, 0, 64, 16, 0, 0, 0, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
                    crate::descriptor::create_placed_uav(null, &resource, &desc, self.handle(at));
                    at += 1;
                }
                for k in 0..self.windows {
                    // A draw's own data, one of the list's windows of the frame: a place no other list of
                    // the frame names and that comes back after `WINDOW_RING` frames.
                    let of_list = pick(list, table, 500 + k) % WINDOWS_A_LIST;
                    let which = ((frame % WINDOW_RING) * LISTS + list) as u64 * WINDOWS_A_LIST + of_list;
                    let address = self.constants as u64 + WINDOWS_AT + which * WINDOW_BYTES;
                    let dwords = WINDOW_DWORDS[of_list as usize % WINDOW_DWORDS.len()];
                    let resource = [1, 0, 0, 0, dwords * 4, 0, 1, 0x10001, 0, 1, 0, 1, 0, 0];
                    let desc = [39, 1, 0x1688, 0, 0, 0, dwords, 0, 1, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
                    crate::descriptor::create_placed_srv(null, &resource, &desc, self.handle(at));
                    at += 1;
                }
            }
        }
    }

    /// What a card fill reads of the card's heap is where a copy of the same address lies.
    fn check_card_source(&self) {
        use windows::core::Interface;
        for address in [self.constants as u64, self.constants as u64 + 0x123_4560] {
            let (buffer, at) = crate::native_r2::source(address, 256).expect("the card's memory");
            let shadow = crate::shadow::find(address, 256).expect("a window over the card's memory");
            assert_eq!((buffer.as_raw(), at), (shadow.buffer.as_raw(), shadow.offset(address)));
        }
    }

    fn send_textures(&self, list: &HostList) {
        let desc: [u32; 10] = [28, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0];
        for &t in &self.textures {
            crate::descriptor::create_srv(std::ptr::null(), t as This, &desc, self.handle(0));
            let view = crate::descriptor::view(self.handle(0)).expect("a texture view");
            super::ready::readable(list, ResourceType::Srv, &view);
        }
        list.close();
    }

    fn buffer_view(&self, n: u64, slot: u32) {
        let address = self.memory as u64 + n * BUFFER_BYTES;
        let resource = [1, 0, 0, 0, BUFFER_BYTES as u32, 0, 1, 0x10001, 0, 1, 0, 1, 0, 0];
        let desc = [0, 1, 0x1688, 0, 0, 0, 64, 16, 0, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, self.handle(slot));
    }

    /// One list, translated: its tables, its submission's second look, its close.
    fn list(&self, list: &HostList, state: &mut State, plans: &[TablePlan], frame: usize, n: usize) -> u64 {
        let ring = frame % RING;
        // As a title list's recording begins: the submission took the state it had, so a new one.
        *state = State::default();
        state.reset(std::ptr::null());
        state.set_heaps(&[self.heap]);
        let mut made = 0u64;
        let (_, held) = crate::list::thin::bench_looks(|| {
            for table in 0..TABLES {
                let shape = shape_of(n, table);
                STORES.set(SHAPES[shape].written != 0);
                state.set_table(true, 0, self.handle(self.firsts[(ring * LISTS + n) * TABLES + table]));
                made += state.tables(list, &plans[shape], true).len() as u64;
            }
        });
        assert!(held, "nothing wrote the title's records during the translation");
        list.close();
        state.tables_done();
        made
    }
}

#[test]
#[ignore = "a measurement, a process of its own with the player's switches: scripts/lab/listbench.py"]
fn list_cost_of_a_frames_tables() {
    let number = |key: &str, other: usize| std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(other);
    let host = host().expect("a hardware host GPU is required");
    crate::descriptor::host::probe_view_limit();
    let threads = number("LISTBENCH_THREADS", 6);
    let frames = number("LISTBENCH_FRAMES", 40);
    let secs = number("LISTBENCH_SECS", 0);
    let title = Title::new();
    // The rate of the counter the thread's cycles are told in.
    // SAFETY: reads the processor's time-stamp counter.
    let ticks = || unsafe { std::arch::x86_64::_rdtsc() };
    let (clock, from) = (std::time::Instant::now(), ticks());
    std::thread::sleep(std::time::Duration::from_millis(200));
    let ticks_a_ms = (ticks() - from) as f64 / (clock.elapsed().as_secs_f64() * 1e3);
    let plans: Vec<TablePlan> = SHAPES
        .iter()
        .map(|s| {
            let used = s.used(title.windows);
            let promoted: Vec<(u8, u32)> = used
                .iter()
                .filter(|u| victory_shader::emit::root_cbv() && u.kind == ResourceType::Cbv)
                .map(|u| (u.slot, u.table_offset_dwords))
                .collect();
            TablePlan::new_with_root_cbvs(&used, &[], &[], &promoted)
        })
        .collect();
    let lists: Vec<HostList> = (0..threads).map(|_| host.new_list().unwrap()).collect();
    // The textures are sent once before the measure, as a title's are long before the frames that
    // sample them: a list that names them all runs.
    title.check_card_source();
    title.send_textures(&lists[0]);
    host.execute(&[&lists[0]]);
    lists[0].reset();
    // Memory read between frames, so that a frame finds its own memory as cold as the title's other work leaves it.
    let mut trash = vec![1u8; number("LISTBENCH_TRASH_MB", 192) << 20];
    let began = std::time::Instant::now();
    let mut results: Vec<(f64, f64)> = Vec::new();
    // The threads live for the whole run (a sampler finds them by name) and wait between frames.
    let (start, done) = (Barrier::new(threads + 1), Barrier::new(threads + 1));
    let next = AtomicUsize::new(0);
    let spent = AtomicU64::new(0);
    let made = AtomicU64::new(0);
    // The frame the threads are to translate (MAX: none any more).
    let at = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for (i, list) in lists.iter().enumerate() {
            let (title, plans, next, spent, made, start, done, at) = (&title, &plans, &next, &spent, &made, &start, &done, &at);
            std::thread::Builder::new()
                .name(format!("victory-list-{i}"))
                .spawn_scoped(scope, move || {
                    crate::cores::keep_many_on_fast_cores("victory-list");
                    let mut state = State::default();
                    loop {
                        start.wait();
                        let frame = at.load(Relaxed);
                        if frame == usize::MAX {
                            break;
                        }
                        loop {
                            let n = next.fetch_add(1, Relaxed);
                            if n >= LISTS {
                                break;
                            }
                            // The thread's own cycles: time another process takes the processor is not counted.
                            let cycles = || crate::flight::dispatch::read().map_or(0, |r| r.cycles);
                            let started = cycles();
                            made.fetch_add(title.list(list, &mut state, plans, frame, n), Relaxed);
                            spent.fetch_add(cycles() - started, Relaxed);
                            list.reset();
                        }
                        done.wait();
                    }
                })
                .unwrap();
        }
        let mut frame = 0;
        loop {
            if (secs != 0 && began.elapsed().as_secs() as usize >= secs) || (secs == 0 && frame >= frames) {
                at.store(usize::MAX, Relaxed);
                start.wait();
                break;
            }
            title.write(frame);
            trash.iter_mut().step_by(64).for_each(|b| *b = b.wrapping_add(1));
            next.store(0, Relaxed);
            spent.store(0, Relaxed);
            made.store(0, Relaxed);
            at.store(frame, Relaxed);
            let wall = std::time::Instant::now();
            start.wait();
            done.wait();
            let wall = wall.elapsed().as_secs_f64() * 1e3;
            let ms = spent.load(Relaxed) as f64 / ticks_a_ms;
            if frame >= 6 {
                results.push((ms, wall));
            }
            if frame < 8 {
                eprintln!("frame {frame}: {ms:.2} ms of thread time, {wall:.2} ms wall, {} of {} tables made afresh", made.load(Relaxed), LISTS * TABLES);
            }
            frame += 1;
        }
    });
    let pick_of = |values: &mut Vec<f64>| {
        values.sort_by(f64::total_cmp);
        (values[values.len() / 4], values[values.len() / 2], values[values.len() * 3 / 4])
    };
    let (q1, median, q3) = pick_of(&mut results.iter().map(|r| r.0).collect());
    let wall = pick_of(&mut results.iter().map(|r| r.1).collect()).1;
    eprintln!(
        "LISTBENCH {} frames, {threads} threads: thread time a frame median {median:.2} ms (quartiles {q1:.2} to {q3:.2}), {:.0} ns a table; wall median {wall:.2} ms",
        results.len(),
        median * 1e6 / (LISTS * TABLES) as f64,
    );
}
