//! Tests of the line of what the title is told late.

use super::{Late, Line, flagged_pieces, landable, late_met_in, publish_relay_write, put_in_line};
use crate::list::ValueWait;
use crate::queue::Written;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A settle waits for the things in the line when it looked, landed,
/// landing or waiting, and not for what is put in after.
#[test]
fn a_settle_waits_for_what_was_in_the_line_and_no_more() {
    // 10 landed, 3 being landed, 2 in the line: 15 put in so far.
    let want = put_in_line(10, 3, 2);
    assert_eq!(want, 15);
    // The 3 land (the line still holds the 2), then the 2 land.
    assert!(10 + 3 < want);
    assert!(10 + 3 + 2 >= want);
    // Something put in after the look is not waited for.
    assert_eq!(put_in_line(13, 0, 3), 16);
    assert!(15 >= want);
}

/// Two flights and what follows each: nothing of the second lands
/// before the card has run it, and nothing behind a flight lands
/// before the flight.
#[test]
fn flights_land_in_the_order_they_were_sent() {
    // Flight (fence 5), its write, a signal, flight (fence 6), its write.
    let line = [Some(5), None, None, Some(6), None];
    assert_eq!(landable(&line, 4), 0);
    assert_eq!(landable(&line, 5), 3);
    assert_eq!(landable(&line, 6), 5);
    assert_eq!(landable(&line, u64::MAX), 5);
    // Signals with no flight ahead land at once; behind one they wait.
    assert_eq!(landable(&[None, None], 0), 2);
    assert_eq!(landable(&[None, Some(9), None], 8), 1);
    assert_eq!(landable(&[], 3), 0);
    // After the first three landed, the rest when its turn comes.
    assert_eq!(landable(&line[3..], 5), 0);
    assert_eq!(landable(&line[3..], 6), 2);
}

#[test]
fn relay_predictions_leave_before_publication_and_label_reuse() {
    for wide in [false, true] {
        let bytes = if wide { 8 } else { 4 };
        let label = AtomicU64::new(0);
        let later = AtomicU64::new(0);
        let queued = AtomicU64::new(0);
        let at = label.as_ptr() as usize;
        let after = later.as_ptr() as usize;
        let in_line = queued.as_ptr() as usize;
        let wait = ValueWait::test_equal(at as u64, 1, wide);
        let later_wait = ValueWait::test_equal(after as u64, 1, wide);
        let queued_wait = ValueWait::test_equal(in_line as u64, 1, wide);
        let mut fence = std::ptr::null();
        assert_eq!(crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence), crate::object::S_OK);
        let owned = crate::fence::OwnedFence::retain(fence);
        assert_eq!(crate::object::slot::<extern "system" fn(crate::object::This) -> u32>(fence, 0x10)(fence), 1);
        let pending = Mutex::new(Line::new_for_test(
            VecDeque::from([(at, Written::Value(1), bytes), (after, Written::Value(1), bytes)]),
            vec![Late::Signal(owned, 7), Late::Write(in_line, Written::Value(1), bytes)],
            true,
            2,
        ));
        assert!(!wait.met());
        assert_eq!(late_met_in(&pending.lock().unwrap(), &wait), Some(true));

        publish_relay_write(&pending, || {
            {
                let line = pending.try_lock().unwrap_or_else(|_| panic!("publication must release the line's lock"));
                assert_eq!(line.in_hand().len(), 1);
                assert_eq!(late_met_in(&line, &wait), Some(false), "retirement precedes the physical write");
                assert_eq!(late_met_in(&line, &later_wait), Some(true));
                assert_eq!(late_met_in(&line, &queued_wait), Some(true));
                assert!(matches!(line.items().first(), Some(Late::Signal(f, 7)) if f.addr() == fence as usize));
                assert!(line.is_settling(), "the rest of the landing is still in progress");
                assert_eq!(line.landing_n(), 2);
            }
            // These constructed bytes have no other reader or writer.
            Written::Value(1).write(label.as_ptr().cast(), bytes);
            assert!(wait.met(), "the real publication meets the wait");
            label.store(0, Relaxed);
            assert!(!wait.met(), "the CPU has reused the label");
            let line = pending.try_lock().unwrap_or_else(|_| panic!("the reset reader must not be blocked"));
            assert_eq!(late_met_in(&line, &wait), Some(false), "an old publication is no future writer");
            assert_eq!(late_met_in(&line, &later_wait), Some(true));
            assert_eq!(late_met_in(&line, &queued_wait), Some(true));
        });
    }
}

