use super::*;
use windows_sys::Win32::System::Memory::{GetWriteWatch, MEM_COMMIT, MEM_RESERVE, VirtualAlloc};

/// Not in `windows_sys`'s list.
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// A piece of a copy in the card's memory, as its compare flags them.
const PIECE: usize = 64 << 10;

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
