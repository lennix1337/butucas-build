//! `Shadow` methods that refresh a copy from title memory: `update`, the
//! watched and the skipping paths, the pretake, the front and pump updates,
//! `copy_stale` and the take paths.
//! Runs on the submit thread and the wide workers. Guards rules 1 and 3: title
//! memory is read at the submission, each page once. Neighbours: `stale`,
//! `snapshots`, `host::refresh`.

use super::*;

/// Large, fully taken spans can use their existing range certificate to
/// prune old journal notes and avoid a dense per-page walk. Kept behind a
/// switch for controlled comparison with the same executable.
fn sparse_ranged(from: usize, to: usize, skip: &[(usize, usize)]) -> bool {
    skip.is_empty()
        && to - from >= 32 * PAGE
        && crate::watch::light()
        && crate::toggled_off!("VICTORY_REFRESH_RANGED_SPARSE")
}

#[cfg(test)]
#[test]
fn ranged_sparse_refresh_revalidates_certificate_and_copies_exact_bytes() {
    let len = 40 * PAGE;
    let mut room = vec![7u8; len + PAGE];
    let offset = (room.as_ptr() as usize).next_multiple_of(PAGE) - room.as_ptr() as usize;
    let title = &mut room[offset..offset + len];
    title[3 * PAGE..5 * PAGE].fill(11);
    title[29 * PAGE..30 * PAGE].fill(19);
    let from = title.as_ptr() as usize;
    let to = from + len;
    let mut side = vec![7u8; len];
    let shadow = Shadow::unbacked(from as u64, side.as_mut_ptr(), len as u64, false);
    let base = from / PAGE;
    let notes = [(base + 3, 11), (base + 4, 12), (base + 29, 13)];
    shadow.ranged.lock().unwrap()[0] = (from, to, 9);

    // Losing the certificate between asking and copying must refuse the
    // pruned answer, even if no page has an individual stamp.
    shadow.ranged.lock().unwrap()[0] = (0, 0, 0);
    assert_eq!(shadow.copy_stale(from, to, 15, &notes, &[], 9), None);
    assert!(side.iter().all(|&byte| byte == 7));
    assert!(shadow.copied.lock().unwrap().iter().all(|&stamp| stamp == 0));

    shadow.ranged.lock().unwrap()[0] = (from, to, 9);
    let enabled = sparse_ranged(from, to, &[]);
    if !enabled {
        assert_eq!(shadow.copy_stale(from, to, 15, &notes, &[], 9), None);
    }
    assert_eq!(
        shadow.copy_stale(from, to, 15, &notes, &[], if enabled { 9 } else { 0 }),
        Some((3 * PAGE, false))
    );
    assert_eq!(side, title);
    let marks = shadow.copied.lock().unwrap();
    for (i, &stamp) in marks.iter().enumerate() {
        assert_eq!(stamp, if [3, 4, 29].contains(&i) { 15 } else { 0 });
    }
    eprintln!("ranged sparse refresh enabled: {enabled}");
}

