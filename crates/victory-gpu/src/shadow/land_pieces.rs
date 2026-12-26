//! `Shadow::land_card`, `land_back` and `landed`: the per-copy side of a
//! landing job of the relay.
//! Runs on `victory-relay` (and wide workers). Guards rule 2. Neighbours:
//! `copy_back`, `merge_back`, `host::relay`.

use super::*;

impl Shadow {
    /// [`Shadow::card_merge_relay`] of several pieces, each within one
    /// 64 KiB block of title memory: from and to (offsets in the copy), and
    /// where the fetched bytes are. On any thread: several may land pieces
    /// of one copy, no two the same bytes. Returns the bytes put into title
    /// memory.
    ///
    /// What is left out is as there, asked once for all of them: the notes
    /// of bytes that went up (or are to go up) behind the fetch only move
    /// from `dirty` to `sent`, with a later number, and grow only by
    /// [`Shadow::merge_under_writes`], which the lock held here keeps out.
    ///
    /// # Safety
    /// The third of each piece is the address of its bytes, which stay as
    /// they are during the call.
    pub(crate) unsafe fn land_card(
        &self,
        pieces: &[(usize, usize, usize)],
        fetched_after: u64,
        notes: &mut crate::land::Notes,
        audit_mask: Option<&dyn Fn(usize) -> Option<u16>>,
    ) -> u64 {
        // SAFETY: same pieces and lifetime as the caller's slice.
        unsafe { self.land_card_from(pieces.iter().copied(), fetched_after, notes, audit_mask) }
    }

