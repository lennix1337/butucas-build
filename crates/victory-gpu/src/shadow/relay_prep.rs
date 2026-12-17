//! The shadow side of one submission's preparation and landing: the `Prep`
//! a submission runs under, the `Flights` that declare ranges in the air,
//! `merge_piece` and `outside`.
//! Runs on the submit thread (prepare) and `victory-relay` (land). Guards
//! rule 2: ranges a flight may write are not refreshed under it.
//! Neighbours: `host::relay`, `host::joins`, `land_pieces`.

use super::*;

/// Whether the copy-back of what shaders wrote runs on a thread of its own,
/// beside the submitting thread and outside the submission lock
/// (`VICTORY_RELAY=1` or `2`; off by default; not with kept snapshots,
/// [`keeps`]). `crate::host::relay` says what it does; here it changes
/// what a copy keeps:
///
/// - the ranges shaders may be writing are counted per submission
///   ([`Flights`]): a range two flights declared stays closed to refreshes
///   until both have been copied back;
/// - the merge of what the card wrote never stores into memory the card
///   may be writing ([`merge_piece`]): what it learns goes into title
///   memory and into the copy's reference (the snapshot, or the CPU's side
///   of a copy in the card's memory), under that reference's lock;
/// - what goes up to a copy in the card's memory is numbered
///   ([`card_dirty`]), so that a merge can tell the title's bytes the card
///   had not received from bytes the card wrote.
pub(crate) fn relay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default (stage 2, `crate::host::relay_exact`); `VICTORY_RELAY=0`
    // turns it off, `=1` asks for the first stage.
    // The crate's own tests run without it unless they ask: several of
    // them look at title memory right after a submission, which the
    // relay's landing thread may still be writing.
    *ON.get_or_init(|| std::env::var("VICTORY_RELAY").map_or(!cfg!(test), |v| v == "1" || v == "2") && !keeps())
}

/// The submission being prepared (its number among those started): what
/// [`Shadow::writing`] counts a declared range for ([`Flights`]).
pub(super) static PREPARED: AtomicU64 = AtomicU64::new(0);

/// A submission's preparing begins (`crate::host`, under the submission
/// lock).
pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

/// What a submission's preparing keeps for itself where it was a process
/// global ([`PREPARED`], [`SNAPS`]): with `VICTORY_PREP_WORKERS` above 1 two
/// submissions are prepared at once, each on a thread of its own, and one's
/// number and snapshots must not be the other's. The thread that prepares
/// puts it on with [`Prep::enter`]; its declares ([`Shadow::writing`]) are
/// made on that thread. A thread with none (every thread, without the
/// switch) uses the globals as before.
///
/// Where the bytes are: the snapshots noted here are (source, snapshot, bytes)
/// triples of addresses: no bytes. They are copied by [`take_snapshots`]
/// from the host copy (our memory) into the snapshot (reused memory).
pub(crate) struct Prep {
    pub(super) number: u64,
    pub(super) snaps: Mutex<Vec<(usize, usize, usize)>>,
}

thread_local! {
    /// The preparing this thread does, if it has its own.
    pub(super) static PREP: std::cell::RefCell<Option<std::sync::Arc<Prep>>> = const { std::cell::RefCell::new(None) };
}

/// Puts a [`Prep`] on a thread until dropped.
pub(crate) struct PrepOn(pub(super) Option<std::sync::Arc<Prep>>);

impl Drop for PrepOn {
    fn drop(&mut self) {
        let ours = PREP.with(|p| std::mem::replace(&mut *p.borrow_mut(), self.0.take()));
        // Snapshots noted after the preparing's `take_snapshots` (the picked
        // ranges' declares come after it) are left for the next one to take,
        // as the process-global list does without a `Prep`: handed over, or
        // they would be dropped with this preparing and the ranges' "before"
        // snapshots never filled (the copy-back's compare would then count
        // unchanged bytes as written by shaders).
        if let Some(ours) = ours {
            let left = std::mem::take(&mut *ours.snaps.lock().unwrap_or_else(|e| e.into_inner()));
            if !left.is_empty() {
                SNAPS.lock().unwrap_or_else(|e| e.into_inner()).extend(left);
            }
        }
    }
}

impl Prep {
    pub(crate) fn new(number: u64) -> std::sync::Arc<Prep> {
        std::sync::Arc::new(Prep { number, snaps: Mutex::new(Vec::new()) })
    }

    /// This thread prepares submission `self` until the guard is dropped (the
    /// previous one, if any, is put back).
    pub(crate) fn enter(self: &std::sync::Arc<Prep>) -> PrepOn {
        PrepOn(PREP.with(|p| p.borrow_mut().replace(self.clone())))
    }

