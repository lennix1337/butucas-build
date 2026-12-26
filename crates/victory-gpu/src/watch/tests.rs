//! Tests of the write watch: opening blocks in runs, written pages reported to
//! every asker, kernel reads into guarded blocks, placeholders and the hooks
//! of the title's mapping calls.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::*;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};
const MEM_WRITE_WATCH: u32 = 0x20_0000;

#[test]
fn blocks_to_open_are_joined_into_runs() {
    let runs = |mut blocks: Vec<usize>| block_runs(&mut blocks);
    assert_eq!(runs(vec![]), []);
    assert_eq!(runs(vec![7]), [(7, 8)]);
    // Out of order, repeated (a block shown at two addresses), and apart.
    assert_eq!(runs(vec![9, 4, 5, 5, 6, 12, 10]), [(4, 7), (9, 11), (12, 13)]);
    assert_eq!(runs(vec![3, 2, 1, 0]), [(0, 4)]);
}

/// One call opens a run of read-only blocks; a run that is not all ours
/// (here: other memory's code protection first) is refused or put back and
/// left to the blocks one by one.
#[test]
fn a_run_of_blocks_is_opened_with_one_call() {
    use windows_sys::Win32::System::Memory::{
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_READONLY, VirtualProtect, VirtualQuery,
    };
    let protection = |at: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        info.Protect
    };
    // SAFETY: four blocks of ours, committed.
    let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * BLOCK, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
    assert_ne!(p, 0);
    let mut old = 0;
    // SAFETY: ours.
    assert_ne!(unsafe { VirtualProtect(p as *const _, 4 * BLOCK, PAGE_READONLY, &mut old) }, 0);
    assert!(open_run(p / BLOCK, p / BLOCK + 4));
    assert!((0..4).all(|i| protection(p + i * BLOCK) == PAGE_READWRITE));
    // The first block is code now: put back, and told not done.
    // SAFETY: ours.
    assert_ne!(unsafe { VirtualProtect(p as *const _, BLOCK, PAGE_EXECUTE_READ, &mut old) }, 0);
    assert!(!open_run(p / BLOCK, p / BLOCK + 4));
    assert_eq!(protection(p), PAGE_EXECUTE_READ);
    // SAFETY: our allocation.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

#[test]
fn a_fed_region_is_answered_by_the_titles_statements_and_not_by_the_kernel() {
    // SAFETY: a fresh write-watched allocation, freed at the end.
    let p = unsafe {
        VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
    } as usize;
    assert_ne!(p, 0);
    let (start, end) = (p, p + 4 * PAGE);
    let _fed = crate::heapfeed::TestFed::new(start, end);
    // The start-up bits (everything is named once) are spent by the first asking.
    let (none, _) = writes(start, end, false).expect("answered");
    // SAFETY: committed pages of ours.
    unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
    // The kernel would report the page; the region is fed and nothing was stated.
    let (_, quiet) = writes(start, end, false).expect("answered");
    assert!(quiet.iter().all(|&(_, w)| w <= none), "{quiet:?}");
    // The title states it.
    crate::heapfeed::written(p + PAGE + 8, 1, crate::heapfeed::Event::Material);
    let (now, after) = writes(start, end, false).expect("answered");
    let new: Vec<_> = after.into_iter().filter(|w| w.1 > none).collect();
    assert_eq!(new, [(p / PAGE + 1, now)]);
    // SAFETY: the allocation above.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

#[test]
fn written_pages_are_reported_to_every_asker() {
    // SAFETY: a fresh write-watched allocation, freed at the end.
    let p = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            4 * PAGE,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        )
    } as usize;
    assert_ne!(p, 0);
    let (start, end) = (p, p + 4 * PAGE);
    // The journal may hold pages of another test's memory that was here.
    let (none, before) = writes(start, end, false).expect("watched");
    assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
    // SAFETY: committed pages of ours.
    unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
    let (now, after) = writes(start, end, false).expect("watched");
    let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
    assert_eq!(new(after), [(p / PAGE + 1, now)]);
    // Another asker after the kernel's bit was cleared still sees it.
    let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
    assert!(later > now);
    assert_eq!(new(again), [(p / PAGE + 1, now)]);
    let mut plain = vec![0u8; PAGE];
    assert!(
        writes(
            plain.as_mut_ptr() as usize,
            plain.as_ptr() as usize + PAGE,
            true
        )
        .is_none()
    );
    // SAFETY: our allocation.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

/// A kernel read into a guarded view block fails; opened first, it
/// lands and the block counts as written.
#[test]
fn kernel_reads_into_guarded_blocks_after_opening() {
    use std::io::{Read, Seek, Write};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
    };
    // SAFETY: a pagefile section of two blocks, mapped read-write.
    let view = unsafe {
        let section = CreateFileMappingW(
            -1isize as _,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            (2 * BLOCK) as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
    };
    assert_ne!(view, 0);
    assert!(guard(view, view + 2 * BLOCK).is_some()); // now read-only
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"from the disk").unwrap();
    // `ReadFile` inside: the kernel writes the view.
    let read = |file: &mut std::fs::File| {
        file.rewind().unwrap();
        // SAFETY: 13 bytes of our view, nothing else refers to them.
        let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
        file.read(into).is_ok_and(|n| n == 13)
    };
    assert!(
        !read(&mut file),
        "the kernel does not fault into our handler"
    );
    writing(view + 100, 13);
    assert!(read(&mut file));
    // SAFETY: the bytes just read.
    let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
    assert_eq!(landed, b"from the disk");
    assert_eq!(
        guard(view, view + 2 * BLOCK),
        Some((view / PAGE..view / PAGE + 1).collect())
    );
    // Before the view goes, as the runtime does: the address may be
    // another test's the moment it is free.
    title_memory_unmapping(view, 2 * BLOCK);
    // SAFETY: our view.
    unsafe {
        UnmapViewOfFile(
            windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                Value: view as *mut _,
            },
        )
    };
}

/// A placeholder of `blocks` blocks, each its own.
fn placeholder(blocks: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a fresh placeholder, split.
    unsafe {
        let p = VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            blocks * BLOCK,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            std::ptr::null_mut(),
            0,
        ) as usize;
        assert_ne!(p, 0);
        for block in 0..blocks - 1 {
            assert_ne!(
                VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                0
            );
        }
        p
    }
}

/// Private memory of `protect` in place of the placeholder of one block.
fn private_at(at: usize, protect: u32) {
    use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
    // SAFETY: our placeholder.
    let got = unsafe {
        VirtualAlloc2(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            at as *const _,
            BLOCK,
            MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
            protect,
            std::ptr::null_mut(),
            0,
        )
    };
    assert_eq!(got as usize, at);
}

fn protection(at: usize) -> u32 {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data the query fills in.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(at as *const _, &mut info, size_of_val(&info));
        info.Protect
    }
}