impl Shadow {
    /// At submission: copies what changed of `[address, address + len)`
    /// since it was last copied (all of it if the memory is not
    /// write-watched). Returns the bytes copied.
    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        // `VICTORY_STREAMED_FINAL`: what the title announced final and the copy holds is passed over.
        if crate::finals::on() && !self.in_place() && !self.written.load(Ordering::SeqCst) && !self.stores_kept() && !send_changed() {
            let (from, to) = self.inside(address, len);
            let start = self.start as usize;
            if from < to {
                let (a, b) = (start + from, start + to);
                let final_here = {
                    let ranges = victory_core::finals::read();
                    !ranges.within(a, b).is_empty()
                };
                if final_here {
                    struct Solo(bool);
                    impl Drop for Solo {
                        fn drop(&mut self) {
                            SOLO.set(self.0);
                        }
                    }
                    // The registry and mapping leases cannot be held while
                    // this thread runs another refresh's job from wide's
                    // shared queue: that job may take either lock again.
                    let _solo = Solo(SOLO.replace(true));
                    // A remapping takes MAPPING.write before it calls finals::end.
                    // Take the mapping's read lock first, then the final read
                    // lease inside refresh: no reverse-order wait on a remap.
                    // Materialize lazy views before either lock is held.
                    crate::watch::materialize(a, b - a);
                    let _mapping = crate::watch::title_memory_reading();
                    return crate::finals::refresh(
                        &self.finals,
                        a,
                        b,
                        |a, b| self.pending_cut(a, b).is_empty() && crate::lazy::held_in(self, a, b).is_empty(),
                        |a, b| self.copy_final(a, b),
                        |a, b| self.update_watched(a, b - a),
                        |a, b| self.copy(a, b),
                    );
                }
            }
        }
        self.update_watched(address, len)
    }

    /// [`Shadow::update`] by the write watch.
    pub(super) fn update_watched(&self, address: usize, len: usize) -> usize {
        // In place: the card reads title memory itself.
        if self.in_place() {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        let mut busy = self.pending_cut(from, to);
        let mut left_out = false;
        let learned = !busy.is_empty() && self.card.is_some() && crate::host::hot::learned();
        if learned {
            busy = self.learned_in(busy);
        } else if !busy.is_empty() && self.card.is_some() && crate::declare::bound() {
            let whole: usize = busy.iter().map(|&(a, e)| e - a).sum();
            busy = crate::declare::shader_writable(busy);
            left_out = busy.iter().map(|&(a, e)| e - a).sum::<usize>() < whole;
        }
        // With `VICTORY_DECLARE_BOUND`: parts of a declared range that no
        // shader writes are refreshed in the gaps below, with a flight in the
        // air that may be landing in the same copy. The landing
        // (`card_merge_relay`) reads the CPU side under the lock of
        // `before`, and skips what is noted to go up: so these gaps are
        // taken under that lock, and noted in the same breath.
        // While it is held this thread must not run another refresh's job
        // from the shared queue (`wide` pops them): that refresh may want
        // this copy's `before` again (the lock is not reentrant) or another
        // copy's that a thread holding it wants of ours. So `SOLO` is set,
        // and `wide` runs this refresh's jobs on this thread, in order. The
        // lock is held across the write-watch asking and the copy of the
        // gaps; `declare::held_side` counts that time, since the landing
        // thread waits for the same lock.
        let _side = left_out.then(|| SideHold::take(&self.before));
        // What shaders wrote that stays on the card (`crate::lazy`): title
        // memory there is older than the copy, as in a range being written.
        busy.extend(crate::lazy::held_in(self, from, to));
        if !busy.is_empty() {
            // Around ranges shaders are writing: the gaps, each as below
            // (in the world most submissions have such ranges; copying the
            // gaps whole cost ~1 s per frame).
            busy.sort_unstable();
            if learned && busy.len() > 1 {
                return self.update_around(from, to, joined(busy));
            }
            let (mut at, mut bytes) = (from, 0);
            for (a, e) in busy {
                if a > at {
                    bytes += self.update_free(at, a);
                }
                at = at.max(e);
            }
            if at < to {
                bytes += self.update_free(at, to);
            }
            return bytes;
        }
        self.update_free(from, to)
    }

    /// [`Shadow::update`] of `[from, to)` around `busy` (in order, apart), with
    /// one asking where the parts between are whole pages: the parts shaders
    /// may write are many (`crate::host::hot::learned`).
    pub(super) fn update_around(&self, from: usize, to: usize, busy: Vec<(usize, usize)>) -> usize {
        let (mut first, mut bytes) = (from, 0);
        let mut skip: Vec<(usize, usize)> = Vec::new();
        for (a, e) in busy {
            if a > first && e < to && a % PAGE == 0 && e % PAGE == 0 {
                skip.push((a, e));
                continue;
            }
            if a > first {
                bytes += self.update_skipping(first, a, &skip);
            }
            skip.clear();
            first = first.max(e);
        }
        if first < to {
            bytes += self.update_skipping(first, to, &skip);
        }
        bytes
    }

    /// The first copy of the whole buffer, ahead of its first refresh
    /// ([`pretake_per_frame`]): the bytes taken, 0 if it was not done. Only a
    /// copy no shader was ever declared to write, not in place, not an arena,
    /// never refreshed and no longer than `most`. On this thread no job goes
    /// to the shared queue ([`SOLO`]), and `pumping` is set while it runs, as
    /// the pump's copy does.
    ///
    /// With `pieces` (`VICTORY_PRETAKE_PIECES`, see [`pretake_pieces`]) not 0,
    /// `most` is not a limit on the copy: its first `most` bytes are taken, in
    /// pieces of `pieces` bytes with the claim of `pumping` held for one piece
    /// at a time (a declaration of shader writes waits only for that piece),
    /// and the taking stops at the first piece after which a shader write has
    /// been declared. The rest is the front refresh's, which asks the write
    /// watch of every page not yet taken: a piece resets only its own pages.
    pub(super) fn pretake(&self, most: usize, pieces: usize) -> usize {
        struct Claim<'a>(&'a std::sync::atomic::AtomicU32);
        impl Drop for Claim<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
                SOLO.set(false);
            }
        }
        if self.in_place()
            || self.arena
            || (pieces == 0 && self.len as usize > most)
            || self.dead.load(Ordering::Relaxed)
            || self.written.load(Ordering::SeqCst)
            || self.declared.load(Ordering::SeqCst)
            || self.watched.load(Ordering::Relaxed) == NOT_WATCHED
            || !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            || self.memo.lock().unwrap_or_else(|e| e.into_inner()).2 != 0
        {
            return 0;
        }
        let bytes = if pieces == 0 {
            self.pumping.fetch_add(1, Ordering::SeqCst);
            SOLO.set(true);
            let _claim = Claim(&self.pumping);
            if self.written.load(Ordering::SeqCst) || self.declared.load(Ordering::SeqCst) {
                return 0;
            }
            self.update(self.start as usize, self.len as usize)
        } else {
            let (first, last) = (self.start as usize, self.start as usize + self.len as usize);
            let (mut at, last) = (first, last.min(first + most));
            let mut bytes = 0;
            while at < last {
                let to = (at + pieces).min(last);
                self.pumping.fetch_add(1, Ordering::SeqCst);
                SOLO.set(true);
                let _claim = Claim(&self.pumping);
                // (Looked at after `pumping` is set, as the pump does: a
                // declaration either is seen here or waits for this piece.)
                if self.written.load(Ordering::SeqCst) || self.declared.load(Ordering::SeqCst) {
                    break;
                }
                bytes += self.update(at, to - at);
                at = to;
            }
            bytes
        };
        // A copy the kernel cannot watch is copied whole again by the front
        // refresh: that take was only bandwidth.
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            PRETAKE_UNWATCHED.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        bytes
    }

    /// For the write-behind pump ([`crate::dirty`]): the range the last
    /// refresh of this copy covered, if the pump may copy it ahead of the
    /// next: a window of title memory (not in place, not a title buffer's
    /// copy) that no shader was ever declared to write and whose pages are
    /// known by the guards' bits rather than asked of the kernel.
    pub(crate) fn pump_view(&self) -> Option<(usize, usize)> {
        if self.in_place()
            || !self.window
            || self.dead.load(Ordering::Relaxed)
            || self.written.load(Ordering::SeqCst)
            || self.declared.load(Ordering::SeqCst)
            || self.watched.load(Ordering::Relaxed) != GUARDED
        {
            return None;
        }
        let (from, to, then) = *self.memo.lock().unwrap_or_else(|e| e.into_inner());
        (then != 0 && from < to).then_some((from, to))
    }

    /// Whether a refresh of the copy may be done ahead of the submission it is
    /// for (`crate::host::front_ahead`): no shader was ever declared to write
    /// it, it is not title memory in place, not an arena, and the write watch
    /// or the guards know its pages.
    pub(crate) fn front_may(&self) -> bool {
        !self.in_place()
            && !self.arena
            && !self.dead.load(Ordering::Relaxed)
            && !self.written.load(Ordering::SeqCst)
            && !self.declared.load(Ordering::SeqCst)
            && self.watched.load(Ordering::Relaxed) != NOT_WATCHED
    }

    /// [`Shadow::update`] of `[from, to)` ahead of the submission it is for,
    /// on a thread of `crate::host::front_ahead` (which is [`solo_thread`]):
    /// whether it was done. Not if a shader write was declared meanwhile (as
    /// for the pump: either the declaration is seen here, or it waits for this
    /// copy), nor if the copy turned out not to be watched.
    pub(crate) fn front_update(&self, from: usize, to: usize) -> bool {
        struct Claim<'a>(&'a std::sync::atomic::AtomicU32);
        impl Drop for Claim<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.pumping.fetch_add(1, Ordering::SeqCst);
        let _claim = Claim(&self.pumping);
        if self.written.load(Ordering::SeqCst)
            || self.declared.load(Ordering::SeqCst)
            || !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
        {
            return false;
        }
        let copied = self.update(from, to - from);
        self.note_heat(copied);
        crate::host::front_ahead::copied(copied);
        self.watched.load(Ordering::Relaxed) != NOT_WATCHED
    }

    /// Whether a refresh of the copy may be done in part ahead of its
    /// submission ([`Shadow::front_update_partly`]).
    pub(crate) fn front_partly(&self) -> bool {
        !self.in_place()
            && !self.arena
            && self.card.is_some()
            && !self.dead.load(Ordering::Relaxed)
            && self.watched.load(Ordering::Relaxed) != NOT_WATCHED
            && crate::host::hot::known(self)
    }

    /// Of a copy shaders write, `[from, to)` less all they were found to write
    /// (`crate::host::hot::learned`), ahead of the submission it is for. The
    /// submission refreshes the range all the same: it takes the rest and what
    /// was written since. No claim of `pumping`: what a declaration is to wait
    /// for is not touched here.
    pub(crate) fn front_update_partly(&self, from: usize, to: usize) {
        let mut busy = Vec::new();
        crate::host::hot::may_write(self, from, to, &mut busy);
        if busy.first() == Some(&(from, to)) {
            return;
        }
        busy.extend(crate::lazy::held_in(self, from, to));
        let copied = self.update_around(from, to, joined(busy));
        crate::host::front_ahead::copied(copied);
    }

    /// [`Shadow::update`] of `[from, to)` for the write-behind pump: the same
    /// refresh, taken earlier. The bytes copied; `None` if nothing was
    /// done because a shader write was declared meanwhile ([`Shadow::pump_view`]
    /// said not) or the copy is not trusted to the guards any more (a copy
    /// made whole for it is not what the pump is for). On this thread no job
    /// goes to the shared queue ([`solo`]): the front refresh's jobs are not
    /// to wait behind these.
    pub(crate) fn pump_update(&self, from: usize, to: usize) -> Option<usize> {
        /// Clears `pumping` however the copy ends.
        struct Claim<'a>(&'a std::sync::atomic::AtomicU32);
        impl Drop for Claim<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        /// This thread runs [`wide`] work itself while it lives.
        struct Solo;
        impl Solo {
            fn new() -> Solo {
                SOLO.set(true);
                Solo
            }
        }
        impl Drop for Solo {
            fn drop(&mut self) {
                SOLO.set(false);
            }
        }
        self.pumping.fetch_add(1, Ordering::SeqCst);
        let _claim = Claim(&self.pumping);
        let _solo = Solo::new();
        if self.written.load(Ordering::SeqCst)
            || self.declared.load(Ordering::SeqCst)
            || self.watched.load(Ordering::Relaxed) != GUARDED
        {
            return None;
        }
        let copied = self.update(from, to - from);
        (self.watched.load(Ordering::Relaxed) == GUARDED).then_some(copied)
    }

    /// Whether the guards know all of `[from, to)` clean and in the journal
    /// (nothing of it was written since the last asking), for what the pump
    /// certified. Asked after [`Shadow::pump_update`]. The `pending` lock is
    /// held for the look at the ranges only, not for the guards' bits.
    pub(crate) fn pump_certified(&self, from: usize, to: usize) -> bool {
        if self.watched.load(Ordering::Relaxed) != GUARDED
            || self.written.load(Ordering::SeqCst)
            || self.declared.load(Ordering::SeqCst)
        {
            return false;
        }
        let apart = self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().all(|&(a, e)| a >= to || e <= from);
        apart && crate::watch::known_clean(from, to)
    }

    /// Notes the bytes a refresh of this copy took (the field `heat`).
    pub(crate) fn note_heat(&self, copied: usize) {
        self.heat.store(heat_units(copied), Ordering::Relaxed);
    }

    /// The bytes the last refresh of this copy took, to the next 4 KiB.
    pub(crate) fn heat(&self) -> usize {
        self.heat.load(Ordering::Relaxed) as usize * 4096
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would copy
    /// nothing, and knows it without asking anything
    /// (`crate::watch::nothing_new`). `false` if it would have to ask.
    pub(crate) fn nothing_new(&self, address: usize, len: usize) -> bool {
        self.nothing_new_with(address, len, true, crate::watch::nothing_new)
    }

    /// [`Shadow::nothing_new`] with the journal held by the caller
    /// ([`crate::watch::look`]).
    pub(crate) fn nothing_new_in(&self, look: &crate::watch::Look, address: usize, len: usize) -> bool {
        self.nothing_new_with(address, len, false, |start, to, base, copied, ranged| look.nothing_new(start, to, base, copied, ranged))
    }

    /// `wait`: for the copy's pages, if a refresh holds them. Not with the
    /// journal held: that refresh may want the journal, and with a writer
    /// waiting for it neither would go on (a refresh done ahead of its
    /// submission, `crate::host::front_ahead`, stood so for good, f1-1129).
    /// The copy is then one to be asked about.
    pub(super) fn nothing_new_with(&self, address: usize, len: usize, wait: bool, ask: impl Fn(usize, usize, usize, &[u64], u64) -> bool) -> bool {
        if self.in_place() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start).max(self.refreshed_from()), (address + len).min(end));
        if from >= to {
            return true;
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return false;
        }
        // Around ranges shaders are writing the refresh asks gap by gap.
        if self.writes_pending_in(from, to) {
            return false;
        }
        // (Before the journal is looked at: every note up to it is seen.)
        let now = crate::watch::asked_now();
        let copied = if wait {
            self.copied.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            match self.copied.try_lock() {
                Ok(copied) => copied,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return false,
            }
        };
        let same = ask(from, to, start / PAGE, &copied, self.ranged(from, to));
        drop(copied);
        if same {
            *self.memo.lock().unwrap_or_else(|e| e.into_inner()) = (from, to, now);
        }
        #[cfg(feature = "diagnostics")]
        if same {
            use crate::copystat::{C, add};
            add(C::Checked, (to - from) as u64);
            add(C::Unchanged, (to - from) as u64);
        }
        same
    }

    /// [`Shadow::nothing_new`], told from what it found last, if that can
    /// tell (`false` else, and then that is to be asked): the span lies in
    /// the range it last found as it is in the copy, the
    /// journal holds every write of it up to now (`look`), and no page of it
    /// was noted since (`crate::watch::noted_since`), without the journal's
    /// notes or the copy's pages. What was so then is so now: a copy's pages
    /// are only ever taken at later askings, and a write of the title's
    /// becomes a note of a later asking before anything is told of it.
    pub(crate) fn nothing_new_since(&self, look: &crate::watch::Look, address: usize, len: usize) -> bool {
        if self.in_place() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start).max(self.refreshed_from()), (address + len).min(end));
        if from >= to {
            return true;
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return false;
        }
        let (a, b, then) = *self.memo.lock().unwrap_or_else(|e| e.into_inner());
        if then == 0 || from < a || b < to {
            return false;
        }
        if self.writes_pending_in(from, to) {
            return false;
        }
        let same = look.current(from, to) && !crate::watch::noted_since(from, to, then);
        #[cfg(feature = "diagnostics")]
        if same {
            use crate::copystat::{C, add};
            add(C::Checked, (to - from) as u64);
            add(C::Unchanged, (to - from) as u64);
        }
        same
    }

    /// The latest asking after which a range that holds `[from, to)` was
    /// taken whole (0: none is known). The caller holds `copied`'s lock.
    pub(super) fn ranged(&self, from: usize, to: usize) -> u64 {
        let ranged = self.ranged.lock().unwrap_or_else(|e| e.into_inner());
        ranged.iter().filter(|r| r.0 <= from && to <= r.1).map(|r| r.2).max().unwrap_or(0)
    }

    /// [`Shadow::update`] of `[from, to)` (inside the buffer) where no
    /// shader writes.
    pub(super) fn update_free(&self, from: usize, to: usize) -> usize {
        self.update_skipping(from, to, &[])
    }

    /// [`Shadow::update_free`] with whole pages left out (`skip`, in order and
    /// apart, inside the range): nothing is noted of them.
    pub(super) fn update_skipping(&self, from: usize, to: usize, skip: &[(usize, usize)]) -> usize {
        // Bytes the card has no memory for are not brought up to date ([`Shadow::refreshed_from`]).
        let backed = self.refreshed_from();
        if from < backed {
            if to <= backed {
                return 0;
            }
            let skip: Vec<(usize, usize)> = skip.iter().filter(|s| s.1 > backed).map(|s| (s.0.max(backed), s.1)).collect();
            return self.update_skipping(backed, to, &skip);
        }
        // `VICTORY_NATIVE_R2`: the part inside the card's mapped heap has no host copy to bring up to date and the write watch
        // cannot be asked about it (a mapping of card memory: the kernel refuses, and the whole range would be taken as not
        // watched and read whole through the bus). Each part outside it is refreshed on its own.
        if crate::native_r2::owns_range(from, to - from) {
            return crate::native_r2::outside(from, to - from)
                .into_iter()
                .filter(|&(_, len)| len != 0)
                .map(|(at, len)| {
                    let part: Vec<(usize, usize)> = skip.iter().filter(|s| s.0 >= at && s.1 <= at + len).copied().collect();
                    self.update_skipping(at, at + len, &part)
                })
                .sum();
        }
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            // (Before the journal is looked at, as in `nothing_new_with`.)
            let then = crate::watch::asked_now();
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            crate::native_r2::asked(from, to - from);
            // With `VICTORY_ASK_PRUNE`: the answer holds only the notes above what every
            // page to be looked at was taken after ([`Shadow::taken_floor`]).
            let ranged_floor = if sparse_ranged(from, to, skip) {
                let _copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                self.ranged(from, to)
            } else {
                0
            };
            let mut floor = if ranged_floor > 0 {
                ranged_floor
            } else if crate::asked_for!("VICTORY_ASK_PRUNE") {
                self.taken_floor(from, to, skip)
            } else {
                0
            };
            let mut answer = WatchAnswer::new();
            let now = crate::watch::writes_above_into(from, to, true, floor, &mut answer.pages);
            #[cfg(feature = "diagnostics")]
            if now.is_some() {
                let at = if floor > 0 { 11 } else { 13 };
                UPD[at].fetch_add(1, Ordering::Relaxed);
                UPD[at + 1].fetch_add(answer.pages.len() as u64, Ordering::Relaxed);
            }
            if let Some(now) = now {
                #[cfg(feature = "diagnostics")]
                let (ask_ns, copying) = (asking.elapsed().as_nanos() as u64, std::time::Instant::now());
                // (A range whose blocks rest after a write has no guard now.)
                let guarded = crate::watch::guarded(from, to) || self.watched.load(Ordering::Relaxed) == GUARDED;
                self.watched.store(if guarded { GUARDED } else { 1 }, Ordering::Relaxed);
                let phase = crate::freeze::enter("refresh: copying changed pages");
                let (copied, left_out) = match self.copy_stale(from, to, now, &answer.pages, skip, floor) {
                    Some(done) => done,
                    None => {
                        // A page was taken at a lower asking than the floor since it was
                        // read (a copy stamps its own asking, which may be below one that
                        // took the page): the notes at or below the floor are needed. The
                        // journal holds them, this asking's too, and what it holds more
                        // (later askings' notes) only makes a page copied that need not be.
                        #[cfg(feature = "diagnostics")]
                        UPD[15].fetch_add(1, Ordering::Relaxed);
                        floor = 0;
                        let whole = crate::watch::noted(from, to);
                        self.copy_stale(from, to, now, &whole, skip, floor).unwrap_or((0, true))
                    }
                };
                drop(phase);
                #[cfg(feature = "diagnostics")]
                {
                    let copy_ns = copying.elapsed().as_nanos() as u64;
                    UPD[0].fetch_add(ask_ns, Ordering::Relaxed);
                    UPD[1].fetch_add(copy_ns, Ordering::Relaxed);
                    UPD[2].fetch_add(1, Ordering::Relaxed);
                    UPD[3].fetch_add((to - from) as u64, Ordering::Relaxed);
                    if copied > 0 {
                        UPD[4].fetch_add(1, Ordering::Relaxed);
                        UPD[5].fetch_add(copied as u64, Ordering::Relaxed);
                    }
                    // The longest of the second, split.
                    if ask_ns + copy_ns > UPD[6].load(Ordering::Relaxed) {
                        UPD[6].store(ask_ns + copy_ns, Ordering::Relaxed);
                        UPD[7].store(ask_ns, Ordering::Relaxed);
                        UPD[8].store((to - from) as u64, Ordering::Relaxed);
                        UPD[9].store(copied as u64, Ordering::Relaxed);
                    }
                }
                // All of it is in the copy as of `then`, for the next
                // [`Shadow::nothing_new_since`]; unless runs were left out
                // ([`pull_bound`]), and then the memo tells nothing, and the
                // check would only find what was left out.
                if left_out {
                    *self.memo.lock().unwrap_or_else(|e| e.into_inner()) = (0, 0, 0);
                } else if skip.is_empty() {
                    *self.memo.lock().unwrap_or_else(|e| e.into_inner()) = (from, to, then);
                    self.refresh_check(from, to);
                }
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            // `VICTORY_NATIVE_R2`: every part of the heap's buffer outside the mapped heap is view memory the watch knows; one
            // that is not is copied whole at every refresh (140 MB of R3 and R4: seconds a frame). Said once, with the range.
            if crate::native_r2::is_whole(&self.buffer) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::error!(from = format_args!("{from:#x}"), to = format_args!("{to:#x}"), id = "E-GPU-NATIVE-R2-TAIL-NOT-WATCHED", "VICTORY_NATIVE_R2: a part of R2 to R4 outside the card's mapped heap is not write-watched")
                });
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let phase = crate::freeze::enter("refresh: copying a whole range (not write-watched)");
        let mut at = from;
        for &(a, e) in skip {
            self.copy(at, a);
            at = e;
        }
        self.copy(at, to);
        drop(phase);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        to - from
    }

    /// Diagnostic (`VICTORY_REFRESH_CHECK=1`; off by default): after a
    /// refresh of `[from, to)` that trusted the write watch or the guards,
    /// the first 256 bytes of every 64 KiB block of it are read from title
    /// memory and compared with the copy. A block that differs on three
    /// refreshes in a row was changed with nothing to tell of it (a write
    /// through another view of its pages, as DirectStorage's page
    /// destinations make) and the card reads old bytes there: said with
    /// the copy and the address. One that differs once is a write of the
    /// title's that arrived between the refresh and the look.
    pub(super) fn refresh_check(&self, from: usize, to: usize) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_REFRESH_CHECK").is_some_and(|v| v == "1")) {
            return;
        }
        const SAMPLE: usize = 256;
        // Blocks found differing: how many refreshes in a row.
        static DIFFERING: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
        static SAID: AtomicU64 = AtomicU64::new(0);
        let start = self.start as usize;
        let mut title = [0u8; SAMPLE];
        let mut at = from;
        while at < to {
            let n = SAMPLE.min(to - at);
            if crate::host::read_into(at as *const u8, &mut title[..n]) {
                self.note_read(6, n);
                // SAFETY: `[from, to)` lies inside the buffer (`update`),
                // so these bytes are inside the copy's mapping.
                let copy = unsafe { std::slice::from_raw_parts(self.data.add(at - start).cast_const(), n) };
                let mut map = DIFFERING.lock().unwrap_or_else(|e| e.into_inner());
                let map = map.get_or_insert_with(Default::default);
                if copy == &title[..n] {
                    map.remove(&at);
                } else {
                    let times = map.entry(at).or_insert(0);
                    *times += 1;
                    if *times == 3 {
                        let said = SAID.fetch_add(1, Ordering::Relaxed) + 1;
                        if said <= 64 || said.is_power_of_two() {
                            tracing::warn!(
                                said,
                                copy = self.id,
                                copy_start = format_args!("{start:#x}"),
                                copy_bytes = self.len,
                                address = format_args!("{at:#x}"),
                                refreshed = format_args!("{from:#x}..{to:#x}"),
                                on_the_card = self.card.is_some(),
                                window = self.window,
                                id = "E-GPU-SHADOW-HOST-COPY-TITLE-MEMORY",
                                "a host copy of title memory is stale after its refresh, three times in a row:                                  the memory changed with nothing to tell of it (VICTORY_REFRESH_CHECK=1)"
                            );
                        }
                    }
                }
            }
            // The first bytes of the next 64 KiB block.
            at = (at / PAGE + 1) * PAGE;
        }
    }

    /// The judge of `VICTORY_NATIVE_RING=2`: whether the copy holds what title memory holds in `[from, to)`
    /// (its run in the copy that holds it). A difference beyond runs of a node's size (24 bytes: the title's
    /// own fence nodes sit among the allocations and are linked after the list is closed, which no shader
    /// reads) is a change the oracle did not copy: the ring is given up, once, and said.
    pub(crate) fn ring_judge(from: usize, to: usize) -> bool {
        let Some(shadow) = find(from as u64, 1) else { return true };
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        // (`VICTORY_NATIVE_R2`: the card's heap has no host copy to judge.)
        if shadow.in_place() || from < start || crate::native_r2::owns_range(from, to.saturating_sub(from)) {
            return true;
        }
        let to = to.min(end);
        let mut title = vec![0u8; PAGE];
        let area = victory_core::ring::area().unwrap_or((0, 0));
        // A word that became a pointer into the chunk area, from zero or from another such pointer, is a link the
        // title patched into a record of its own command stream after the list was closed (the record's slots at
        // +0x60 and +0x68, and the tail slot at +0x70 of the one before it: traced in the title's code, read by its
        // CPU only). Not a byte the card reads, so not a miss.
        let linked = |held: &[u8], title: &[u8], (lo, hi): (usize, usize)| {
            let (Ok(h), Ok(t)) = (<[u8; 8]>::try_from(held), <[u8; 8]>::try_from(title)) else { return false };
            let (h, t) = (usize::from_le_bytes(h), usize::from_le_bytes(t));
            (lo..hi).contains(&t) && (h == 0 || (lo..hi).contains(&h))
        };
        let (mut at, mut big, mut small) = (from, 0usize, 0usize);
        let mut first = 0;
        while at < to {
            let n = (PAGE - at % PAGE).min(to - at);
            crate::host::copy_mapped(title.as_mut_ptr(), at as *const u8, n, false);
            shadow.note_read(7, n);
            // SAFETY: inside the copy's mapping (`[start, end)`); only compared.
            let held = unsafe { std::slice::from_raw_parts(shadow.data.add(at - start).cast_const(), n) };
            if held != &title[..n] {
                // Runs of differing 8-byte words.
                let mut run = 0usize;
                for (i, (a, b)) in held.chunks(8).zip(title[..n].chunks(8)).enumerate() {
                    if a != b && !linked(a, b, area) {
                        run += 1;
                        if run == 1 && first == 0 {
                            first = at + i * 8;
                        }
                    } else if run > 0 {
                        if run > 3 { big += 1 } else { small += 1 }
                        run = 0;
                    }
                }
                if run > 0 {
                    if run > 3 { big += 1 } else { small += 1 }
                }
            }
            at += n;
        }
        // (`VICTORY_RING_JUDGE_TRIP=0`: the differences are counted and the first said, the ring stays.)
        static SAID: AtomicU64 = AtomicU64::new(0);
        if big + small > 0 && SAID.fetch_add(1, Ordering::Relaxed) < 40 {
            tracing::info!(
                from = format_args!("{from:#x}"),
                to = format_args!("{to:#x}"),
                first = format_args!("{first:#x}"),
                big,
                small,
                "ring judge: the copy differs from title memory"
            );
        }
        if big + small > 0 {
            crate::tally!("native_ring.judge_differs", big + small);
        }
        if big > 0 {
            victory_core::ring::note_hit();
        }
        if std::env::var_os("VICTORY_RING_JUDGE_TRIP").is_some_and(|v| v == "0") {
            return big == 0;
        }
        if big > 0 && victory_core::ring::trip() {
            victory_core::ring::note_hit();
            tracing::warn!(
                first = format_args!("{first:#x}"),
                runs = big,
                id = "E-GPU-RING-JUDGE-CHANGED",
                "VICTORY_NATIVE_RING=2: the copy of a chunk differs from title memory beyond node-sized runs: the ring is given up"
            );
            crate::tally!("native_ring.gave_up");
            crate::watch::ring_off();
        }
        big == 0
    }

    /// Copies the pages of `[from, to)` written after their last copy
    /// (`written`: last writes by page, in page order; `now`: this
    /// asking), whole pages within the buffer. The bytes, and whether runs
    /// the copy held before were left out ([`pull_bound`]): then nothing of
    /// those runs is marked taken, and the caller does not note the range as
    /// current either.
    pub(super) fn copy_stale(&self, from: usize, to: usize, now: u64, written: &[(usize, u64)], skip: &[(usize, usize)], floor: u64) -> Option<(usize, bool)> {
        let base = self.start as usize / PAGE;
        // Decided once for the whole refresh, so that what is marked taken
        // below and what `take` leaves out agree even if the A/B phase or
        // the copy's kind changes meanwhile.
        let leave_out = self.pulls_bound();
        #[cfg(feature = "diagnostics")]
        let waiting = std::time::Instant::now();
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        UPD[10].fetch_add(waiting.elapsed().as_nanos() as u64, Ordering::Relaxed);
        // `written` holds only notes above `floor` (`VICTORY_ASK_PRUNE`): a page it
        // leaves out was written at or before it, so it is as taken only while
        // the page was taken at or after it, which is looked at here, under the
        // lock the marks below are made under. If one was not, nothing is done.
        // Pages the range holds in part are never noted in `copied`, and
        // were copied again at every refresh of the range, written or not:
        // of the heap's buffer views alone two ends for each of 4,400
        // copies, every frame. A range that was taken whole, and not written
        // since, is as it was.
        let ranged = if crate::watch::light() {
            self.ranged(from, to)
        } else {
            0
        };
        let sparse = sparse_ranged(from, to, skip);
        // Revalidate the range certificate under the copied lock. A later
        // refresh could have replaced it while the journal answer was made.
        // If neither certificate holds, the caller gets the unpruned notes.
        if floor > 0
            && !(sparse && ranged >= floor)
            && !Self::taken_after(&copied, base, from, to, skip, floor)
        {
            return None;
        }
        let mut writes = written.iter().peekable();
        let (mut runs, mut run) = (Vec::new(), None::<(usize, bool)>);
        // Pages taken before and written since: in the order of their runs.
        let mut again_at: Vec<(usize, u64)> = Vec::new();
        // (`VICTORY_NATIVE_RING` check: those inside the oracle's chunks.)
        #[cfg(feature = "diagnostics")]
        let oracle = victory_core::ring::area().filter(|&(lo, hi)| from < hi && to > lo);
        #[cfg(feature = "diagnostics")]
        let mut first_pages: Vec<usize> = Vec::new();
        let last = (to - 1) / PAGE;
        let mut skips = skip.iter().peekable();
        if sparse && ranged > 0 {
            let plan = ranged_stale(
                from..to,
                self.start as usize..(self.start + self.len) as usize,
                &mut copied,
                now,
                ranged,
                written,
                leave_out,
            );
            runs = plan.runs;
            again_at = plan.again_at;
        } else {
            for page in from / PAGE..=last {
                let write = match writes.peek() {
                    Some(&&(p, w)) if p == page => {
                        writes.next();
                        w
                    }
                    _ => 0,
                };
                while skips.next_if(|s| s.1 <= page * PAGE).is_some() {}
                if skips.peek().is_some_and(|s| s.0 <= page * PAGE) {
                    if let Some((first, known)) = run.take() {
                        runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
                    }
                    continue;
                }
                let at = &mut copied[page - base];
                let taken = (*at).max(ranged);
                if taken == 0 || write > taken {
                    let again = taken != 0;
                    #[cfg(feature = "diagnostics")]
                    if !again && oracle.is_some() {
                        first_pages.push(page * PAGE);
                    }
                    // A page only partly in the range is copied in part: it
                    // stays stale for the rest. A page left out keeps the
                    // asking of its last real copy.
                    let (start, end) = (self.start as usize, (self.start + self.len) as usize);
                    if (page * PAGE).max(start) >= from
                        && ((page + 1) * PAGE).min(end) <= to
                        && !(again && leave_out)
                    {
                        *at = now;
                    }
                    // Cut where pages taken before meet pages never taken.
                    if again {
                        again_at.push((page, taken));
                    }
                    if let Some((first, known)) = run
                        && known != again
                    {
                        runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
                        run = None;
                    }
                    run.get_or_insert((page, again));
                } else if let Some((first, known)) = run.take() {
                    runs.push(((first * PAGE).max(from), (page * PAGE).min(to), known));
                }
            }
            // Cut to the range: next to it shaders may be writing the copy.
            if let Some((first, known)) = run {
                runs.push(((first * PAGE).max(from), ((last + 1) * PAGE).min(to), known));
            }
        }
        // Runs held before exist where pages taken before were stale.
        let left_out = leave_out && !again_at.is_empty();
        #[cfg(feature = "diagnostics")]
        if let Some((lo, hi)) = oracle {
            let pages: Vec<usize> = again_at.iter().map(|&(p, _)| p * PAGE).filter(|&a| a >= lo && a < hi).collect();
            let firsts: Vec<usize> = first_pages.iter().copied().filter(|&a| a >= lo && a < hi).collect();
            victory_core::ring::check(from.max(lo), to.min(hi), &pages, &firsts);
        }
        let runs = by_parts(runs, &again_at, &crate::watch::parts_written(&again_at));
        if refresh_split() {
            for &(a, b, known) in &runs {
                REFRESH_SPLIT[if known { 3 } else { 2 }].fetch_add((b - a) as u64, Ordering::Relaxed);
            }
        }
        let bytes = self.take_all(runs, leave_out);
        if crate::watch::light() && !left_out && skip.is_empty() {
            // All of the range is in the copy as of this asking.
            let mut ranged = self.ranged.lock().unwrap_or_else(|e| e.into_inner());
            ranged[0] = (from, to, now);
            if to - from >= ranged[1].1 - ranged[1].0 {
                ranged[1] = (from, to, now);
            }
        }
        Some((bytes, left_out))
    }

    /// The lowest asking after which a page of `[from, to)` outside `skip` was
    /// taken (0 if one never was), to prune the notes of an asking by it
    /// (`VICTORY_ASK_PRUNE`): a note at or below it is of a write that every one
    /// of those pages was taken after. 0 when nothing is to be pruned.
    pub(super) fn taken_floor(&self, from: usize, to: usize, skip: &[(usize, usize)]) -> u64 {
        let base = self.start as usize / PAGE;
        let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let mut floor = u64::MAX;
        Self::each_page_taken(&copied, base, from, to, skip, |taken| {
            floor = floor.min(taken);
            floor > 0
        });
        if floor == u64::MAX { 0 } else { floor }
    }

    /// Whether every page of `[from, to)` outside `skip` was taken at or after `floor`.
    pub(super) fn taken_after(copied: &[u64], base: usize, from: usize, to: usize, skip: &[(usize, usize)], floor: u64) -> bool {
        Self::each_page_taken(copied, base, from, to, skip, |taken| taken >= floor)
    }

    /// `each` of the askings the pages of `[from, to)` outside `skip` were taken
    /// at (the pages [`Shadow::copy_stale`] looks at), until it says no: whether
    /// it never did.
    pub(super) fn each_page_taken(copied: &[u64], base: usize, from: usize, to: usize, skip: &[(usize, usize)], mut each: impl FnMut(u64) -> bool) -> bool {
        let mut skips = skip.iter().peekable();
        for page in from / PAGE..=(to - 1) / PAGE {
            while skips.next_if(|s| s.1 <= page * PAGE).is_some() {}
            if skips.peek().is_some_and(|s| s.0 <= page * PAGE) {
                continue;
            }
            if !each(copied[page - base]) {
                return false;
            }
        }
        true
    }

    /// Whether a refresh of this copy leaves out the runs it held before
    /// ([`pull_bound`]): a copy in the card's memory no shader writes, with
    /// the switch on. Always `false` outside diagnostics builds.
    pub(super) fn pulls_bound(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        {
            self.taken_class() == 1 && pull_bound()
        }
        #[cfg(not(feature = "diagnostics"))]
        false
    }

    /// [`Shadow::take`] of `runs` (from, to, known), on several threads if
    /// they are long: the big heap's copy has some 4 MB of them in each of
    /// 14 refreshes a frame, on one thread while the others had nothing.
    /// `leave_out`: as [`Shadow::take`]'s.
    pub(super) fn take_all(&self, runs: Vec<(usize, usize, bool)>, leave_out: bool) -> usize {
        const LONG: usize = 1 << 20;
        const PART: usize = 256 << 10;
        let bytes = runs.iter().map(|r| r.1 - r.0).sum();
        if bytes < LONG || !crate::watch::light() {
            for (from, to, known) in runs {
                self.take(from, to, known, leave_out);
            }
            return bytes;
        }
        let mut parts = Vec::with_capacity(bytes / PART + runs.len());
        for (from, to, known) in runs {
            let mut at = from;
            while at < to {
                // Whole pages to a part.
                let next = ((at / PAGE) * PAGE + PART).min(to);
                parts.push((at, next, known));
                at = next;
            }
        }
        let this = std::ptr::from_ref(self) as usize;
        wide_each(parts.len(), move |i| {
            // SAFETY: `wide_each` returns when every part is done, before
            // the borrow of `self` ends. The parts lie apart.
            let this = unsafe { &*(this as *const Shadow) };
            let (from, to, known) = parts[i];
            this.take(from, to, known, leave_out);
        });
        bytes
    }

    /// What shaders wrote in `[from, to)` (offsets) was put into title memory.
    pub(super) fn note_landing(&self, from: usize, to: usize) {
        let first = self.start as usize / KERNEL_PAGE;
        let pages = (self.start as usize + from) / KERNEL_PAGE - first..(self.start as usize + to).div_ceil(KERNEL_PAGE) - first;
        let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
        if bits.is_empty() {
            let all = (self.start + self.len).div_ceil(KERNEL_PAGE as u64) as usize - first;
            bits.resize(all.div_ceil(64), 0);
        }
        for page in pages {
            bits[page / 64] |= 1 << (page % 64);
        }
        self.landing.store(true, Ordering::Release);
    }

    /// [`Shadow::take`] of `[from, to)`, which the copy held before and which
    /// is written since: where it may be only the landing that wrote it, the
    /// 4 KiB that title memory and the CPU's side have alike are left as they
    /// are, and nothing of them is sent ([`land_echo`]).
    pub(super) fn take_landed(&self, from: usize, to: usize) -> usize {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let start = self.start as usize;
        let first = start / KERNEL_PAGE;
        // Runs of pages noted, and not noted (any more).
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        {
            let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
            let mut at = from;
            while at < to {
                let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                let page = at / KERNEL_PAGE - first;
                let noted = bits.get(page / 64).is_some_and(|word| word >> (page % 64) & 1 != 0);
                // (A page looked at in part is looked at again.)
                if noted && next - at == KERNEL_PAGE {
                    bits[page / 64] &= !(1 << (page % 64));
                }
                match runs.last_mut() {
                    Some(last) if last.2 == noted && next - last.0 <= PAGE => last.1 = next,
                    _ => runs.push((at, next, noted)),
                }
                at = next;
            }
        }
        TITLE.with_borrow_mut(|title| {
            for (from, to, noted) in runs {
                if !noted {
                    self.copy(from, to);
                    continue;
                }
                title.resize(to - from, 0);
                // (Pages that are not there read as zeros.)
                let observed = fanout::begin();
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, to - from, false);
                fanout::end(observed, self.id, from, to - from, fanout::Read::Opaque);
                let mut at = from;
                while at < to {
                    let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                    let title = &title[at - from..next - from];
                    // SAFETY: inside the mapping of the copy's CPU side, which
                    // nothing else reads or writes there: no shader's range
                    // holds it, and the parts of a refresh lie apart.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at - start), next - at) };
                    backing_audit::record(self, backing_audit::Use::EchoCompare, next - at);
                    if title == held {
                        ECHO[0].fetch_add((next - at) as u64, Ordering::Relaxed);
                    } else {
                        ECHO[1].fetch_add((next - at) as u64, Ordering::Relaxed);
                        self.going_up(at - start, next - start);
                        held.copy_from_slice(title);
                        backing_audit::record(self, backing_audit::Use::RefreshFill, next - at);
                        self.changed(at - start, next - start);
                        self.card_changed(at - start, next - start);
                    }
                    at = next;
                }
            }
        });
        to - from
    }

    /// [`Shadow::take_now`], counted by the kind of copy in [`TAKEN`]
    /// (diagnostics builds), and not at all for runs the copy held before
    /// when `leave_out` ([`Shadow::pulls_bound`], decided by the caller for
    /// the whole refresh).
    pub(super) fn take(&self, from: usize, to: usize, known: bool, leave_out: bool) -> usize {
        if known && leave_out {
            #[cfg(feature = "diagnostics")]
            TAKEN[8].fetch_add((to - from) as u64, Ordering::Relaxed);
            return to - from;
        }
        #[cfg(feature = "diagnostics")]
        {
            let class = self.taken_class();
            let started = std::time::Instant::now();
            let bytes = self.take_now(from, to, known);
            TAKEN[class].fetch_add(bytes as u64, Ordering::Relaxed);
            TAKEN[4 + class].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            bytes
        }
        #[cfg(not(feature = "diagnostics"))]
        self.take_now(from, to, known)
    }

    /// Which of [`TAKEN`]'s kinds the copy is: 0 a window, 1 a copy in the
    /// card's memory no shader was declared to write (`written`), 2 one that
    /// was, 3 a copy with no side on the card.
    #[cfg(feature = "diagnostics")]
    pub(super) fn taken_class(&self) -> usize {
        match (self.window, self.card.is_some(), self.written()) {
            (true, _, _) => 0,
            (false, true, false) => 1,
            (false, true, true) => 2,
            (false, false, _) => 3,
        }
    }

    /// Copies title memory `[from, to)` (inside the buffer) into the copy;
    /// `known`: the copy held it before ([`send_changed`]).
    pub(super) fn take_now(&self, from: usize, to: usize, known: bool) -> usize {
        if refresh_split() {
            REFRESH_SPLIT[4].fetch_add(1, Ordering::Relaxed);
        }
        thread_local! {
            /// A page of title memory, as read.
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let Some(card) = self.card.as_ref().filter(|_| self.changes_only.load(Ordering::Relaxed) || send_changed()) else {
            if known && self.card.is_some() && self.landing.load(Ordering::Acquire) && land_echo() && !crate::host::upcheck::on() {
                return self.take_landed(from, to);
            }
            if known && refresh_split() {
                sample_rewrites(self.data as *const u8, self.start as usize, from, to);
            }
            return self.copy(from, to);
        };
        let whole = !known && card.before.lock().unwrap_or_else(|e| e.into_inner()).is_none();
        let start = self.start as usize;
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let mut at = from;
            while at < to {
                let n = (PAGE - at % PAGE).min(to - at);
                let title = &mut title[..n];
                // (Pages that are not there read as zeros.)
                let observed = fanout::begin();
                crate::host::copy_mapped(title.as_mut_ptr(), at as *const u8, n, false);
                fanout::end(observed, self.id, at, n, fanout::Read::Opaque);
                // SAFETY: inside the mapping of the copy's CPU side, which
                // nothing else reads or writes there (the card copies from
                // it): no shader's range holds it, and the parts of a
                // refresh lie apart.
                let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at - start), n) };
                let was = crate::host::upcheck::on().then(|| held.to_vec());
                if !whole {
                    backing_audit::record(self, backing_audit::Use::RefreshCompare, n);
                }
                // VICTORY_REFRESH_WORD_RUNS=1: use the same exact aligned
                // word scanner as under-flight refreshes. Title bytes and
                // held are already stable here; no publication moves.
                // A whole transfer has one range, with no allocation needed.
                let fast = crate::toggled_off!("VICTORY_REFRESH_WORD_RUNS");
                let whole_run = [(0, n)];
                let owned;
                let runs = if whole && fast {
                    &whole_run[..]
                } else {
                    owned = if whole {
                        vec![(0, n)]
                    } else if fast {
                        word_runs(at, held, title)
                    } else {
                        dword_runs(at, held, title, 0)
                    };
                    &owned[..]
                };
                for &(a, len) in runs {
                    held[a..a + len].copy_from_slice(&title[a..a + len]);
                    backing_audit::record(self, backing_audit::Use::RefreshFill, len);
                    self.changed(at - start + a, at - start + a + len);
                }
                self.card_changed_runs(runs.iter().map(|&(a, len)| (at - start + a, at - start + a + len)));
                if let Some(was) = was {
                    crate::host::upcheck::note(self.id, at - start, &was, held);
                }
                SEND[0].fetch_add(n as u64, Ordering::Relaxed);
                if runs.is_empty() {
                    SEND[1].fetch_add(n as u64, Ordering::Relaxed);
                }
                SEND[2].fetch_add(runs.iter().map(|r| r.1 as u64).sum(), Ordering::Relaxed);
                SEND[3].fetch_add(runs.len() as u64, Ordering::Relaxed);
                at += n;
            }
        });
        to - from
    }

    /// A final part is taken only if every title page was readable. On a
    /// partial read the copy is still marked changed before the caller
    /// restores the whole part through the ordinary sparse-aware path.
    pub(super) fn copy_final(&self, from: usize, to: usize) -> Option<usize> {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if from >= to {
            return Some(0);
        }
        if crate::native_r2::owns_range(from, to - from) {
            return None;
        }
        // Title memory -> the copy's CPU side -> the card. A checked read
        // replaces the ordinary copy; it adds no intermediate copy of bytes.
        self.going_up(from - start, to - start);
        let mut complete = true;
        if self.card.is_some() && crate::host::upcheck::on() {
            for_pieces_of(from - start, to - start, |a, b| {
                let was = self.card_held(a, b - a);
                // SAFETY: the copy's mapped CPU side holds this entire piece.
                let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(a), b - a) };
                let observed = fanout::begin();
                let read = crate::host::read_into((start + a) as *const u8, held);
                fanout::end(observed, self.id, start + a, b - a, fanout::Read::Checked(read));
                complete &= read;
                crate::host::upcheck::note(self.id, a, &was, held);
            });
        } else {
            // SAFETY: the copy's mapped CPU side holds this entire range.
            let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(from - start), to - from) };
            let observed = fanout::begin();
            complete = crate::host::read_into(from as *const u8, held);
            fanout::end(observed, self.id, from, to - from, fanout::Read::Checked(complete));
        }
        crate::native_r2::copied(from, to - from);
        backing_audit::record(self, backing_audit::Use::RefreshFill, to - from);
        // A failed ReadProcessMemory can still have written a prefix: tell the
        // card and every snapshot about it before any fallback compares it.
        self.changed(from - start, to - start);
        self.card_changed(from - start, to - start);
        complete.then_some(to - from)
    }

    /// Copies title memory `[from, to)`, cut to the buffer, into the copy.
    pub(super) fn copy(&self, from: usize, to: usize) -> usize {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if from >= to {
            return 0;
        }
        // `VICTORY_NATIVE_R2`: never read the card's mapped heap with the CPU into a host copy (0.1 GB/s through the bus).
        if crate::native_r2::owns_range(from, to - from) {
            return crate::native_r2::outside(from, to - from).into_iter().filter(|&(_, len)| len != 0).map(|(at, len)| self.copy(at, at + len)).sum();
        }
        self.going_up(from - start, to - start);
        // SAFETY: inside the mapping (`from` and `to` are within the buffer).
        let at = unsafe { self.data.add(from - start) };
        if self.card.is_some() && from < to && crate::host::upcheck::on() {
            for_pieces_of(from - start, to - start, |a, b| {
                let was = self.card_held(a, b - a);
                let observed = fanout::begin();
                // SAFETY: `a` is inside the shadow mapping (`from..to` clipped to `start..end`).
                crate::host::copy_mapped(unsafe { self.data.add(a) }, (start + a) as *const u8, b - a, false);
                fanout::end(observed, self.id, start + a, b - a, fanout::Read::Opaque);
                crate::host::upcheck::note(self.id, a, &was, &self.card_held(a, b - a));
            });
        } else {
            let observed = fanout::begin();
            crate::host::copy_mapped(at, from as *const u8, to - from, false);
            fanout::end(observed, self.id, from, to - from, fanout::Read::Opaque);
        }
        crate::native_r2::copied(from, to - from);
        backing_audit::record(self, backing_audit::Use::RefreshFill, to - from);
        // After the bytes are in: a snapshot taken meanwhile is not current.
        self.changed(from - start, to - start);
        self.card_changed(from - start, to - start);
        to - from
    }
}