    /// Same merge, with repeatable metadata borrowed from the relay's run.
    ///
    /// # Safety
    /// Both iterator traversals must yield identical pieces in the same
    /// order; their fetched addresses must stay valid and unchanged until
    /// this call returns, as for `land_card`.
    pub(crate) unsafe fn land_card_from(
        &self,
        pieces: impl ExactSizeIterator<Item = (usize, usize, usize)> + Clone,
        fetched_after: u64,
        notes: &mut crate::land::Notes,
        audit_mask: Option<&dyn Fn(usize) -> Option<u16>>,
    ) -> u64 {
        let Some(card) = &self.card else {
            return 0;
        };
        let waiting = std::time::Instant::now();
        let _merging = self.merge_shared();
        crate::land::spent(crate::land::stat::LOCK, waiting);
        let (from, to) = pieces.clone().fold((usize::MAX, 0), |(a, b), p| (a.min(p.0), b.max(p.1)));
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < to && b > from).collect();
            sent.near(fetched_after, from, to, &mut skip);
            skip
        };
        // The same snapshot is used by every piece in this run. Union its
        // exclusions once; retain the old walk for invalid ranges or with
        // the experiment off. No change to the merge lock or exclusions.
        let planned = crate::land::range_plan() && skip.iter().all(|&(a, b)| a < b);
        let exclusions = skip.len();
        let skip = if planned { join_policy(skip, true) } else { skip };
        if crate::land::range_stats() {
            crate::land::range_run(planned, pieces.len(), exclusions, skip.len());
        }
        let mut planned_parts = Vec::new();
        let mut put = 0;
        // The pieces of the run are cut by what they leave out first when
        // the guards of those that touch are opened together
        // (`VICTORY_LAND_OPEN_AHEAD`, [`crate::land::open_ahead`]); the
        // buffers are the thread's own, kept between runs.
        let ahead = planned && crate::land::open_ahead_wanted() && pieces.len() > 1;
        let mut cut = if ahead { take_cut() } else { Cut::default() };
        if ahead {
            for (lo, hi, now) in pieces.clone() {
                if lo >= hi || hi > self.len as usize {
                    continue;
                }
                crate::land::unskipped_parts(lo, hi, &skip, &mut planned_parts);
                let from = cut.parts.len();
                cut.parts.extend_from_slice(&planned_parts);
                cut.pieces.push((lo, hi, now, from, cut.parts.len()));
            }
            // SAFETY: the pieces are the ones put below, in this order; the
            // fetched bytes and the CPU's side are ours for the run (the
            // caller's, and the merge lock).
            unsafe {
                crate::land::open_ahead(
                    notes,
                    cut.pieces.iter().map(|&(lo, _, now, a, b)| (self.start as usize + lo, now as *const u8, self.data.add(lo), &cut.parts[a..b])),
                )
            };
        }
        let mut one = |lo: usize, hi: usize, now: usize, parts: &[(usize, usize)]| -> u64 {
            // SAFETY: inside the mapping (checked by the caller), in a range
            // declared and not done with, which no refresh writes; the
            // title's bytes are kept out by the lock; the caller's.
            // Where title memory is not mapped the CPU's side keeps what
            // the card wrote, as before.
            self.note_read(9, hi - lo);
            // SAFETY: identical stable fetched bytes and eligible held
            // ranges as the following merge, under the same merging lock.
            unsafe { crate::land::merge_oracle::observe(self.start as usize + lo, now as *const u8, self.data.add(lo), hi - lo, parts) };
            if let Some(mask) = audit_mask.and_then(|mask| mask(lo)) {
                debug_assert_eq!(hi - lo, crate::land::BLOCK);
                // Check only bytes the old merge would consider, under
                // exactly the same exclusion snapshot and merge lock.
                let page = crate::host::subpage::PAGE;
                let (mut spans, mut different) = (0, 0);
                for &(from, end) in parts {
                    let mut at = from;
                    while at < end {
                        let index = at / page;
                        let to = end.min((index + 1) * page);
                        if mask >> index & 1 == 0 {
                            spans += 1;
                            // SAFETY: these are disjoint, stable subranges of the
                            // fetched snapshot and held mapping, as for piece_fetched.
                            let differs = unsafe { crate::safecopy::differ((now as *const u8).add(at), self.data.add(lo + at), to - at) };
                            different += u64::from(differs);
                        }
                        at = to;
                    }
                }
                crate::host::subpage::checked(spans, different);
            }
            let merged =
                // SAFETY: `now` is the fetched snapshot, `self.data.add(lo)` is inside the mapping, and `parts` are disjoint subranges.
                unsafe { crate::land::piece_fetched(self.start as usize + lo, now as *const u8, self.data.add(lo), parts, notes, self) };
            self.walls_merged(hi - lo, merged as usize);
            #[cfg(feature = "diagnostics")]
            {
                crate::origin::fetched(self.start as usize + lo, hi - lo);
                crate::origin::landed(self.start as usize + lo, merged as usize);
            }
            if merged > 0 {
                self.note_landing(lo, hi);
                crate::land::census::put(self, merged);
            }
            merged
        };
        if ahead {
            for &(lo, hi, now, a, b) in &cut.pieces {
                put += one(lo, hi, now, &cut.parts[a..b]);
            }
            keep_cut(cut);
        } else {
            for (lo, hi, now) in pieces {
                if lo >= hi || hi > self.len as usize {
                    continue;
                }
                let old_parts;
                let parts = if planned {
                    crate::land::unskipped_parts(lo, hi, &skip, &mut planned_parts);
                    &planned_parts
                } else {
                    let near: Vec<(usize, usize)> = skip.iter().copied().filter(|&(a, b)| a < hi && b > lo).collect();
                    old_parts = outside(lo, hi, near).into_iter().map(|(a, b)| (a - lo, b - lo)).collect();
                    &old_parts
                };
                put += one(lo, hi, now, parts);
            }
        }
        // (What was opened or looked at for this copy is of no use to the next.)
        notes.end_run();
        put
    }

    /// [`Shadow::relay_merge`] of a piece `[at, at + n)` (within one 64 KiB
    /// block of title memory) of a copy in the PC's memory; on any thread,
    /// as [`Shadow::land_card`]. The copy is read once and never written.
    /// Returns the bytes put into title memory.
    pub(crate) fn land_back(&self, at: usize, n: usize, notes: &mut crate::land::Notes) -> u64 {
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let waiting = std::time::Instant::now();
        let _merging = self.merge_shared();
        crate::land::spent(crate::land::stat::LOCK, waiting);
        // The snapshot's memory stays where it is until the range is done
        // with (`copy_back_done`), which comes after this.
        let Some(held) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(Vec::as_mut_ptr) else {
            return 0;
        };
        // SAFETY: inside the copy's mapping (checked above), which only the
        // card writes there, and inside the snapshot's allocation, which
        // holds the copy's length (`writing`): these offsets are in a range
        // declared and not done with, whose bytes it holds, and the lock
        // keeps out what else writes them. Title memory that is not there
        // is looked at again when the next flight that declared the range
        // lands.
        {
            self.note_read(10, n);
            // SAFETY: `at + n <= self.len` checked above; `self.merging` and `self.before` locks keep `held` and `self.data` valid.
            unsafe { crate::land::piece(self.start as usize + at, self.data.add(at), held.add(at), &[(0, n)], false, notes, self) }
        }
    }

    /// What shaders wrote in 64 KiB block `block` (of title memory) of this
    /// copy was put into title memory beside the guard, which was noted as a
    /// write with number `now`, `before` the number of the block's last write
    /// before. If the copy held title memory's bytes of the block ahead of
    /// that it holds them still, and is noted to ([`crate::land`] says why);
    /// whether it was.
    ///
    /// That it did: it took the whole block after that write, and no other
    /// came that is not noted yet. Looked at after the note, whatever comes
    /// later has a number above it: a write of the title's takes the block's
    /// bit, until an asking has noted it.
    pub(crate) fn landed(&self, block: usize, before: u64, now: u64) -> bool {
        let Some(page) = block.checked_sub(self.start as usize / PAGE) else {
            return false;
        };
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let Some(at) = copied.get_mut(page) else {
            return false;
        };
        let held = *at != 0 && *at >= before && crate::watch::block_published(block);
        if held {
            *at = (*at).max(now);
        }
        held
    }
}