/// A refresh between the opening of a kernel read's destination and the
/// read itself leaves it open: the read lands, and is seen.
#[test]
fn a_refresh_leaves_open_what_the_kernel_is_writing() {
    use std::io::{Read, Seek, Write};
    use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
    // SAFETY: a pagefile section of two blocks, mapped read-write.
    let view = unsafe {
        let section = CreateFileMappingW(
            -1isize as _,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            (2 * BLOCK) as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
    };
    let at = view.Value as usize;
    assert_ne!(at, 0);
    let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
    assert!(writes(at, at + 2 * BLOCK, true).is_some());
    assert!(published(at, at + 2 * BLOCK) || !light());
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"from the disk").unwrap();
    file.rewind().unwrap();
    let writing = kernel_writing(at + 100, 13);
    // The refresh: the block being written is new to it every time, and
    // stays open; the other is as it was.
    for _ in 0..2 {
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        let (now, found) = writes(at, at + BLOCK, true).expect("a view");
        assert!(found.contains(&(at / PAGE, now)));
        assert!(writable(at) && !writable(at + BLOCK));
        assert!(!published(at, at + BLOCK));
    }
    // SAFETY: 13 bytes of our view, nothing else refers to them.
    let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
    assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
    assert_eq!(into, b"from the disk");
    drop(writing);
    // Seen by the next refresh, and guarded again.
    assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
    assert!(!writable(at));
    assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
    title_memory_unmapping(at, 2 * BLOCK);
    // SAFETY: our view.
    unsafe { UnmapViewOfFile(view) };
}

/// A hole the kernel is to write is no known hole meanwhile, nor is one
/// the runtime has begun to change; after that it is again.
#[test]
fn what_is_left_alone_is_no_known_hole() {
    let p = placeholder(3);
    let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
    let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
    ask();
    let holes = known_holes();
    assert!((0..3).all(known) == holes);
    let writing = kernel_writing(p + BLOCK + 5, 100);
    for _ in 0..2 {
        assert!(known(0) == holes && !known(1) && known(2) == holes);
        let (now, written) = ask();
        assert!(written.contains(&(p / PAGE + 1, now)));
        assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
    }
    assert!(!guards().held.contains(p / BLOCK + 1));
    drop(writing);
    ask();
    assert!((0..3).all(known) == holes);
    {
        let _changing = title_memory_remapping();
        title_memory_unmapping(p, BLOCK);
        ask();
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
    }
    ask();
    assert!((0..3).all(known) == holes);
    title_memory_freed(p, BLOCK);
    assert!(!known(0) && !guards().held.contains(p / BLOCK));
    title_memory_unmapping(p, 3 * BLOCK);
    // SAFETY: our placeholders.
    unsafe {
        for block in 0..3 {
            VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
        }
    }
}

/// A refresh during a change of mapping guards nothing the runtime has
/// begun to unmap: no note of it stays behind.
#[test]
fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
    use windows_sys::Win32::System::Memory::CreateFileMappingW;
    // SAFETY: a pagefile section of a block.
    let section =
        unsafe { CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null()) };
    assert!(!section.is_null());
    let at = view_kept(section, 0, BLOCK);
    assert!(writes(at, at + BLOCK, true).is_some());
    let changing = title_memory_remapping();
    title_memory_unmapping(at, BLOCK);
    assert!(writes(at, at + BLOCK, true).is_some());
    {
        let g = guards();
        assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
    }
    assert!(!published(at, at + BLOCK));
    unmap_keeping(at);
    drop(changing);
    release_address(at, BLOCK);
    assert!(!guards().left_alone(at / BLOCK));
}

/// Memory at an address where blocks were guarded or absent is not
/// taken for them: code stays code, private memory is not guarded.
#[test]
fn other_memory_at_a_guarded_address_keeps_its_protection() {
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let p = placeholder(3);
    // SAFETY: a section's block in place of the first placeholder.
    let view = unsafe {
        let section =
            CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
        assert!(!section.is_null());
        MapViewOfFile3(
            section,
            GetCurrentProcess(),
            p as *const _,
            0,
            BLOCK,
            MEM_REPLACE_PLACEHOLDER,
            PAGE_READWRITE,
            std::ptr::null_mut(),
            0,
        )
    };
    assert_eq!(view.Value as usize, p);
    // One block guarded, two absent.
    assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
    // Not told of what comes: the view goes, code is there; and private
    // memory in the holes.
    // SAFETY: our view.
    assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
    private_at(p, PAGE_EXECUTE_READ);
    private_at(p + BLOCK, PAGE_READWRITE);
    private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
    // (The runtime's allocations it tells of, or the holes stay known.)
    title_memory_allocated(p + BLOCK, 2 * BLOCK);
    let as_made = || {
        assert_eq!(protection(p), PAGE_EXECUTE_READ);
        assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
        assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
    };
    let holes = [p / PAGE + 1, p / PAGE + 2];
    for _ in 0..2 {
        let written = guard(p, p + 3 * BLOCK).expect("as a view");
        assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
        as_made();
        let g = guards();
        assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
    }
    writing(p, BLOCK);
    as_made();
    title_memory_unmapping(p, 3 * BLOCK);
    // SAFETY: our allocations.
    unsafe {
        for block in 0..3 {
            VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
        }
    }
}

/// Memory the title frees leaves no note of its blocks, whether it names
/// its length or the allocation.
#[test]
fn freed_memory_leaves_no_notes() {
    let p = placeholder(3);
    let noted = |block: usize| {
        let g = guards();
        let block = p / BLOCK + block;
        g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
    };
    assert!(guard(p, p + 3 * BLOCK).is_some());
    assert!(noted(0) && noted(1) && noted(2));
    // The middle allocation.
    title_memory_freed(p + BLOCK, 0);
    assert!(noted(0) && !noted(1) && noted(2));
    title_memory_freed(p, BLOCK);
    assert!(!noted(0) && noted(2));
    // Nothing noted there: nothing to do, and nothing beside it.
    title_memory_freed(p + BLOCK, 0);
    assert!(noted(2));
    title_memory_freed(p + 2 * BLOCK, 0);
    assert!(!noted(2));
    // SAFETY: our placeholders.
    unsafe {
        for block in 0..3 {
            VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
        }
    }
}

/// [`tight`]: ranges join when near or in one kernel page table, and
/// not across a gap that the spans' 8 MiB would have walked.
#[test]
fn tight_ranges_join_only_near_or_in_one_page_table() {
    let t = KERNEL_TABLE;
    // In the page table where the run ends, however far.
    assert!(joins(5 * t + 1, 6 * t - 1, 0, true));
    // The next page table: only within the gap.
    assert!(!joins(5 * t + 1, 6 * t, 0, true));
    assert!(joins(5 * t + 1, 6 * t, t, true));
    // A run that ends where a table ends is not in the next one.
    assert!(!joins(6 * t, 6 * t + 1, 0, true));
    // As before without the switch.
    assert!(joins(1, 1 + AHEAD_GAP, AHEAD_GAP, false));
    assert!(!joins(1, 2 + AHEAD_GAP, AHEAD_GAP, false));
    // Ranges that share pages are one, those that only meet are not
    // (a reservation may end there), in order.
    let at = 0x7ff1_0000_0000usize;
    let joined = tight_ranges(&[
        (at + 5 * PAGE, at + 6 * PAGE),
        (at + 100, at + PAGE + 1),
        (at + PAGE + 10, at + 2 * PAGE),
        (at + 2 * PAGE, at + 3 * PAGE),
        (at + 9 * PAGE, at + 9 * PAGE),
    ]);
    assert_eq!(joined, [(at, at + 2 * PAGE), (at + 2 * PAGE, at + 3 * PAGE), (at + 5 * PAGE, at + 6 * PAGE)]);
}

