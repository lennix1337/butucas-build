//! Mapping changes of title memory: `Remapping` and `Reading`, remap, unmap
//! and free hooks, lazy and soft views, and `title_memory_made_real`.
//! Called on the title's threads; readers wait on the mapping lock.
//! Guards rule 1 for memory that is remapped under a copy. Neighbours: `holes`,
//! `guard_book`, `crate::shadow::registry`.

use super::*;

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
pub(super) static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping(
    #[allow(dead_code)] std::sync::RwLockWriteGuard<'static, ()>,
    /// When the lock was got; `Some` only with [`map_stats`] on.
    Option<std::time::Instant>,
    /// Noted for the flight record's names ([`names`]).
    #[allow(dead_code)] Option<names::Hold>,
);

/// Counters for what the title's remaps cost (`VICTORY_MAP_STATS=1`; always
/// on in diagnostics builds, which are stats only; off otherwise, and then
/// no clock is read). Read once. Taken apart by [`map_stats::take`] about
/// every 5 s by the storage summary. Nothing here changes behaviour: the
/// counters only look at the calls, the lock and the time between them.
pub mod map_stats {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Whether the counters run.
    pub fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| cfg!(feature = "diagnostics") || std::env::var_os("VICTORY_MAP_STATS").is_some_and(|v| v == "1"))
    }

    /// Slots: 0 copy-page-mappings calls, 1 their ns, 2 map-physical-pages
    /// calls, 3 their ns, 4 times the mapping lock was held, 5 ns held, 6 ns
    /// waited to get it, 7 the longest hold in ns.
    static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

    /// Adds one call of `what` (0 copy of mappings, 1 map of physical pages)
    /// that took `ns`.
    pub fn call(what: usize, ns: u64) {
        COUNTS[what * 2].fetch_add(1, Relaxed);
        COUNTS[what * 2 + 1].fetch_add(ns, Relaxed);
    }

    pub(super) fn held(waited: u64, ns: u64) {
        COUNTS[4].fetch_add(1, Relaxed);
        COUNTS[5].fetch_add(ns, Relaxed);
        COUNTS[6].fetch_add(waited, Relaxed);
        COUNTS[7].fetch_max(ns, Relaxed);
    }

    /// The sums since the last call, as one line, or `None` if nothing ran
    /// or the counters are off.
    pub fn take() -> Option<String> {
        if !on() {
            return None;
        }
        let n: [u64; 8] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
        let ms = |ns: u64| ns as f64 / 1e6;
        (n[0] + n[2] + n[4] > 0).then(|| {
            format!(
                "title remaps, the last window: {} page-mapping copies ({:.1} ms), {} XMem map calls ({:.1} ms); the mapping lock held {} times for {:.1} ms (longest {:.1} ms) after waiting {:.1} ms to get it (VICTORY_MAP_STATS)",
                n[0], ms(n[1]), n[2], ms(n[3]), n[4], ms(n[5]), ms(n[7]), ms(n[6])
            )
        })
    }
}

impl Drop for Remapping {
    fn drop(&mut self) {
        // The change is done: what is there now may be guarded.
        if CHANGING.replace((false, false)).1 {
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Last, so the hold counts the guard clearing too: the lock goes
        // when this body ends.
        if let Some((got, waited)) = self.1.take().zip(WAITED.take()) {
            map_stats::held(waited, got.elapsed().as_nanos() as u64);
        }
    }
}

/// How often the runtime began or ended a change of what title memory
/// shows: odd while one is under way.
pub(super) static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// Nanoseconds this thread waited for [`Remapping`], while it holds it
    /// (with [`map_stats`] on).
    pub(super) static WAITED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// This thread holds [`Remapping`]; and put blocks in
    /// [`Guards::changing`].
    pub(super) static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// For [`again_after_change`]: to be asked before what may fail.
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Returns when the change of a mapping that is under way, if one is, is
/// over (or has been going on for 2 ms): pages it took away for its moment
/// are back. Another may have begun.
pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

/// [`changes`], when no change is under way (or one has been for a second).
pub(super) fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
pub(super) static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for.
pub(super) fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open_faulted(at).0 != 0 || writable(at)
    };
    let before = changes();
    // (A fault that finds its page gone for the moment waits for the change of mapping to be done.)
    let _waiting = (before % 2 == 1).then(|| names::waiting(names::Lock::Mapping)).flatten();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
