//! `Shadow` methods for ranges that flights may still write: pieces and
//! pending runs, `stale_under_writes`, `merge_under_writes*`.
//! Runs on the submit thread at preparation. Guards rules 1 and 2 together: a
//! refresh must not read under a flight's writes. Neighbours: `host::blocked`,
//! `relay_prep`, `stale`.

use super::*;

impl Shadow {
    /// The 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
    /// [`Shadow::differing`] cuts them) that hold offsets `[from, to)` of
    /// the copy; `from < to`.
    pub(super) fn pieces(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        pieces_of(self.start as usize, from, to)
    }

    /// The offsets in the copy that piece `piece` holds.
    pub(super) fn piece(&self, piece: usize) -> (usize, usize) {
        piece_at(self.start as usize, self.len as usize, piece)
    }

    /// The copy's bytes at offsets `[from, to)` change: a kept snapshot is
    /// not current there any more.
    pub(super) fn changed(&self, from: usize, to: usize) {
        if self.window && from < to && hot_on() {
            // What the title rewrites of a window: the card side of it would
            // be sent these bytes again ([`rebalance_hot`]).
            self.hot[3].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
        if !keeps() || from >= to {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.0.is_empty() {
            return;
        }
        for piece in self.pieces(from, to) {
            kept.0[piece] = false;
        }
    }

    /// The ranges of submissions not yet copied back that overlap offsets
    /// `[from, to)` of title memory, cut to it: where shaders may be writing
    /// the copy. With `VICTORY_DECLARE_BOUND` ([`crate::declare::bound`]), for
    /// a copy in the card's memory, only the parts of them in memory the
    /// title's protections let shaders write: the rest is refreshed as if no
    /// flight held it (`Shadow::update` takes it under the CPU side's lock).
    pub(super) fn pending_in(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let busy = self.pending_cut(from, to);
        if busy.is_empty() || self.card.is_none() {
            return busy;
        }
        if crate::host::hot::learned() {
            return self.learned_in(busy);
        }
        if !crate::declare::bound() {
            return busy;
        }
        crate::declare::shader_writable(busy)
    }

    /// What of the declared ranges `busy` shaders may write
    /// (`crate::host::hot::learned`), in order and apart.
    pub(super) fn learned_in(&self, busy: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (a, e) in joined(busy) {
            crate::host::hot::may_write(self, a, e, &mut out);
        }
        out
    }

    /// [`Shadow::pending_in`] with every declared range whole.
    pub(crate) fn pending_cut(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect()
    }

    /// Of the ranges `busy` (title addresses) the stale pass is to look at
    /// within `[from, to)`, those not left on the card (`crate::lazy`), as
    /// [`Shadow::update`] leaves them out of a refresh.
    ///
    /// Where the bytes are: a piece is left there only when title memory and
    /// the CPU's side hold the same of it and nothing of it is to go up, and
    /// its pages are then closed to the CPU, so that any access lands the
    /// card's bytes first. The title has therefore written nothing there
    /// that the copy lacks, and a comparison would find no run. Reading it to
    /// find that out faulted: the card's bytes were fetched on this thread,
    /// behind everything given to the card, with the submission lock and the
    /// copy's merge lock held (2.5 to 3.5 ms a piece, 15 to 18 ms in a pass
    /// in the flight records of 20/12), and the piece was not left again.
    ///
    /// What another thread leaves there after this look is read as before
    /// (a fault lands it: only slower). `VICTORY_UNDER_SKIP_LEFT=0` reads
    /// all of it, as before.
    fn without_left(&self, busy: Vec<(usize, usize)>, from: usize, to: usize) -> Vec<(usize, usize)> {
        if !crate::toggled!("VICTORY_UNDER_SKIP_LEFT") {
            return busy;
        }
        let left = crate::lazy::held_in(self, from, to);
        if left.is_empty() {
            return busy;
        }
        UNDER_NS[7].fetch_add(left.len() as u64, Ordering::Relaxed);
        busy.into_iter().flat_map(|(a, e)| crate::shadow::outside(a, e, left.clone())).collect()
    }

    /// The merge lock held shared, as a landing holds it; a wait for it has
    /// a span of its own.
    pub(super) fn merge_shared(&self) -> std::sync::RwLockReadGuard<'_, ()> {
        match self.merging.try_read() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let _wait = crate::timeline::span("waiting for a copy's merge lock");
                self.merging.read().unwrap_or_else(|e| e.into_inner())
            }
        }
    }

    /// [`Shadow::merge_shared`], held alone.
    pub(super) fn merge_alone(&self) -> std::sync::RwLockWriteGuard<'_, ()> {
        match self.merging.try_write() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let _wait = crate::timeline::span("waiting for a copy's merge lock");
                self.merging.write().unwrap_or_else(|e| e.into_inner())
            }
        }
    }

    /// Census (`crate::declare`): offsets `[lo, hi)` of this copy were
    /// fetched from the card as changed by a flight.
    pub(crate) fn census_fetched(&self, lo: usize, hi: usize) {
        #[cfg(feature = "diagnostics")]
        crate::origin::fetched(self.start as usize + lo, hi - lo);
        crate::declare::fetched(self.len, self.start as usize + lo, hi - lo);
    }

    /// Whether shaders of a submission not yet copied back may be writing
    /// the copy.
    pub(crate) fn writes_pending(&self) -> bool {
        !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Whether one of those submissions may be writing in title memory
    /// `[from, to)`.
    pub(crate) fn writes_pending_in(&self, from: usize, to: usize) -> bool {
        if self.card.is_some() && crate::host::hot::learned() {
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            return pending
                .iter()
                .any(|&(a, e)| a < to && e > from && crate::host::hot::may_write_any(self, a.max(from), e.min(to)));
        }
        if self.card.is_some() && crate::declare::bound() {
            // No allocation: a range counts unless it lies wholly in memory
            // shaders cannot write (a range partly in it has a writable
            // part, and the cut of a part would leave a part).
            return self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|&(a, e)| a < to && e > from && !crate::declare::all_read_only(a.max(from), e.min(to)));
        }
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, e)| a < to && e > from)
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would leave
    /// title bytes behind: a range shaders may be writing holds a page the
    /// title wrote since the copy last took it. The answer comes from the
    /// write-watch journal alone, as the submission's one asking left it
    /// (`crate::watch::asked`); where the journal cannot say (memory not
    /// write-watched, a range not asked about) it is yes. A page the copy
    /// never took whole counts as written if the title ever wrote it.
    ///
    /// For submissions sent to the card without a wait
    /// (`crate::host::late`): the ranges are those of flights in the air,
    /// which are then settled before this refresh.
    pub(crate) fn stale_under_writes(&self, address: usize, len: usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy = self.pending_in(from, to);
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return true;
        }
        let base = start / PAGE;
        let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        if crate::watch::scan_reuse() {
            if busy.iter().any(|&(a, e)| never_taken(base, &copied, a, e)) {
                return true;
            }
            if busy.len() > 1
                && crate::host::hot::learned()
                && let Some(stale) = crate::watch::asked_any(busy[0].0, busy[busy.len() - 1].1, |page, write| {
                    stale_note(base, &copied, page, write) && {
                        let i = busy.partition_point(|&(_, e)| e.div_ceil(PAGE) <= page);
                        busy.get(i).is_some_and(|&(a, _)| a / PAGE <= page)
                    }
                })
            {
                return stale;
            }
            return busy.into_iter().any(|(a, e)| {
                crate::watch::asked_any(a, e, |page, write| stale_note(base, &copied, page, write)).unwrap_or(true)
            });
        }
        // (Many parts: one look at the journal.)
        if busy.len() > 1
            && crate::host::hot::learned()
            && let Some((_, written)) = crate::watch::asked(busy[0].0, busy[busy.len() - 1].1)
        {
            return busy.into_iter().any(|(a, e)| stale_pages_iter(base, &copied, a, e, &written).next().is_some());
        }
        busy.into_iter().any(|(a, e)| match crate::watch::asked(a, e) {
            Some((_, written)) => stale_pages_iter(base, &copied, a, e, &written).next().is_some(),
            None => true,
        })
    }

    /// Where [`Shadow::stale_under_writes`] says yes: puts the bytes the
    /// title changed into the copy, in the ranges shaders may be writing,
    /// and only those bytes, so that what the shaders write beside them
    /// stays (`crate::host::late_exact`). For each page of such a range
    /// that the title wrote since the copy last took it, title memory as
    /// it is now is compared with what the copy held when the range was
    /// given to the shaders: the copy's CPU side for a copy in the card's
    /// memory (the changed runs go up before the next submission, each a
    /// copy of its own bytes, `runs_left` of them at most), the snapshot
    /// for the others (the changed bytes go into the copy and into the
    /// snapshot, so the compare after the card ran takes them for the
    /// title's and not the shaders').
    ///
    /// Whether the caller must still settle the flights: the journal
    /// cannot say what was written, a snapshot is missing, or `runs_left`
    /// ran out. Pages done before that stay done.
    #[cfg(test)]
    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let left = std::sync::atomic::AtomicI64::new(*runs_left as i64);
        let stale = self.merge_under_writes_with(address, len, &left, true);
        *runs_left = left.into_inner().max(0) as usize;
        stale
    }

    /// [`Shadow::merge_under_writes`] with a budget of changed runs that
    /// several copies' calls share, on several threads at once; `pages_wide`:
    /// a call's pages may be compared on the threads of
    /// [`crate::land::each_under`] (not from inside one of its calls).
    pub(crate) fn merge_under_writes_with(
        &self,
        address: usize,
        len: usize,
        left: &std::sync::atomic::AtomicI64,
        pages_wide: bool,
    ) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy = self.pending_in(from, to);
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            note_stale(0);
            return true;
        }
        // The declared ranges overlap (views of the title's whole heap from
        // dozens of offsets): as one range each page is asked about and
        // compared once. Every byte of it is in a declared range, and of a
        // copy in the PC's memory in the snapshot.
        let busy = if crate::watch::light() { joined(busy) } else { busy };
        let base = start / PAGE;
        UNDER_NS[9].fetch_add(1, Ordering::Relaxed);
        let busy = self.without_left(busy, from, to);
        if busy.is_empty() {
            return false;
        }
        // Many parts of one copy (`crate::host::hot::learned`): asked as one, per stretch of parts that
        // holds no card-memory arena (a range over one is refused by the kernel and goes to the guards,
        // which walk and protect all of it: 60 to 90 ms a frame in the wide layout's load).
        let mut stretches: Vec<(usize, (u64, WatchAnswer))> = Vec::new();
        if busy.len() > 1 && crate::host::hot::learned() {
            let mut i = 0;
            while i < busy.len() {
                let mut k = i + 1;
                while k < busy.len() && !crate::native_r2::between(busy[k - 1].1, busy[k].0) {
                    k += 1;
                }
                let t = std::time::Instant::now();
                let Some(all) = under_watch_answer(busy[i].0, busy[k - 1].1) else {
                    note_stale(1);
                    return true;
                };
                under_ns(0, t);
                stretches.push((k, all));
                i = k;
            }
        }
        let mut stretch = 0;
        for (n, (a, e)) in busy.into_iter().enumerate() {
            let asked = loop {
                match stretches.get(stretch) {
                    Some((end, _)) if n >= *end => stretch += 1,
                    other => break other.map(|s| &s.1),
                }
            };
            let t = std::time::Instant::now();
            let own;
            // As the refresh itself asks (`update_free`): the journal if
            // the submission's asking covered the range, else the kernel,
            // else the guards. The journal alone said nothing for copies
            // of view memory, which is guarded and not write-watched, and
            // those were all of run 99's cases: the flights were settled
            // 4-5 times a frame for "0 pages looked at".
            let (now, written) = match asked {
                Some(all) => all,
                None => {
                    let Some(all) = under_watch_answer(a, e) else {
                        note_stale(1);
                        return true;
                    };
                    own = all;
                    &own
                }
            };
            let now = *now;
            let t = under_ns(0, t);
            let stale: Vec<usize> = {
                let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                stale_pages_in(base, &copied, a, e, &written.pages)
            };
            UNDER_NS[8].fetch_add(stale.len() as u64, Ordering::Relaxed);
            crate::declare::under_pages(stale.iter().copied());
            let t = under_ns(1, t);
            if stale.is_empty() {
                continue;
            }
            // The lock of the copy's reference (the snapshot, or the
            // CPU's side of a copy in the card's memory), from before
            // title memory is read until the title's bytes are in: with
            // the copy-back on its own thread ([`relay`]) that thread
            // puts what the card wrote into title memory and into the
            // reference under the same lock, and a page read before
            // such a merge and compared after it would take the card's
            // bytes for the title's.
            let merging = self.merge_alone();
            let mut before = crate::lazy::waited(&self.before, crate::lazy::WAIT_SIDE);
            let held = if self.card.is_some() {
                self.data as usize
            } else {
                before.as_mut().map_or(0, |snapshot| snapshot.as_mut_ptr() as usize)
            };
            if held == 0 {
                note_stale(3);
                return true;
            }
            let t = under_ns(2, t);
            // Collect the same successful pages in page order. The serial
            // path needs no result slots, mutexes or atomic stop flag: no
            // other thread can enter this copy's inner page loop.
            let page_of = |i: usize| -> (usize, usize) { ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e)) };
            let mut taken = Vec::new();
            let move_runs = crate::toggled_off!("VICTORY_UNDER_MOVE_RUNS");
            let mut changed: Vec<(usize, usize)> = Vec::new();
            let (mut runs_in, mut bytes_in) = (0u64, 0u64);
            let mut record = |i: usize, runs: Vec<(usize, usize)>| {
                let (lo, hi) = page_of(i);
                runs_in += runs.len() as u64;
                if self.card.is_some() && move_runs {
                    bytes_in += append_card_runs(&mut changed, runs, lo - start);
                } else {
                    bytes_in += runs.iter().map(|r| r.1 as u64).sum::<u64>();
                    if self.card.is_some() {
                        changed.extend(runs.into_iter().map(|(r, m)| (lo - start + r, lo - start + r + m)));
                    }
                }
                // Taken only when the range holds the copy's entire page.
                if lo < hi && (stale[i] * PAGE).max(start) >= a && ((stale[i] + 1) * PAGE).min(end) <= e {
                    taken.push(stale[i]);
                }
            };
            let parallel = pages_wide && stale.len() > 2 && under_wide();
            let (over, t) = if !parallel && serial_under_results_on() {
                let over = serial_under_results(stale.len(), |i| {
                    let (lo, hi) = page_of(i);
                    if lo >= hi {
                        return Ok(None);
                    }
                    // SAFETY: same reference and merge locks as the original
                    // page loop. Only this thread enters the loop; page
                    // order and the shared changed-run budget are unchanged.
                    unsafe { self.merge_page_under_writes(lo, hi - lo, held as *mut u8, left) }
                }, &mut record);
                // Local result assembly now occurs in the page loop; the
                // phase-3 diagnostic includes it, unlike the old path.
                (over, under_ns(3, t))
            } else {
                type Done = Option<Vec<(usize, usize)>>;
                let over = std::sync::atomic::AtomicBool::new(false);
                let done: Vec<Mutex<Done>> = stale.iter().map(|_| Mutex::new(None)).collect();
                let one = |i: usize| {
                    let (lo, hi) = page_of(i);
                    if lo < hi && !over.load(Ordering::Relaxed) {
                        // SAFETY: the reference holds the copy's bytes at the
                        // copy's offsets, and these are in a declared range;
                        // the locks held above keep out what else writes them,
                        // and no two pages are the same.
                        let runs = unsafe { self.merge_page_under_writes(lo, hi - lo, held as *mut u8, left) };
                        match runs {
                            Ok(runs) => *done[i].lock().unwrap_or_else(|e| e.into_inner()) = runs,
                            Err(()) => over.store(true, Ordering::Relaxed),
                        }
                    }
                };
                if parallel {
                    crate::land::each_under_soon(stale.len(), &one);
                } else {
                    (0..stale.len()).for_each(one);
                }
                let t = under_ns(3, t);
                for (i, runs) in done.into_iter().enumerate() {
                    if let Some(runs) = runs.into_inner().unwrap_or_else(|e| e.into_inner()) {
                        record(i, runs);
                    }
                }
                (over.into_inner(), t)
            };
            MERGED[1].fetch_add(runs_in, Ordering::Relaxed);
            MERGED[2].fetch_add(bytes_in, Ordering::Relaxed);
            self.card_changed_owned(changed);
            drop(before);
            drop(merging);
            {
                let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                for page in taken {
                    if let Some(at) = copied.get_mut(page - base) {
                        *at = now;
                    }
                }
            }
            under_ns(4, t);
            if over {
                note_stale(2);
                return true;
            }
        }
        false
    }

    /// Of [`Shadow::merge_under_writes`]: title memory `[lo, lo + n)`, in one
    /// page, compared with the reference, which begins at `held`, and put in.
    /// The runs that changed, none if it cannot be read, and an error if
    /// there were more to copy one by one than `left`.
    ///
    /// # Safety
    /// The reference holds the copy's length, and nothing else writes these
    /// bytes of it during the call.
    pub(super) unsafe fn merge_page_under_writes(
        &self,
        lo: usize,
        n: usize,
        held: *mut u8,
        left: &std::sync::atomic::AtomicI64,
    ) -> Result<Option<Vec<(usize, usize)>>, ()> {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let title = &mut title[..n];
            let t = std::time::Instant::now();
            let observed = fanout::begin();
            let complete = crate::host::read_into(lo as *const u8, title);
            fanout::end(observed, self.id, lo, n, fanout::Read::Checked(complete));
            if !complete {
                return Ok(None);
            }
            let t = under_ns(5, t);
            let _compared = Compared(t);
            MERGED[0].fetch_add(1, Ordering::Relaxed);
            let at = lo - self.start as usize;
            // SAFETY: the caller's.
            let held = unsafe { std::slice::from_raw_parts_mut(held.add(at), n) };
            if self.card.is_some() {
                backing_audit::record(self, backing_audit::Use::UnderCompare, n);
                // Whole words go up as pairs, all of them in one
                // dispatch: only what is a copy of its own counts.
                // Compared and put in, in one pass ([`under_fused`]), where
                // the most copies of their own the page can have are left
                // to take: they are taken first, and what is not used is
                // given back. (Whole words at word offsets of the copy: a
                // copy of its own is a run of more than 256 bytes.)
                let most = (n / 260 + 1) as i64;
                let fused = crate::host::words_under()
                    && under_fused()
                    && !crate::host::upcheck::on()
                    && at.is_multiple_of(4)
                    && lo.is_multiple_of(4)
                    && n.is_multiple_of(4)
                    && {
                        if left.fetch_sub(most, Ordering::Relaxed) >= most {
                            true
                        } else {
                            left.fetch_add(most, Ordering::Relaxed);
                            false
                        }
                    };
                let runs = if fused {
                    word_runs_put(lo, title, held)
                } else if crate::host::words_under() {
                    word_runs(lo, title, held)
                } else {
                    changed_runs(title, held)
                };
                let own = |&&(r, m): &&(usize, usize)| !crate::host::words_under() || !crate::host::goes_as_words(at + r, m);
                let copies = runs.iter().filter(own).count() as i64;
                if fused {
                    debug_assert!(copies <= most);
                    left.fetch_add(most - copies, Ordering::Relaxed);
                    if backing_audit::on() {
                        backing_audit::record(self, backing_audit::Use::RefreshFill, runs.iter().map(|r| r.1).sum());
                    }
                    return Ok(Some(runs));
                }
                if copies > 0 && left.fetch_sub(copies, Ordering::Relaxed) < copies {
                    return Err(());
                }
                let was = (!runs.is_empty() && crate::host::upcheck::on()).then(|| held.to_vec());
                if !fused {
                    for &(r, m) in &runs {
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                    }
                    if backing_audit::on() {
                        backing_audit::record(self, backing_audit::Use::RefreshFill, runs.iter().map(|r| r.1).sum());
                    }
                }
                if let Some(was) = was {
                    crate::host::upcheck::note(self.id, at, &was, held);
                }
                return Ok(Some(runs));
            }
            let runs = changed_runs(title, held);
            for &(r, m) in &runs {
                // SAFETY: inside the copy's mapping. The card may be
                // writing the copy beside these bytes; they are
                // written here and nothing around them.
                unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data.add(at + r), m) };
                held[r..r + m].copy_from_slice(&title[r..r + m]);
            }
            Ok(Some(runs))
        })
    }
}

