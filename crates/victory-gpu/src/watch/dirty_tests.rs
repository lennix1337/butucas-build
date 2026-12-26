//! Tests of a copy taken as `Shadow::update` takes one (the asking, then the
//! pages it names) against a title write that comes between.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::tests::{drop_views, two_views};
use super::*;
use crate::dirty::{Ahead, State, Visit, visit};
use std::sync::Mutex;

const SIZE: usize = 2 * BLOCK;
const QUIET: u64 = 3;

/// A copy of two blocks of a section's pages, taken as `Shadow::update` takes
/// one: the asking (which guards), then the pages it names, read at `one`.
struct Copy {
    one: usize,
    two: usize,
    /// Per block: the asking after which it was taken (0: never).
    taken: Mutex<[u64; 2]>,
    bytes: Mutex<Vec<u8>>,
    /// Run after the asking, before the bytes are read: the title's write that
    /// comes between the protection and the copy.
    between: Mutex<Option<Box<dyn FnMut() + Send>>>,
    copies: std::sync::atomic::AtomicUsize,
}

impl Copy {
    fn new(one: usize, two: usize) -> Copy {
        Copy {
            one,
            two,
            taken: Mutex::new([0; 2]),
            bytes: Mutex::new(vec![0; SIZE]),
            between: Mutex::new(None),
            copies: Default::default(),
        }
    }

    fn same(&self) -> bool {
        let held = self.bytes.lock().unwrap();
        // SAFETY: the test's views, committed and readable.
        let there = unsafe { std::slice::from_raw_parts(self.one as *const u8, SIZE) };
        *held == there
    }
}

impl Ahead for Copy {
    fn view(&self) -> Option<(usize, usize)> {
        Some((self.one, self.one + SIZE))
    }

    fn copy(&self, from: usize, to: usize) -> Option<usize> {
        self.copies.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // (Both views are asked, as the guards need to know the page at
        // each; the copy reads one.)
        let _ = writes(self.two, self.two + (to - from), true)?;
        let (now, written) = writes(from, to, true)?;
        if let Some(between) = self.between.lock().unwrap().as_mut() {
            between();
        }
        let mut taken = self.taken.lock().unwrap();
        let mut held = self.bytes.lock().unwrap();
        let mut copied = 0;
        for (page, note) in written {
            let at = page - self.one / PAGE;
            if at < 2 && (taken[at] == 0 || note > taken[at]) {
                // SAFETY: the test's view, committed and readable.
                let there = unsafe { std::slice::from_raw_parts((self.one + at * BLOCK) as *const u8, BLOCK) };
                held[at * BLOCK..(at + 1) * BLOCK].copy_from_slice(there);
                taken[at] = now;
                copied += BLOCK;
            }
        }
        Some(copied)
    }

    fn certified(&self, from: usize, to: usize) -> bool {
        known_clean(from, to)
    }
}

fn later() -> u64 {
    crate::dirty::now_ms() + 50
}

/// Takes the copy once and has the pump certify it.
fn certify(copy: &Copy, st: &mut State) {
    crate::dirty::event_span(copy.one, 8);
    for _ in 0..8 {
        match visit(copy, st, later(), QUIET, false) {
            Visit::Copied(_, true) | Visit::Clean => return,
            other => assert!(matches!(other, Visit::Copied(_, false) | Visit::Waiting), "{other:?}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(QUIET * 3));
    }
    panic!("not certified: the guards do not know the span clean");
}

/// A store that faults after the epoch was read and the span asked: the
/// pump's certificate does not hold it clean; what is there is copied by
/// the next visit.
#[test]
fn a_store_between_protect_and_copy_is_copied_by_the_next_visit() {
    let _lock = super::ask_once_test_lock();
    let (section, one, two) = two_views(SIZE);
    let copy = Copy::new(one, two);
    let mut st = State::default();
    // SAFETY (all stores): the second view, opened by the handler if guarded.
    unsafe { (two as *mut u8).write(1) };
    certify(&copy, &mut st);
    assert!(copy.same());
    let taken = copy.copies.load(std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(visit(&copy, &mut st, later(), QUIET, false), Visit::Clean));
    assert_eq!(copy.copies.load(std::sync::atomic::Ordering::Relaxed), taken, "certified: nothing copied");
    // The title writes (a fault: an event); and again while the pump is
    // between its asking and its copy.
    unsafe { ((two + BLOCK + 40) as *mut u8).write(5) };
    *copy.between.lock().unwrap() = Some(Box::new(move || unsafe { ((two + 24) as *mut u8).write(7) }));
    let seen = crate::dirty::newest_epoch(one, one + SIZE);
    let first = visit(&copy, &mut st, later(), QUIET, false);
    assert!(matches!(first, Visit::Copied(..)), "{first:?}");
    assert!(crate::dirty::newest_epoch(one, one + SIZE) > seen, "the stores were events");
    if let Visit::Copied(_, certified) = first {
        assert!(!certified, "the block the store opened is not known clean");
    }
    *copy.between.lock().unwrap() = None;
    // (The store during the copy is an event the copy's own end reads in: no
    // newer event, so the pump looks again after its long wait, passed here
    // by the clock it is given.)
    for round in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(QUIET * 3));
        if matches!(visit(&copy, &mut st, later() + 1000 * (round + 1), QUIET, false), Visit::Clean) {
            break;
        }
    }
    assert!(copy.same(), "the copy holds every store");
    drop_views(section, &[one, two], SIZE);
}

