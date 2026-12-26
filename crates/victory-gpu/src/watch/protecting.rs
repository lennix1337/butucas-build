//! Guarding and opening title memory: `guard`, `protect*`, `cover`,
//! `open*`, `unguard` and the census hooks.
//! Runs on the submit thread and the fault handler; takes the guard book.
//! Guards rule 1: a block is clean only while every view of it is protected.
//! Neighbours: `guard_book`, `block_state`, `bits`.

use super::*;

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
/// Whether the looks of [`guard`] (which blocks of a range are clean or
/// holes: a question, nothing changed) take [`GUARDS`] shared, as with
/// renderer port #6, also without it (`VICTORY_GUARD_LOOK_SHARED=1`; off by
/// default; A/B-able with `VICTORY_AB=<s>,VICTORY_GUARD_LOOK_SHARED`). Alone,
/// every look of a refresh waited for the lock behind each other's, and the
/// title's faults', changes of protections: "looking at what is not clean" was
/// 5-8 ms a frame over the threads (run ab4). The sets are words read
/// atomically and nothing is kept from the look to the change that follows
/// (the lock is let go between them).
pub(super) fn look_shared() -> bool {
    if port_guard() {
        return true;
    }
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_GUARD_LOOK_SHARED") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GUARD_LOOK_SHARED"))
}