/// With [`tight`] a submission's one asking walks the ranges it is given
/// and not the memory between them: a page written there is still the
/// kernel's to report. What the ranges hold that was written is noted.
/// Serializes tests that drive the process-wide `ask_once`/`ask_ahead`
/// submission state (which in production has one submitting thread).
pub(super) static ASK_ONCE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// These fixtures assert process-wide journal invariants, including the
// absence of unrelated standings and an unchanged global asking number.
// The submission mutex cannot prevent other tests' remaps or writes.
// Run only the selected fixture in a fresh copy of this test executable;
// its own scoped threads still exercise the real concurrent journal.
fn isolated_journal(name: &str, fixture: impl FnOnce()) {
    const CASE: &str = "VICTORY_WATCH_JOURNAL_TEST_CASE";
    const DONE: &str = "VICTORY_WATCH_JOURNAL_FIXTURE_COMPLETED";
    if std::env::var(CASE).as_deref().ok() == Some(name) {
        fixture();
        // libtest may print the test's name without a trailing newline.
        println!("\n{DONE}:{name}");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CASE, name)
        .output()
        .expect("start isolated journal test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // libtest also exits successfully when the filter matches zero tests.
    let completed = format!("{DONE}:{name}");
    assert!(
        output.status.success() && stdout.lines().any(|line| line == completed),
        "isolated journal fixture {name}: {}\n{stdout}\n{stderr}", output.status,
    );
}

struct WatchedAllocation(usize);

impl WatchedAllocation {
    fn new(pages: usize) -> Self {
        // SAFETY: a fresh write-watched allocation owned by the fixture.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), pages * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(at, 0);
        Self(at)
    }
}

impl Drop for WatchedAllocation {
    fn drop(&mut self) {
        // SAFETY: this fixture owns the allocation; its asking guards
        // and scoped threads have ended before the allocation is freed.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

struct TestStanding(u64);

impl Drop for TestStanding {
    fn drop(&mut self) {
        end_standing(self.0);
    }
}

struct TestOnce;

impl Drop for TestOnce {
    fn drop(&mut self) {
        ask_once_end();
    }
}

struct TestCarry(u64);

impl Drop for TestCarry {
    fn drop(&mut self) {
        // The borrowed journal asking must end before its own standing.
        ask_once_end();
        carry_end(self.0);
    }
}

#[test]
fn a_tight_asking_leaves_the_memory_between_its_ranges_alone() {
    let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    const LEN: usize = 8 << 20;
    // SAFETY: a fresh write-watched allocation, freed at the end.
    let p = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) }
        as usize;
    assert_ne!(p, 0);
    let (a, between, b) = (p, p + (3 << 20), p + (6 << 20));
    // SAFETY: committed pages of ours.
    unsafe {
        for at in [a, between, b] {
            (at as *mut u8).write_volatile(1);
        }
    }
    TIGHT_IN_TEST.set(Some(Some(0)));
    // (6 MiB apart: the spans' gap would join them, and walk `between`.)
    ask_once(&[(a, a + PAGE), (b, b + PAGE)]);
    let (_, written) = writes(a, a + PAGE, false).expect("write-watched");
    ask_once_end();
    TIGHT_IN_TEST.set(None);
    assert!(written.iter().any(|w| w.0 == a / PAGE && w.1 > 0), "the write in the range was noted");
    let still = {
        let _held = Asking::hold(between / PAGE, between / PAGE + 1);
        kernel_written(between / PAGE, between / PAGE + 1).expect("write-watched")
    };
    assert_eq!(still.len(), 1, "the page between the ranges was asked about");
    // SAFETY: our allocation.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

/// Two submissions' askings stand beside each other, each answering for
/// its own ranges under its own number: a page the title wrote between
/// the first asking and the second, in the first's range, is answered
/// under the first's number (which is older than the write), not the
/// second's; ending one leaves the other; and once none holds the range
/// the kernel finds the write and notes it above both numbers.
#[test]
fn askings_beside_each_other_answer_under_their_own_numbers() {
    isolated_journal("watch::tests::askings_beside_each_other_answer_under_their_own_numbers", check_askings_beside_each_other);
}

fn check_askings_beside_each_other() {
    let memory = WatchedAllocation::new(8);
    let p = memory.0;
    let (a, b) = ([(p, p + 2 * PAGE)], [(p + 4 * PAGE, p + 6 * PAGE)]);
    let ha = TestStanding(standing_in(&a));
    // After A's asking, in A's range, before B's.
    // SAFETY: a committed page of ours.
    unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
    let hb = TestStanding(standing_in(&b));
    assert!(ha.0 != 0 && hb.0 != 0 && ha.0 != hb.0);
    let (na, noted_a) = writes(p, p + 2 * PAGE, false).expect("watched");
    let (nb, _) = writes(p + 4 * PAGE, p + 6 * PAGE, false).expect("watched");
    assert!(na < nb, "A's range is answered under A's number ({na}), not B's ({nb})");
    assert!(noted_a.iter().all(|&(_, at)| at <= na), "nobody noted the write yet: {noted_a:?}");
    // B ends: A's range is still answered from the journal, as before.
    drop(hb);
    assert_eq!(writes(p, p + 2 * PAGE, false).map(|a| a.0), Some(na));
    // A ends: the kernel is asked, and finds the write.
    drop(ha);
    assert!(journal().standings.is_empty());
    let (n3, found) = writes(p, p + 2 * PAGE, false).expect("watched");
    assert!(n3 > nb, "{n3} is not after {nb}");
    assert!(found.iter().any(|&(page, at)| page == p / PAGE + 1 && at > nb), "the write is noted above both askings: {found:?}");
}

/// A thread in the mode of [`alongside`] leaves the journal's one asking
/// alone (and ends only its own), and its `wrote` moves only its own
/// number.
#[test]
fn a_thread_beside_leaves_the_journals_one_asking_alone() {
    isolated_journal("watch::tests::a_thread_beside_leaves_the_journals_one_asking_alone", check_thread_beside);
}

fn check_thread_beside() {
    let memory = WatchedAllocation::new(8);
    let p = memory.0;
    let (single, own) = ([(p, p + 2 * PAGE)], [(p + 4 * PAGE, p + 6 * PAGE)]);
    let single_asking = TestOnce;
    ask_once(&single);
    assert!(journal().kept);
    let n_single = journal().ahead_asked;
    let n_own = std::thread::scope(|s| {
        s.spawn(|| {
            let _beside = alongside();
            ask_once(&own);
            let n = journal().standings.iter().map(|s| s.number).max().expect("a standing asking");
            // Its own writes move its own number, not the single asking's.
            wrote(p + 4 * PAGE, 8);
            let after = journal().standings.iter().map(|s| s.number).max().unwrap();
            assert!(after > n, "{after} is not after {n}");
            assert_eq!(journal().ahead_asked, n_single);
            // (Dropped with the guard: the thread's asking ends.)
            after
        })
        .join()
        .unwrap()
    });
    assert!(n_own > n_single);
    assert!(journal().kept, "the single asking stands");
    assert_eq!(journal().ahead_asked, n_single);
    assert!(journal().standings.is_empty(), "the thread's own ended with it");
    drop(single_asking);
    assert!(!journal().kept);
}

/// Beside others, a thread's standing asking is the submission's one
/// asking: a flush's `ask_ahead` makes no asking of the kernel (no new
/// number) and `ask_ahead_done` leaves the journal's ranges alone, as with
/// the journal's `kept` in the serial run.
#[test]
fn a_flush_after_a_standing_asking_asks_nothing() {
    isolated_journal("watch::tests::a_flush_after_a_standing_asking_asks_nothing", check_flush_after_standing);
}

fn check_flush_after_standing() {
    let memory = WatchedAllocation::new(8);
    let p = memory.0;
    let ranges = [(p, p + PAGE), (p + 2 * PAGE, p + 3 * PAGE), (p + 5 * PAGE, p + 6 * PAGE)];
    std::thread::scope(|s| {
        s.spawn(|| {
            let _beside = alongside();
            ask_once(&ranges);
            assert!(once_stands());
            let (asked, ahead_asked) = (ASKED.load(std::sync::atomic::Ordering::Relaxed), journal().ahead_asked);
            ask_ahead(&ranges);
            ask_ahead_done();
            assert_eq!(ASKED.load(std::sync::atomic::Ordering::Relaxed), asked, "the flush asked the kernel again");
            assert_eq!(journal().ahead_asked, ahead_asked);
        })
        .join()
        .unwrap();
    });
    assert!(!once_stands());
}

/// A write between another thread's asking about a range and the second
/// part of a submission's one asking is later than what that thread
/// copied.
#[test]
fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
    let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: a fresh write-watched allocation, freed at the end.
    let p = unsafe {
        VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
    } as usize;
    assert_ne!(p, 0);
    // One range: `ask_ahead` leaves it.
    let ranges = [(p, p + 4 * PAGE)];
    ask_ahead(&ranges);
    let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
    // SAFETY: committed pages of ours.
    unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
    ask_rest(&ranges, false);
    let last = journal().notes.range(p / PAGE + 1, p / PAGE + 2).first().map(|n| n.1);
    ask_once_end();
    assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
    // SAFETY: our allocation.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

/// A carried asking (`VICTORY_ASK_LINE`) answers a later submission whose
/// ranges it holds, under its own number: what was written before it is in
/// the notes, what a told landing writes after it is noted above that
/// number, and what the title writes after it is found by the asking that
/// follows it (no bit was reset), above every number a copy could have been
/// stamped with on the carried answers.
#[test]
fn a_carried_asking_leaves_no_write_unnoticed() {
    isolated_journal("watch::tests::a_carried_asking_leaves_no_write_unnoticed", check_carried_asking);
}

fn check_carried_asking() {
    let memory = WatchedAllocation::new(16);
    let p = memory.0;
    let page = |n: usize| p + n * PAGE;
    let (a, b) = ((page(0), page(4)), (page(4), page(8)));
    let write = |n: usize| {
        // SAFETY: a committed page of ours.
        unsafe { (page(n) as *mut u8).write_volatile(1) };
    };
    // Written before the asking, in both lists' ranges.
    write(1);
    write(5);
    let carried = TestCarry(carry_ask(&[a, b]));
    let handle = carried.0;
    assert_ne!(handle, 0);
    // The first submission: answered under the carried asking's number.
    let (n1, found) = writes(a.0, a.1, false).expect("watched");
    assert!(found.iter().any(|&(pg, at)| pg == page(1) / PAGE && at <= n1 && at > 0), "page 1 is noted: {found:?}");
    ask_once_end();
    assert!(!journal().kept);
    // After the asking: a told landing in the first range, a write of the
    // title in the second (the kernel's bit for it stays set).
    writing_as(writers::Writer::Landed, page(2), 8);
    write(6);
    // The second submission is answered from the journal, under the same
    // number, and does not ask the kernel.
    assert!(carry_use(handle));
    let asked = ASKED.load(std::sync::atomic::Ordering::Relaxed);
    let (n2, found_b) = writes(b.0, b.1, false).expect("watched");
    assert_eq!(n2, n1, "the same number as the asking made");
    assert_eq!(ASKED.load(std::sync::atomic::Ordering::Relaxed), asked, "the carried asking asked the kernel again");
    assert!(found_b.iter().any(|&(pg, _)| pg == page(5) / PAGE), "page 5 was written before the asking: {found_b:?}");
    let (_, found_a) = writes(a.0, a.1, false).expect("watched");
    assert!(
        found_a.iter().any(|&(pg, at)| pg == page(2) / PAGE && at > n1),
        "a told landing is noted above the carried number: {found_a:?}"
    );
    drop(carried);
    // Nothing stands: the kernel is asked and finds the late write, above
    // every number a copy taken on the carried answers carries.
    let (n3, found_late) = writes(b.0, b.1, false).expect("watched");
    assert!(n3 > n1);
    assert!(found_late.iter().any(|&(pg, at)| pg == page(6) / PAGE && at > n1), "page 6 is found: {found_late:?}");
    assert!(!carry_use(handle), "an ended asking is not used");
}

#[test]
fn an_invalidated_carried_asking_is_cleaned_up_on_unwind() {
    isolated_journal("watch::tests::an_invalidated_carried_asking_is_cleaned_up_on_unwind", || {
        struct ExpectedUnwind;
        let memory = WatchedAllocation::new(4);
        let p = memory.0;
        let result = std::panic::catch_unwind(|| {
            let carried = TestCarry(carry_ask(&[(p, p + 4 * PAGE)]));
            assert_ne!(carried.0, 0);
            assert!(carry_use(carried.0));
            // The same global invalidation that an unrelated mapping
            // change publishes, from another thread.
            std::thread::scope(|s| s.spawn(carry_break).join().unwrap());
            assert!(!carry_use(carried.0));
            std::panic::panic_any(ExpectedUnwind);
        });
        assert!(result.unwrap_err().is::<ExpectedUnwind>());
        assert!(!journal().kept);
        assert!(journal().standings.is_empty());
        assert_eq!(CARRIES.load(std::sync::atomic::Ordering::Acquire), 0);
    });
}

/// What the carried asking saves, in kernel time: 9 submissions a frame
/// over a 192 MiB heap write-watched with the title's threads running (6
/// spinning, so that a flush of the page tables reaches their cores) and
/// 1,500 pages written a frame, spread; each submission asked alone, or
/// three at a time as the line allows. Run by hand: `cargo test --profile
/// quick -p victory-gpu --lib carried_asking_microbench -- --ignored
/// --nocapture`.
#[test]
#[ignore = "a measurement"]
fn carried_asking_microbench() {
    let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    const HEAP: usize = 192 << 20;
    const GROUPS: usize = 9;
    // SAFETY: a fresh write-watched allocation, freed at the end.
    let p = unsafe { VirtualAlloc(std::ptr::null(), HEAP, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
    assert_ne!(p, 0);
    let pages = HEAP / PAGE;
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut seed = 12345u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    // Each group's ranges: 24 pieces of 64 KiB to 2 MiB in the heap, as a
    // submission's spans are.
    let groups: Vec<Vec<(usize, usize)>> = (0..GROUPS)
        .map(|_| {
            (0..24)
                .map(|_| {
                    let at = next(pages - 600);
                    (p + at * PAGE, p + (at + 16 + next(500)) * PAGE)
                })
                .collect()
        })
        .collect();
    let mut run = |carry: usize| -> (f64, u64) {
        let mut total = std::time::Duration::ZERO;
        let mut kernel = 0;
        for _ in 0..40 {
            let mut g = 0;
            while g < GROUPS {
                // The title writes between submissions: ~170 pages.
                for _ in 0..170 {
                    // SAFETY: committed memory of ours.
                    unsafe { ((p + next(pages) * PAGE) as *mut u8).write_volatile(1) };
                }
                let before = ASKED.load(std::sync::atomic::Ordering::Relaxed);
                let began = std::time::Instant::now();
                let upto = (g + carry).min(GROUPS);
                let all: Vec<(usize, usize)> = groups[g..upto].iter().flatten().copied().collect();
                if carry == 1 {
                    ask_once(&all);
                    ask_once_end();
                } else {
                    let handle = carry_ask(&all);
                    ask_once_end();
                    carry_end(handle);
                }
                total += began.elapsed();
                kernel += ASKED.load(std::sync::atomic::Ordering::Relaxed) - before;
                g = upto;
            }
        }
        (total.as_secs_f64() * 1e3 / 40.0, kernel / 40)
    };
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        for carry in [1, 2, 3, 4, 1] {
            let (ms, kernel) = run(carry);
            eprintln!("{carry} submissions to an asking: {ms:.2} ms a frame, {kernel} kernel askings a frame");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    // SAFETY: our allocation.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

/// The runtime maps a view and then tells us; a copy's refresh on another
/// thread can guard it in between. Told, it is the title's to write: a
/// block left read-only and forgotten would be an access violation in
/// title code.
#[test]
fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
    };
    // SAFETY: a pagefile section of two blocks, mapped read-write; the
    // view holds it.
    let view = unsafe {
        let section = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            (2 * BLOCK) as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
        CloseHandle(section);
        view
    };
    let at = view.Value as usize;
    assert_ne!(at, 0);
    // The refresh, then the runtime's word.
    assert!(guard(at, at + 2 * BLOCK).is_some());
    assert!(!writable(at) && !writable(at + BLOCK));
    title_memory_remapped(at, 2 * BLOCK);
    assert!(writable(at) && writable(at + BLOCK));
    // SAFETY: inside the view; a fault would end the process.
    unsafe { ((at + 8) as *mut u8).write_volatile(1) };
    // Looked at again as new, and guarded again.
    assert_eq!(
        guard(at, at + 2 * BLOCK),
        Some((at / PAGE..at / PAGE + 2).collect())
    );
    assert!(!writable(at));
    title_memory_unmapping(at, 2 * BLOCK);
    // SAFETY: our view.
    unsafe { UnmapViewOfFile(view) };
}

#[test]
fn writes_in_partly_committed_view_blocks_are_reported() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        SEC_RESERVE, UnmapViewOfFile,
    };

    const SIZE: usize = 3 * BLOCK;
    struct View(MEMORY_MAPPED_VIEW_ADDRESS);
    impl Drop for View {
        fn drop(&mut self) {
            title_memory_unmapping(self.0.Value as usize, SIZE);
            // SAFETY: our view is still mapped.
            unsafe { UnmapViewOfFile(self.0) };
        }
    }
    // SAFETY: a new reserved pagefile section. The view holds its own
    // reference after we close the handle, including on assertion failure.
    let view = unsafe {
        let section = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE | SEC_RESERVE,
            0,
            SIZE as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
        CloseHandle(section);
        assert!(!view.Value.is_null());
        View(view)
    };
    let start = view.0.Value as usize;
    let commit = |at: usize, len| {
        // SAFETY: these pages belong to our reserved view.
        let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
        assert_eq!(committed as usize, at);
    };
    let early = start + BLOCK + 3 * KERNEL_PAGE;
    let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
    commit(start, BLOCK);
    commit(early, KERNEL_PAGE);
    let refresh = || guard(start, start + SIZE).unwrap();
    assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
    // The last block is still entirely reserved.
    assert!(!refresh().contains(&(late / PAGE)));

    commit(late, KERNEL_PAGE); // Ordinary commit, without a runtime mapping notification.
    for at in [early, late] {
        assert!(writable(at));
        // SAFETY: each address is inside its committed read-write page.
        unsafe { (at as *mut u8).write_volatile(1) };
    }
    assert_eq!(refresh(), [early / PAGE, late / PAGE]);
}

/// A range of view memory whose first block is not mapped is a view
/// all the same: its blocks are reported once, then the ones written
/// or mapped since.
#[test]
fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
        MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
        VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a fresh placeholder of three blocks and a pagefile
    // section of three; the middle block is mapped first.
    let (p, section) = unsafe {
        let p = VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            3 * BLOCK,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            std::ptr::null_mut(),
            0,
        ) as usize;
        assert_ne!(p, 0);
        let section = CreateFileMappingW(
            -1isize as _,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            (3 * BLOCK) as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        (p, section)
    };
    let map = |block: usize| {
        // SAFETY: splits the placeholder at the block and maps the
        // section's block there.
        let view = unsafe {
            VirtualFree(
                (p + block * BLOCK) as *mut _,
                BLOCK,
                MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
            );
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                (p + block * BLOCK) as *const _,
                (block * BLOCK) as u64,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p + block * BLOCK);
        view
    };
    let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
    let all: Vec<usize> = (0..3).flat_map(pages).collect();
    // Nothing mapped at all: a view with every block absent.
    assert!(is_view(p, p + 3 * BLOCK));
    let middle = map(1);
    title_memory_remapped(p + BLOCK, BLOCK);
    // The range begins in the placeholder, its middle block is a view.
    assert!(is_view(p, p + 3 * BLOCK));
    assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
    assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
    // SAFETY: inside the mapped middle block.
    unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
    assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
    let first = map(0);
    title_memory_remapped(p, BLOCK);
    assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
    assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
    // Memory of ours that is no view stays none.
    let mut local = [0u8; 16];
    let at = local.as_mut_ptr() as usize;
    assert!(!is_view(at, at + local.len()));
    title_memory_unmapping(p, 3 * BLOCK);
    // SAFETY: our views and placeholder.
    unsafe {
        UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
        UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
        for block in 0..3 {
            VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
        }
        windows_sys::Win32::Foundation::CloseHandle(section);
    }
}

/// Blocks of a placeholder between views are reported once, then not
/// again (they cannot be guarded) until the runtime maps them.
#[test]
fn unmapped_blocks_are_reported_once_until_mapped() {
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
        MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
        VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a fresh placeholder of three blocks and a pagefile
    // section of two; block 0 shows the section's first block, as the
    // runtime maps physical pages.
    let (p, section) = unsafe {
        let p = VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            3 * BLOCK,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            std::ptr::null_mut(),
            0,
        ) as usize;
        assert_ne!(p, 0);
        let section = CreateFileMappingW(
            -1isize as _,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            (2 * BLOCK) as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        (p, section)
    };
    let map = |block: usize| {
        // SAFETY: splits the placeholder at the block and maps the
        // section's block there.
        let view = unsafe {
            VirtualFree(
                (p + block * BLOCK) as *mut _,
                BLOCK,
                MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
            );
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                (p + block * BLOCK) as *const _,
                (block * BLOCK) as u64,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p + block * BLOCK);
        view
    };
    let first = map(0);
    let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
    let all: Vec<usize> = (0..3).flat_map(pages).collect();
    assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
    assert_eq!(
        guard(p, p + 3 * BLOCK),
        Some(Vec::new()),
        "nothing written since"
    );
    let second = map(1);
    title_memory_remapped(p + BLOCK, BLOCK);
    assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
    assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
    title_memory_unmapping(p, 3 * BLOCK);
    // SAFETY: our views and placeholder.
    unsafe {
        UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
        UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
        for block in 0..3 {
            VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
        }
        windows_sys::Win32::Foundation::CloseHandle(section);
    }
}

/// A view of `bytes` of `section` from `offset`, mapped into a placeholder
/// of its own (as the runtime maps title memory). Unmapped by
/// [`unmap_keeping`] it leaves its address ours, so that no other test
/// maps something there while a change of mapping that names the address
/// is under way ([`Guards::changing`] holds it until the change is done:
/// memory a test mapped there meanwhile would be left alone by every
/// asking). Freed by [`release_address`] after the change.
pub(super) fn view_kept(section: *mut std::ffi::c_void, offset: u64, bytes: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a fresh placeholder, replaced by a view of the section.
    unsafe {
        let at = VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            bytes,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            std::ptr::null_mut(),
            0,
        );
        assert!(!at.is_null(), "{}", std::io::Error::last_os_error());
        let view = MapViewOfFile3(
            section,
            GetCurrentProcess(),
            at,
            offset,
            bytes,
            MEM_REPLACE_PLACEHOLDER,
            PAGE_READWRITE,
            std::ptr::null_mut(),
            0,
        );
        assert_eq!(view.Value, at, "{}", std::io::Error::last_os_error());
        at as usize
    }
}

