//! The title's writes reported to the watch: `writing`, `kernel_writing`,
//! `title_memory_written`, `views_mapped`, `title_memory_splitting` and the
//! page-write counters.
//! Called on the title's threads (and from the kernel-write hooks); each call
//! notes the write for the next submission (rule 1). Neighbours: `journal`,
//! `writers`, `guard_book`.

use super::*;

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    victory_core::finals::end(at, len);
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::told("runtime write notice", at, len);
    writing_as(writers::Writer::Notice, at, len);
    // DirectStorage also uses this notice after writing through its own view.
    // A pass made before that completion must not leave the old bytes out.
    crate::fresh::own(&[(at, at.saturating_add(len))], 0);
}

/// [`writing`], told as `who` for the ledger of writers ([`writers`]).
pub(super) fn writing_as(who: writers::Writer, at: usize, len: usize) {
    // The length is the title's (`fread`'s size times count, saturated).
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let g = guards_timed();
        let opened = open(&g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    carry_told(at, len);
    // A placed texture there changes with no descriptor written.
    writers::told(who, at, len);
    crate::descriptor::host::remapped(at, len);
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]).
pub struct KernelWrite(usize, usize);

/// Whether `kernel_writing` uses a shared `GUARDS.read()` lock when no block
/// in `[first, last)` is currently guarded (`VICTORY_KERNEL_WRITE_SHARED=1`,
/// off by default; live with `VICTORY_AB`).
///
/// Why: `dstorage`'s 16 streaming workers call `kernel_writing` on every read;
/// taking exclusive `GUARDS.write()` unconditionally serialized them behind
/// `guard_shared`'s `VirtualProtect` calls and accumulated 5.5 s/60 s in
/// "waiting for the guards' lock" (`pgo-rcbv5-1204-1200`). Dekker with
/// `KERNEL_ACTIVE` (SeqCst) and `PROTECTED` (SeqCst) keeps `protect_here` /
/// `protect_alias` from arming `PAGE_READONLY` under an active kernel write,
/// and `unguard` only clears `PROTECTED` after `VirtualProtect(PAGE_READWRITE)`.
pub(super) fn kernel_write_shared() -> bool {
    crate::toggled_off!("VICTORY_KERNEL_WRITE_SHARED")
}

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    victory_core::finals::end(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    if len != 0 {
        {
            let mut kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            kw.push((first, last));
        }
        KERNEL_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    // After the write is listed: nothing arms these blocks from here to its end.
    // What shaders wrote and was left on the card through views lands first:
    // the kernel's write does not fault into the handler (`crate::lazy::aliased`).
    if len != 0 && crate::lazy::aliased::any() {
        crate::lazy::aliased::land_range(at, at.saturating_add(len));
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::told("kernel write", at, len);
    let fast_done = kernel_write_shared()
        && port_guard()
        && !PROTECTED.any(first, last)
        && {
            let g = guards_timed_shared();
            if len != 0 {
                let absent: Vec<usize> = g.absent.range(first..last).collect();
                for block in absent {
                    g.absent.remove(block);
                    if g.held.remove(block) {
                        unpublish(block);
                    }
                }
            }
            !PROTECTED.any(first, last)
        };
    if !fast_done {
        // Exclusive `GUARDS` lock guarantees any concurrent `open_faulted`
        // (under `GUARDS.read()`) has finished `VirtualProtect(PAGE_READWRITE)`
        // before `kernel_writing` returns to the caller.
        let g = guards_timed();
        open(&g, at, at.saturating_add(len));
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    unpublish(block);
                }
            }
        }
    }
    carry_told(at, len);
    writers::told(writers::Writer::Kernel, at, len);
    crate::descriptor::host::remapped(at, len);
    // (The blocks it opens are events of their own; this is for the ones it
    // finds open, resting or not guarded: the kernel writes all of it.)
    crate::dirty::event(first, if len == 0 { first } else { last });
    KernelWrite(first, if len == 0 { first } else { last })
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        if self.0 == self.1 {
            return;
        }
        {
            let mut kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = kw.iter().position(|&r| r == (self.0, self.1)) {
                kw.swap_remove(i);
            }
            KERNEL_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
        // The end of the kernel's write: its bytes are all in now.
        crate::dirty::event(self.0, self.1);
        crate::heapfeed::layer_wrote(self.0 * BLOCK, self.1.saturating_sub(self.0).saturating_mul(BLOCK));
        crate::fresh::own(&[(self.0 * BLOCK, self.1.saturating_mul(BLOCK))], 0);
    }
}

