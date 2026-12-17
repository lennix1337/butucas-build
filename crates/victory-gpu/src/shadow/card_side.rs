//! `Shadow` methods on the card side of a copy: keeping stores, what is dirty,
//! spans and pieces of the compare, and `card_merge*` that take card bytes
//! back into title memory.
//! Runs on the submit thread, the send thread and `victory-relay`. Guards
//! rule 3. Neighbours: `card_sent`, `card_room`, `host::card_work`.

use super::*;

impl Shadow {
    /// Whether shaders read and write this copy in the card's own memory
    /// ([`cards`]).
    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    /// Shaders store in it what is not declared: from here on only the dwords
    /// the title changes go up ([`by_address`]).
    pub(crate) fn keep_stores(&self) {
        self.changes_only.store(true, Ordering::Relaxed);
    }

    /// Offsets `[from, to)` go up again whole, as the CPU's side has them.
    pub(crate) fn resend(&self, from: usize, to: usize) {
        self.card_changed(from, to);
    }

    /// With `crate::host::hot::learned`, before the bytes of offsets `[from, to)`
    /// are put in: the landing of a flight that declared them leaves them out
    /// ([`Shadow::card_merge_relay`]), whenever it looks.
    pub(super) fn going_up(&self, from: usize, to: usize) {
        if self.card.is_some() && crate::host::hot::learned() {
            self.card_changed(from, to);
        }
    }

    /// Whether only the dwords the title changes go up
    /// ([`Shadow::keep_stores`]).
    pub(crate) fn stores_kept(&self) -> bool {
        self.changes_only.load(Ordering::Relaxed)
    }

    /// The CPU side's bytes at offsets `[from, to)` changed: they go to the
    /// card's side before the next submission.
    pub(super) fn card_changed(&self, from: usize, to: usize) {
        self.card_changed_runs(std::iter::once((from, to)));
    }

    /// [`Shadow::card_changed`] of each of `runs`.
    pub(super) fn card_changed_runs(&self, runs: impl Iterator<Item = (usize, usize)>) {
        let Some(card) = &self.card else {
            return;
        };
        let most = runs.size_hint().0;
        let mut runs = runs.filter(|r| r.0 < r.1).peekable();
        if runs.peek().is_none() {
            return;
        }
        let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        dirty.reserve(most);
        for (from, to) in runs {
            crate::declare::sent(self.len, self.start as usize + from, to - from);
            match dirty.last_mut() {
                Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
                _ => dirty.push((from, to)),
            }
        }
        // (Under the lock: what takes the list sees it or finds it set.)
        if !card.touched.swap(true, Ordering::AcqRel) {
            TOUCHED_IDS.lock().unwrap_or_else(|e| e.into_inner()).push(self.id);
        }
    }

    /// VICTORY_UNDER_DIRTY_MOVE=1: the under-flight merge already owns its
    /// changed-run metadata. Move that allocation into an empty dirty ledger
    /// rather than allocate and copy every pair again. The dirty lock, exact
    /// last-run fold, census and touched publication are the same as above.
    /// Only metadata moves here; the CPU-side bytes and all GPU sends stay put.
    pub(super) fn card_changed_owned(&self, runs: Vec<(usize, usize)>) {
        if !crate::toggled_off!("VICTORY_UNDER_DIRTY_MOVE") {
            self.card_changed_runs(runs.into_iter());
            return;
        }
        let Some(card) = &self.card else { return };
        if runs.is_empty() { return; }
        let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        // The census observes every original nonempty range, not its union.
        if crate::declare::census() {
            for &(from, to) in &runs {
                if from < to {
                    crate::declare::sent(self.len, self.start as usize + from, to - from);
                }
            }
        }
        if !append_owned_dirty(&mut dirty, runs) { return; }
        if !card.touched.swap(true, Ordering::AcqRel) {
            TOUCHED_IDS.lock().unwrap_or_else(|e| e.into_inner()).push(self.id);
        }
    }

    /// Whether shaders were ever declared to write it.
    pub(crate) fn written(&self) -> bool {
        self.written.load(Ordering::Relaxed)
    }