/// The view of [`view_kept`] is unmapped, and its address is a placeholder
/// of ours again.
pub(super) fn unmap_keeping(view: usize) {
    use windows_sys::Win32::System::Memory::{
        MEM_PRESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a view of ours.
    let done = unsafe {
        UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }, MEM_PRESERVE_PLACEHOLDER)
    };
    assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
}

/// What the title's bytes put in beside a guard left noted for the blocks
/// of `[at, at + bytes)` ([`BESIDE`]), which no asking took, is forgotten:
/// it is of the view there, and the next memory at the address would be
/// told as written by it, whatever test it is of. (Every view of a page
/// is noted, so one that goes while another test's thread puts bytes in
/// beside its own guard is noted too.)
fn forget_beside(at: usize, bytes: usize) {
    (at / BLOCK..(at + bytes).div_ceil(BLOCK)).for_each(|block| BESIDE.clear(block));
}

/// The placeholder [`unmap_keeping`] left is given back.
pub(super) fn release_address(at: usize, bytes: usize) {
    forget_beside(at, bytes);
    // SAFETY: our placeholder.
    assert_ne!(unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) }, 0);
}

/// A pagefile section mapped twice: two views of the same physical
/// pages, the second left for the test; the section handle, the two
/// addresses.
pub(super) fn two_views(bytes: usize) -> (usize, usize, usize) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
    };
    // SAFETY: a fresh pagefile section, mapped twice; the views keep
    // the section alive and the handle is closed by the caller.
    unsafe {
        let section = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            bytes as u32,
            std::ptr::null(),
        );
        assert!(!section.is_null());
        let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
        let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
        assert_ne!(one, 0);
        assert_ne!(two, 0);
        crate::inplace::title_memory_view(one, bytes, section as usize, 0);
        crate::inplace::title_memory_view(two, bytes, section as usize, 0);
        (section as usize, one, two)
    }
}

