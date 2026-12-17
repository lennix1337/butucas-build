use super::*;
use windows_sys::Win32::System::Memory::{GetWriteWatch, MEM_COMMIT, MEM_RESERVE, PAGE_READONLY, VirtualAlloc};

#[test]
fn registry_index_never_refuses_live_ranges_including_collisions_and_large_ranges() {
    let index = LeftIndex::new();
    let cell = 1usize << LeftIndex::SHIFT;
    let a = 19 * cell + 4096;
    // Find a different cell folded onto the same bucket.
    let b = (20..LeftIndex::CELLS * 4).find(|&i| LeftIndex::cell(i) == LeftIndex::cell(19)).unwrap() * cell;
    assert!(!index.possible(a));
    index.change(a, a + cell, true);
    index.change(b, b + 4096, true);
    assert!(index.possible(a) && index.possible(a + cell - 1) && index.possible(b));
    index.change(a, a + cell, false);
    assert!(index.possible(b));
    index.change(b, b + 4096, false);
    assert!(!index.possible(a) && !index.possible(b));
    let end = cell * (LeftIndex::CELLS + 1);
    index.change(0, end, true);
    assert!(index.possible(usize::MAX));
    index.change(0, end, false);
    assert!(!index.possible(usize::MAX));
}

#[test]
fn registry_index_publication_survives_overlapping_cells_and_concurrent_readers() {
    let index = LeftIndex::new();
    let cell = 1usize << LeftIndex::SHIFT;
    let first = cell - 4096;
    index.change(first, cell, true);
    index.change(cell, cell + 4096, true);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let index = &index;
            scope.spawn(move || {
                for _ in 0..10_000 {
                    assert!(index.possible(cell));
                }
            });
        }
        // The permanent entry must stay visible while disjoint entries
        // in the same coarse cells come and go.
        for _ in 0..1_000 {
            index.change(cell + 4096, cell * 2 + 4096, true);
            index.change(cell + 4096, cell * 2 + 4096, false);
        }
        index.change(first, cell, false);
    });
    assert!(index.possible(cell));
    index.change(cell, cell + 4096, false);
    assert!(!index.possible(cell));
}

/// Not in `windows_sys`'s list.
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// A piece of a copy in the card's memory, as its compare flags them.
const PIECE: usize = 64 << 10;

/// A split packed snapshot writes exactly the same bytes into either
/// destination, including a split at either end and an unaligned split.
#[test]
fn split_snapshot_copies_only_the_requested_destination_bytes() {
    let source: Vec<u8> = (0..257).map(|i| (i * 31 + i / 3) as u8).collect();
    for split in 0..=source.len() {
        let (first, second) = source.split_at(split);
        let mut destination = vec![0xa5; source.len() + 14];
        // SAFETY: destination has exactly the requested length starting
        // seven bytes in and does not overlap the source.
        unsafe { copy_slices(destination.as_mut_ptr().add(7), [first, second]) };
        assert_eq!(&destination[..7], &[0xa5; 7]);
        assert_eq!(&destination[7..7 + source.len()], source.as_slice());
        assert_eq!(&destination[7 + source.len()..], &[0xa5; 7]);
    }
}

/// A copy in the card's memory of `n` pieces of private title memory
/// holding `byte`, its CPU side holding the same, and its card side, for a
/// landing on this thread, holding `card`. Kept: what is left on the card
/// is noted by address. `watch`: the memory is the title's kind, with a
/// write watch.
fn copy(n: usize, byte: u8, card: u8, watch: bool) -> (usize, &'static mut [u8], Arc<Shadow>) {
    let len = n * PIECE;
    let kind = MEM_RESERVE | MEM_COMMIT | if watch { MEM_WRITE_WATCH } else { 0 };
    // SAFETY: memory of our own.
    let title = unsafe { VirtualAlloc(std::ptr::null(), len, kind, PAGE_READWRITE) } as usize;
    assert_ne!(title, 0);
    // SAFETY: the memory just committed.
    unsafe { (title as *mut u8).write_bytes(byte, len) };
    let side = Box::leak(vec![byte; len].into_boxed_slice());
    let shadow = Shadow::unbacked(title as u64, side.as_mut_ptr(), len as u64, true);
    CARD.with_borrow_mut(|c| *c = Some(vec![card; len]));
    (title, side, shadow)
}