/// A run's pieces cut by what they leave out: offsets in the copy, where
/// the fetched bytes are, and the range of `parts` that belongs to each.
#[derive(Default)]
struct Cut {
    pieces: Vec<(usize, usize, usize, usize, usize)>,
    parts: Vec<(usize, usize)>,
}

thread_local! {
    static CUT: std::cell::RefCell<Cut> = std::cell::RefCell::new(Cut::default());
}

/// The thread's buffers for [`Cut`], emptied.
fn take_cut() -> Cut {
    let mut cut = CUT.with(|c| std::mem::take(&mut *c.borrow_mut()));
    cut.pieces.clear();
    cut.parts.clear();
    cut
}

/// Keeps the buffers for the next run, unless a run made them very large.
fn keep_cut(cut: Cut) {
    const MOST: usize = 1 << 14;
    if cut.pieces.capacity() <= MOST && cut.parts.capacity() <= MOST * 4 {
        CUT.with(|c| *c.borrow_mut() = cut);
    }
}

#[cfg(test)]
mod land_tests {
    use super::{Card, PIECE, Shadow};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// A copy in the card's memory of title memory at `title` (its card side
    /// is never looked at here), all bytes 0 on the CPU's side.
    fn copy_of(title: usize, len: usize) -> Option<Shadow> {
        let (buffer, data) = crate::host::host()?.shared_buffer(len as u64)?;
        // SAFETY: the mapping, `len` bytes.
        unsafe { std::ptr::write_bytes(data, 0, len) };
        let mut shadow = Shadow::new(buffer.clone(), data, 0, title as u64, len as u64);
        shadow.card = Some(Card {
            staging: Some(buffer),
            before: Mutex::default(),
            dirty: Mutex::default(),
            sent: Mutex::default(),
                touched: Default::default(),
            size: len as u64,
        });
        Some(shadow)
    }