/// The section of [`two_views`] is closed and its views unmapped; the
/// guard is told they are gone first.
pub(super) fn drop_views(section: usize, views: &[usize], bytes: usize) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
    for &view in views {
        title_memory_remapped(view, bytes);
        forget_beside(view, bytes);
        // SAFETY: a view of the section mapped by `two_views`.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: view as *mut _,
            })
        };
    }
    // SAFETY: the section's last reference.
    unsafe { CloseHandle(section as *mut std::ffi::c_void) };
}

/// The title wrote the pages of a guarded texture through another view
/// of them: the fault at that view is the guard's to see, and the
/// guarded view's next check reports the pages written.
#[test]
fn a_write_through_another_view_is_reported_at_the_guarded_one() {
    const SIZE: usize = 2 * BLOCK;
    let (section, guarded, other) = two_views(SIZE);
    let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
    // The first check takes it in (and every view of its pages).
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
    assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
    // Writing through the other view faults into the handler, which
    // opens that view and the guarded one: the next check sees it.
    // SAFETY: the second view, read-write once the handler has opened it.
    unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
    assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
    drop_views(section, &[guarded, other], SIZE);
}

/// A view of guarded pages is mapped anew: it is writable, so the
/// guarded view checks its pages again (and guards the new view).
#[test]
fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
    const SIZE: usize = 2 * BLOCK;
    let (section, guarded, other) = two_views(SIZE);
    let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
    assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
    title_memory_remapped(other, SIZE);
    crate::inplace::title_memory_view(other, SIZE, section, 0);
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
    assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
    drop_views(section, &[guarded, other], SIZE);
}