/// A plain read, as the title's code makes one.
fn read(at: usize) -> u8 {
    // SAFETY: title memory of a test's copy.
    unsafe { (at as *const u8).read_volatile() }
}

/// What shaders wrote and stays on the card is in title memory the moment
/// the CPU reads it: the read faults, every piece left there lands (title
/// memory and the CPU's side take the card's bytes), and the read goes on.
/// Nothing of that copy is left on the card again.
#[test]
fn what_is_left_on_the_card_lands_when_the_cpu_reads_it() {
    assert!(crate::safecopy::on());
    let (title, side, shadow) = copy(2, 0x11, 0x22, false);
    assert_eq!(defer(&shadow, &[(0, PIECE), (PIECE, 2 * PIECE)]), [true, true]);
    assert_eq!(held_in(&shadow, title, title + 2 * PIECE), [(title, title + 2 * PIECE)]);
    assert_eq!(read(title + PIECE + 5), 0x22);
    // SAFETY: accessible again.
    assert!(unsafe { std::slice::from_raw_parts(title as *const u8, 2 * PIECE) }.iter().all(|&b| b == 0x22));
    assert!(side.iter().all(|&b| b == 0x22));
    assert!(held_in(&shadow, title, title + 2 * PIECE).is_empty());
    assert_eq!(defer(&shadow, &[(0, PIECE)]), [false]);
}

/// The next submission's refresh of a copy with pieces left on the card
/// takes what the title wrote beside them and leaves them alone: it reads
/// no byte of them (nothing lands), and nothing of them goes up to put the
/// CPU side's older bytes over the card's. Read afterwards, they are the
/// card's.
#[test]
fn a_refresh_leaves_what_is_left_on_the_card_and_none_of_it_goes_up() {
    assert!(crate::safecopy::on());
    let (title, side, shadow) = copy(3, 0x11, 0x22, false);
    assert_eq!(defer(&shadow, &[(0, PIECE), (2 * PIECE, 3 * PIECE)]), [true, true]);
    // The title writes the piece between, which the card did not.
    // SAFETY: title memory of ours, read-write.
    unsafe { ((title + PIECE) as *mut u8).write_bytes(0x33, PIECE) };
    shadow.update(title, 3 * PIECE);
    assert!(side[PIECE..2 * PIECE].iter().all(|&b| b == 0x33));
    assert!(side[..PIECE].iter().chain(&side[2 * PIECE..]).all(|&b| b == 0x11));
    assert_eq!(held_in(&shadow, title, title + 3 * PIECE), [(title, title + PIECE), (title + 2 * PIECE, title + 3 * PIECE)]);
    let up = cut(&shadow, shadow.take_dirty());
    assert!(!up.is_empty() && up.iter().all(|&(a, b)| a >= PIECE && b <= 2 * PIECE), "{up:x?}");
    // Even noted to go up, none of what is left on the card does.
    assert_eq!(cut(&shadow, vec![(0, 3 * PIECE)]), [(PIECE, 2 * PIECE)]);
    assert_eq!((read(title), read(title + PIECE), read(title + 3 * PIECE - 1)), (0x22, 0x33, 0x22));
}

/// A piece whose title memory holds bytes the CPU's side does not (the
/// title wrote them and they are still to go up) is fetched as before, and
/// its memory stays as it was.
#[test]
fn a_piece_the_title_changed_is_not_left_on_the_card() {
    assert!(crate::safecopy::on());
    let (title, side, shadow) = copy(2, 0x11, 0x22, false);
    side[PIECE + 7] = 0x44;
    assert_eq!(defer(&shadow, &[(0, PIECE), (PIECE, 2 * PIECE)]), [true, false]);
    assert_eq!(held_in(&shadow, title, title + 2 * PIECE), [(title, title + PIECE)]);
    // SAFETY: title memory of ours, read-write still.
    unsafe { ((title + PIECE) as *mut u8).write_volatile(0x55) };
    assert_eq!(read(title + PIECE + 7), 0x11);
    assert_eq!(read(title), 0x22);
}