    /// `bytes` were put into title memory at `address`, and the submission
    /// being prepared copies the same to the copy at that copy's place in its
    /// list: the reference (the CPU's side of a copy in the card's memory, the
    /// snapshot) takes them and nothing is sent. What the card makes of them
    /// is then what differs from them when the submission has run. The range
    /// is declared written by it, and its sends are taken.
    pub(crate) fn placed_copy(&self, address: usize, bytes: &[u8]) {
        let (from, to) = self.inside(address, bytes.len());
        if from >= to || self.in_place() {
            return;
        }
        let bytes = &bytes[self.start as usize + from - address..][..to - from];
        let _merging = self.merging.write().unwrap_or_else(|e| e.into_inner());
        if self.card.is_some() {
            // SAFETY: inside the mapping of the CPU's side, in a range no
            // refresh writes; the lock keeps the landing out.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(from), bytes.len()) };
        } else if let Some(snapshot) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            // SAFETY: the snapshot's allocation holds the copy's length.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), snapshot.as_mut_ptr().add(from), bytes.len()) };
        }
        self.changed(from, to);
    }

    /// Of a copy in the card's memory: where its CPU side is.
    pub(crate) fn card_data(&self) -> *const u8 {
        self.data
    }

    /// Diagnostics: of a copy in the card's memory, what its CPU side holds
    /// at offsets `[at, at + len)` (cut to the copy).
    pub(crate) fn card_held(&self, at: usize, len: usize) -> Vec<u8> {
        let to = (at + len).min(self.len as usize);
        if self.card.is_none() || at >= to {
            return Vec::new();
        }
        self.note_read(11, to - at);
        // SAFETY: inside the mapping; the caller holds the submission lock,
        // under which it is written but for what is being landed.
        unsafe { std::slice::from_raw_parts(self.data.add(at).cast_const(), to - at) }.to_vec()
    }

    /// Of a copy in the card's memory: `f` of the offsets whose bytes are
    /// still to go to the card's side, with the CPU side's lock held (the
    /// snapshot's, as [`Shadow::card_merge_relay`] takes it) and the list's:
    /// nothing puts title bytes into the CPU's side meanwhile
    /// ([`Shadow::merge_under_writes`]), nor notes any to go up
    /// (`crate::lazy`).
    pub(crate) fn card_side_held<R>(&self, f: impl FnOnce(&[(usize, usize)]) -> R) -> R {
        let Some(card) = &self.card else {
            return f(&[]);
        };
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        f(&dirty)
    }

    /// Diagnostics: the offsets whose bytes have not gone to the card's side
    /// yet.
    pub(crate) fn card_dirty_now(&self) -> Vec<(usize, usize)> {
        self.card.as_ref().map_or_else(Vec::new, |c| c.dirty.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Of a copy in the card's memory: the CPU's side (PC memory, if it has
    /// a D3D12 staging buffer), the card side's bytes from before if made
    /// yet, and their size.
    pub(crate) fn card_sides(&self) -> Option<(Option<&ID3D12Resource>, Option<ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Some((card.staging.as_ref(), before, card.size))
    }

    /// Shader writes are declared for a copy in the card's memory: makes
    /// its "before" twin with `make` (bytes to buffer) if it has none.
    /// Whether one was made now: the caller fills it, whole, from the
    /// card's side before the submission's lists run. Without one (no
    /// memory) every piece of a declared range is fetched.
    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<ID3D12Resource>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        let mut before = card.before.lock().unwrap_or_else(|e| e.into_inner());
        if before.is_some() {
            return false;
        }
        *before = make(card.size);
        if before.is_some() {
            CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        }
        before.is_some()
    }

    /// The declared range `[address, end)` as the compare on the card
    /// takes it; `None` if none of it lies in the copy.
    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    /// The pieces that hold offsets `[from, to)` of the copy (cut to it),
    /// as the card's hashing takes them.
    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    /// The offsets of piece `i` of `span` that lie in the span.
    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    /// The piece that holds offset `at`.
    pub(crate) fn card_piece_of(&self, at: usize) -> u32 {
        self.pieces(at, at + 1).start as u32
    }

    /// The offsets the compare on the card hashes of a piece: what lies of
    /// it in the card's buffer (which may be longer than the copy), widened
    /// to 16 bytes.
    pub(crate) fn card_hashed(&self, piece: u32) -> (usize, usize) {
        let size = self.card_hash_size() as usize;
        card_hashed_of(self.start as usize, size, piece as usize)
    }

    /// The bytes of the copy the card's hashes cover: the title buffer's own,
    /// rounded up to the hash's 16-byte step. The card's buffer is the title
    /// buffer rounded up to 64 KiB, of which a title buffer of 288 bytes can
    /// give nothing back but those (after fxceless c36971b2).
    /// `VICTORY_CARD_HASH_LEN=0`: the whole buffer.
    pub(crate) fn card_hash_size(&self) -> u64 {
        static OWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let size = self.card.as_ref().map_or(self.len, |c| c.size);
        if *OWN.get_or_init(|| std::env::var_os("VICTORY_CARD_HASH_LEN").is_none_or(|v| v != "0")) {
            self.len.next_multiple_of(16).min(size)
        } else {
            size
        }
    }

    /// The walls trace (`crate::host::walls_trace`): a piece of `fetched`
    /// bytes of this copy came back from the card and `written` of them
    /// went into title memory. Summed per buffer and logged once a frame:
    /// which shader-written buffers the title's CPU could see fresh in
    /// that frame, and how much of each changed.
    pub(crate) fn walls_merged(&self, fetched: usize, written: usize) {
        if !crate::host::walls_trace() {
            return;
        }
        static SEEN: Mutex<(u64, BTreeMap<u64, (u64, u32, u64, u64)>)> = Mutex::new((0, BTreeMap::new()));
        let frame = crate::frame::current();
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.0 != frame {
            let buffers: Vec<String> = seen
                .1
                .iter()
                .map(|(at, v)| format!("{at:#x}+{:#x}: {} pieces, {} fetched, {} written", v.0, v.1, v.2, v.3))
                .take(32)
                .collect();
            if !buffers.is_empty() {
                tracing::info!(
                    frame = seen.0,
                    count = seen.1.len(),
                    buffers = ?buffers,
                    "walls trace: shader-written card buffers merged into title memory in this frame"
                );
            }
            seen.1.clear();
            seen.0 = frame;
        }
        let entry = seen.1.entry(self.start).or_insert((self.len, 0, 0, 0));
        entry.1 += 1;
        entry.2 += fetched as u64;
        entry.3 += written as u64;
    }

    /// After a submission, for a copy in the card's memory: `gpu` is what
    /// the card's side holds at offset `at` on, in a piece the compare
    /// found differing. The bytes shaders wrote (those that differ from the
    /// CPU's side, which is what the card's side held when they started)
    /// go into title memory, from the first to the last of them, as
    /// [`Shadow::copy_back`] puts them; the CPU's side takes the result and
    /// sends it up before the next submission. `title` is scratch memory.
    /// Returns the bytes written to title memory.
    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        // SAFETY: inside the mapping (checked above); only the submitting
        // thread writes it.
        self.note_read(8, gpu.len());
        let old = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        title.clear();
        title.resize(n, 0);
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            // The stretch as read: what the card did not change is the
            // title's, and may have been written again since.
            // As in `copy_back`: the card's byte where it is not what it
            // was before the submission, else the title's.
            let mut differs = 0u8;
            let was = title.clone();
            for ((t, g), o) in title.iter_mut().zip(gpu).zip(old.iter_mut()) {
                let wrote = if *g != *o { 0xffu8 } else { 0 };
                let merged = (*t & !wrote) | (*g & wrote);
                differs |= merged ^ *t;
                *t = merged;
                *o = merged;
            }
            if differs != 0 {
                written = put_changed(start + at, &was, title);
            }
        } else {
            // Title memory is not mapped there: the copy keeps what the
            // card wrote, as before.
            old.copy_from_slice(gpu);
        }
        // The card's side and its "before" take the result.
        self.card_changed(at, at + n);
        written
    }

    /// [`relay`], for a copy in the card's memory: `gpu` is what the
    /// card's side held at offset `at` on when a fetch sent after send
    /// `fetched_after` (`crate::host`'s order of the queue) ran, in a piece
    /// the compare found differing. The bytes that differ from the CPU's
    /// side are what shaders wrote; they go into title memory, from the
    /// first to the last of them, and into the CPU's side. Nothing is sent
    /// up afterwards (the card holds these bytes or newer ones: sending
    /// them up could undo a later flight's write), and the title's other
    /// bytes are left to the refresh.
    ///
    /// Left out: bytes of the CPU's side that hold title bytes the card
    /// had not received when the fetch ran, those still to go up and those
    /// that went up with a later send. There the card's side is the older
    /// one, and taking it for a shader's write would put it over what the
    /// title wrote. Under the CPU side's lock (the snapshot's, which such
    /// a copy has no other use for), as [`Shadow::merge_under_writes`].
    /// `title` is scratch memory. Returns the bytes written to title
    /// memory.
    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: inside the mapping (checked above). The offsets are in a
        // range declared and not done with, which no refresh writes; what
        // does write it (the title's bytes put in under shader writes)
        // holds the lock held here.
        self.note_read(8, gpu.len());
        let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < at + n && b > at).collect();
            sent.near(fetched_after, at, at + n, &mut skip);
            skip
        };
        title.clear();
        title.resize(n, 0);
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        let was = title.clone();
        let mut changed = false;
        let parts = outside(at, at + n, skip);
        for &(a, b) in &parts {
            let (a, b) = (a - at, b - at);
            // What differs there and no send explains: a flight wrote it, in
            // memory the title's protection may have called read-only.
            if crate::declare::counting() {
                crate::declare::miss(start + at + a, &gpu[a..b], &held[a..b]);
            }
            // Title memory that is not mapped: the CPU's side keeps what
            // the card wrote, as before; `title` is scratch then.
            if mapped {
                changed |= merge_title(&gpu[a..b], &held[a..b], &mut title[a..b]);
            } else {
                merge_piece(&gpu[a..b], &mut held[a..b], &mut title[a..b]);
            }
        }
        if !mapped {
            return 0;
        }
        let mut failed = Vec::new();
        let written = if changed {
            put_changed_report(start + at, &was, title, |a, n| failed.push((a, n)))
        } else {
            0
        };
        for (a, b) in parts {
            let (a, b) = (a - at, b - at);
            take_stored(&mut held[a..b], &gpu[a..b], a, &failed);
        }
        written
    }
}