/// A write of the runtime's own, told at one view of the pages
/// (`writing`): the other views' next checks report the pages written.
#[test]
fn a_write_told_at_one_view_is_reported_at_the_others() {
    const SIZE: usize = 2 * BLOCK;
    let (section, guarded, other) = two_views(SIZE);
    let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
    assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
    writing(other + BLOCK, BLOCK);
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
    assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
    // Half a page and the next: both blocks, not just the first's.
    writing(other + BLOCK / 2, BLOCK);
    assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
    drop_views(section, &[guarded, other], SIZE);
}

/// Both views of the pages are checked, each for a copy of its own
/// (the title shows one physical page at several addresses, and each
/// address has its host copy): a write through either is reported at
/// both, whichever is checked first. Guarding the pages for the first
/// view's check must not note the second view clean, or its copy would
/// keep the bytes from before the write.
#[test]
fn a_write_is_reported_at_every_checked_view() {
    const SIZE: usize = 2 * BLOCK;
    let (section, one, two) = two_views(SIZE);
    let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
    assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
    assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
    assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
    assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
    // SAFETY: the second view, read-write once the handler has opened it.
    unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
    assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
    assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
    // SAFETY: the first view, as above.
    unsafe { ((one + 8) as *mut u8).write(1) };
    assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
    assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
    assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
    assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
    drop_views(section, &[one, two], SIZE);
}

/// A write opens the view it goes through and no other: the others stay
/// read-only, are told as written, and take writes of their own.
#[test]
fn a_write_opens_the_view_it_goes_through() {
    let (section, one, two) = two_views(BLOCK);
    let page = |view: usize| view / PAGE;
    for view in [one, two] {
        assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
    }
    // SAFETY (all): a view, opened by the handler.
    unsafe { ((two + 8) as *mut u8).write(1) };
    assert!(writable(two) && !writable(one));
    unsafe { ((one + 8) as *mut u8).write(1) };
    assert!(writable(two) && writable(one));
    assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
    assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
    // Written at the view that was left as it was, after the other.
    unsafe { ((two + 8) as *mut u8).write(1) };
    assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
    assert!(!writable(two) && !writable(one));
    assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
    // Of a page that was told at one view, a kernel write to the other
    // finds it open.
    unsafe { ((two + 8) as *mut u8).write(1) };
    assert!(!writable(one));
    writing(one, 8);
    assert!(writable(one));
    drop_views(section, &[one, two], BLOCK);
}