    /// Memory that stays (`crate::watch` knows its addresses): private, or a
    /// view noted as the runtime notes the title's.
    fn memory(len: usize, view: bool) -> usize {
        use windows_sys::Win32::System::Memory as mem;
        // SAFETY: plain allocations of our own.
        unsafe {
            if !view {
                return mem::VirtualAlloc(std::ptr::null(), len, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as usize;
            }
            let section = mem::CreateFileMappingW(-1isize as _, std::ptr::null(), mem::PAGE_READWRITE, 0, len as u32, std::ptr::null());
            let at = mem::MapViewOfFile(section, mem::FILE_MAP_WRITE, 0, 0, len).Value as usize;
            crate::inplace::title_memory_section(section as usize, len as u64, true);
            crate::title_memory::title_memory_remapped(at, len);
            crate::inplace::title_memory_view(at, len, section as usize, 0);
            at
        }
    }

    fn random(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 8) as usize
    }

    /// [`Shadow::land_card`] leaves title memory and the CPU's side as
    /// [`Shadow::card_merge_relay`] does, with title bytes that went up
    /// behind the fetch, or have not gone up, left out.
    #[test]
    fn pieces_land_as_the_merge_one_by_one_lands_them() {
        assert!(crate::safecopy::on());
        const LEN: usize = 3 * PIECE;
        let mut seed = 0x1234_5678_9abcu64;
        for view in [false, true] {
            let (a, b) = (memory(LEN, view), memory(LEN, view));
            let (Some(one), Some(many)) = (copy_of(a, LEN), copy_of(b, LEN)) else {
                return; // no host GPU
            };
            // SAFETY: the two memories and the two mappings.
            let bytes = |at: usize| unsafe { std::slice::from_raw_parts_mut(at as *mut u8, LEN) };
            for round in 0..40u32 {
                let base: Vec<u8> = (0..LEN).map(|_| random(&mut seed) as u8).collect();
                let (mut held, mut title, mut now) = (base.clone(), base.clone(), base);
                let (mut dirty, mut sent) = (Vec::new(), Vec::new());
                for k in 0..120 {
                    let at = random(&mut seed) % LEN / 4 * 4;
                    let n = (random(&mut seed) % 900 / 4 * 4).min(LEN - at);
                    match k % 4 {
                        0 | 1 => now[at..at + n].fill(random(&mut seed) as u8),
                        2 => title[at..at + n].fill(random(&mut seed) as u8),
                        // Title bytes put into the CPU's side meanwhile.
                        _ => {
                            let byte = random(&mut seed) as u8;
                            held[at..at + n].fill(byte);
                            title[at..at + n].fill(byte);
                            if k % 8 == 3 {
                                dirty.push((at, at + n));
                            } else {
                                sent.push((at, at + n, u64::from(round % 3) + (k as u64 / 16)));
                            }
                        }
                    }
                }
                let after = 4u64;
                for (shadow, at) in [(&one, a), (&many, b)] {
                    crate::watch::writing(at, LEN);
                    bytes(at).copy_from_slice(&title);
                    bytes(shadow.data as usize).copy_from_slice(&held);
                    let card = shadow.card.as_ref().expect("made with one");
                    *card.dirty.lock().unwrap() = dirty.clone();
                    *card.sent.lock().unwrap() = super::SentRuns::of(&sent);
                }
                let pieces: Vec<(usize, usize)> = (0..3).map(|p| (p * PIECE + 16, (p + 1) * PIECE - 4)).collect();
                let mut scratch = Vec::new();
                for &(lo, hi) in &pieces {
                    one.card_merge_relay(lo, &now[lo..hi], after, &mut scratch);
                }
                let addressed = pieces.iter().map(|&(lo, hi)| (lo, hi, now.as_ptr() as usize + lo));
                let mut notes = crate::land::Notes::default();
                // SAFETY: the fetched bytes are `now`'s; both passes read the same pieces.
                unsafe {
                    if round % 2 == 0 {
                        many.land_card_from(addressed, after, &mut notes, None);
                    } else {
                        many.land_card(&addressed.collect::<Vec<_>>(), after, &mut notes, None);
                    }
                };
                notes.flush();
                assert!(bytes(a) == bytes(b), "title memory, round {round}");
                assert!(bytes(one.data as usize) == bytes(many.data as usize), "the CPU's side, round {round}");
            }
        }
    }