/// The pages of `[at, at + len)` the write watch reports written since the
/// last asking, by number from `at`'s; the watch starts over.
fn written(at: usize, len: usize) -> Vec<usize> {
    let mut pages = vec![std::ptr::null_mut(); len / KERNEL_PAGE];
    let (mut count, mut size) = (pages.len(), 0u32);
    // SAFETY: memory of ours with a write watch, and room for every page.
    let r = unsafe { GetWriteWatch(WRITE_WATCH_FLAG_RESET, at as *const _, len, pages.as_mut_ptr(), &mut count, &mut size) };
    assert_eq!(r, 0);
    pages[..count].iter().map(|&p| (p as usize - at) / KERNEL_PAGE).collect()
}

/// What is left on the card counts as written, as a copy-back's write makes
/// it count: the other copies and textures over that memory, which take
/// what the write watch reports, refresh it (and their read lands it)
/// rather than keep what was there before the shaders wrote. The piece the
/// card did not change is not reported.
#[test]
fn what_is_left_on_the_card_counts_as_written() {
    assert!(crate::safecopy::on());
    let (title, _side, shadow) = copy(2, 0x11, 0x22, true);
    written(title, 2 * PIECE);
    assert_eq!(defer(&shadow, &[(PIECE, 2 * PIECE)]), [true]);
    let per = PIECE / KERNEL_PAGE;
    assert_eq!(written(title, 2 * PIECE), (per..2 * per).collect::<Vec<_>>());
    assert_eq!(read(title + PIECE), 0x22);
}

#[test]
fn a_copy_is_left_after_so_many_landings() {
    let held = Held::default();
    assert!(!warm(&held, 2));
    assert!(!warm(&held, 2));
    assert!(warm(&held, 2));
    held.any.store(true, Ordering::Release);
    assert!(warm(&Held { any: AtomicBool::new(true), ..Default::default() }, 100));
}

/// A changed piece cut at other edges than a run held (it overlaps it
/// without lying inside) is fetched as before, not left: its pages are not
/// touched or protected again, and the run stays whole until a read lands it.
#[test]
fn a_piece_overlapping_a_held_run_is_fetched() {
    assert!(crate::safecopy::on());
    let (title, _side, shadow) = copy(3, 0x11, 0x22, false);
    assert_eq!(defer(&shadow, &[(0, 2 * PIECE)]), [true]);
    assert_eq!(defer(&shadow, &[(PIECE, 3 * PIECE)]), [false]);
    assert_eq!(held_in(&shadow, title, title + 3 * PIECE), [(title, title + 2 * PIECE)]);
    assert_eq!(read(title + 2 * PIECE), 0x11);
    assert_eq!(read(title + PIECE), 0x22);
    assert!(held_in(&shadow, title, title + 3 * PIECE).is_empty());
}

/// Memory let go in part lands what lies outside the part: the pages the
/// title keeps are readable, with the card's bytes.
#[test]
fn memory_let_go_in_part_lands_the_rest() {
    assert!(crate::safecopy::on());
    let (title, side, shadow) = copy(2, 0x11, 0x22, false);
    assert_eq!(defer(&shadow, &[(0, 2 * PIECE)]), [true]);
    forget(title + PIECE, title + 2 * PIECE);
    assert!(held_in(&shadow, title, title + 2 * PIECE).is_empty());
    assert_eq!(read(title + 5), 0x22);
    assert_eq!(side[5], 0x22);
    assert!(!overlaps(title, title + 2 * PIECE));
}