    /// The submission number [`Shadow::writing`] counts a declared range
    /// for on this thread.
    pub(super) fn current_number() -> u64 {
        PREP.with(|p| p.borrow().as_ref().map(|p| p.number)).unwrap_or_else(|| PREPARED.load(Ordering::Relaxed))
    }

    /// Notes snapshots to take: this thread's own, or the process's.
    pub(super) fn note_snaps(snaps: impl Iterator<Item = (usize, usize, usize)>) {
        match PREP.with(|p| p.borrow().clone()) {
            Some(prep) => prep.snaps.lock().unwrap_or_else(|e| e.into_inner()).extend(snaps),
            None => SNAPS.lock().unwrap_or_else(|e| e.into_inner()).extend(snaps),
        }
    }

    /// The snapshots noted for what this thread prepares, taken.
    pub(super) fn take_snaps() -> Vec<(usize, usize, usize)> {
        match PREP.with(|p| p.borrow().clone()) {
            Some(prep) => std::mem::take(&mut *prep.snaps.lock().unwrap_or_else(|e| e.into_inner())),
            None => std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner())),
        }
    }
}

/// With [`relay`]: the number of the last send of changed ranges to the
/// card (`crate::host`'s order of the queue) that every fetch still to be
/// merged came after. Notes of sends up to it are of no use any more.
pub(super) static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

/// A fetch sent after send `number` is the oldest one that may still be
/// merged ([`RELAY_FETCHED`]).
pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

/// With [`relay`]: how many submissions that are not copied back yet
/// declared each range shaders may be writing (range, count, the last
/// submission that declared it).
///
/// Without it a range declared by two flights was one entry, and the end
/// of the first flight's copy-back removed it while the second was still
/// writing: the next refresh would have put title bytes over what the
/// second flight's shaders were writing.
#[derive(Default)]
pub(super) struct Flights(
    pub(super) std::collections::HashMap<(usize, usize), (u32, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
);

impl Flights {
    /// Submission `number` declares `range`: counted once for it, however
    /// often it declares it.
    pub(super) fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, number));
        if f.0 == 0 || f.1 != number {
            *f = (f.0 + 1, number);
        }
    }

    /// One submission that declared `ranges` (each once) is copied back:
    /// the ranges no other submission still holds, in order.
    pub(super) fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) if f.0 > 1 => f.0 -= 1,
                Some(_) => {
                    self.0.remove(range);
                    free.push(*range);
                }
                // Not counted (declared before anything counted): free.
                None => free.push(*range),
            }
        }
        free.sort_unstable();
        free
    }
}

/// The relay's merge of a stretch of a copy ([`relay`]). `now` is what the
/// card's memory holds, read once; `held` is the copy's reference for the
/// stretch (its snapshot, or the CPU's side of a copy in the card's
/// memory): what the card's memory held when it was last looked at;
/// `title` is title memory as just read. Every byte the card changed
/// (`now` differs from `held`) goes into `title` and into `held`; every
/// other byte of both stays as it is, so a byte the title wrote and the
/// card did not keeps the title's value. Whether `title` changed.
///
/// Nothing is stored into `now`'s source: the card may be writing it for a
/// later flight at this moment, and a store there, even of the value just
/// read, could undo that write. (The merge of a waited-for submission
/// stores every byte of a differing stretch back into the copy.)
pub(super) fn merge_piece(now: &[u8], held: &mut [u8], title: &mut [u8]) -> bool {
    let changed = merge_title(now, held, title);
    held.copy_from_slice(now);
    changed
}

/// Prepare the merge without accepting its bytes into the reference yet.
pub(super) fn merge_title(now: &[u8], held: &[u8], title: &mut [u8]) -> bool {
    let mut differs = 0u8;
    for ((n, h), t) in now.iter().zip(held).zip(title.iter_mut()) {
        let wrote = if *n != *h { 0xffu8 } else { 0 };
        let merged = (*t & !wrote) | (*n & wrote);
        differs |= merged ^ *t;
        *t = merged;
    }
    differs != 0
}

/// Accept bytes already in title memory or whose stores completed; leave
/// unconfirmed ranges in the old reference for a subsequent relay (#5122).
/// Failures are (offset, length) relative to the complete merged stretch.
pub(super) fn take_stored(held: &mut [u8], now: &[u8], offset: usize, failed: &[(usize, usize)]) {
    let end = offset + held.len();
    let mut at = offset;
    for &(from, n) in failed {
        let to = from + n;
        if to <= at || from >= end {
            continue;
        }
        let next = from.max(at);
        held[at - offset..next - offset].copy_from_slice(&now[at - offset..next - offset]);
        at = to.min(end);
    }
    held[at - offset..].copy_from_slice(&now[at - offset..]);
}