    /// Landings of one copy on several threads, the title writing dwords of
    /// the same blocks, and the title's bytes put into the CPU's side under
    /// the shaders' writes ([`Shadow::merge_under_writes`]), all at once. The
    /// card has never received the title's bytes: what is fetched holds older
    /// ones there, which must not be taken for shaders' writes.
    #[test]
    fn landings_and_title_bytes_going_in_keep_each_others_bytes() {
        assert!(crate::safecopy::on());
        const BLOCKS: usize = 16;
        const LEN: usize = BLOCKS * PIECE;
        let title = memory(LEN, true);
        let Some(shadow) = copy_of(title, LEN) else {
            return; // no host GPU
        };
        shadow.pending.lock().unwrap().push((title, title + LEN));
        // SAFETY: committed, aligned; touched as atomics or by the landing's
        // stores of whole dwords.
        let dword = |i: usize| unsafe { &*((title + i * 4) as *const AtomicU32) };
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                let mut value = 1u32;
                while !stop.load(Ordering::Relaxed) {
                    for i in (1..LEN / 4).step_by(4 * 331) {
                        assert_eq!(dword(i).swap(value, Ordering::Relaxed), value - 1, "dword {i}: undone");
                    }
                    value += 1;
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                value - 1
            });
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let mut runs = usize::MAX;
                    assert!(!shadow.merge_under_writes(title, LEN, &mut runs));
                    // Sent up, as the preparing of a submission would: noted
                    // with a number behind the fetches'.
                    let card = shadow.card.as_ref().expect("made with one");
                    let mut dirty = card.dirty.lock().unwrap();
                    let mut sent = card.sent.lock().unwrap();
                    sent.note(9, std::mem::take(&mut *dirty));
                }
            });
            let mut now = vec![0u8; LEN];
            for round in 1..200u32 {
                for block in (0..BLOCKS).filter(|b| !(*b as u32 * 5 + round).is_multiple_of(3)) {
                    for i in (block * PIECE / 4 + 3..(block + 1) * PIECE / 4).step_by(4) {
                        now[i * 4..i * 4 + 4].copy_from_slice(&(round << 20 | i as u32).to_le_bytes());
                    }
                }
                let at = now.as_ptr() as usize;
                crate::land::each(BLOCKS, &|b| {
                    let mut notes = crate::land::Notes::default();
                    let (lo, hi) = (b * PIECE, (b + 1) * PIECE);
                    // SAFETY: the fetched bytes are `now`'s; each block once.
                    unsafe {
                        if round % 2 == 0 {
                            shadow.land_card_from(std::iter::once((lo, hi, at + lo)), 8, &mut notes, None);
                        } else {
                            shadow.land_card(&[(lo, hi, at + lo)], 8, &mut notes, None);
                        }
                    };
                    notes.flush();
                });
                for i in (3..LEN / 4).step_by(4 * 53) {
                    let expect = u32::from_le_bytes(now[i * 4..i * 4 + 4].try_into().expect("four"));
                    assert_eq!(dword(i).load(Ordering::Relaxed), expect, "round {round} dword {i}");
                }
            }
            stop.store(true, Ordering::Relaxed);
            let last = writer.join().expect("nothing undone");
            assert!((1..LEN / 4).step_by(4 * 331).all(|i| dword(i).load(Ordering::Relaxed) == last));
        });
    }
}
