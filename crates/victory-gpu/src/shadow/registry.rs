//! The registry of copies by address: `BUFFERS`, `remember`, `register`,
//! `unregister`, the cover answers and the find tallies.
//! Written when the title makes or frees a buffer (list threads), read on every
//! preparation; the map is sharded. Neighbours: `lookup`, `loose`, `shadow_keep`.

use super::*;

pub(super) struct Entry {
    pub(super) end: u64,
    pub(super) shadow: Option<Arc<Shadow>>,
}

/// Title buffers by (start address, resource), with their copy once made.
///
/// Read by every view a draw names, on all recording threads at once, and
/// written when a buffer comes, goes or gets its copy: readers share it.
pub(super) static BUFFERS: crate::sharded::RwLock<BTreeMap<(u64, usize), Entry>> = crate::sharded::RwLock::new(BTreeMap::new());

pub(super) fn buffers() -> crate::sharded::WriteGuard<'static, BTreeMap<(u64, usize), Entry>> {
    let map = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    // What threads remember of it ([`FOUND`]) is of before.
    BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
    map
}

/// How often [`BUFFERS`] was taken to be changed.
pub(super) static BUFFERS_CHANGED: AtomicU64 = AtomicU64::new(1);

/// How often a window outside buffers ([`LOOSE`]) that may have been found
/// before was let go or replaced.
pub(super) static LOOSE_CHANGED: AtomicU64 = AtomicU64::new(0);

/// A count that moves when a host copy a descriptor slot may have found
/// before (of a buffer or of a window) was made, let go, replaced or taken
/// in place: what a range found from `find` before is good for while it
/// stands (`VICTORY_HEAP_INCREMENTAL`). A copy let go for good by the title's
/// release of its buffer with `VICTORY_FOUND_KEEP` is told by
/// [`Shadow::is_dead`] instead.
pub(crate) fn copies_mark() -> u64 {
    BUFFERS_CHANGED.load(Ordering::SeqCst).wrapping_add(LOOSE_CHANGED.load(Ordering::SeqCst))
}

/// Answers a thread remembers.
pub(super) const FOUND_MOST: usize = 1024;

/// `VICTORY_FOUND_BIG=1` (off by default, live with `VICTORY_AB`): the table
/// of the answers a thread remembers ([`FOUND`], [`LOOSE_FOUND`]) has 8,192
/// places, not 1,024. It is direct-mapped by a hash of the ask, and a list
/// thread asks about some 2,000 distinct (address, length) ranges a frame (a
/// view each, of the 12,000 a frame the six threads make), so with 1,024 places
/// many asks push each other out and walk the buffer map again, a dozen nodes
/// under its lock (the lines of the map's walk are 3 % of the list threads'
/// samples, us1-1203-1203-0229). What an answer is good for is the same
/// (`BUFFERS_CHANGED`, the copy's `dead` flag); only more of them are kept.
/// The cost: a thread's table is 256 KiB where it is touched, not 32 KiB.
pub(super) fn found_bits() -> u32 {
    if crate::toggled_off!("VICTORY_FOUND_BIG") { 13 } else { 10 }
}

/// How the asks of [`lookup`] were answered since the last frame line:
/// remembered by the thread, remembered window outside buffers, the buffer
/// map walked. Summed per thread and put in the shared counts now and then, so
/// that counting is not a shared write for each ask.
pub(super) static FIND_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

thread_local! {
    pub(super) static FIND_TALLY: std::cell::Cell<[u32; 5]> = const { std::cell::Cell::new([0; 5]) };
}

pub(super) fn find_tally(kind: usize) {
    FIND_TALLY.with(|t| {
        let mut n = t.get();
        n[kind] += 1;
        if n[0] + n[1] + n[2] + n[3] >= 1024 {
            for (i, c) in n.iter().enumerate() {
                FIND_STATS[i].fetch_add(u64::from(*c), Ordering::Relaxed);
            }
            n = [0; 5];
        }
        t.set(n);
    });
}

/// With the frame line: how the asks for a title buffer's copy were answered,
/// per frame over `frames` (the table of remembered answers: `VICTORY_FOUND_BIG`).
pub(crate) fn find_line(frames: f64) {
    let [remembered, loose, walked, skipped, outside] = [0, 1, 2, 3, 4].map(|i| FIND_STATS[i].swap(0, Ordering::Relaxed));
    if remembered + loose + walked + skipped == 0 {
        return;
    }
    tracing::info!(
        "asks for a buffer's host copy per frame (VICTORY_FOUND_BIG={}): {:.0} answered from the thread's table, {:.0} from its table of windows, {:.0} by walking the buffer map ({:.0} of those found no buffer), {:.0} left the walk out (VICTORY_LOOSE_SKIP_WALK={})",
        u8::from(found_bits() == 13),
        remembered as f64 / frames,
        loose as f64 / frames,
        walked as f64 / frames,
        outside as f64 / frames,
        skipped as f64 / frames,
        u8::from(loose_skip_walk())
    );
}