/// Fold in precisely the order used by card_changed_runs. Unlike the later
/// union at send time this must also preserve the raw dirty ledger observed
/// by a concurrent landing. An empty ledger can take the input allocation;
/// when no adjacent overlap occurs, no run is copied to another allocation.
fn append_owned_dirty(dirty: &mut Vec<(usize, usize)>, mut runs: Vec<(usize, usize)>) -> bool {
    if dirty.is_empty() {
        let mut write = 0usize;
        for read in 0..runs.len() {
            let (from, to) = runs[read];
            if from >= to { continue; }
            if write != 0 && from <= runs[write - 1].1 && to >= runs[write - 1].0 {
                let last = &mut runs[write - 1];
                *last = (last.0.min(from), last.1.max(to));
            } else {
                if read != write { runs[write] = (from, to); }
                write += 1;
            }
        }
        runs.truncate(write);
        if runs.is_empty() { return false; }
        *dirty = runs;
        return true;
    }
    let mut changed = false;
    dirty.reserve(runs.len());
    for (from, to) in runs {
        if from >= to { continue; }
        changed = true;
        match dirty.last_mut() {
            Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
            _ => dirty.push((from, to)),
        }
    }
    changed
}

#[cfg(test)]
mod owned_dirty_tests {
    use super::append_owned_dirty;