/// Same asking as watch::writes (floor zero), but the answer may reuse the
/// worker's existing bounded scratch. All pre-asked stretches still own their
/// independent answer until the original loop finishes; no journal guard or
/// borrowed TLS storage crosses a title read or merge.
fn under_watch_answer(from: usize, to: usize) -> Option<(u64, WatchAnswer)> {
    let mut answer = WatchAnswer::new();
    let now = crate::watch::writes_above_into(from, to, true, 0, &mut answer.pages)?;
    Some((now, answer))
}

/// Consume one successful page's runs in the original page/run order.
/// The first nonempty card page already owns a Vec with the correct length:
/// convert it in place and move it into the per-range accumulator, rather
/// than allocate a second Vec and copy every tuple. Count bytes in the same
/// conversion pass; later pages append in exactly the old order. No union,
/// changed-byte comparison, budget charge or publication happens here.
fn append_card_runs(changed: &mut Vec<(usize, usize)>, mut runs: Vec<(usize, usize)>, offset: usize) -> u64 {
    let mut bytes = 0u64;
    let mut convert = |(r, m): (usize, usize)| {
        bytes += m as u64;
        (offset + r, offset + r + m)
    };
    if changed.is_empty() && !runs.is_empty() {
        for run in &mut runs {
            *run = convert(*run);
        }
        *changed = runs;
    } else {
        changed.extend(runs.into_iter().map(convert));
    }
    bytes
}