#[cfg(test)]
#[test]
fn a_failed_relay_store_remains_a_difference() {
    let mut held = [1; 8];
    let now = [2; 8];
    let mut title = [1; 8];
    assert!(merge_title(&now, &held, &mut title));
    assert_eq!(title, now);
    take_stored(&mut held[2..5], &now[2..5], 2, &[(1, 2), (4, 2), (9, 1)]);
    assert_eq!(held, [1, 1, 1, 2, 1, 1, 1, 1]);
    let mut title = [2; 8];
    title[0] = 1;
    assert!(merge_title(&now, &held, &mut title));
    take_stored(&mut held, &now, 0, &[]);
    assert_eq!(held, now);
}

/// `[from, to)` without the ranges of `skip`, in order.
pub(crate) fn outside(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

#[cfg(test)]
mod relay_tests {
    use super::{Flights, changed_runs, merge_piece, outside};

    /// A range two flights declared is free only when both are done, in
    /// either order; a submission that declares it many times counts once.
    #[test]
    fn a_range_stays_closed_until_every_flight_that_declared_it_is_done() {
        let (a, b) = ((0x1000, 0x2000), (0x1800, 0x3000));
        let mut flights = Flights::default();
        for _ in 0..3 {
            flights.declare(a, 7);
        }
        flights.declare(b, 7);
        flights.declare(a, 8);
        // Flight 7 lands: `a` is still flight 8's, `b` was only flight 7's.
        assert_eq!(flights.done(&[a, b]), vec![b]);
        // Declared again meanwhile by a third.
        flights.declare(a, 9);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        assert!(flights.0.is_empty());
        // The later flight first: the same.
        flights.declare(a, 1);
        flights.declare(a, 2);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        // A range never counted is free at once.
        assert_eq!(flights.done(&[b]), vec![b]);
    }

    /// The merge moves exactly the bytes the card changed, into title
    /// memory and into the reference, and stores nothing else.
    #[test]
    fn the_merge_stores_only_what_the_card_changed() {
        let held0: Vec<u8> = (0..200u32).map(|i| (i * 5 + 1) as u8).collect();
        let mut now = held0.clone();
        for at in [0usize, 3, 4, 5, 64, 199] {
            now[at] ^= 0x33;
        }
        // The title wrote other bytes meanwhile, and one the card wrote too.
        let mut title = held0.clone();
        for at in [1usize, 5, 100] {
            title[at] = 0xee;
        }
        let title0 = title.clone();
        let mut held = held0.clone();
        assert!(merge_piece(&now, &mut held, &mut title));
        for at in 0..200 {
            if now[at] != held0[at] {
                assert_eq!((title[at], held[at]), (now[at], now[at]), "the card's byte at {at}");
            } else {
                assert_eq!((title[at], held[at]), (title0[at], held0[at]), "untouched at {at}");
            }
        }
        // Again with nothing new: nothing changes and nothing is reported.
        let (title1, held1) = (title.clone(), held.clone());
        assert!(!merge_piece(&now, &mut held, &mut title));
        assert_eq!((title, held), (title1, held1));
    }

    #[test]
    fn ranges_are_cut_out() {
        assert_eq!(outside(10, 50, vec![]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(0, 10), (50, 60)]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(30, 35), (0, 12), (34, 40), (48, 99)]), vec![(12, 30), (40, 48)]);
        assert_eq!(outside(10, 50, vec![(0, 99)]), vec![]);
    }

    /// A model of a copy in the PC's memory under the relay: the card
    /// writes `copy` directly; `snap` is the snapshot; `title` is title
    /// memory. Flight A and flight B declare overlapping ranges and both
    /// are in the air; the title's CPU writes in between and its bytes are
    /// put in beside the flights' (`merge_under_writes`: into the copy and
    /// the snapshot); A lands while B is still writing; then B lands.
    #[test]
    fn two_flights_overlapping_ranges_and_a_cpu_write_in_between() {
        const N: usize = 64;
        let base: Vec<u8> = (0..N as u32).map(|i| i as u8).collect();
        let (mut copy, mut title) = (base.clone(), base.clone());
        // A declares [0, 40), B declares [24, 64): each byte's snapshot is
        // taken when the first range that holds it is declared.
        let (a, b) = ((0usize, 40usize), (24usize, 64usize));
        let mut snap = base.clone();
        // The card runs A: writes 4..12 and 30..34.
        for at in (4..12).chain(30..34) {
            copy[at] = 0xa0;
        }
        // The title's CPU writes 8..10 (over A's bytes), 20 and 50, after
        // A's refresh: the next submission's preparing finds them against
        // the snapshot and puts them in, into the copy and the snapshot.
        for at in [8usize, 9, 20, 50] {
            title[at] = 0x77;
        }
        for (at, n) in changed_runs(&title, &snap) {
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        // The card starts B: it has written 32..36 so far, over A's 32..34.
        for at in 32..36 {
            copy[at] = 0xb0;
        }
        // A lands (B still on the card): its range is merged. The copy is
        // read once and not written.
        let seen = copy.clone();
        {
            let mut t = title[a.0..a.1].to_vec();
            assert!(merge_piece(&seen[a.0..a.1], &mut snap[a.0..a.1], &mut t));
            title[a.0..a.1].copy_from_slice(&t);
        }
        assert_eq!(copy, seen, "the merge stores nothing into the copy");
        // A's bytes are in title memory, except where the title wrote
        // after A's shaders did (8, 9: the title's); B's first bytes came
        // along; nothing of B's range beyond A's was touched.
        for at in (4..8).chain(10..12).chain(30..32) {
            assert_eq!(title[at], 0xa0, "A's byte at {at}");
        }
        assert_eq!((title[8], title[9], title[20], title[50]), (0x77, 0x77, 0x77, 0x77));
        for at in 32..36 {
            assert_eq!(title[at], 0xb0, "B's byte so far at {at}");
        }
        // The card finishes B: 36..44.
        for at in 36..44 {
            copy[at] = 0xb1;
        }
        // The title's CPU writes 40 after B's shader did: found against
        // the snapshot at the next preparing, which is before B lands.
        title[40] = 0x55;
        for (at, n) in changed_runs(&title[b.0..b.1], &snap[b.0..b.1]) {
            let at = at + b.0;
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        // B lands.
        let seen = copy.clone();
        {
            let mut t = title[b.0..b.1].to_vec();
            assert!(merge_piece(&seen[b.0..b.1], &mut snap[b.0..b.1], &mut t));
            title[b.0..b.1].copy_from_slice(&t);
        }
        // B's results are there, never replaced by A's older ones.
        for at in 32..36 {
            assert_eq!(title[at], 0xb0);
        }
        for at in (36..40).chain(41..44) {
            assert_eq!(title[at], 0xb1, "B's byte at {at}");
        }
        assert_eq!(title[40], 0x55, "the title wrote it last");
        // In the declared ranges the copy, the snapshot and title memory
        // now agree byte for byte: nothing is left to hand back, and
        // nothing was lost.
        assert_eq!(copy[a.0..b.1], title[a.0..b.1]);
        assert_eq!(snap[a.0..b.1], title[a.0..b.1]);
        // A third merge finds nothing.
        let mut t = title.clone();
        assert!(!merge_piece(&copy, &mut snap, &mut t));
    }

    /// A model of a copy in the card's memory under the relay: `card` is
    /// the card's side, `cpu` the CPU's side, `title` title memory. The
    /// title's changed bytes go into the CPU's side at once and up to the
    /// card with a later send; pieces fetched before that send must not
    /// take the card's older bytes there for something the card wrote.
    #[test]
    fn title_bytes_not_yet_on_the_card_are_not_taken_for_shader_writes() {
        const N: usize = 48;
        let base: Vec<u8> = (0..N as u32).map(|i| (i + 100) as u8).collect();
        let (mut card, mut cpu, mut title) = (base.clone(), base.clone(), base.clone());
        // Flight A's shaders write 10..14 on the card.
        for at in 10..14 {
            card[at] = 0xa0;
        }
        // The title's CPU writes 12 (over A's) and 30; the preparing of
        // the next submission puts both into the CPU's side and notes them
        // to go up (send 5). They are not on the card yet.
        title[12] = 0x77;
        title[30] = 0x78;
        let mut noted = Vec::new();
        for (at, n) in changed_runs(&title, &cpu) {
            cpu[at..at + n].copy_from_slice(&title[at..at + n]);
            noted.push((at, at + n, 5u64));
        }
        // A's pieces are fetched after send 4, before send 5: the fetch
        // holds A's bytes and the card's old bytes at 12 and 30.
        let fetched = card.clone();
        let fetched_after = 4u64;
        // Send 5 goes up behind it.
        for &(a, b, _) in &noted {
            card[a..b].copy_from_slice(&cpu[a..b]);
        }
        // The merge leaves out what went up after the fetch.
        let skip: Vec<(usize, usize)> = noted.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)).collect();
        let mut changed = false;
        for (a, b) in outside(0, N, skip) {
            let mut t = title[a..b].to_vec();
            changed |= merge_piece(&fetched[a..b], &mut cpu[a..b], &mut t);
            title[a..b].copy_from_slice(&t);
        }
        assert!(changed);
        // A's bytes arrived; the title's two writes stand, in title memory
        // and on both sides of the copy.
        for at in [10usize, 11, 13] {
            assert_eq!((title[at], cpu[at]), (0xa0, 0xa0));
        }
        assert_eq!((title[12], cpu[12], card[12]), (0x77, 0x77, 0x77));
        assert_eq!((title[30], cpu[30], card[30]), (0x78, 0x78, 0x78));
        assert_eq!(card, cpu);
        assert_eq!(card, title);
        // Without the leaving out, the card's old byte at 30 would have
        // been taken for a shader write and put over the title's.
        let mut wrong_title = title.clone();
        let mut wrong_cpu = cpu.clone();
        merge_piece(&fetched, &mut wrong_cpu, &mut wrong_title);
        assert_eq!(wrong_title[30], base[30]);
    }
}