pub(super) fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, id = "E-GPU-WATCH-TITLE-MEMORY-WRITTEN", "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
#[track_caller]
pub fn title_memory_remapping() -> Remapping {
    // For the title's own threads ([`came_back`]).
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let asked = map_stats::on().then(std::time::Instant::now);
    let changing = match MAPPING.try_write() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            // Named for the freeze catcher: the holders are reads of title
            // memory in place ([`title_memory_reading`]), which a long one
            // (or one that waits for a lock of its own) makes the title's
            // mapping call stand behind.
            let _phase = crate::freeze::enter("waiting for the mapping lock to change title memory (reads in place hold it)");
            MAPPING.write().unwrap_or_else(|e| e.into_inner())
        }
    };
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    let got = asked.map(|asked| {
        let got = std::time::Instant::now();
        WAITED.set(Some(got.duration_since(asked).as_nanos() as u64));
        got
    });
    Remapping(changing, got, names::held(names::Lock::Mapping, true, std::panic::Location::caller()))
}

/// `VICTORY_MAPPING_SPIN` (off by default, live with `VICTORY_AB` in the
/// `ab` build): a reader of title memory that finds the mapping lock taken
/// by a change of mapping (or one waiting for it) looks again for up to
/// [`SPIN_MAPPING_NS`] before it parks. The changes are short (the storage
/// summary of `VICTORY_MAP_STATS` in tl-1129-1144: about 4,500 holds in 5 s,
/// about 50 us each, longest 2 to 6 ms), but a reader that parks is woken by
/// the writer's release and then waits for a core, with 14.8 of 16 logical
/// CPUs busy (p4-1129-1516: the landing thread waited here 1,679 times for
/// 1,038 ms, 0.6 ms a time, and the list threads in `texback::Target::new`
/// 200 to 240 ms each). A reader that gets the lock inside the spin never
/// parks. Changes nothing about who holds the lock when: a longer change
/// still parks the reader.
pub(super) fn spin_for_mapping() -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    if !crate::toggled_off!("VICTORY_MAPPING_SPIN") {
        return None;
    }
    let started = std::time::Instant::now();
    loop {
        for _ in 0..32 {
            std::hint::spin_loop();
        }
        match MAPPING.try_read() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if started.elapsed().as_nanos() as u64 >= SPIN_MAPPING_NS {
            return None;
        }
    }
}

/// How long [`spin_for_mapping`] looks before it parks: a few times the
/// usual hold of a change of mapping, far under the wake-up it saves.
pub(super) const SPIN_MAPPING_NS: u64 = 150_000;

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] std::sync::RwLockReadGuard<'static, ()>);

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    match MAPPING.try_read() {
        Ok(guard) => Reading(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Reading(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => {
            if let Some(guard) = spin_for_mapping() {
                return Reading(guard);
            }
            // Named for the freeze catcher: the holder is the runtime's
            // change of a mapping ([`title_memory_remapping`]), which stands
            // in the kernel's address-space lock for as long as it takes.
            let _phase = crate::freeze::enter("waiting for the mapping lock to read title memory in place (a change of mapping holds it)");
            Reading(MAPPING.read().unwrap_or_else(|e| e.into_inner()))
        }
    }
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(guard)),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(e.into_inner())),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
pub fn title_memory_remapped(at: usize, len: usize) {
    title_memory_remapped_batch(&[(at, len)]);
}