thread_local! {
    /// For tests: `VICTORY_LAND_ONLY_READ` on this thread.
    pub(super) static ONLY_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// For tests: `VICTORY_LAZY_LANDING_ALIASED` on this thread.
    pub(super) static ALIASED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// With `only_read`, a read of one piece left on the card lands that piece
/// alone: the others stay on the card (their title memory still no-access,
/// their CPU side older), and the piece read is not left again while the
/// rest of the copy is.
#[test]
fn a_read_lands_the_piece_it_touched_alone() {
    assert!(crate::safecopy::on());
    ONLY_READ.set(true);
    let (title, side, shadow) = copy(3, 0x11, 0x22, false);
    assert_eq!(defer(&shadow, &[(0, PIECE), (PIECE, 2 * PIECE), (2 * PIECE, 3 * PIECE)]), [true, true, true]);
    assert_eq!(read(title + PIECE + 5), 0x22);
    assert!(side[PIECE..2 * PIECE].iter().all(|&b| b == 0x22));
    assert!(side[..PIECE].iter().chain(&side[2 * PIECE..]).all(|&b| b == 0x11));
    assert_eq!(held_in(&shadow, title, title + 3 * PIECE), [(title, title + PIECE), (title + 2 * PIECE, title + 3 * PIECE)]);
    assert!(!shadow.lazy.touched.load(Ordering::Acquire));
    // The piece read is fetched from now on; the others stay left.
    assert_eq!(defer(&shadow, &[(0, PIECE), (PIECE, 2 * PIECE), (2 * PIECE, 3 * PIECE)]), [true, false, true]);
    assert_eq!(read(title + 2 * PIECE), 0x22);
    assert_eq!(held_in(&shadow, title, title + 3 * PIECE), [(title, title + PIECE)]);
    assert_eq!(read(title), 0x22);
    assert!(held_in(&shadow, title, title + 3 * PIECE).is_empty());
    ONLY_READ.set(false);
}

/// What `VirtualQuery` says the protection of the page at `at` is.
fn protection(at: usize) -> u32 {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    assert_ne!(unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) }, 0);
    info.Protect
}

/// A section of `n` pieces shown at `views` addresses, as the runtime tells
/// the GPU side of its views (`crate::inplace::title_memory_view`), holding
/// `byte`; a copy in the card's memory over the first view, whose CPU side
/// holds the same and whose card side holds `card`. A write through any view
/// is one through all.
struct Shown {
    views: Vec<usize>,
    section: usize,
    side: &'static mut [u8],
    shadow: Arc<Shadow>,
}

fn shown(n: usize, views: usize, byte: u8, card: u8) -> Shown {
    use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile};
    let len = n * PIECE;
    // SAFETY: a section of our own, of the size asked, in the page file.
    let section = unsafe { CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, len as u32, std::ptr::null()) } as usize;
    assert_ne!(section, 0);
    let views: Vec<usize> = (0..views)
        .map(|_| {
            // SAFETY: the whole of that section.
            let at = unsafe { MapViewOfFile(section as _, FILE_MAP_WRITE, 0, 0, len) }.Value as usize;
            assert_ne!(at, 0);
            crate::inplace::title_memory_view(at, len, section, 0);
            at
        })
        .collect();
    // SAFETY: committed view memory of ours.
    unsafe { (views[0] as *mut u8).write_bytes(byte, len) };
    let side = Box::leak(vec![byte; len].into_boxed_slice());
    let shadow = Shadow::unbacked(views[0] as u64, side.as_mut_ptr(), len as u64, true);
    CARD.with_borrow_mut(|c| *c = Some(vec![card; len]));
    Shown { views, section, side, shadow }
}

impl Drop for Shown {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &at in &self.views {
            crate::inplace::views_gone(at, 1);
            // SAFETY: a view this made, not used again.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        // SAFETY: the handle this made.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.section as _) };
    }
}