#[cfg(test)]
mod prep_tests {
    use super::*;
    use crate::host::prep::{Section, Tickets};

    /// The flight counts of the declares (`Shadow::writing`), which count a
    /// range once for a submission, come out as the serial run's when the
    /// declares of two submissions are made in the order of their tickets,
    /// from two threads each with a [`Prep`] of its own. Out of that order
    /// `Flights::declare` counts a range again each time the submission
    /// changes: the reason the declares are a chain.
    #[test]
    fn declares_from_two_threads_in_ticket_order_count_as_the_serial_run_does() {
        let ranges: Vec<(usize, usize)> = (0..64).map(|i| (i * 4096, i * 4096 + 4096)).collect();
        let serial = {
            let mut f = Flights::default();
            for n in 1..=2u64 {
                for r in &ranges {
                    f.declare(*r, n);
                    f.declare(*r, n);
                }
            }
            f.0
        };
        assert!(serial.values().all(|&(count, _)| count == 2), "each range is held by both submissions");
        for round in 0..20 {
            let tickets = Tickets::new();
            let flights = Mutex::new(Flights::default());
            let groups = [tickets.group(), tickets.group()];
            std::thread::scope(|s| {
                // The later group's thread starts first, and the earlier waits.
                for (i, mut g) in groups.into_iter().enumerate().rev() {
                    let (flights, ranges) = (&flights, &ranges);
                    s.spawn(move || {
                        let prep = Prep::new(i as u64 + 1);
                        let _on = prep.enter();
                        if i == 0 {
                            std::thread::sleep(std::time::Duration::from_micros(300 * (round % 3) as u64));
                        }
                        let _turn = g.enter(Section::Declare);
                        for r in ranges {
                            // (As `Shadow::writing` does: twice, which counts once.)
                            flights.lock().unwrap().declare(*r, Prep::current_number());
                            flights.lock().unwrap().declare(*r, Prep::current_number());
                        }
                    });
                }
            });
            assert_eq!(flights.lock().unwrap().0, serial, "round {round}");
        }
    }

