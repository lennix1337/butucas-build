//! What one round of the heaps' records costs in processor time
//! ([`sync_heaps`] and the records pool), on a heap of the game's shape: a
//! round finds `SYNCBENCH_PAGES` (22) changed 64 KiB pages and on each
//! `SYNCBENCH_WRITTEN` (290) records written as bytes in runs of eight (a
//! table's), `SYNCBENCH_NEW` (73) of them records that were not there, most of
//! those in slots a draw read through a table. `SYNCBENCH_ROUNDS_A_FRAME`
//! (15) rounds are a frame: 330 changed pages, 96,000 records written and
//! 24,000 new a frame (diagnostics logs of 19/12; the written ones are the
//! slots told in the run of 05/12). Nothing of the title.
//!
//! With `VICTORY_PORT_DESCRIPTORS=1` each written slot is marked as the
//! title's patched stores mark it (the marking is timed, without the stores'
//! trampoline), the round takes the marks in place of asking for the pages,
//! and the fallback looks at its pages as the frames advance.
//!
//! The time told is the cycles of the calling thread (the heap-sync thread's
//! part) and of the records pool's threads, the threads asleep before each
//! round, as they are in the game. The test executable allocates with
//! mimalloc, as the player does (`lib.rs`). Run it with the player's switches
//! (`apps/victory/play-defaults.txt`) in the environment.

use super::*;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

/// The title's view heap (read in its code): the watch is asked about all of it.
const SLOTS: u32 = 1_245_184;
const PAGE: usize = 1 << 16;