#[test]
fn relay_predictions_keep_later_writes_until_their_publication() {
    for wide in [false, true] {
        for future in [Written::Value(1), Written::GpuTimestamp, Written::SystemTimestamp] {
            let bytes = if wide { 8 } else { 4 };
            let label = AtomicU64::new(0);
            let at = label.as_ptr() as usize;
            let wait = ValueWait::test_equal(at as u64, 1, wide);
            let pending = Mutex::new(Line::new_for_test(
                VecDeque::from([(at, Written::Value(1), bytes), (at, future, bytes)]),
                Vec::new(),
                false,
                0,
            ));
            let expected = if matches!(future, Written::Value(_)) { Some(true) } else { None };
            assert_eq!(late_met_in(&pending.lock().unwrap(), &wait), Some(true));

            publish_relay_write(&pending, || {
                Written::Value(1).write(label.as_ptr().cast(), bytes);
                assert!(wait.met());
                label.store(0, Relaxed);
                let line = pending.try_lock().unwrap_or_else(|_| panic!("publication must release the line's lock"));
                assert_eq!(line.in_hand().len(), 1, "retire only the write being published");
                assert_eq!(late_met_in(&line, &wait), expected, "a later known or unknown writer remains pending");
            });

            publish_relay_write(&pending, || {
                {
                    let line = pending.try_lock().unwrap_or_else(|_| panic!("publication must release the line's lock"));
                    assert!(line.in_hand().is_empty());
                    assert_eq!(late_met_in(&line, &wait), Some(false));
                }
                future.write(label.as_ptr().cast(), bytes);
                label.store(0, Relaxed);
                assert!(!wait.met());
                assert_eq!(late_met_in(&pending.lock().unwrap(), &wait), Some(false));
            });
        }
    }
}

/// A piece flagged under one range of a plan is fetched under every
/// range that holds a part of it; pieces of other copies are not.
#[test]
fn a_piece_flagged_under_one_range_is_fetched_under_all() {
    let (a, b) = (0x1000usize, 0x2000usize);
    // Copy a: piece 3 under two ranges, flagged under the first only;
    // piece 4 not flagged; copy b: piece 3 not flagged, piece 9 flagged.
    let flags = [(a, 3, true), (a, 4, false), (a, 3, false), (b, 3, false), (b, 9, true)];
    let fetch = flagged_pieces(flags);
    assert_eq!(fetch, flagged_pieces(flags.iter().copied()));
    assert!(fetch.contains(&(a, 3)));
    assert!(!fetch.contains(&(a, 4)));
    assert!(!fetch.contains(&(b, 3)));
    assert!(fetch.contains(&(b, 9)));
    assert_eq!(fetch.len(), 2);
}

#[test]
fn positive_range_walk_matches_every_original_membership_test() {
    use super::flagged_in_range;
    let flags = [
        (1, 0, true), (1, 3, false), (1, 3, true), (1, 3, true),
        (1, 5, true), (1, 9, false), (1, u32::MAX, true),
        (2, 0, true), (2, 3, false), (2, 5, true), (4, 7, true),
    ];
    let keys = flagged_pieces(flags);
    for copy in 0..=5 {
        for first in (0..=10).chain([u32::MAX - 2, u32::MAX - 1, u32::MAX]) {
            for count in 0..=12 {
                if u64::from(first) + u64::from(count) > u64::from(u32::MAX) + 1 { continue; }
                let old: Vec<_> = (0..count)
                    .filter(|&p| keys.binary_search(&(copy, first + p)).is_ok()).collect();
                let new: Vec<_> = flagged_in_range(&keys, copy, first, count).collect();
                assert_eq!(new, old);
            }
        }
    }
    // The same positive piece is yielded in each overlapping range, so
    // their distinct clipped byte intervals still reach the caller.
    assert_eq!(flagged_in_range(&keys, 1, 2, 2).collect::<Vec<_>>(), [1]);
    assert_eq!(flagged_in_range(&keys, 1, 3, 1).collect::<Vec<_>>(), [0]);
    assert_eq!(flagged_in_range(&keys, 1, u32::MAX, 1).collect::<Vec<_>>(), [0]);
    assert_eq!(flagged_in_range(&[], 1, 0, u32::MAX).count(), 0);
}