    /// Without a `Prep` a thread declares under the process's number and
    /// notes snapshots in the process's list, as before.
    #[test]
    fn a_thread_without_a_prep_uses_the_globals() {
        let own = Prep::new(41);
        {
            let _on = own.enter();
            assert_eq!(Prep::current_number(), 41);
            Prep::note_snaps([(1, 2, 3)].into_iter());
            assert_eq!(Prep::take_snaps(), [(1, 2, 3)]);
        }
        assert!(own.snaps.lock().unwrap().is_empty(), "taken");
    }

    /// Snapshots noted after `take_snapshots` (the picked ranges' declares
    /// come after it) are not lost with the `Prep`: they go to the process's
    /// list for the next take, as they stay there serially.
    #[test]
    fn snapshots_noted_after_the_take_are_left_for_the_next() {
        let mark = (0x5eed_0001usize, 0x5eed_0002usize, 7usize);
        std::thread::spawn(move || {
            let own = Prep::new(42);
            {
                let _on = own.enter();
                assert!(Prep::take_snaps().is_empty());
                // (After the take, as `writing` after `picked::declare`.)
                Prep::note_snaps([mark].into_iter());
            }
            assert!(own.snaps.lock().unwrap().is_empty());
            // A thread with no Prep takes it, as the next submission does.
            assert!(Prep::take_snaps().contains(&mark), "the snapshot was dropped with its Prep");
        })
        .join()
        .unwrap();
    }
}