/// A block the title has just written is not made read-only, and is told
/// as written at each asking, at every view of it, until it has rested.
#[test]
fn a_block_just_written_rests() {
    let (section, one, two) = two_views(BLOCK);
    let page = one / PAGE;
    let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
    assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
    rests(true);
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
    // SAFETY (all): a view, opened by the handler.
    unsafe { ((two + 8) as *mut u8).write(1) };
    for _ in 0..3 {
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(writable(two), "no fault for the next write");
        assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
        unsafe { ((two + 8) as *mut u8).write(1) };
    }
    rests(false);
    assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
    assert!(!writable(two) && !writable(one));
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
    drop_views(section, &[one, two], BLOCK);
}

/// What is put in beside a guard is told at every view, once, and the
/// block stays read-only; until it has had its share.
#[test]
fn what_the_title_puts_in_beside_a_guard_is_told() {
    let (section, one, two) = two_views(BLOCK);
    crate::title_memory::title_memory_section(section, BLOCK as u64, true);
    let page = |view: usize| view / PAGE;
    for view in [one, two] {
        assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
    }
    assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
    put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
    let put = |byte: u8| loop {
        // SAFETY: a byte of the section's only page.
        let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
        // (Other tests hold changes of mapping.)
        if done != Beside::Cannot {
            return done;
        }
    };
    for round in 1..4 {
        assert_eq!(put(round), Beside::Done);
        // SAFETY: the view the title reads it by.
        assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
        assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
        for view in [two, one] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
            assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
        }
    }
    for _ in 0..crate::titlewrite::MOST {
        assert_eq!(put(9), Beside::Done);
    }
    assert_eq!(put(9), Beside::Full);
    // A refresh between gives it its share again.
    assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
    assert_eq!(put(9), Beside::Done);
    // Opened by a fault, it is told by that.
    assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
    // SAFETY: a view, opened by the handler.
    unsafe { ((one + 8) as *mut u8).write(1) };
    assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
    assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
    drop_views(section, &[one, two], BLOCK);
    crate::title_memory::title_memory_section_gone(section);
}

/// Stores that fault, and copies, as the title makes them: what is there
/// after, the block's guard and what the next asking says.
#[test]
fn stores_and_copies_of_the_title_leave_the_guard() {
    use std::sync::atomic::{AtomicU32, Ordering};
    unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
        // SAFETY: by the caller.
        unsafe { std::ptr::copy(from, to, n) };
        to
    }
    const SIZE: usize = 2 * BLOCK;
    let (section, one, two) = two_views(SIZE);
    crate::title_memory::title_memory_section(section, SIZE as u64, true);
    let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
    assert_eq!(guard(one, one + SIZE), Some(pages(one)));
    assert_eq!(guard(two, two + SIZE), Some(pages(two)));
    let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
    crate::titlewrite::ON_IN_TEST.set(true);
    let copy = if copy == real as *const () as usize {
        crate::titlewrite::copy_for_test(real as *const () as usize)
    } else {
        copy
    };
    // SAFETY: of that signature.
    let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
    // No change of mapping meanwhile but the other tests' moments of it:
    // a store that meets one opens the block, as before.
    let mut kept = 0;
    let quiet = || {
        while title_memory_reading_now().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    for round in 1..200u32 {
        quiet();
        // SAFETY (all): words of the view.
        unsafe { ((one + 64) as *mut u32).write_volatile(round) };
        let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
        assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
        let bytes = vec![round as u8; 3000 + round as usize];
        // Over the end of the first block.
        assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
        let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
        assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
        kept += usize::from(!writable(one) && !writable(two));
        for view in [one, two] {
            assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
            assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
        }
    }
    assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
    // A non-temporal store of 32 bytes (the title's zeroing of a chunk), as
    // the handler finds its value in the thread's state.
    if std::arch::is_x86_feature_detected!("avx") {
        let value: [u8; 32] = std::array::from_fn(|i| 100 + i as u8);
        let mut kept = false;
        for _ in 0..20 {
            quiet();
            // SAFETY: 32 aligned bytes of the view; `value` is 32 bytes.
            unsafe {
                std::arch::asm!(
                    "vmovups ymm0, [{value}]", "vmovntps [{to}], ymm0", "sfence", "vzeroupper",
                    value = in(reg) value.as_ptr(), to = in(reg) one + 256, out("ymm0") _, options(nostack)
                );
            }
            // SAFETY: the same bytes by the other view.
            assert_eq!(unsafe { ((two + 256) as *const [u8; 32]).read_volatile() }, value);
            kept |= !writable(one) && !writable(two);
            // SAFETY: as above; zeroed so that the next round changes it.
            unsafe { ((one + 256) as *mut u64).write_volatile(0) };
            for view in [one, two] {
                guard(view, view + SIZE);
                guard(view, view + SIZE);
            }
        }
        assert!(kept, "the guard never stayed over a 32 byte store: {:?}", crate::titlewrite::DONE);
    }
    // What is there already is not written: nothing to tell.
    for k in 0..10 {
        // SAFETY (all): as above.
        unsafe { ((one + 64) as *mut u32).write_volatile(198) };
        let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
        unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
        assert!(!writable(one) && !writable(two), "{k}");
    }
    assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
    // Many stores to a block: it is opened.
    quiet();
    for k in 0..20 {
        unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
    }
    assert!(writable(one));
    crate::titlewrite::ON_IN_TEST.set(false);
    drop_views(section, &[one, two], SIZE);
    crate::title_memory::title_memory_section_gone(section);
}