/// Pieces of a section the title shows twice stay on the card, every view of
/// them no-access; a read through the view the copy is not over faults, lands
/// them (title memory, the copy's CPU side and so every view show the card's
/// bytes) and opens every view again.
#[test]
fn a_piece_in_two_views_is_left_on_the_card_and_a_read_through_the_other_lands_it() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    let s = shown(2, 2, 0x11, 0x22);
    let (a, b) = (s.views[0], s.views[1]);
    assert_eq!(defer(&s.shadow, &[(0, PIECE), (PIECE, 2 * PIECE)]), [true, true]);
    assert_eq!(held_in(&s.shadow, a, a + 2 * PIECE), [(a, a + 2 * PIECE)]);
    assert!([a, a + PIECE, b, b + PIECE].iter().all(|&at| protection(at) == PAGE_NOACCESS));
    assert!(overlaps(b, b + 1) && overlaps(a, a + 1) && aliased::is_primary(a));
    // The other view: the fault is at an address no piece starts at.
    assert_eq!(read(b + PIECE + 5), 0x22);
    assert!(s.side.iter().all(|&x| x == 0x22));
    assert!(held_in(&s.shadow, a, a + 2 * PIECE).is_empty());
    assert!([a, a + PIECE, b, b + PIECE].iter().all(|&at| protection(at) == PAGE_READWRITE));
    assert!(!overlaps(a, a + 2 * PIECE) && !overlaps(b, b + 2 * PIECE) && !aliased::is_primary(a));
    // SAFETY: readable again, in both views.
    assert!(unsafe { std::slice::from_raw_parts(a as *const u8, 2 * PIECE) }.iter().all(|&x| x == 0x22));
    // SAFETY: as above.
    assert!(unsafe { std::slice::from_raw_parts(b as *const u8, 2 * PIECE) }.iter().all(|&x| x == 0x22));
    // The copy was touched: not left again.
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [false]);
    ALIASED.set(false);
}

/// A read through the copy's own view lands the piece too, and the other
/// views are open at once (nothing else faults on them).
#[test]
fn a_read_through_the_copys_view_opens_the_other_views() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    let s = shown(1, 3, 0x11, 0x33);
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [true]);
    assert!(s.views.iter().all(|&at| protection(at) == PAGE_NOACCESS));
    assert_eq!(read(s.views[0] + 9), 0x33);
    assert!(s.views.iter().all(|&at| protection(at) == PAGE_READWRITE));
    assert_eq!(read(s.views[2] + 9), 0x33);
    ALIASED.set(false);
}

/// The changes of mapping that touch any view of a piece left on the card
/// land it first: what the runtime does without a fault.
#[test]
fn a_change_over_any_view_lands_what_is_left_on_the_card() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    for view in [1usize, 0] {
        let s = shown(1, 2, 0x11, 0x44);
        assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [true], "view {view}");
        // The runtime is about to change the mapping at that view.
        crate::watch::title_memory_unmapping(s.views[view] + 4096, 4096);
        assert!(s.views.iter().all(|&at| protection(at) == PAGE_READWRITE), "view {view}");
        assert!(held_in(&s.shadow, s.views[0], s.views[0] + PIECE).is_empty());
        assert!(s.side.iter().all(|&x| x == 0x44));
        assert_eq!(read(s.views[1 - view] + 7), 0x44);
    }
    ALIASED.set(false);
}

/// A write of page destinations through the section's own window (nothing
/// faults) lands what is left first, and until it is done no piece is left
/// over those pages.
#[test]
fn a_write_through_the_sections_window_lands_first_and_keeps_pieces_off() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    let s = shown(2, 2, 0x11, 0x55);
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [true]);
    let (a, b) = (s.views[0], s.views[1]);
    {
        let writing = aliased::pages_writing(&[(b + 100, 200)]).expect("a piece is left");
        // Landed before the bytes are written.
        assert!(held_in(&s.shadow, a, a + 2 * PIECE).is_empty());
        assert!(s.side[..PIECE].iter().all(|&x| x == 0x55));
        assert_eq!(protection(a), PAGE_READWRITE);
        assert!(crate::watch::kernel_busy(b, b + 4096));
        drop(writing);
    }
    assert!(!crate::watch::kernel_busy(b, b + 4096));
    ALIASED.set(false);
}

/// A piece with a view that is guarded is fetched as before; so is every
/// piece with the switch off.
#[test]
fn a_piece_with_a_view_that_does_not_fit_is_fetched_as_before() {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    assert!(crate::safecopy::on());
    let s = shown(1, 2, 0x11, 0x22);
    // Off: the copy is not private, so nothing is left.
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [false]);
    ALIASED.set(true);
    let mut old = 0;
    // SAFETY: a view of ours, made read-only as a guard would.
    unsafe { VirtualProtect(s.views[1] as *const _, PIECE, PAGE_READONLY, &mut old) };
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [false]);
    // SAFETY: as above, put back.
    unsafe { VirtualProtect(s.views[1] as *const _, PIECE, PAGE_READWRITE, &mut old) };
    assert!(!overlaps(s.views[1], s.views[1] + PIECE) && !aliased::is_primary(s.views[0]));
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [true]);
    assert_eq!(read(s.views[1]), 0x22);
    ALIASED.set(false);
}