/// A block that rests after a fault is left open by the asking: the pump
/// copies what was written, never certifies it, and does after the rest.
#[test]
fn a_resting_block_is_not_certified_until_it_rests_no_more() {
    let _lock = super::ask_once_test_lock();
    let (section, one, two) = two_views(SIZE);
    let copy = Copy::new(one, two);
    let mut st = State::default();
    unsafe { (two as *mut u8).write(1) };
    certify(&copy, &mut st);
    REST_IN_TEST.set(std::time::Duration::from_secs(3600));
    // SAFETY (stores): the view, opened by the handler.
    unsafe { ((two + 8) as *mut u8).write(2) };
    let outcome = visit(&copy, &mut st, later(), QUIET, false);
    assert!(matches!(outcome, Visit::Copied(_, false)), "{outcome:?}");
    // Written again with no fault (it rests, it is open): never skipped.
    unsafe { ((two + 16) as *mut u8).write(3) };
    let outcome = visit(&copy, &mut st, later() + 1000, QUIET, false);
    assert!(matches!(outcome, Visit::Copied(_, false)), "{outcome:?}");
    assert!(copy.same(), "what was written while it rested is in the copy");
    REST_IN_TEST.set(std::time::Duration::ZERO);
    for round in 0..6 {
        if matches!(visit(&copy, &mut st, later() + 5000 * (round + 1), QUIET, false), Visit::Clean) {
            break;
        }
    }
    assert!(copy.same());
    assert!(matches!(visit(&copy, &mut st, later() + 60_000, QUIET, false), Visit::Clean), "closed again, certified");
    drop_views(section, &[one, two], SIZE);
}

/// Every source of an event leaves the span above its certificate.
#[test]
fn every_source_of_an_event_uncertifies_the_span() {
    let _lock = super::ask_once_test_lock();
    let (section, one, two) = two_views(SIZE);
    crate::title_memory::title_memory_section(section, SIZE as u64, true);
    let copy = Copy::new(one, two);
    let mut st = State::default();
    unsafe { (two as *mut u8).write(1) };
    certify(&copy, &mut st);
    let mut round = 1u64;
    let mut check = |name: &str, source: &dyn Fn()| {
        // Certified at the moment: clean.
        for _ in 0..8 {
            round += 1;
            if matches!(visit(&copy, &mut st, later() + 100_000 * round, QUIET, false), Visit::Clean) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(QUIET * 3));
        }
        assert!(matches!(visit(&copy, &mut st, later() + 100_000 * round, QUIET, false), Visit::Clean), "{name}: certified before");
        let before = crate::dirty::newest_epoch(one, one + SIZE);
        source();
        assert!(crate::dirty::newest_epoch(one, one + SIZE) > before, "{name} made no event");
        round += 1;
        assert!(!matches!(visit(&copy, &mut st, later() + 100_000 * round, QUIET, false), Visit::Clean), "{name}: still called clean");
    };
    // A fault opening a block.
    check("fault", &|| unsafe { ((two + 64) as *mut u8).write(9) });
    // Our own write, told.
    check("wrote", &|| wrote(one + 100, 8));
    // The kernel's write, begun and ended.
    check("kernel_writing", &|| drop(kernel_writing(one, BLOCK)));
    // Shaders' bytes put beside the guards.
    check("landed_beside", &|| {
        landed_beside(&[one / KERNEL_PAGE], &[(one, KERNEL_PAGE)]);
    });
    // The title's bytes put beside the guards.
    check("put_beside", &|| {
        for _ in 0..1000 {
            // SAFETY: a byte of the section's page.
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(4) });
            if done != Beside::Cannot {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // (Not guarded or mapping changes under way all the while: a fault is the event then.)
        crate::dirty::event_span(one, 8);
    });
    // A view mapped beside it, and a mapping changed under it (which takes the
    // views the runtime told of away: last).
    check("views_mapped", &|| views_mapped(section, 0, SIZE));
    check("title_memory_remapped", &|| title_memory_remapped(one, BLOCK));
    drop_views(section, &[one, two], SIZE);
    crate::title_memory::title_memory_section_gone(section);
}

#[test]
fn written_skip_unguarded_still_opens_when_protected() {
    assert!(!written_needs_guards(true, true, false));
    assert!(written_needs_guards(true, true, true));
    assert!(written_needs_guards(true, false, false));
    assert!(written_needs_guards(false, true, false));
}