/// Of a page taken before, what is taken again is the kernel's pages
/// written since; where they are not known, all of it.
#[test]
fn what_is_taken_again_is_what_was_written() {
    // SAFETY: a fresh write-watched allocation, freed at the end.
    let p = unsafe {
        VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
    } as usize;
    assert_ne!(p, 0);
    let write = |at: usize| {
        // SAFETY: committed pages of ours.
        unsafe { ((p + at) as *mut u8).write_volatile(1) }
    };
    let tracked = track(p, 4 * PAGE, false).expect("watched");
    // (Other tests' memory was here.)
    (0..4).for_each(|page| write(page * PAGE + 5));
    assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
    assert!(tracked.take(p, p + 4 * PAGE).is_empty());
    write(PAGE + 5000);
    write(PAGE + 8192);
    write(PAGE + 65535);
    write(2 * PAGE);
    assert_eq!(
        tracked.take(p, p + 4 * PAGE),
        [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
    );
    write(2 * PAGE + 70);
    // Two askings' writes are in what is taken after both.
    assert!(writes(p, p + 4 * PAGE, false).is_some());
    write(2 * PAGE + 9000);
    assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
    // SAFETY: our allocation.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

/// The frames pages were last landed in.
#[test]
fn landed_pages_are_known_by_their_frame() {
    static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
    let landed = &LANDED;
    for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
        assert!(!landed.since(page, 0, 100));
        landed.note(page, 100);
        assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
        assert!(!landed.since(page, 101, 110));
        landed.note(page, 0x1_0000_0005);
        assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
        assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
    }
    landed.note(usize::MAX / 4096, 1);
    assert!(!landed.since(usize::MAX / 4096, 0, 1));
}

/// The set of blocks against another of the same.
#[test]
fn blocks_are_a_set() {
    let (set, mut other) = (Blocks::new(), BTreeSet::new());
    let mut seed = 1u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for round in 0..40_000u32 {
        // About the ends of pieces and words.
        let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
        if next(3) == 0 {
            assert_eq!(set.remove(block), other.remove(&block));
        } else {
            assert_eq!(set.insert(block), other.insert(block));
        }
        assert_eq!(set.contains(block), other.contains(&block));
        if round.is_multiple_of(64) {
            let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
            assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
            assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
            assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
            assert_eq!(set.len(), other.len());
        }
    }
    assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
}

/// What is known of a block by its bit is so at every view of its page:
/// the write through one takes the bits of all.
#[test]
fn bits_go_at_every_view() {
    const SIZE: usize = 2 * BLOCK;
    let (section, one, two) = two_views(SIZE);
    let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
    for at in [one, two, one, two] {
        ask(at);
    }
    assert!(published(one, one + SIZE) && published(two, two + SIZE));
    let (before, _) = ask(two);
    // SAFETY: the first view, opened by the handler.
    unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
    assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
    assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
    let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
    assert!(told(two) > before && told(one) > before);
    drop_views(section, &[one, two], SIZE);
}

/// While the kernel writes through one view, the same page at another
/// is told as written at every asking, and the first is not guarded.
#[test]
fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
    let (section, one, two) = two_views(BLOCK);
    let page = one / PAGE;
    assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
    let writing = kernel_writing(two, 100);
    for _ in 0..3 {
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
        assert!(writable(two));
    }
    assert!(!written_since_taken(one, 8), "by whom is not known");
    drop(writing);
    assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
    assert!(!writable(two));
    assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
    // SAFETY: opened by the handler.
    unsafe { ((two + 8) as *mut u8).write(1) };
    assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
    drop_views(section, &[one, two], BLOCK);
}

/// A pass made while an asynchronous write was pending must be invalidated
/// at completion, including copies at another view of the same pages.
#[test]
#[ignore = "run in a fresh process with VICTORY_MARKS=1"]
fn marks_notice_kernel_completions_at_every_view() {
    assert!(crate::fresh::armed(), "set VICTORY_MARKS=1 for this test");
    let (section, one, two) = two_views(BLOCK);
    for completion in 0..4 {
        let writing = (completion == 0).then(|| kernel_writing(one, 8));
        let mark = crate::fresh::stamp();
        let pass = crate::fresh::stamp();
        let taken = [crate::fresh::Taken::default(), crate::fresh::Taken::default()];
        for (copy, at) in taken.iter().zip([one, two]) {
            copy.set(pass, at, at + BLOCK);
        }
        let fresh = |copy: usize, at: usize| {
            crate::fresh::look().fresh(&taken[copy], copy as u64 + 1, mark, at, at + BLOCK).is_some()
        };
        assert!(fresh(0, one) && fresh(1, two));
        match completion {
            0 => drop(writing),
            1 => title_memory_written(one, 8, false),
            2 => title_memory_written(one, 8, true),
            _ => super::writing(one, 8),
        }
        assert!(!fresh(0, one) && !fresh(1, two), "completion {completion} left a cached copy fresh");
    }
    let mark = crate::fresh::stamp();
    let pass = crate::fresh::stamp();
    let taken = crate::fresh::Taken::default();
    taken.set(pass, one, one + BLOCK);
    writing_as(writers::Writer::Landed, one, 8);
    crate::fresh::own(&[(one, one + 8)], 1);
    assert!(crate::fresh::look().fresh(&taken, 1, mark, one, one + BLOCK).is_some(), "a copy still holds its own landing");
    drop_views(section, &[one, two], BLOCK);
}

#[test]
#[ignore = "run in a fresh process with VICTORY_MARKS=1"]
fn marks_notice_remapped_memory_and_new_aliases() {
    assert!(crate::fresh::armed(), "set VICTORY_MARKS=1 for this test");
    let (section, one, two) = two_views(BLOCK);
    let mark = crate::fresh::stamp();
    let pass = crate::fresh::stamp();
    let taken = [crate::fresh::Taken::default(), crate::fresh::Taken::default()];
    let fresh = |copy: usize, at: usize| {
        crate::fresh::look().fresh(&taken[copy], copy as u64 + 1, mark, at, at + BLOCK).is_some()
    };
    taken[0].set(pass, one, one + BLOCK);
    assert!(fresh(0, one));
    title_memory_remapped(one, BLOCK);
    assert!(!fresh(0, one), "a retained copy still certifies the replaced mapping");

    // The mapping callback precedes registration of its physical alias.
    let pass = crate::fresh::stamp();
    for (copy, at) in taken.iter().zip([one, two]) {
        copy.set(pass, at, at + BLOCK);
    }
    assert!(fresh(0, one) && fresh(1, two));
    crate::inplace::title_memory_view(one, BLOCK, section, 0);
    assert!(!fresh(0, one) && !fresh(1, two), "the new alias leaves a retained copy fresh");
    drop_views(section, &[one, two], BLOCK);
}

/// What shaders wrote, put in past the guards and told at one view, is
/// told at the others, whose copies have not got it; and so is what we
/// wrote while a submission's one asking stands.
#[test]
fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
    let (section, one, two) = two_views(BLOCK);
    writes(two, two + BLOCK, true).expect("a view");
    let (before, _) = writes(two, two + BLOCK, true).expect("a view");
    assert!(published(two, two + BLOCK));
    landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
    let (_, told) = writes(two, two + BLOCK, true).expect("a view");
    assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
    assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
    drop_views(section, &[one, two], BLOCK);
}

/// A view is cut in two by the runtime: until that is done, its pages
/// count as written wherever else they are shown.
#[test]
fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
    const SIZE: usize = 3 * BLOCK;
    let (section, one, two) = two_views(SIZE);
    let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
    assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
    assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
    let changing = title_memory_remapping();
    title_memory_splitting(two, SIZE);
    title_memory_unmapping(two, SIZE);
    for _ in 0..2 {
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
    }
    // The first and last page stay mapped.
    for k in [0, 2] {
        title_memory_remapped(two + k * BLOCK, BLOCK);
        crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
    }
    drop(changing);
    assert_eq!(guard(one, one + SIZE), Some(pages));
    assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
    assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
    drop_views(section, &[one, two], SIZE);
}

/// A page shown in more than `MANY_VIEWS` views is guarded at each by
/// itself: the others stay writable, and nothing looks through them all.
#[test]
fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
    let (section, one, two) = two_views(BLOCK);
    let filler = one + (1 << 45);
    for n in 0..MANY_VIEWS {
        crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
    }
    assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
    assert!(writable(two), "another view of it is left alone");
    // SAFETY: the guarded view, opened by the handler.
    unsafe { ((one + 8) as *mut u8).write(1) };
    assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
    title_memory_remapped(filler, MANY_VIEWS * BLOCK);
    drop_views(section, &[one, two], BLOCK);
}

/// A write or mapping that runs past the end of the address space (a
/// title's `fread` with a huge count) covers up to the end; the sum used
/// to overflow. Up there no test has guarded blocks.
#[test]
fn ranges_past_the_address_space_end_do_not_overflow() {
    let top = usize::MAX - 16;
    writing(top, PAGE);
    title_memory_remapped(top, usize::MAX);
}