/// An ask (address, bytes), the count of changes it was answered at, and the
/// answer.
pub(super) type Found = (u64, u64, u64, std::sync::Weak<Shadow>);

thread_local! {
    /// The last answers of [`lookup`] out of [`BUFFERS`], by a hash of the
    /// ask: the same buffers are asked about draw after draw, from five
    /// threads, each time through the map's lock and a dozen of its nodes
    /// (7 % of the recording threads' time, profile waits-1).
    pub(super) static FOUND: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether [`FOUND`] is kept (`VICTORY_QUICK_FIND=0`: not).
pub(super) fn quick_find() -> bool {
    crate::toggled!("VICTORY_QUICK_FIND")
}

pub(super) fn found_at(address: u64, len: u64) -> usize {
    let h = (address ^ len.rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> (64 - found_bits())) as usize
}

/// The places a table of answers is made with (it is not made smaller again
/// when the switch goes off: the places in use are the first 1,024 then, which
/// the hash of the smaller table reaches too).
pub(super) fn found_most() -> usize {
    if found_bits() == 13 { FOUND_MOST * 8 } else { FOUND_MOST }
}

/// What this thread remembers of an ask, if nothing changed since.
pub(super) fn found(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let changed = BUFFERS_CHANGED.load(Ordering::SeqCst);
    let shadow = FOUND.with(|f| {
        let f = f.borrow();
        let (a, n, at, shadow) = f.get(found_at(address, len))?;
        ((*a, *n, *at) == (address, len, changed)).then(|| shadow.upgrade()).flatten()
    })?;
    // Whoever takes the map to let a copy go that nobody holds finds it held
    // now, or had counted before: then it is not handed out.
    std::sync::atomic::fence(Ordering::SeqCst);
    if shadow.dead.load(Ordering::Acquire) {
        return None;
    }
    (BUFFERS_CHANGED.load(Ordering::SeqCst) == changed).then_some(shadow)
}

/// Whether what threads remember of the buffer map ([`FOUND`]) is dropped
/// only when a buffer is registered over another, or a copy is released or
/// let go, and not at every registration and every copy made (the answer
/// of a released buffer is told by `Shadow::dead`): `VICTORY_FOUND_KEEP`,
/// off; ported from maren-halv/VIctory-Fast 7c90c19.
pub(super) fn found_keep() -> bool {
    crate::toggled_off!("VICTORY_FOUND_KEEP")
}

/// The map to change without the threads' answers dropped ([`found_keep`]).
pub(super) fn buffers_mut() -> crate::sharded::WriteGuard<'static, BTreeMap<(u64, usize), Entry>> {
    BUFFERS.write().unwrap_or_else(|e| e.into_inner())
}

/// Remembers an answer given while `changed` was the count.
pub(super) fn remember(address: u64, len: u64, changed: u64, shadow: &Arc<Shadow>) {
    FOUND.with(|f| {
        let mut f = f.borrow_mut();
        if f.len() < found_most() {
            f.resize_with(found_most(), || (0, 0, 0, std::sync::Weak::new()));
        }
        f[found_at(address, len)] = (address, len, changed, Arc::downgrade(shadow));
    });
}

pub(super) fn buffers_read() -> crate::sharded::ReadGuard<'static, BTreeMap<(u64, usize), Entry>> {
    BUFFERS.read().unwrap_or_else(|e| e.into_inner())
}

/// The longest title buffer ever registered, to bound how far below an
/// address a buffer that holds it can start ([`title_cover`]).
pub(super) static MOST_BUFFER: AtomicU64 = AtomicU64::new(0);

/// What shaders can have written of a title buffer through host buffers,
/// for a barrier that names it (`VICTORY_BARRIER_PRECISE`).
pub(crate) enum Cover {
    /// Its copy is the only host buffer shaders see of that memory.
    Copy(Arc<Shadow>),
    /// No copy of it was made and no other host buffer lies over the
    /// memory: nothing could have written it.
    Untouched,
    /// Another buffer or window overlaps it, it is in place (heaps over title
    /// memory may alias), it is not registered, or the search was too long:
    /// the caller keeps the barrier on every resource.
    Unknown,
}

/// The most buffers [`title_cover`] looks at.
pub(super) const COVER_SCAN: usize = 1024;