    fn original(mut dirty: Vec<(usize, usize)>, runs: &[(usize, usize)]) -> (Vec<(usize, usize)>, bool) {
        let mut changed = false;
        for &(from, to) in runs {
            if from >= to { continue; }
            changed = true;
            match dirty.last_mut() {
                Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
                _ => dirty.push((from, to)),
            }
        }
        (dirty, changed)
    }

    #[test]
    fn owned_dirty_preserves_raw_order_overlap_and_invalid_ranges() {
        let cases = [(0, 0), (4, 2), (0, 2), (2, 4), (5, 9), (1, 7), (9, 10)];
        for mut mask in 0..cases.len().pow(5) {
            let runs = (0..5).map(|_| {
                let r = cases[mask % cases.len()];
                mask /= cases.len();
                r
            }).collect::<Vec<_>>();
            for mut dirty in [vec![], vec![(3, 4)], vec![(8, 10), (0, 1)]] {
                let expected = original(dirty.clone(), &runs);
                let changed = append_owned_dirty(&mut dirty, runs.clone());
                assert_eq!((dirty, changed), expected);
            }
        }
    }

    #[test]
    fn owned_dirty_moves_large_disjoint_allocation_without_copy() {
        let runs = (0..74_108).map(|n| (n * 8, n * 8 + 4)).collect::<Vec<_>>();
        let allocation = runs.as_ptr();
        let mut dirty = Vec::new();
        assert!(append_owned_dirty(&mut dirty, runs));
        assert_eq!(dirty.as_ptr(), allocation);
        assert_eq!(dirty.len(), 74_108);
        assert_eq!(dirty[74_107], (74_107 * 8, 74_107 * 8 + 4));
    }
}