/// With `only_read`, a read of one of two pieces left through views lands that
/// piece alone and counts the next ask as demoted; the other stays on the card
/// in every view.
#[test]
fn a_read_lands_one_piece_of_two_through_views() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    ONLY_READ.set(true);
    let s = shown(2, 2, 0x11, 0x66);
    let (a, b) = (s.views[0], s.views[1]);
    assert_eq!(defer(&s.shadow, &[(0, PIECE), (PIECE, 2 * PIECE)]), [true, true]);
    assert_eq!(read(b + 3), 0x66);
    assert_eq!(held_in(&s.shadow, a, a + 2 * PIECE), [(a + PIECE, a + 2 * PIECE)]);
    assert_eq!(
        [protection(a), protection(b), protection(a + PIECE), protection(b + PIECE)],
        [PAGE_READWRITE, PAGE_READWRITE, PAGE_NOACCESS, PAGE_NOACCESS]
    );
    let before = STATS[DEMOTED].load(Ordering::Relaxed);
    assert_eq!(defer(&s.shadow, &[(0, PIECE), (PIECE, 2 * PIECE)]), [false, true]);
    assert!(STATS[DEMOTED].load(Ordering::Relaxed) > before);
    assert_eq!(read(a + PIECE), 0x66);
    ONLY_READ.set(false);
    ALIASED.set(false);
}

/// Where the guards have the blocks (view memory is read-only by our hand, so
/// that a title write is seen), a piece is left on the card in that state: all
/// its views no-access, and what a landing leaves is read-only again, the
/// guards' bits as they were. A write of the title's then is a guard fault as
/// ever, and opens the block.
#[test]
fn guarded_pieces_are_left_and_come_back_guarded() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    let s = shown(1, 2, 0x11, 0x77);
    let (a, b) = (s.views[0], s.views[1]);
    // A refresh asking about view memory, which only the guards can answer.
    assert!(crate::watch::writes(a, a + PIECE, true).is_some());
    assert_eq!((protection(a), protection(b)), (PAGE_READONLY, PAGE_READONLY));
    assert_eq!(crate::watch::guard_state(a, a + PIECE), Some(true));
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [true]);
    assert_eq!((protection(a), protection(b)), (PAGE_NOACCESS, PAGE_NOACCESS));
    // A guard cannot be put over what is left: it stays as it is.
    assert!(overlaps(a, a + 1) && overlaps(b, b + 1));
    assert_eq!(read(b + 8), 0x77);
    assert!(s.side.iter().all(|&x| x == 0x77));
    assert_eq!((protection(a), protection(b)), (PAGE_READONLY, PAGE_READONLY));
    assert_eq!(crate::watch::guard_state(a, a + PIECE), Some(true));
    // The title's write is the guards': one fault, which they take as ever.
    // SAFETY: view memory of ours, read-only until the handler takes the store.
    unsafe { ((b + 16) as *mut u8).write_volatile(0x01) };
    assert_eq!(read(a + 16), 0x01);
    ALIASED.set(false);
}

/// Opening a guarded block that holds a piece left on the card lands it first.
#[test]
fn opening_a_guard_lands_what_is_left_under_it() {
    assert!(crate::safecopy::on());
    ALIASED.set(true);
    let s = shown(1, 2, 0x11, 0x88);
    let (a, b) = (s.views[0], s.views[1]);
    assert!(crate::watch::writes(a, a + PIECE, true).is_some());
    assert_eq!(defer(&s.shadow, &[(0, PIECE)]), [true]);
    // What the runtime or a notice does without a fault.
    crate::watch::opened_for_writing(b + 4);
    assert!(held_in(&s.shadow, a, a + PIECE).is_empty());
    assert!(s.side.iter().all(|&x| x == 0x88));
    // The view that was opened is, and the other stays guarded as the guards leave it.
    assert_eq!((protection(b), protection(a)), (PAGE_READWRITE, PAGE_READONLY));
    ALIASED.set(false);
}