/// How [`Cover`] answers for title buffer `resource` at `start`, `len` bytes
/// long. Taken one lock at a time (the buffers', then the windows').
pub(crate) fn title_cover(resource: usize, start: u64, len: u64) -> Cover {
    let Some(end) = start.checked_add(len).filter(|_| len > 0) else {
        return Cover::Unknown;
    };
    let own = {
        let map = buffers_read();
        let Some(own) = map.get(&(start, resource)) else {
            return Cover::Unknown;
        };
        if own.end != end {
            return Cover::Unknown;
        }
        // Any other buffer that overlaps: a shader may have named that one.
        // A buffer starts at most `MOST_BUFFER` below what it overlaps.
        let reach = start.saturating_sub(MOST_BUFFER.load(Ordering::Relaxed));
        let mut seen = 0;
        for (key, e) in map.range((reach, 0)..(end, 0)) {
            if *key != (start, resource) && e.end > start {
                return Cover::Unknown;
            }
            seen += 1;
            if seen > COVER_SCAN {
                return Cover::Unknown;
            }
        }
        own.shadow.clone()
    };
    // Windows are outside buffers, but one asked for across a buffer's edge
    // overlaps it. Their lengths have no bound: the nearest 64 below the
    // end are looked at.
    let overlapped = {
        let loose = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        loose.range(..(end, 0)).rev().take(64).any(|(&(at, bytes), _)| at.saturating_add(bytes) > start)
    };
    match own {
        _ if overlapped => Cover::Unknown,
        Some(shadow) if shadow.in_place() => Cover::Unknown,
        Some(shadow) => Cover::Copy(shadow),
        None => Cover::Untouched,
    }
}

/// Keeps a buffer of pieces alive until the list is reset (once a list).
pub(super) fn hold_pieces(list: &HostList, copy: &Arc<Shadow>) {
    if list.first_use(Arc::as_ptr(copy) as usize) {
        list.keep(&copy.buffer);
    }
}

/// A buffer of pieces appeared or went: what threads and descriptor passes remember of the tables is dropped.
pub(crate) fn pieces_changed() {
    BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
    LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
}

/// `VICTORY_SHADOW_DROP_UNLOCKED=1` (off, fixed for the run): release a
/// removed/replaced map owner after unlocking BUFFERS. Lists and slots keep
/// their own owners; no deferred retirement, mapping or fence changes.
pub(super) fn shadow_drop_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADOW_DROP_UNLOCKED").is_some_and(|v| v == "1"))
}

pub(super) fn finish_buffer_change<G, T>(guard: G, removed: Option<T>, unlocked: bool) {
    if unlocked {
        drop(guard);
        drop(removed);
    } else {
        drop(removed);
        drop(guard);
    }
}

/// A title buffer exists at `start` (`len` bytes).
pub(crate) fn register(resource: usize, start: u64, len: u64) {
    MOST_BUFFER.fetch_max(len, Ordering::Relaxed);
    let unlocked = shadow_drop_unlocked();
    if found_keep() {
        let end = start + len;
        let mut map = buffers_mut();
        // A buffer over another (or under one) may become the innermost
        // that a thread's remembered answer should name.
        let overlaps = map.range(..=(start, usize::MAX)).rev().take(64).any(|(_, e)| e.end > start)
            || map.range((start, 0)..(end, 0)).next().is_some();
        let mut old = map.insert((start, resource), Entry { end, shadow: None });
        if !unlocked {
            drop(old.take());
        }
        registered(start, end);
        if overlaps {
            BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
        }
        finish_buffer_change(map, old, unlocked);
        return;
    }
    let mut map = buffers();
    let old = map.insert(
        (start, resource),
        Entry {
            end: start + len,
            shadow: None,
        },
    );
    finish_buffer_change(map, old, unlocked);
}

/// The title released it; lists that still hold its copy keep it alive.
pub(crate) fn unregister(resource: usize, start: u64) {
    let unlocked = shadow_drop_unlocked();
    if found_keep() {
        let mut map = buffers_mut();
        let old = map.remove(&(start, resource));
        if let Some(shadow) = old.as_ref().and_then(|entry| entry.shadow.as_ref()) {
            // A cached Weak may still upgrade while the removed owner lives.
            shadow.dead.store(true, Ordering::Release);
        }
        finish_buffer_change(map, old, unlocked);
        return;
    }
    let mut map = buffers();
    let old = map.remove(&(start, resource));
    finish_buffer_change(map, old, unlocked);
}

#[cfg(test)]
mod buffer_drop_tests {
    use super::finish_buffer_change;

    struct CheckDrop<'a> {
        lock: &'a crate::sharded::RwLock<u32>,
        unlocked: bool,
        dropped: &'a std::cell::Cell<bool>,
    }

    impl Drop for CheckDrop<'_> {
        fn drop(&mut self) {
            let read = self.lock.try_read();
            assert_eq!(read.is_ok(), self.unlocked);
            if let Ok(value) = read {
                assert_eq!(*value, 2);
            }
            self.dropped.set(true);
        }
    }

    #[test]
    fn removed_owner_drops_on_selected_side_of_the_real_sharded_lock() {
        for unlocked in [false, true] {
            let lock = crate::sharded::RwLock::new(1);
            let dropped = std::cell::Cell::new(false);
            let mut guard = lock.write().unwrap();
            *guard = 2;
            finish_buffer_change(guard, Some(CheckDrop { lock: &lock, unlocked, dropped: &dropped }), unlocked);
            assert!(dropped.get());
            assert_eq!(*lock.read().unwrap(), 2);
        }
    }
}
