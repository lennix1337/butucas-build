//! Tests of the parts of a range and the journal's notes under many threads:
//! notes only go up and a reader with a fresh number sees every lower note.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::*;

fn rng(seed: &mut u64, n: usize) -> usize {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (*seed >> 33) as usize % n.max(1)
}

/// The parts of a range, its pieces, and what is read of it a part at a
/// time or holding its parts, over ranges across the parts' bounds.
#[test]
fn parts_pieces_and_ranges_agree() {
    const P: usize = 1 << SHARD_SHIFT;
    assert_eq!(shards_of(0, 0), 0);
    assert_eq!(shards_of(0, 1), 1);
    assert_eq!(shards_of(P - 1, P + 1), 0b11);
    assert_eq!(shards_of(63 * P, 65 * P), 1 << 63 | 1);
    assert_eq!(shards_of(5, 5 + SHARDS * P), u64::MAX);
    assert_eq!(pieces(P - 2, 2 * P + 3), Some(vec![(P - 2, P), (P, 2 * P), (2 * P, 2 * P + 3)]));
    assert_eq!(pieces(0, 1 << 40), None);
    let notes = Notes::new();
    let mut want: BTreeMap<usize, u64> = BTreeMap::new();
    let mut seed = 7;
    for n in 1..4000u64 {
        let page = rng(&mut seed, 70 * P);
        let mut held = notes.hold(shards_of_pages([page]), true);
        held.note(page, WHOLE, n);
        want.insert(page, n);
    }
    let mut scratch = Vec::with_capacity(4096);
    let capacity = scratch.capacity();
    for _ in 0..500 {
        let first = rng(&mut seed, 70 * P);
        let last = first + rng(&mut seed, 3 * P);
        let expected: Vec<(usize, u64)> = want.range(first..last).map(|(&p, &w)| (p, w)).collect();
        assert_eq!(notes.range(first, last), expected, "{first}..{last} a part at a time");
        assert_eq!(notes.hold(shards_of(first, last), false).range(first, last), expected, "{first}..{last} held");
        // With a floor (`VICTORY_ASK_PRUNE`): the notes above it, no more, no fewer.
        let floor = rng(&mut seed, 4200) as u64;
        let above: Vec<(usize, u64)> = expected.iter().copied().filter(|n| n.1 > floor).collect();
        assert_eq!(notes.range_above(first, last, floor), above, "{first}..{last} above {floor}");
        assert_eq!(notes.hold(shards_of(first, last), false).range_above(first, last, floor), above, "{first}..{last} held above {floor}");
        notes.range_above_into(first, last, floor, &mut scratch);
        assert_eq!(scratch, above);
        notes.hold(shards_of(first, last), false).range_above_into(first, last, 0, &mut scratch);
        assert_eq!(scratch, expected);
        assert_eq!(notes.any(first, last, |p, w| p % 3 == 1 && w > floor), expected.iter().any(|&(p, w)| p % 3 == 1 && w > floor));
        assert_eq!(scratch.capacity(), capacity);
    }
    // The whole space: each part once.
    assert_eq!(notes.range(0, usize::MAX / 2), want.iter().map(|(&p, &w)| (p, w)).collect::<Vec<_>>());
    assert_eq!(notes.hold(u64::MAX, false).range(0, usize::MAX / 2).len(), want.len());
    notes.range_above_into(0, usize::MAX / 2, 2000, &mut scratch);
    assert_eq!(scratch, want.iter().filter(|&(_, &w)| w > 2000).map(|(&p, &w)| (p, w)).collect::<Vec<_>>());
    assert!(!notes.any(0, usize::MAX / 2, |_, w| w >= 4000));
    notes.range_above_into(10, 10, 0, &mut scratch);
    assert!(scratch.is_empty());
}