/// What `VICTORY_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Upstream's c75fdba does the same for its trackers (its `Writing` marks
/// the pages once more when dropped; page destinations are reported at
/// each address showing them). Here it is counted always and acted on as
/// [`page_writes`] says. Called without the runtime's page-table lock;
/// takes the guards' lock when a guarded block may lie under it, then, alone,
/// the lock of the ranges kept for the texture pass.
///
/// Whether [`title_memory_written`] checks [`PROTECTED`] before taking the
/// exclusive guards lock (`VICTORY_WRITTEN_SKIP_UNGUARDED=1`, off by default,
/// read once).
///
/// Why: `title_memory_written` runs on every DirectStorage page-backed
/// completion (`xmem::pages_written`); taking `GUARDS.write()` unconditionally
/// serialized 16 `dstorage` workers and list threads behind `waiting for the
/// guards' lock`. `PROTECTED` (`SeqCst` bits) is set before a block becomes
/// read-only, so `!PROTECTED.any(first, last)` with `light()` leaves zero
/// guarded blocks to open (same contract as `writing_as`).
pub(super) fn written_skip_unguarded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITTEN_SKIP_UNGUARDED").is_some_and(|v| v == "1"))
}

pub(super) fn written_needs_guards(skip_unguarded: bool, light_mode: bool, protected_any: bool) -> bool {
    !skip_unguarded || !light_mode || protected_any
}

pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::told(if pages { "streamed into pages" } else { "read finished" }, at, len);
    let mode = page_writes();
    let end = at.saturating_add(len);
    crate::heapfeed::layer_wrote(at, len);
    // Completion precedes the title's notification, even when the texture
    // notice is disabled. Take no guards' or page-table lock under this one.
    crate::fresh::own(&[(at, end)], 0);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            // Not acted on, but a writer all the same.
            carry_told(at, len);
            writers::told(writers::Writer::Plain, at, len);
            return;
        }
    }
    let (first, last) = (at / BLOCK, end.div_ceil(BLOCK));
    if written_needs_guards(written_skip_unguarded(), light(), PROTECTED.any(first, last)) {
        let g = guards_timed();
        let guarded = g.protected.range(first..last).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&g, at, end);
        }
    }
    carry_told(at, len);
    // A placed texture there changed with no descriptor written.
    writers::told(if pages { writers::Writer::Pages } else { writers::Writer::Plain }, at, len);
    crate::descriptor::host::page_written(at, len);
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
#[allow(dead_code)]
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    views_mapped_batch(&[(0, len, section, offset)]);
}

/// Batched [`views_mapped`]: looks up all affected views once and acquires
/// `GUARDS` and `fresh::OWN` at most once for the whole batch.
pub(crate) fn views_mapped_batch(entries: &[(usize, usize, usize, u64)]) {
    if entries.is_empty() || (!view_guard() && !crate::dirty::armed() && !crate::fresh::armed()) {
        return;
    }
    let ranges = crate::inplace::views_of_sections(entries);
    if ranges.is_empty() {
        return;
    }
    // A view of pages whose bytes stayed on the card is readable from now on: they land first.
    if crate::lazy::aliased::any() {
        for &(at, n) in &ranges {
            crate::lazy::aliased::land_range(at, at.saturating_add(n));
        }
    }
    // (Before anything is looked at: a copy that certified the span since is
    // told by this, and by the opening below if a block of it is guarded.)
    for &(at, n) in &ranges {
        crate::dirty::event_span(at, n);
    }
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    if view_guard() && ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        let g = guards();
        let blocks: Vec<usize> =
            ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
        #[cfg(feature = "diagnostics")]
        ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
        if !blocks.is_empty() {
            unguard(&g, &blocks);
        }
    }
    if crate::fresh::armed() {
        let changed: Vec<(usize, usize)> = ranges.iter().map(|&(at, n)| (at, at.saturating_add(n))).collect();
        crate::fresh::own(&changed, 0);
    }
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    if crate::lazy::aliased::any() {
        crate::lazy::aliased::land_range(at, at.saturating_add(len));
    }
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    let mut g = guards();
    crate::dirty::event_span(at, len);
    for &other in &others {
        crate::dirty::event_span(other, BLOCK);
    }
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        unpublish(other / BLOCK);
    }
    open(&g, at, at.saturating_add(len));
    for other in others {
        open(&g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}