#[track_caller]
pub(super) fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    names::asking(start, end);
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `VICTORY_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let known = !*ASK.get_or_init(|| std::env::var_os("VICTORY_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            // (Renderer port #6: shared, a look only.)
            let of = |g: &Guards| g.protected.contains(first) || g.absent.contains(first);
            if look_shared() { of(&guards_timed_shared()) } else { of(&guards_timed()) }
        });
    #[cfg(feature = "diagnostics")]
    WR[7].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    let view = known || is_view(start, end);
    #[cfg(feature = "diagnostics")]
    wr(8, t);
    if !view {
        return None;
    }
    install();
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let unsure: Vec<usize> = {
        let of = |g: &Guards| -> Option<Vec<usize>> {
            if g.clean.range(first..last).count() == last - first && !BESIDE.any(first, last) {
                return None;
            }
            Some(g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect())
        };
        // (Renderer port #6: shared, a look only. A block a fault opens
        // meanwhile was clean, read-only and unwritten when looked at.)
        #[cfg(feature = "diagnostics")]
        let t = std::time::Instant::now();
        let unsure = if look_shared() { of(&guards_timed_shared()) } else { of(&guards_timed()) };
        #[cfg(feature = "diagnostics")]
        wr(9, t);
        match unsure {
            Some(unsure) => unsure,
            None => {
                // Nothing written, mapped or new since the range was last taken.
                #[cfg(feature = "diagnostics")]
                tally(3, 1);
                return Some(Vec::new());
            }
        }
    };
    let mut came: Vec<(usize, bool)> = Vec::new();
    let mut uncommitted_until = first;
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    for block in unsure {
        // One question for the blocks of a region.
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block >= uncommitted_until {
            // The hole may have been given up, and its address be the
            // title's heap's, or code's, now: not ours to guard.
            came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
        }
    }
    #[cfg(feature = "diagnostics")]
    wr(10, t);
    let rest = rest();
    if port_guard() {
        // (Renderer port #6: known for a view from now on.)
        if !VIEWS.all(first, last) {
            (first..last).for_each(|block| VIEWS.set(block));
        }
        #[cfg(feature = "diagnostics")]
        let t = std::time::Instant::now();
        let r = guard_shared(first, last, &came, rest);
        #[cfg(feature = "diagnostics")]
        wr(12, t);
        return Some(r);
    }
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    let mut g = guards_timed();
    #[cfg(feature = "diagnostics")]
    wr(11, t);
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            protect(&g, from, to);
            run = None;
            // Faults of the title's wait for the lock: each block is done on
            // its own, and looked at anew below.
            drop(g);
            g = guards_timed();
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            if let Some((from, to)) = run.take() {
                protect(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            if cover(&g, block, block + 1, None) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    wr(12, t);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written)
}

/// The rest of [`guard`] with renderer port #6: the lock shared, and a
/// block's claim held while its state changes. What a fault opens meanwhile
/// is opened before or after the block's state is looked at and changed,
/// never in between; a block whose claim another holds (a fault, a cover of
/// another range's) is left as it is, written: told so now, and looked at
/// again at the next asking.
pub(super) fn guard_shared(first: usize, last: usize, came: &[(usize, bool)], rest: std::time::Duration) -> Vec<usize> {
    if !came.is_empty() {
        // (Changes no block's protection: the sets of what is where.)
        let mut g = guards_timed();
        for &(block, view) in came {
            if g.absent.remove(block) && !view {
                g.foreign.insert(block);
            }
        }
    }
    PORT6.guards.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let g = guards_timed_shared();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            protect_claimed(&g, from, to);
            run = None;
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            if let Some((from, to)) = run.take() {
                protect_claimed(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            // (No other claim is held here.)
            let mut claims = Claims::wait_for(&[block]);
            if g.protected.contains(block) && !g.clean.contains(block) && cover(&g, block, block + 1, Some(&mut claims)) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect_claimed(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect_claimed(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    written
}

/// [`protect`] of `[from, to)` with the lock shared: of the blocks whose
/// claims can be had now, each run, its other views' blocks only where their
/// claims can be had too.
pub(super) fn protect_claimed(g: &Guards, from: usize, to: usize) {
    let mut claims = Claims::none();
    let mut start = None;
    for block in from..to {
        if claims.try_one(block) {
            start.get_or_insert(block);
        } else if let Some(s) = start.take() {
            protect_run(g, s, block, &mut claims);
        }
    }
    if let Some(s) = start {
        protect_run(g, s, to, &mut claims);
    }
}

pub(super) fn protect_run(g: &Guards, from: usize, to: usize, claims: &mut Claims) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to, Some(claims));
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `VICTORY_GUARD_HOLES=0` looks at the first address only, as before.
pub(super) fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("VICTORY_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `VICTORY_VIEW_GUARD=0` leaves the other views as they are, as before.
pub(super) fn protect(g: &Guards, from: usize, to: usize) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to, None);
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`VICTORY_VIEW_GUARD`).
pub(super) fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_GUARD").is_none_or(|v| v != "0"))
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
///
/// With the lock shared (renderer port #6), `claims` holds the claims of
/// `[from, to)`'s blocks, and gets those of the other views' blocks it can
/// have now; a view whose block's claim cannot be had is not covered.
pub(super) fn cover(g: &Guards, from: usize, to: usize, mut claims: Option<&mut Claims>) -> bool {
    let mut all = true;
    for (page, others) in elsewhere(from * BLOCK, (to - from) * BLOCK) {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.aliased.insert(block);
        let mut covered = true;
        for other in others {
            covered &= protect_alias(g, other / BLOCK, claims.as_deref_mut());
        }
        if !covered {
            all = false;
            g.clean.remove(block);
            crate::dirty::event(block, block + 1);
        }
    }
    all
}

/// The freeze catcher's phase of a change of protections of title memory
/// (`VirtualProtect`, which takes the address space's lock).
pub(super) const PROTECTING: &str = "VirtualProtect (guarding title memory)";

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
pub(super) fn protect_alias(g: &Guards, block: usize, claims: Option<&mut Claims>) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if let Some(claims) = claims
        && !claims.holds(block)
        && !claims.try_one(block)
    {
        // Another changes it now (a fault opens it): not covered.
        return false;
    }
    g.aliased.insert(block);
    if g.protected.contains(block) {
        return true;
    }
    if g.left_alone(block) || crate::lazy::overlaps(block * BLOCK, (block + 1) * BLOCK) {
        // (Or held on the card, no-access: a guard would open it.)
        return false;
    }
    // A view in the runtime's books alone ([`use_soft_views`]): guarded
    // there, with no call to the host, which has a placeholder and would
    // refuse. Nothing writes through it before a fault makes it real, which
    // opens it ([`title_memory_made_real`]).
    if soft_block(block) {
        PROTECTED.set(block);
        g.protected.insert(block);
        names::guarded(block, block + 1);
        SOFT_GUARDS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    if g.rests(block, rest()) {
        return false;
    }
    // Ahead of the protection.
    PROTECTED.set(block);
    // Dekker with `kernel_writing` (`VICTORY_KERNEL_WRITE_SHARED=1`): if a
    // kernel reader registered `[first, last)` in `KERNEL_WRITES` + `KERNEL_ACTIVE`
    // (SeqCst) before observing `PROTECTED`, abort before `VirtualProtect`.
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) != 0 && g.left_alone(block) {
        PROTECTED.clear(block);
        return false;
    }
    // Again, now that the bit is set: a piece noted since the look above is
    // seen here, or who notes it sees the bit (`crate::lazy::aliased::hold`).
    if crate::lazy::overlaps(block * BLOCK, (block + 1) * BLOCK) {
        PROTECTED.clear(block);
        return false;
    }
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let _phase = crate::freeze::enter(PROTECTING);
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(13, 1);
        tally(8, started.elapsed().as_nanos() as u64);
        crate::origin::guard(0, block * BLOCK, BLOCK, started.elapsed().as_nanos() as u64);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        g.protected.insert(block);
        names::guarded(block, block + 1);
        #[cfg(feature = "diagnostics")]
        crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        return true;
    }
    if done {
        // Not for us to guard: as it was.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    false
}

/// [`protect`] for one range, without the other views of its pages.
pub(super) fn protect_here(g: &Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    // `VICTORY_NATIVE_RING=2`: whole blocks of the chunk area that are open now are guarded in the books alone,
    // with no call (the oracle tells their writes at the closes of lists); the rest as always.
    if ring_on()
        && let Some((lo, hi)) = victory_core::ring::area()
    {
        let (a, b) = (lo.div_ceil(BLOCK).max(from), (hi / BLOCK).min(to));
        if a < b {
            let mut run_from = from;
            for block in a..b {
                if g.protected.contains(block) {
                    continue;
                }
                if run_from < block {
                    protect_here(g, run_from, block);
                }
                PROTECTED.set(block);
                RING_SOFT.set(block);
                g.protected.insert(block);
                g.clean.insert(block);
                names::guarded(block, block + 1);
                run_from = block + 1;
            }
            if run_from < to {
                protect_here(g, run_from, to);
            }
            return;
        }
    }
    let set = |from: usize, to: usize| {
        // Not over pieces left on the card (no-access): the protection a
        // call applies is the first page's, over every page.
        if crate::lazy::overlaps(from * BLOCK, to * BLOCK) {
            return false;
        }
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _phase = crate::freeze::enter(PROTECTING);
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(5, (to - from) as u64);
            tally(13, 1);
            tally(8, started.elapsed().as_nanos() as u64);
            crate::origin::guard(0, from * BLOCK, (to - from) * BLOCK, started.elapsed().as_nanos() as u64);
        }
        done
    };
    let note = |g: &Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
        names::guarded(from, to);
    };
    // Ahead of the protection (`PROTECTED`).
    (from..to).for_each(|block| PROTECTED.set(block));
    // Dekker with `kernel_writing` (`VICTORY_KERNEL_WRITE_SHARED=1`): if a
    // kernel reader registered `[first, last)` in `KERNEL_WRITES` + `KERNEL_ACTIVE`
    // (SeqCst) before observing `PROTECTED`, do not flip those blocks to
    // `PAGE_READONLY` underneath the kernel write.
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        let mut any_left = false;
        for block in from..to {
            if g.left_alone(block) {
                PROTECTED.clear(block);
                any_left = true;
            }
        }
        if any_left {
            let mut sub_from = None;
            for block in from..to {
                if !g.left_alone(block) {
                    sub_from.get_or_insert(block);
                } else {
                    PROTECTED.clear(block);
                    if let Some(s) = sub_from.take() {
                        protect_here(g, s, block);
                    }
                }
            }
            if let Some(s) = sub_from {
                protect_here(g, s, to);
            }
            return;
        }
    }
    // Views in the runtime's books alone ([`use_soft_views`]) are guarded
    // there: the host has a placeholder at their addresses, would refuse,
    // and the block would count as not there. Nothing writes through one
    // before a fault makes it real, which opens it
    // ([`title_memory_made_real`]).
    let soft = soft_runs(from * BLOCK, (to - from) * BLOCK);
    let in_books = |block: usize| soft.iter().any(|&(at, n)| at <= block * BLOCK && (block + 1) * BLOCK <= at + n);
    if soft.is_empty() && set(from, to) {
        note(g, from, to);
        return;
    }
    let mut uncommitted_until = from;
    for block in from..to {
        if in_books(block) {
            note(g, block, block + 1);
            SOFT_GUARDS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        // (Not one question a block of a region that is not there.)
        if block >= uncommitted_until && set(block, block + 1) {
            note(g, block, block + 1);
            continue;
        }
        PROTECTED.clear(block);
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block < uncommitted_until {
            g.absent.insert(block);
            if known_holes_all() || (known_holes() && placeholder(block)) {
                g.held.insert(block);
            }
        }
    }
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
pub(super) fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
pub(super) fn open(g: &Guards, start: usize, end: usize) -> usize {
    open_given(g, start, end, None)
}

/// Batched [`open`] for a slice of `(at, len)` ranges under one held `GUARDS`
/// lock: gathers all guarded (and aliased) blocks across `ranges` and calls
/// [`unguard`] once.
pub(super) fn open_ranges(g: &Guards, ranges: &[(usize, usize)]) -> usize {
    let mut blocks: Vec<usize> = Vec::new();
    let mut aliased_blocks: Vec<usize> = Vec::new();
    for &(at, len) in ranges {
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        if first >= last {
            continue;
        }
        blocks.extend(g.protected.range(first..last));
        aliased_blocks.extend(g.aliased.range(first..last));
    }
    blocks.sort_unstable();
    blocks.dedup();
    let here = blocks.len();
    if !aliased_blocks.is_empty() {
        aliased_blocks.sort_unstable();
        aliased_blocks.dedup();
        let one = open_one_view();
        for block in aliased_blocks {
            g.aliased.remove(block);
            let others: Vec<usize> = crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect();
            for other in others {
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    unpublish(other);
                    continue;
                }
                g.aliased.remove(other);
                if g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        blocks.sort_unstable();
        blocks.dedup();
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    if !blocks.is_empty() {
        unguard(g, &blocks);
    }
    here
}

/// [`open`]; `given`: the blocks of the page's views, for a fault opening one
/// block with the lock shared, which holds their claims ([`open_faulted`]).
pub(super) fn open_given(g: &Guards, start: usize, end: usize, given: Option<&[usize]>) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.aliased.remove(block);
            let others: Vec<usize> = match given {
                Some(given) => given.to_vec(),
                None => crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect(),
            };
            for other in others {
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    unpublish(other);
                    continue;
                }
                g.aliased.remove(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// The blocks [`unguard`] gives their write access back to now: set before it
/// looks for pieces left on the card there, cleared when they are open. Who
/// is about to leave a piece there (`crate::lazy::aliased::hold`) notes the
/// piece first and looks here after, so one of the two sees the other: the
/// piece lands before the block opens, or is not left.
static OPENING: Bits = Bits::new();

/// Whether any block of title memory `[from, to)` is being opened ([`OPENING`]).
pub(crate) fn opening(from: usize, to: usize) -> bool {
    OPENING.any(from / BLOCK, to.div_ceil(BLOCK))
}

/// Gives write access back to `blocks`, guarded ones.
pub(super) fn unguard(g: &Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let _phase = crate::freeze::enter(PROTECTING);
    // Blocks whose bytes a flight's shaders wrote stay on the card, behind no access (`crate::lazy::aliased`):
    // they land first, or this would make them readable with the older bytes. None is left there from here
    // to the end ([`OPENING`]): one noted read-only and left between the two would have its pages put back
    // read-only when it landed, with no guard in the books to open them at the title's next write.
    let opening = blocks;
    opening.iter().for_each(|&block| OPENING.set(block));
    if crate::lazy::aliased::any() {
        for &block in blocks {
            crate::lazy::aliased::land_range(block * BLOCK, (block + 1) * BLOCK);
        }
    }
    // (From here: the landings above are timed as landings.)
    let _protecting = names::protecting();
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        unpublish(block);
    }
    // Blocks guarded in the books alone have no call to undo (`VICTORY_NATIVE_RING=2`).
    let soft: Vec<usize> = blocks.iter().copied().filter(|&b| RING_SOFT.any(b, b + 1)).collect();
    for &block in &soft {
        RING_SOFT.clear(block);
        PROTECTED.clear(block);
    }
    let blocks: Vec<usize> = if soft.is_empty() { blocks.to_vec() } else { blocks.iter().copied().filter(|b| !soft.contains(b)).collect() };
    let blocks = &blocks[..];
    // One block, with a call of its own.
    let one = |block: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        {
            tally(13, 1);
            tally(14, 1);
        }
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !matches!(old, PAGE_READONLY | PAGE_READWRITE)
            {
                // Not what we left there: the address is other memory's
                // (code's, say), which keeps its protection.
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::origin::guard(1, block * BLOCK, BLOCK, began.elapsed().as_nanos() as u64);
        PROTECTED.clear(block);
    };
    if open_runs() && blocks.len() > 1 {
        let mut sorted = blocks.to_vec();
        for (from, to) in block_runs(&mut sorted) {
            if to - from > 1 && open_run(from, to) {
                (from..to).for_each(|block| PROTECTED.clear(block));
            } else {
                (from..to).for_each(one);
            }
        }
    } else {
        blocks.iter().copied().for_each(one);
    }
    opening.iter().for_each(|&block| OPENING.clear(block));
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
    }
}

/// Whether the blocks [`unguard`] opens that follow one another are opened
/// with one `VirtualProtect` for the run (`VICTORY_OPEN_RUNS=1`, off by
/// default, read once; A/B-able with `VICTORY_AB=<s>,VICTORY_OPEN_RUNS`).
/// A call costs the address space's lock and a flush of the cores' tables
/// whatever it covers (about 17 us here: 9.4 ms of changing protections a
/// frame over ~550 calls, run lock1-1127-1716), so a run of n blocks is one
/// such cost, not n. It helps where one write covers many blocks (a file
/// read, a copy into title memory, views mapped), which hold the guards'
/// lock alone meanwhile; faults open one block each and gain nothing. A run
/// that spans views, or whose first block is not what we left there, is done
/// block by block as without the switch.
pub(super) fn open_runs() -> bool {
    crate::toggled_off!("VICTORY_OPEN_RUNS")
}

/// `blocks` as runs `[from, to)` of consecutive blocks, each once, in order.
pub(super) fn block_runs(blocks: &mut Vec<usize>) -> Vec<(usize, usize)> {
    blocks.sort_unstable();
    blocks.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &block in blocks.iter() {
        match runs.last_mut() {
            Some(run) if run.1 == block => run.1 += 1,
            _ => runs.push((block, block + 1)),
        }
    }
    runs
}

/// Makes the guarded blocks `[from, to)` writable with one call; whether it
/// did. A call that is refused (the run spans views: nothing changed) or that
/// finds the first block neither read-only nor writable (the run is put back
/// as that block was) leaves the blocks to be done one by one.
pub(super) fn open_run(from: usize, to: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(13, 1);
        tally(14, (to - from) as u64);
    }
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    // SAFETY: blocks we made read-only; only their protection changes.
    let done = unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READWRITE, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    crate::origin::guard(1, from * BLOCK, (to - from) * BLOCK, began.elapsed().as_nanos() as u64);
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // SAFETY: as above; the protection the first block had.
        unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
        return false;
    }
    done
}

/// Whether a guard of ours protects `block` ([`crate::announce`] then leaves it to the guard).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn census_guarded(block: usize) -> bool {
    PROTECTED.any(block, block + 1)
}

/// Runs `arm` with the guards held alone and no kernel write able to begin, giving it the test of a block that
/// neither has a hand in (the writer census, [`crate::announce`]).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn census_arming(arm: impl FnOnce(&dyn Fn(usize) -> bool)) {
    let g = guards();
    let writes = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    arm(&|block| {
        !PROTECTED.any(block, block + 1)
            && !g.held.contains(block)
            && !writes.iter().any(|&(first, last)| (first..last).contains(&block))
            && !g.changing.iter().any(|&(first, last)| (first..last).contains(&block))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_runs_sorts_dedups_and_merges_consecutive_blocks() {
        let mut empty = Vec::new();
        assert_eq!(block_runs(&mut empty), Vec::new());

        let mut single = vec![42];
        assert_eq!(block_runs(&mut single), vec![(42, 43)]);

        let mut mixed = vec![10, 3, 2, 10, 4, 11, 20, 2, 12];
        assert_eq!(block_runs(&mut mixed), vec![(2, 5), (10, 13), (20, 21)]);
        assert_eq!(mixed, vec![2, 3, 4, 10, 11, 12, 20]);
    }
}
