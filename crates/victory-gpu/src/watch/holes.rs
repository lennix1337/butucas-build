//! Holes in the title's address space: `publish`, placeholders, and what the
//! title commits (`title_memory_allocated`) and the look at holes.
//! Called from the title's allocation hooks and the submit thread.
//! Neighbours: `block_state`, `mapping`, `guard_book`.

use super::*;

/// An asking made blocks of `pages` clean and noted them in the journal.
pub(super) fn publish(pages: impl IntoIterator<Item = usize>) {
    if port_guard() {
        // A block's claim while its bit is set: a fault opening it meanwhile
        // clears the bit after this sets it, never before.
        let g = guards_shared();
        for page in pages {
            let _claim = Claims::wait_for(&[page]);
            if g.clean.contains(page) || g.held.contains(page) {
                PUBLISHED.set(page);
                if BESIDE.any(page, page + 1) {
                    unpublish(page);
                }
            }
        }
        return;
    }
    let g = guards();
    for page in pages {
        if g.clean.contains(page) || g.held.contains(page) {
            PUBLISHED.set(page);
            // (Put there since: whoever did clears the bit after this is
            // set, or its own bit is found here.)
            if BESIDE.any(page, page + 1) {
                unpublish(page);
            }
        }
    }
}

/// Whether placeholders are known for what they are (`VICTORY_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
pub(super) fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

/// Whether all uncommitted (`MEM_RESERVE | MEM_FREE`) blocks—not only
/// `MEM_RESERVE_PLACEHOLDER` reservations—are tracked in `g.held` once found
/// absent (`VICTORY_KNOWN_HOLES_ALL=1`, off by default). Safe because
/// `XMemVirtualAlloc`, `title_virtual_alloc`, `capacities`, and remaps notify
/// `title_memory_allocated` / `title_memory_remapped`, and `look_at_holes`
/// still audits `g.held` every frame.
pub(super) fn known_holes_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KNOWN_HOLES_ALL").is_some_and(|v| v == "1") && known_holes())
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
pub(super) fn placeholder(block: usize) -> bool {
    placeholder_at(block * BLOCK)
}

/// Query the address itself; an observation, not a mapping-stability proof.
pub(crate) fn placeholder_at(at: usize) -> bool {
    /// `MEMORY_REGION_INFORMATION` (ntddk).
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    let mut region = Region::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            at as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

/// Whether [`title_memory_allocated`] and [`look_at_holes`] inspect `g.held`
/// under a shared `GUARDS.read()` lock first (`VICTORY_HOLES_SHARED=1`, off by
/// default, read once) instead of taking exclusive `GUARDS.write()` every frame
/// or allocation.
pub(super) fn holes_shared() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HOLES_SHARED").is_some_and(|v| v == "1"))
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    crate::heapfeed::memory_changed(at, len);
    crate::lazy::unread::committed_by_call(at, len);
    if len == 0 || !known_holes() {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    if holes_shared() && !guards_shared().held.0.any(first, last) {
        crate::dirty::event_span(at, len);
        return;
    }
    let g = guards();
    let blocks: Vec<usize> = g.held.range(first..last).collect();
    for block in blocks {
        g.held.remove(block);
        unpublish(block);
    }
    drop(g);
    crate::dirty::event_span(at, len);
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let sample = |g: &Guards| -> Vec<usize> {
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let blocks = if holes_shared() { sample(&guards_shared()) } else { sample(&guards()) };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let g = guards();
            if g.held.remove(block) {
                unpublish(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    // Info: the guard is forgotten here and the block told
                    // as written, so nothing is lost; the line only names a
                    // title that fills a placeholder without the runtime.
                    tracing::info!(
                        address = format_args!("{:#x}", block * BLOCK),
                        id = "E-GPU-WATCH-PLACEHOLDER-TITLE-S-FILLED",
                        "a placeholder of the title's was filled with nobody telling (VICTORY_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}