/// Batched [`title_memory_remapped`]: notifies each watcher subsystem once for
/// all `(at, len)` ranges, acquiring and releasing each lock sequentially.
pub fn title_memory_remapped_batch(ranges: &[(usize, usize)]) {
    if ranges.is_empty() {
        return;
    }
    crate::heapfeed::memory_changed_batch(ranges);
    if crate::lazy::aliased::any() {
        for &(at, len) in ranges {
            crate::lazy::aliased::land_range(at, at.saturating_add(len));
        }
    }
    for &(at, len) in ranges {
        victory_core::finals::end(at, len);
    }
    // What was found readable there is not known to be ("VICTORY_MAPPED_CACHE").
    crate::host::card_steps::invalidate_mapped_ranges(ranges);
    crate::texback::remapped_batch(ranges);
    {
        let g = title_memory_changed_batch(ranges);
        open_ranges(&g, ranges);
    }
    // A mapping changed: what a copy took there is not what is there now.
    for &(at, len) in ranges {
        crate::dirty::event_span(at, len);
    }
    if crate::fresh::armed() {
        let fresh_ranges: Vec<(usize, usize)> = ranges.iter().map(|&(at, len)| (at, at.saturating_add(len))).collect();
        crate::fresh::own(&fresh_ranges, 0);
    }
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    title_memory_unmapping_batch(&[(at, len)]);
}

