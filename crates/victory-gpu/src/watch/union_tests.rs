//! Tests of the union asking: ranges that share pages are one piece, no write
//! is missed, and a range given twice is asked once.

use super::*;
use windows_sys::Win32::System::Memory::*;

const LEN: usize = 16 << 20;
const MEM_WRITE_WATCH: u32 = 0x20_0000;

fn region() -> usize {
    // SAFETY: a fresh write-watched allocation; each test frees its own.
    let p = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
    assert!(!p.is_null());
    p as usize
}

fn touch(at: usize) {
    // SAFETY: committed pages of ours.
    unsafe { (at as *mut u8).write_volatile(1) };
}

fn free(p: usize) {
    // SAFETY: the allocation of `region`.
    unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
}

/// Ranges that share pages are one piece, those that only meet stay two,
/// empty ones are left out, in order.
#[test]
fn union_pieces_merge_what_shares_pages_and_dedupe() {
    let at = 0x7ff2_0000_0000usize;
    let pieces = union_pieces(&[
        (at + 8 * PAGE, at + 9 * PAGE),
        (at, at + 4 * PAGE),
        (at + PAGE, at + 2 * PAGE),
        (at + 3 * PAGE, at + 5 * PAGE),
        (at + 5 * PAGE, at + 6 * PAGE),
        (at + 8 * PAGE, at + 9 * PAGE),
        (at + 7 * PAGE, at + 7 * PAGE),
    ]);
    let page = at / PAGE;
    assert_eq!(pieces, [(page, page + 5), (page + 5, page + 6), (page + 8, page + 9)]);
}

/// Every range given lies in one asked, the page between ranges stays
/// the kernel's, a write between two askings is found by the second,
/// and the journal holds what the per-window asking held.
#[test]
fn a_union_asking_holds_every_range_and_misses_no_write() {
    let _one = ask_once_test_lock();
    TIGHT_IN_TEST.set(Some(Some(0)));
    let mut regions = Vec::new();
    for union in [false, true] {
        // A region of its own for each, as the journal keeps its notes.
        let p = region();
        let (b, far) = (p + 2 * PAGE, p + (9 << 20));
        let given =
            [(p, p + 3 * PAGE), (b, b + 4 * PAGE), (p + 6 * PAGE, p + 7 * PAGE), (far, far + PAGE), (p, p + PAGE)];
        let between = p + (4 << 20);
        UNION_IN_TEST.set(Some(union));
        // Written before the asking: noted by it.
        touch(p + PAGE);
        touch(far);
        touch(between);
        ask_once(&given);
        for &(s, e) in &given {
            let (_, written) = asked(s, e).unwrap_or_else(|| panic!("union {union}: {s:#x} is not held"));
            if s == far {
                assert!(written.iter().any(|w| w.1 > 0), "union {union}: the write in the range was noted");
            }
        }
        let note_of = |page: usize| {
            let (_, written) = asked(p, p + 7 * PAGE).expect("held");
            written.iter().find(|w| w.0 == p / PAGE + page).map(|w| w.1)
        };
        assert!(note_of(1).is_some(), "union {union}: the page written before was noted");
        // (An address another test used may have notes of its own.)
        let before = note_of(5);
        // A write between two askings: the asking that stands ends, the
        // page is written, the next finds it.
        ask_once_end();
        touch(p + 5 * PAGE);
        ask_once(&given);
        assert!(note_of(5) > before, "union {union}: the write between askings was missed");
        ask_once_end();
        // The page between the ranges was not asked about.
        let still = {
            let _held = Asking::hold(between / PAGE, between / PAGE + 1);
            kernel_written(between / PAGE, between / PAGE + 1).expect("write-watched")
        };
        assert_eq!(still.len(), 1, "union {union}: the page between the ranges was asked about");
        // (Kept until both are done: an address given again would bring
        // the journal's notes of the first with it.)
        regions.push(p);
    }
    UNION_IN_TEST.set(None);
    TIGHT_IN_TEST.set(None);
    regions.into_iter().for_each(free);
}

/// The same range given twice in one submission is asked once: the
/// second is inside the first, and a range alone is asked too.
#[test]
fn a_range_given_twice_is_asked_once() {
    let _one = ask_once_test_lock();
    let p = region();
    UNION_IN_TEST.set(Some(true));
    TIGHT_IN_TEST.set(None);
    ask_once(&[(p, p + 2 * PAGE), (p, p + 2 * PAGE), (p + PAGE, p + 2 * PAGE)]);
    assert!(journal().kept);
    assert!(asked(p, p + PAGE).is_some() && asked(p + PAGE, p + 2 * PAGE).is_some());
    ask_once_end();
    assert!(!journal().kept);
    UNION_IN_TEST.set(None);
    free(p);
}