/// VICTORY_UNDER_SERIAL_RESULTS=1 (off): remove private result slots and
/// locking only when the inner stale-page loop is already serial.
fn serial_under_results_on() -> bool {
    crate::toggled_off!("VICTORY_UNDER_SERIAL_RESULTS")
}

/// The original serial loop stopped starting pages after the first budget
/// failure, skipped unreadable pages, and published successful results in
/// page order. Aggregate only caller-private data here, then publish once
/// after the whole loop under the existing merging/before locks.
fn serial_under_results<T>(
    count: usize,
    mut merge: impl FnMut(usize) -> Result<Option<T>, ()>,
    mut record: impl FnMut(usize, T),
) -> bool {
    for i in 0..count {
        match merge(i) {
            Ok(Some(runs)) => record(i, runs),
            Ok(None) => {}
            Err(()) => return true,
        }
    }
    false
}

#[cfg(test)]
mod serial_under_results_tests {
    use super::serial_under_results;

    #[test]
    fn serial_result_fold_matches_original_slots() {
        // Exhaustively cover success (including empty runs), unreadable
        // pages, budget failure and later pages that must not be attempted.
        for count in 0..=6 {
            for mut mask in 0..4usize.pow(count as u32) {
                let inputs: Vec<_> = (0..count).map(|i| {
                    let k = mask % 4;
                    mask /= 4;
                    match k {
                        0 => Ok(None),
                        1 => Ok(Some(Vec::new())),
                        2 => Ok(Some(vec![(i, 4), (i + 8, 1)])),
                        _ => Err(()),
                    }
                }).collect();
                let mut slots = vec![None; count];
                let mut old_calls = Vec::new();
                let mut over = false;
                for (i, input) in inputs.iter().enumerate() {
                    if !over {
                        old_calls.push(i);
                        match input {
                            Ok(runs) => slots[i] = runs.clone(),
                            Err(()) => over = true,
                        }
                    }
                }
                let expected: Vec<_> = slots.into_iter().enumerate().filter_map(|(i, runs)| Some((i, runs?))).collect();
                let mut got = Vec::new();
                let mut calls = Vec::new();
                let actual = serial_under_results(count, |i| {
                    calls.push(i);
                    inputs[i].clone()
                }, |i, runs| got.push((i, runs)));
                assert_eq!((actual, calls, got), (over, old_calls, expected));
            }
        }
    }