fn number(key: &str, or: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// Handles of this process's threads whose name begins with `part`.
fn threads(part: &str) -> Vec<*mut std::ffi::c_void> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading as th;
    let mut found = Vec::new();
    // SAFETY: a snapshot of our own walked with a sized entry; handles opened here.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let process = th::GetCurrentProcessId();
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..std::mem::zeroed() };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == process {
                let thread = th::OpenThread(th::THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut name = std::ptr::null_mut();
                    let mut keep = false;
                    if th::GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                        keep = String::from_utf16_lossy(std::slice::from_raw_parts(name, len)).starts_with(part);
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

fn cycles(of: &[*mut std::ffi::c_void]) -> u64 {
    of.iter()
        .map(|&t| {
            let mut n = 0;
            // SAFETY: a thread handle kept open, or this thread's own pseudo handle.
            unsafe { QueryThreadCycleTime(t, &mut n) };
            n
        })
        .sum()
}

#[test]
#[ignore = "a measurement, a process of its own with the player's switches in the environment"]
fn round_cost_of_the_heaps_records() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    const MEM_WRITE_WATCH: u32 = 0x20_0000;
    let _host = crate::host::host().expect("a hardware host GPU is required");
    crate::descriptor::host::probe_view_limit();
    let port = crate::port_descriptors::on();
    if port {
        crate::port_descriptors::hooked(0, 0, 6, 6);
    }
    let pages = number("SYNCBENCH_PAGES", 22) as usize;
    let new = number("SYNCBENCH_NEW", 73) as usize;
    let written = (number("SYNCBENCH_WRITTEN", 290) as usize).max(new);
    let a_frame = number("SYNCBENCH_ROUNDS_A_FRAME", 15).max(1) as usize;
    let rounds = number("SYNCBENCH_ROUNDS", 600) as usize;
    let bytes = SLOTS as usize * 32;
    // Low in the address space, as the title's memory is: its records name placed views whole.
    let place = |len: usize, flags: u32| {
        (0x20u64..0x40)
            // SAFETY: a private mapping kept until the process ends.
            .map(|gib| unsafe { VirtualAlloc((gib << 32) as *const _, len, MEM_COMMIT | MEM_RESERVE | flags, PAGE_READWRITE) })
            .find(|at| !at.is_null())
            .expect("memory")
            .cast::<u8>()
    };
    let memory = place(bytes, MEM_WRITE_WATCH);
    let data = place(64 << 20, MEM_WRITE_WATCH);
    #[repr(C)]
    struct Extended {
        desc: [u32; 4],
        placement: [u64; 2],
    }
    let desc = Extended { desc: [0, SLOTS, 1, 0], placement: [memory as u64, bytes as u64] };
    let mut made = std::ptr::null();
    assert_eq!(create_heap(std::ptr::null(), std::ptr::from_ref(&desc.desc).cast(), &crate::object::IUNKNOWN, &mut made), crate::object::S_OK);
    let heap = heap(made);
    let host = heap.host().expect("a host view heap");
    // The records the title writes: two sets of placed buffer views, so that each write is a record not there before.
    let mut record = [[0u8; 32]; 4096];
    for (k, record) in record.iter_mut().enumerate() {
        let at = data as u64 + (k as u64 * 7919 % 3000) * 0x4000 + (k as u64 % 16) * 256;
        let resource = [1, 0, 0, 0, 0x1000, 0, 1, 0x10001, 0, 1, 0, 1, 0, 0];
        let view = [0, 1, 0x1688, 0, 0, 0, 64, 16, 0, 0, at as u32, (at >> 32) as u32, 0, 0, 0, 0];
        create_placed_srv(std::ptr::null(), &resource, &view, record.as_mut_ptr() as u64);
    }
    let per_page = PAGE / 32;
    // Only pages whose slots all have a host slot.
    let total_pages = (host.count().min(SLOTS) as usize * 32) / PAGE;
    let mut turn = 0usize;
    // One round's writes: `pages` pages far apart, on each `written` records
    // in runs of eight, of which `new` change. `told` gets their addresses.
    let write = |turn: usize, told: &mut Vec<u64>| {
        told.clear();
        for p in 0..pages {
            let page = (turn * pages + p) * 7 % total_pages;
            let mut fresh = new;
            for k in 0..written {
                let (run, within) = (k / 8, k % 8);
                let slot = page * per_page + (run * 184 + turn % 7 * 8 + within) % per_page;
                // Spread over the runs: a run's first slots are the ones that change.
                let changes = within < (new * 8).div_ceil(written) && fresh > 0;
                // SAFETY: a record of the heap's memory.
                let at = unsafe { memory.add(slot * 32) };
                if changes {
                    fresh -= 1;
                    let record = &record[(slot + turn * 2048) % record.len()];
                    // SAFETY: as above.
                    unsafe { std::ptr::copy_nonoverlapping(record.as_ptr(), at, 32) };
                    // Most new records are a draw's table's, as in the game.
                    if !(slot + turn).is_multiple_of(8) {
                        host.slot_tabled(slot as u32);
                    }
                } else {
                    // The record the slot had, stored again.
                    // SAFETY: as above.
                    let there = unsafe { at.cast::<[u8; 32]>().read() };
                    // SAFETY: as above.
                    unsafe { at.cast::<[u8; 32]>().write_volatile(there) };
                }
                told.push(at as u64);
            }
        }
    };
    let tsc = || {
        // SAFETY: the time stamp counter.
        unsafe { std::arch::x86_64::_rdtsc() }
    };
    // The marking of a round's writes, in ticks of the counter.
    let mark = |told: &[u64]| {
        if !port {
            return 0;
        }
        let from = tsc();
        for &at in told {
            crate::port_descriptors::mark_as_the_stores_do(at);
        }
        tsc() - from
    };
    let began = std::time::Instant::now();
    // SAFETY: the time stamp counter.
    let from = unsafe { std::arch::x86_64::_rdtsc() };
    std::thread::sleep(std::time::Duration::from_millis(100));
    // SAFETY: as above.
    let per_ms = (unsafe { std::arch::x86_64::_rdtsc() } - from) as f64 / (began.elapsed().as_secs_f64() * 1000.0);
    let mut told = Vec::new();
    // Every page written once, so that the rounds after find pages of records last seen.
    for _ in 0..total_pages / pages + 1 {
        write(turn, &mut told);
        mark(&told);
        turn += 1;
        sync_heaps();
        if turn.is_multiple_of(a_frame) {
            crate::frame::test_advance();
        }
    }
    // The wall of a round's parts: asking the watch, reading and comparing, making.
    let split = || [2, 3, 4].map(|i| SYNC_SPLIT[i].load(std::sync::atomic::Ordering::Relaxed));
    let split_from = split();
    let marks_from = crate::port_descriptors::taken_since();
    let mut marking = 0u64;
    let pool = threads("victory-records");
    // SAFETY: no arguments; this thread's pseudo handle.
    let own = unsafe { windows_sys::Win32::System::Threading::GetCurrentThread().cast() };
    let (mut wall, mut here, mut there) = (0.0, 0u64, 0u64);
    for _ in 0..rounds {
        write(turn, &mut told);
        marking += mark(&told);
        turn += 1;
        // (The helpers asleep, as between the game's rounds.)
        std::thread::sleep(std::time::Duration::from_micros(500));
        let (mine, theirs) = (cycles(&[own]), cycles(&pool));
        let began = std::time::Instant::now();
        sync_heaps();
        wall += began.elapsed().as_secs_f64() * 1000.0;
        here += cycles(&[own]) - mine;
        std::thread::sleep(std::time::Duration::from_micros(300));
        there += cycles(&pool) - theirs;
        if turn.is_multiple_of(a_frame) {
            crate::frame::test_advance();
        }
    }
    let n = rounds as f64;
    let split_to = split();
    let [asking, reading, making] = std::array::from_fn(|i| (split_to[i] - split_from[i]) as f64 / 1e6 / n);
    println!("  split, wall ms a round: asking {asking:.3}, reading and comparing {reading:.3}, making {making:.3}");
    let marking = marking as f64 / per_ms / n;
    if port {
        let [took, takings, ns, missed] = std::array::from_fn(|i| crate::port_descriptors::taken_since()[i] - marks_from[i]);
        println!(
            "  marks: {:.0} slots a taking, {:.3} ms a taking, marking {marking:.3} ms a round; {missed} view records missed",
            took as f64 / takings.max(1) as f64,
            ns as f64 / takings.max(1) as f64 / 1e6
        );
    }
    let [here, there] = [here, there].map(|c| c as f64 / per_ms / n);
    let all = here + there + marking;
    println!(
        "port={} {pages} pages of 64 KiB changed a round, {written} records written and {new} new each, {rounds} rounds, {a_frame} a frame: wall {:.3} ms, thread ms a round {all:.3} (this {here:.3}, pool of {} {there:.3}, marking {marking:.3}), thread ms a frame {:.3}",
        u8::from(port),
        wall / n,
        pool.len(),
        all * a_frame as f64
    );
}