/// Noted out of order (shared noters' numbers may come in any order): a
/// page's note, and its parts', only go up.
#[test]
fn notes_only_go_up() {
    let mut s = Shard::new();
    assert_eq!(s.note(3, WHOLE, 9), 0);
    assert_eq!(s.note(3, 0b11, 5), 9);
    assert_eq!(s.written[&3], 9);
    assert_eq!(s.parts_since(3, 8), WHOLE, "all of it at 9");
    assert_eq!(s.note(3, 0b100, 12), 9);
    assert_eq!(s.parts_since(3, 9), 0b100);
    // An older whole note leaves the newer part as it is.
    assert_eq!(s.note(3, WHOLE, 10), 12);
    assert_eq!(s.parts_since(3, 10), 0b100);
    assert_eq!(s.parts_since(3, 9), WHOLE);
    assert_eq!(s.written[&3], 12);
}

/// Many threads note pages (holding their parts for writing, a number
/// taken under them) and read ranges with a fresh number (holding their
/// parts for reading), the parts taken in any mix: every reader sees
/// every note of a lower number of its range's pages (what keeps a write
/// from being lost), and nobody waits for ever. (A watchdog fails the
/// test after 60 s.)
#[test]
fn a_fresh_number_sees_every_lower_note_and_nobody_deadlocks() {
    const P: usize = 1 << SHARD_SHIFT;
    const THREADS: usize = 8;
    const ROUNDS: usize = 3000;
    static NOTES: Notes = Notes::new();
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Per thread: what it noted (page, number) and what it read
        // (first, last, number, the notes read).
        type Read = (usize, usize, u64, Vec<(usize, u64)>);
        let logs: Vec<(Vec<(usize, u64)>, Vec<Read>)> = std::thread::scope(|s| {
            let all: Vec<_> = (0..THREADS)
                .map(|t| {
                    s.spawn(move || {
                        let mut seed = t as u64 * 104_729 + 3;
                        let (mut noted, mut read) = (Vec::new(), Vec::new());
                        for _ in 0..ROUNDS {
                            let first = rng(&mut seed, 200 * P);
                            if rng(&mut seed, 2) == 0 {
                                // A few pages, some far apart.
                                let mut pages: Vec<usize> =
                                    (0..1 + rng(&mut seed, 6)).map(|_| first + rng(&mut seed, 3 * P)).collect();
                                if rng(&mut seed, 4) == 0 {
                                    pages.push(rng(&mut seed, 200 * P));
                                }
                                let mut held = NOTES.hold(shards_of_pages(pages.iter().copied()), true);
                                let now = NUMBER.fetch_add(1, Relaxed) + 1;
                                for &p in &pages {
                                    held.note(p, WHOLE, now);
                                    noted.push((p, now));
                                }
                            } else {
                                let last = first + 1 + rng(&mut seed, 3 * P);
                                let held = NOTES.hold(shards_of(first, last), false);
                                let now = NUMBER.fetch_add(1, Relaxed) + 1;
                                read.push((first, last, now, held.range(first, last)));
                            }
                        }
                        (noted, read)
                    })
                })
                .collect();
            all.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut by_page: std::collections::HashMap<usize, Vec<u64>> = Default::default();
        for (noted, _) in &logs {
            for &(p, n) in noted {
                by_page.entry(p).or_default().push(n);
            }
        }
        by_page.values_mut().for_each(|v| v.sort_unstable());
        let mut checked = 0;
        for (_, read) in &logs {
            for (first, last, now, seen) in read {
                let seen: std::collections::HashMap<usize, u64> = seen.iter().copied().collect();
                for (&p, ns) in by_page.iter().filter(|(p, _)| (*first..*last).contains(*p)) {
                    // The highest note below the reader's number.
                    let below = ns.partition_point(|n| n < now);
                    if below > 0 {
                        let wanted = ns[below - 1];
                        let got = seen.get(&p).copied().unwrap_or(0);
                        assert!(got >= wanted, "page {p}: read {got} with number {now}, note {wanted} missed");
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 1000, "only {checked} checks");
        done.send(()).unwrap();
    });
    wait.recv_timeout(std::time::Duration::from_secs(60)).expect("the parts' holders deadlocked (or a check failed)");
}

/// The journal's functions themselves, with the switch on in all threads
/// and in every other one (as in an A/B run): writers and askers of one
/// region; a submission's one asking standing over another region, its
/// thread writing there (told with `wrote` or found by its asking), and
/// other threads asking about that region meanwhile. Whoever wrote a page
/// before asking is told of that write.
#[test]
fn no_write_is_lost_with_port_7() {
    let _guard = super::tests::ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    askers_and_a_submission(1);
    askers_and_a_submission(2);
}

/// `port`: 1, renderer port #7 on in all threads; 2, in every other.
fn askers_and_a_submission(port: u8) {
    const MEM_WRITE_WATCH: u32 = 0x20_0000;
    const PAGES: usize = 48;
    const HALF: usize = PAGES / 2;
    const THREADS: usize = 6;
    // SAFETY: a reservation of our own, freed at the end.
    let at = unsafe {
        VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
    } as usize;
    assert!(at != 0 && at.is_multiple_of(PAGE));
    let shared_before = PORT7.shared_notes.load(Relaxed);
    let skipped_before = PORT7.skipped.load(Relaxed);
    std::thread::scope(|s| {
        // Writers and askers of the first half.
        for t in 0..THREADS {
            s.spawn(move || {
                PORT_JOURNAL_IN_TEST.set(port == 1 || t % 2 == 0);
                let mut last = [0u64; HALF];
                let mut seed = t as u64 * 7919 + 1;
                for _ in 0..2500 {
                    let page = rng(&mut seed, HALF);
                    let from = page - rng(&mut seed, page.min(8) + 1);
                    let to = page + 1 + rng(&mut seed, (HALF - page).min(8));
                    // SAFETY: committed memory of ours.
                    unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                    let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                    let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                    assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                    for l in &mut last[from..to] {
                        *l = now;
                    }
                    // Now and then a no-op of the standing asking's.
                    if rng(&mut seed, 16) == 0 {
                        wrote(at + page * PAGE, 8);
                        ask_ahead_done();
                    }
                }
            });
        }
        // Askers of the second half that write nothing there: they take
        // the kernel's answers from the submission's thread.
        for t in 0..2 {
            s.spawn(move || {
                PORT_JOURNAL_IN_TEST.set(port == 1 || t == 0);
                let mut seed = t as u64 * 31 + 5;
                for _ in 0..3000 {
                    let page = HALF + rng(&mut seed, HALF);
                    let to = (page + 1 + rng(&mut seed, 4)).min(PAGES);
                    let _ = writes(at + page * PAGE, at + to * PAGE, false);
                }
            });
        }
        // The submission: writes pages of the second half, asks once over
        // all of it, writes more and tells `wrote`, reads everything from
        // the standing asking, ends it.
        s.spawn(move || {
            let mut last = [0u64; HALF];
            let mut seed = 99;
            for round in 0..400 {
                PORT_JOURNAL_IN_TEST.set(port == 1 || round % 2 == 0);
                let before: Vec<usize> = (0..3).map(|_| rng(&mut seed, HALF)).collect();
                for &p in &before {
                    // SAFETY: committed memory of ours.
                    unsafe { ((at + (HALF + p) * PAGE) as *mut u64).write_volatile(round) };
                }
                let ranges: Vec<(usize, usize)> =
                    (0..4).map(|k| (at + (HALF + k * 6) * PAGE, at + (HALF + k * 6 + 6) * PAGE)).collect();
                ask_once(&ranges);
                let told = rng(&mut seed, HALF);
                // SAFETY: committed memory of ours.
                unsafe { ((at + (HALF + told) * PAGE + 64) as *mut u64).write_volatile(round) };
                wrote(at + (HALF + told) * PAGE + 64, 8);
                let mut read: Vec<usize> = before.iter().copied().chain([told]).collect();
                read.sort_unstable();
                read.dedup();
                for p in read {
                    let (now, written) =
                        writes(at + (HALF + p) * PAGE, at + (HALF + p + 1) * PAGE, false).expect("write-watched");
                    let number = written.iter().find(|w| w.0 == at / PAGE + HALF + p).map_or(0, |w| w.1);
                    assert!(number > last[p], "round {round}, page {p}: {number} is not after {}", last[p]);
                    last[p] = now;
                }
                ask_ahead_done();
                ask_once_end();
            }
        });
    });
    assert!(PORT7.shared_notes.load(Relaxed) > shared_before, "the shared notings ran");
    assert!(PORT7.skipped.load(Relaxed) > skipped_before, "needless takings alone were left out");
    // SAFETY: the reservation made above.
    unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
}
