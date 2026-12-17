//! Tests of the parts of a page the journal notes as written.

use super::*;

#[test]
fn ranges_asked_ahead_hold_what_lies_in_one_of_them() {
    let all = [(10, 20), (12, 14), (30, 40), (15, 35), (50, 51)];
    let mut ahead = Ahead::new();
    ahead.set(all.to_vec());
    for first in 0..60 {
        for last in first + 1..62 {
            let slow = all.iter().any(|&(a, b)| a <= first && last <= b);
            assert_eq!(ahead.holds_with_cover(first, last, || false), slow, "{first}..{last}");
        }
    }
    assert!(!Ahead::new().holds(0, 1));
    assert_eq!(ahead.take().len(), all.len());
    assert!(ahead.is_empty() && !ahead.holds(10, 11));
}

#[test]
fn same_asking_continuous_cover_matches_each_page() {
    let mut ahead = Ahead::new();
    // Overlap, touching intervals, nested intervals, duplicates, and holes.
    let all = [(30, 40), (10, 20), (20, 25), (12, 14), (24, 30), (30, 40), (41, 45)];
    ahead.set(all.to_vec());
    for first in 0..50 {
        for last in first + 1..51 {
            let expected = (first..last).all(|p| all.iter().any(|&(a, b)| a <= p && p < b));
            assert_eq!(ahead.holds_with_cover(first, last, || true), expected, "{first}..{last}");
        }
    }
    assert!(ahead.holds_with_cover(10, 40, || true));
    assert!(!ahead.holds_with_cover(10, 40, || false));
    assert!(!ahead.holds_with_cover(10, 45, || true));
    assert_eq!(ahead.take().len(), all.len());
    assert!(!ahead.holds_with_cover(10, 40, || true));
}

#[test]
fn distinct_standing_numbers_do_not_supply_combined_cover() {
    let mut j = Journal { notes: Notes::new(), ahead: Ahead::new(), ahead_asked: 7, kept: true, standings: Vec::new() };
    j.ahead.set(vec![(10, 20)]);
    let mut beside = Ahead::new();
    beside.set(vec![(20, 30)]);
    j.standings.push(Standing { handle: 1, number: 9, ahead: beside });
    assert_eq!(j.holder(10, 20), Some(7));
    assert_eq!(j.holder(20, 30), Some(9));
    assert_eq!(j.holder(10, 30), None);
}

#[test]
fn the_parts_of_a_page_written_since_it_was_taken() {
    let mut j = Shard::new();
    assert_eq!(j.parts_since(7, 0), WHOLE);
    assert_eq!(j.note(7, WHOLE, 3), 0);
    // Parts 0 and 5 at 4, part 5 again at 6: at 2 the whole page is due.
    assert_eq!(j.note(7, 0b10_0001, 4), 3);
    assert_eq!(j.note(7, 0b10_0000, 6), 4);
    assert_eq!(j.parts_since(7, 2), WHOLE);
    assert_eq!(j.parts_since(7, 3), 0b10_0001);
    assert_eq!(j.parts_since(7, 4), 0b10_0000);
    assert_eq!(j.parts_since(7, 5), 0b10_0000);
    assert_eq!(j.parts_since(7, 6), 0);
    // Written whole: all of it, whoever took it before.
    assert_eq!(j.note(7, WHOLE, 8), 6);
    assert_eq!(j.parts_since(7, 7), WHOLE);
    // A page never written before: what was not named was never written.
    assert_eq!(j.note(9, 0b100, 9), 0);
    assert_eq!(j.parts_since(9, 5), 0b100);
}