    #[test]
    fn serial_budget_failure_preserves_prefix_and_attempt_order() {
        let mut budget = 3i64;
        let costs = [1, 0, 2, 4, 0];
        let mut called = Vec::new();
        let mut accepted = Vec::new();
        let over = serial_under_results(costs.len(), |i| {
            called.push(i);
            let cost = costs[i];
            let before = budget;
            budget -= cost;
            if before < cost { Err(()) } else { Ok(Some(cost)) }
        }, |i, cost| accepted.push((i, cost)));
        assert!(over);
        assert_eq!(called, [0, 1, 2, 3]);
        assert_eq!(accepted, [(0, 1), (1, 0), (2, 2)]);
        assert_eq!(budget, -4);
    }
}

#[cfg(test)]
mod move_card_runs_tests {
    use super::append_card_runs;

    #[test]
    fn first_nonempty_page_moves_its_exact_allocation() {
        let mut changed = Vec::new();
        assert_eq!(append_card_runs(&mut changed, Vec::new(), 7), 0);
        let mut runs = Vec::with_capacity(64);
        runs.extend([(0, 4), (5, 1), (6, 3)]);
        let allocation = runs.as_ptr();
        let capacity = runs.capacity();
        assert_eq!(append_card_runs(&mut changed, runs, 19), 8);
        assert_eq!(changed.as_ptr(), allocation);
        assert_eq!(changed.capacity(), capacity);
        assert_eq!(changed, [(19, 23), (24, 25), (25, 28)]);
        assert_eq!(append_card_runs(&mut changed, vec![(0, 2)], 28), 2);
        assert_eq!(changed, [(19, 23), (24, 25), (25, 28), (28, 30)]);
    }

    #[test]
    fn move_runs_matches_old_count_and_order_for_sparse_dense_and_partial_pages() {
        for mut mask in 0..4usize.pow(5) {
            let mut old = Vec::new();
            let mut moved = Vec::new();
            let mut old_bytes = 0u64;
            let mut moved_bytes = 0u64;
            for i in 0..5 {
                let kind = mask % 4;
                mask /= 4;
                let offset = 3 + i * 65536;
                let runs: Vec<_> = match kind {
                    0 => Vec::new(),
                    1 => vec![(3, 1), (9, 4)],
                    2 => vec![(0, 65535)],
                    _ => (0..8192).map(|j| (8 * j, 4)).collect(),
                };
                old_bytes += runs.iter().map(|r| r.1 as u64).sum::<u64>();
                old.extend(runs.iter().map(|&(r, m)| (offset + r, offset + r + m)));
                moved_bytes += append_card_runs(&mut moved, runs, offset);
                assert_eq!(moved_bytes, old_bytes);
                assert_eq!(moved, old);
            }
        }
    }
}