/// Batched [`title_memory_unmapping`]: notifies each watcher subsystem once for
/// all `(at, len)` ranges, acquiring and releasing each lock sequentially.
pub fn title_memory_unmapping_batch(ranges: &[(usize, usize)]) {
    if ranges.is_empty() {
        return;
    }
    crate::heapfeed::memory_changed_batch(ranges);
    // A piece left on the card through views lands while its pages are still shown.
    if crate::lazy::aliased::any() {
        for &(at, len) in ranges {
            crate::lazy::aliased::land_range(at, at.saturating_add(len));
        }
    }
    for &(at, len) in ranges {
        victory_core::finals::end(at, len);
    }
    crate::host::card_steps::invalidate_mapped_ranges(ranges);
    crate::texback::remapped_batch(ranges);
    for &(at, len) in ranges {
        forget_views(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    }
    let mut g = title_memory_changed_batch(ranges);
    let changing = CHANGING.get().0;
    let mut blocks: Vec<usize> = Vec::new();
    for &(at, len) in ranges {
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        if changing && len != 0 {
            CHANGING.set((true, true));
            match g.changing.last_mut() {
                Some(before) if before.1 == first => before.1 = last,
                _ => g.changing.push((first, last)),
            }
        }
        blocks.extend(g.protected.range(first..last));
    }
    if !blocks.is_empty() {
        blocks.sort_unstable();
        blocks.dedup();
        for block in blocks {
            g.protected.remove(block);
            g.clean.remove(block);
            unpublish(block);
            PROTECTED.clear(block);
        }
    }
    for &(at, len) in ranges {
        crate::dirty::event_span(at, len);
    }
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    if crate::heapfeed::active() {
        crate::heapfeed::memory_changed(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    }
    victory_core::finals::end(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    if crate::lazy::any() {
        crate::lazy::forget(at, if len != 0 { at.saturating_add(len) } else { allocation_end(at, at) });
    }
    let (cached_at, cached_len) = free_span(at, len);
    crate::host::card_steps::invalidate_mapped_range(cached_at, cached_len);
    crate::shadow::write_combined_freed(at, len);
    if crate::declare::any() {
        crate::declare::protection_freed(at, if len != 0 { at.saturating_add(len) } else { allocation_end(at, at) });
    }
    if len != 0 {
        forget_views(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    } else if VIEWS.any(at / BLOCK, at / BLOCK + 1) {
        forget_views(at / BLOCK, allocation_end(at, at).div_ceil(BLOCK).max(at / BLOCK + 1));
    }
    let mut g = guards();
    crate::dirty::event_span(at, if len != 0 { len } else { cached_len.min(usize::MAX - at) });
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next().copied()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            unpublish(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&g, at, end * BLOCK);
    crate::dirty::event(first, end);
}

/// What a free of `[at, at + len)` takes away, for what is kept of readable
/// title memory (`VICTORY_MAPPED_CACHE`): with no length the whole
/// allocation at `at`, which only the system can say, and only before the
/// free. `len == 0` back means nothing is kept or nothing could be found
/// out: then it is all of the address space, which is forgotten.
pub fn free_span(at: usize, len: usize) -> (usize, usize) {
    if len != 0 || !crate::host::card_steps::mapped_cache_on() {
        return (at, len);
    }
    let end = allocation_end(at, at);
    if end > at { (at, end - at) } else { (0, usize::MAX) }
}

/// What was found readable in `span` (what [`free_span`] said) is forgotten,
/// and nothing else is done. Called after a free has returned, as a lookup
/// that read the pages while it was under way may have noted them since; and
/// by a free that has no other business with the guards. A no-op without
/// `VICTORY_MAPPED_CACHE=1`.
pub fn forget_readable(span: (usize, usize)) {
    crate::host::card_steps::invalidate_mapped_range(span.0, span.1);
}

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
pub(super) fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// What is known of `[first, last)` as view memory ([`VIEWS`]) is forgotten.
pub(super) fn forget_views(first: usize, last: usize) {
    if !VIEWS.any(first, last) {
        return;
    }
    let set: Vec<usize> = VIEWS.set_in(first, last).collect();
    for block in set {
        VIEWS.clear(block);
    }
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
#[allow(dead_code)]
pub(super) fn title_memory_changed(at: usize, len: usize) -> GuardsAlone {
    title_memory_changed_batch(&[(at, len)])
}

/// Batched [`title_memory_changed`]: notifies descriptor spans, in-place views,
/// and `GUARDS` once each for all `(at, len)` ranges without nesting locks.
pub(super) fn title_memory_changed_batch(ranges: &[(usize, usize)]) -> GuardsAlone {
    #[cfg(all(windows, feature = "diagnostics"))]
    for &(at, len) in ranges {
        crate::announce::gone(at, len);
    }
    // Before anything is looked at again, and once more by the callers after
    // their change (a copy that certified the span between the two is told by
    // the second).
    for &(at, len) in ranges {
        crate::dirty::event_span(at, len);
    }
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    carry_break();
    for &(at, len) in ranges {
        writers::told(writers::Writer::Mapping, at, len);
    }
    crate::descriptor::host::remapped_batch(ranges);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone_batch(ranges);
    // And nothing stays in place over it.
    for &(at, len) in ranges {
        crate::inplace::title_memory_freeing(at, len);
    }
    let mut g = guards();
    for &(at, len) in ranges {
        let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
        let absent: Vec<usize> = g.absent.range(range.clone()).collect();
        for block in absent {
            g.absent.remove(block);
            if g.held.remove(block) {
                unpublish(block);
            }
        }
        let foreign: Vec<usize> = g.foreign.range(range.clone()).copied().collect();
        for block in foreign {
            g.foreign.remove(&block);
        }
        let aliased: Vec<usize> = g.aliased.range(range).collect();
        for block in aliased {
            g.aliased.remove(block);
        }
    }
    g
}

/// The runtime's way to make title memory it mapped only in its books
/// real (`xmem`, `VICTORY_LAZY_VIEWS=1`): `(address, bytes)` makes every
/// such view that overlaps the range a mapping of the host's, and says
/// whether there was one (and all of them could be made).
pub(super) static LAZY_VIEWS: std::sync::OnceLock<fn(usize, usize) -> bool> = std::sync::OnceLock::new();

/// The runtime maps title memory lazily: views it tells of (as mapped, by
/// [`title_memory_remapped`] and `title_memory_view`) may be no mapping of
/// the host's until something touches them. `materialize` makes them one.
pub fn use_lazy_views(materialize: fn(usize, usize) -> bool) {
    let _ = LAZY_VIEWS.set(materialize);
}

/// Makes title memory `[at, at + len)` that the runtime mapped lazily a
/// mapping of the host's ([`use_lazy_views`]); whether any of it was lazy.
/// Called before every touch of title memory the fault handler below does
/// not see: reads and writes through the kernel, protection changes, and
/// questions to Windows about the pages. (A fault in title memory, the
/// title's or ours, comes to [`install`]'s handler, which asks first.)
pub(crate) fn materialize(at: usize, len: usize) -> bool {
    match soft() {
        Some(soft) => (soft.materialize)(at, len.max(1)),
        None => LAZY_VIEWS.get().is_some_and(|f| f(at, len.max(1))),
    }
}

/// What the runtime gives for the views it keeps in its books alone
/// (`xmem`, `VICTORY_SOFT_VIEWS`): title memory it tells of as mapped
/// ([`title_memory_remapped`], `title_memory_view`) where the host has a
/// placeholder and no view, until the title's CPU touches it.
///
/// With these the GPU side leaves such a view as it is where it can: it
/// reads its bytes from the pages ([`SoftViews::read`], `crate::host`'s
/// reads; a texture all or partly in such views is read through a copy),
/// takes it for committed (`crate::texture::committed`) and guards it in
/// the books ([`protect_here`], [`protect_alias`]: no protection change, no
/// question to the host). Whatever else touches one makes it a mapping of
/// the host's first: a fault, the title's or ours (the handler below), and
/// what that handler does not see ([`materialize`]: our writes through the
/// kernel, the kernel's writes the runtime announces).
pub struct SoftViews {
    /// `(address, bytes)`: makes every such view that overlaps the range a
    /// mapping of the host's; whether there was one and all could be made.
    pub materialize: fn(usize, usize) -> bool,
    /// The same for an access that faulted: `(address, the code's address)`.
    pub fault: fn(usize, usize) -> bool,
    /// `(address, to, bytes)`: if such a view holds `address`, copies its
    /// bytes from there on to `to`, to the view's end at most, and says
    /// `(true, bytes copied)`; else `(false, n)`: the next `n` bytes (up to
    /// `bytes`) are in no such view, and are read as other memory is.
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    /// `(address, bytes)`: the parts of the range such views show, in
    /// order, those that touch as one: `(address, bytes)`.
    pub runs: fn(usize, usize) -> Vec<(usize, usize)>,
}

pub(super) static SOFT_VIEWS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

/// The runtime keeps views in its books alone ([`SoftViews`]).
pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_VIEWS.set(hooks);
}

pub(crate) fn soft() -> Option<&'static SoftViews> {
    SOFT_VIEWS.get()
}

/// The parts of `[at, at + len)` that views in the runtime's books alone
/// show ([`SoftViews::runs`]); none without such views.
pub(crate) fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    match soft() {
        Some(soft) if len != 0 => (soft.runs)(at, len),
        _ => Vec::new(),
    }
}

/// Whether a view in the runtime's books alone shows all of `block`.
pub(super) fn soft_block(block: usize) -> bool {
    soft_runs(block * BLOCK, BLOCK) == [(block * BLOCK, BLOCK)]
}

/// Since the start: blocks of views in the runtime's books alone guarded
/// there ([`protect_here`]), and such blocks guarded there as another view
/// of a page that is guarded ([`protect_alias`]).
pub(super) static SOFT_GUARDS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`SOFT_GUARDS`], for the runtime's line about its views.
pub fn soft_view_guards() -> [u64; 2] {
    [0, 1].map(|i| SOFT_GUARDS[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// The runtime made a view it had in its books alone a mapping of the
/// host's, read-write, at `[at, at + len)` ([`SoftViews`]): from now on the
/// title writes through it without a fault. What was guarded of it in the
/// books is opened, and with it every other view of its pages
/// ([`open`]): all of them count as written at the next asking. Called when
/// the view is there (as [`title_memory_remapped`] is), with the runtime's
/// lock on its views held.
pub fn title_memory_made_real(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    if crate::lazy::aliased::any() {
        crate::lazy::aliased::land_range(at, at.saturating_add(len));
    }
    open(&guards(), at, at.saturating_add(len));
}
