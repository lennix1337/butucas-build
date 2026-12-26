//! Finding the copy of an address: `find`, `lookup`, `by_address`, the grid
//! of windows and tails, `in_place_let_go` and the span lists.
//! Called from the list threads (first use) and the submit thread. Guards
//! rule 3: one copy per range. Neighbours: `registry`, `loose`, `card_room`.

use super::*;

/// The title buffer holding `address`, as (start, length), without making
/// its copy (diagnostics: which buffer a dropped program's root view names).
#[cfg(feature = "diagnostics")]
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    buffers()
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end > address)
        .map(|(k, e)| (k.0, e.end - k.0))
}

/// Title memory `[at, at + len)` is about to show something else or be
/// given up: what is in place there (`crate::inplace`) is taken out of the
/// tables, so that the next ask makes a copy or opens the memory anew, and
/// goes when no list and no slot holds it any more. Returns how many.
pub(crate) fn in_place_let_go(at: u64, len: u64) -> u64 {
    let end = at.saturating_add(len);
    let mut gone: Vec<Arc<Shadow>> = Vec::new();
    {
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<(u64, u64)> = map
            .range((at.saturating_sub(WINDOW), 0)..(end, 0))
            .filter(|(key, shadow)| shadow.place.is_some() && key.0 + key.1 > at)
            .map(|(key, _)| *key)
            .collect();
        gone.extend(keys.into_iter().filter_map(|key| map.remove(&key)));
    }
    {
        // As `lookup` finds a buffer: among the 256 that start below.
        let mut map = buffers();
        for (_, entry) in map.range_mut(..(end, 0)).rev().take(256) {
            if entry.end > at && entry.shadow.as_ref().is_some_and(|s| s.place.is_some()) {
                gone.extend(entry.shadow.take());
            }
        }
    }
    let n = gone.len() as u64;
    if n > 0 {
        LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
    }
    for shadow in gone {
        shadow.dead.store(true, Ordering::Release);
        crate::host::retire(shadow);
    }
    n
}

/// Whether a copy placed over title memory (`crate::inplace`,
/// `crate::port`) holds any of `[at, end)`: shaders read that memory
/// itself, with no fault to catch, as [`in_place_let_go`] finds them.
pub(crate) fn placed_over(at: u64, end: u64) -> bool {
    let loose = LOOSE.read().unwrap_or_else(|e| e.into_inner());
    if loose.range((at.saturating_sub(WINDOW), 0)..(end, 0)).any(|(key, shadow)| shadow.place.is_some() && key.0 + key.1 > at) {
        return true;
    }
    drop(loose);
    let map = buffers_read();
    map.range(..(end, 0))
        .rev()
        .take(256)
        .any(|(_, entry)| entry.end > at && entry.shadow.as_ref().is_some_and(|s| s.place.is_some()))
}

/// For the in-place census (`crate::inplace`): the title buffers (start,
/// bytes, false) and the windows outside buffers that have a copy (start,
/// bytes, true).
pub(crate) fn spans() -> Vec<(u64, u64, bool)> {
    let mut spans: Vec<(u64, u64, bool)> = buffers_read().iter().map(|(key, entry)| (key.0, entry.end - key.0, false)).collect();
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    spans.extend(loose.keys().map(|&(start, len)| (start, len, true)));
    spans
}

/// The smallest title buffer with a copy, or window outside buffers, that holds `at`: its first byte, length and
/// whether it is a window (`crate::watch::names`, from a thread that writes the flight record out: what it cannot
/// read without waiting it leaves out).
pub(crate) fn title_around(at: u64) -> Option<(u64, u64, bool)> {
    // (A buffer that holds it may begin many buffers before it: so many are looked at, no more.)
    const MOST: usize = 4096;
    let mut best: Option<(u64, u64, bool)> = None;
    let mut see = |start: u64, len: u64, window: bool| {
        if start <= at && at - start < len && best.is_none_or(|b| len < b.1) {
            best = Some((start, len, window));
        }
    };
    if let Ok(map) = BUFFERS.try_read() {
        for (key, entry) in map.range(..=(at, usize::MAX)).rev().take(MOST) {
            see(key.0, entry.end - key.0, false);
        }
    }
    if let Ok(loose) = LOOSE.try_read() {
        for &(start, len) in loose.range(..=(at, u64::MAX)).rev().take(MOST).map(|(key, _)| key) {
            see(start, len, true);
        }
    }
    best
}

/// The copy of the innermost title buffer holding `[address, address +
/// len)`, made on first use. A `len` of 0 or 1 is an ask without a length
/// (a root view: the caller reads on to the copy's end).
pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    lookup(address, len, false)
}

/// As [`find`], for an ask that is done with the copy when its list has
/// run (a draw's vertex and index buffers, indirect arguments): outside
/// buffer objects it takes a window that is there already and holds the
/// range ([`holder`]), and makes one of its own only if none does.
///
/// [`find`] names a window by the ask alone, which a descriptor slot needs
/// (the slot shows the window its view found when it was made, and the
/// pass that brings it up to date must find the same one). A draw needs no
/// such thing: it binds the copy it found and brings that copy up to date.
/// Named by the ask alone, every draw's range was a window of its own
/// wherever the windows are cut finer than 4 MiB: draws that bind
/// different ranges of the same memory then each copied their range, and
/// windows nothing asked for again for ten seconds were let go and made
/// (and copied) anew. Run 71, on a 256 KiB grid: 350 MB copied per frame
/// against 120 MB, 7,087 write-watch askings against 2,600, and 5,263
/// windows (4.5 GB) let go in two minutes against 393 in a whole run.
pub(crate) fn find_any(address: u64, len: u64) -> Option<Arc<Shadow>> {
    // With whole windows (the default) there is one window to a cell and
    // nothing to choose: exactly `find`.
    if !fine() {
        return find(address, len);
    }
    lookup(address, len, true)
}

/// The copy [`find`] gives for a range inside a title buffer, if it was made.
pub(crate) fn peek(address: u64, len: u64) -> Option<Arc<Shadow>> {
    if crate::pieces::holds(address, len) {
        return crate::pieces::answer(address);
    }
    let end = address.checked_add(len.max(1))?;
    buffers_read().range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end).and_then(|(_, e)| e.shadow.clone())
}

/// `VICTORY_LOOSE_SKIP_WALK=1` (off by default; live with `VICTORY_AB`; needs
/// `VICTORY_FOUND_KEEP`, the only path that counts registered buffers in
/// [`REGISTERED`]): an ask whose 1 MiB cells never held a registered buffer
/// ([`loose_mark`], its `unreg`) is answered by [`loose`] without the walk of
/// the buffer map, which could only find nothing: a buffer holding the ask
/// overlaps its first cell and so would have counted there. The walk looked at
/// up to 64 nodes (cold memory) under the map's read lock; model: lines
/// 8085-8098 of the 3/12 profile, 3.6 % of the list threads' samples for the
/// 17,000 to 23,000 walks a frame (find line, cpu1/ch1), a part of them asks
/// outside every buffer. Counted in the "asks for a buffer's host copy" line.
pub(super) fn loose_skip_walk() -> bool {
    crate::toggled_off!("VICTORY_LOOSE_SKIP_WALK")
}

pub(super) fn lookup(address: u64, len: u64, any: bool) -> Option<Arc<Shadow>> {
    // A piece's address (`crate::pieces`) is its buffer's, before any table or remembered answer.
    if crate::pieces::holds(address, len) {
        return crate::pieces::answer(address);
    }
    let quick = quick_find();
    if quick && let Some(shadow) = found(address, len) {
        find_tally(0);
        return Some(shadow);
    }
    let end = address.checked_add(len.max(1))?;
    // Memory outside buffer objects, answered before: no walk of the buffer
    // map (`VICTORY_BUFFER_COPY_FAST`).
    // (The mark is read before the walk: a buffer made after it leaves the answer old.)
    let mark = if loose_fast() { loose_mark(address, end) } else { None };
    if let Some((mark_val, unreg)) = mark
        && let Some(shadow) = loose_remembered(address, end, len <= 1, any, mark_val, unreg)
    {
        find_tally(1);
        return Some(shadow);
    }
    if let Some((_, true)) = mark
        && loose_skip_walk()
        && found_keep()
    {
        find_tally(3);
        return loose(address, end, len <= 1, any, mark);
    }
    find_tally(2);
    {
        let map = crate::slowmake::timed(crate::slowmake::LOCK_ALL, buffers_read);
        match map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end) {
            // The copy is made already (nearly always).
            Some((_, Entry { shadow: Some(shadow), .. })) => {
                if quick {
                    // (Nobody changes the map while this lock is held.)
                    remember(address, len, BUFFERS_CHANGED.load(Ordering::SeqCst), shadow);
                }
                return Some(shadow.clone());
            }
            Some(_) => {}
            None => {
                drop(map);
                find_tally(4);
                return loose(address, end, len <= 1, any, mark);
            }
        }
    }
    let mut map = crate::slowmake::timed(crate::slowmake::LOCK_ALL, if found_keep() { buffers_mut } else { buffers });
    let _held = crate::slowmake::span(crate::slowmake::COPY_MADE);
    let key = map
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end >= end)
        .map(|(k, _)| *k);
    let Some(key) = key else {
        drop(map);
        return loose(address, end, len <= 1, any, mark);
    };
    let entry = map.get_mut(&key)?;
    if entry.shadow.is_none() {
        let len = entry.end - key.0;
        // Rounded up so that views ending in the buffer's last 256 bytes fit.
        // Shaders write some buffers (unordered access), so not upload memory.
        let size = len.next_multiple_of(1 << 16);
        // In place, if asked for and the memory can be opened
        // (`crate::inplace::place_for`): the buffer is the title's own
        // memory. Not the big ones `cards` puts in the card's memory: those
        // are read too often to stay in the PC's.
        let big = cards() && (size >= card_limits().0 || card_all());
        // Renderer port 1 (`crate::port`, `VICTORY_PORT_CONSTANTS=1`): the
        // title's 32-bit graphics heap in place, big or not.
        // `VICTORY_NATIVE_R2`: title memory that is the card's own mapped heap.
        if let Some(placed) = crate::native_r2::place_for(key.0, len, false).or_else(|| crate::port::place_for(key.0, len, false)) {
            entry.shadow = Some(Arc::new(Shadow::placed(placed, key.0, len, false)));
            return entry.shadow.clone();
        }
        if !big && let Some(placed) = crate::inplace::place_for(key.0, len, false) {
            entry.shadow = Some(Arc::new(Shadow::placed(placed, key.0, len, false)));
            return entry.shadow.clone();
        }
        // Write-combined memory with `VICTORY_WC_BAR`: one buffer in the card's
        // memory that the CPU maps, no CPU's side, nothing sent, and what
        // shaders write stays there ([`wc_bar`]).
        if wc_bar()
            && is_write_combined(key.0, len)
            && let Some((buffer, data)) = wc_mapped_for(size)
        {
            crate::host::name(&buffer, || {
                format!("title buffer {:#x}+{len:#x} mapped on the card", key.0)
            });
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "a write-combined buffer's host copy is in card memory the CPU maps"
            );
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
            shadow.mapped = true;
            *shadow.wc.get_mut() = 2;
            entry.shadow = Some(Arc::new(shadow));
            return entry.shadow.clone();
        }
        let (buffer, data) = crate::slowmake::timed(crate::slowmake::COPY_BUFFER, || host()?.copy_buffer(size))?;
        crate::host::name(&buffer, || format!("title buffer {:#x}+{len:#x}", key.0));
        // A big one, with `cards`: shaders get a buffer in the card's own
        // memory, and the one just made is the CPU's side.
        // `VICTORY_NATIVE_R2=2`: the title's heap buffer, whose first tiles are the card's mapped memory (R2) and the rest a copy
        // on the card made as for any title buffer: the card side is that one reserved buffer, nothing of it is sent for R2.
        let mixed = crate::native_r2::mixed_card(key.0, len).map(|whole| (whole, false));
        let (buffer, card, used) = match mixed.or_else(|| crate::slowmake::timed(crate::slowmake::CARD_FOR, || card_for(size))) {
            Some((on_card, used)) => {
                crate::host::name(&on_card, || format!("title buffer {:#x}+{len:#x} on the card", key.0));
                tracing::info!(
                    start = format_args!("{:#x}", key.0),
                    len,
                    "a buffer's host copy is in the card's memory"
                );
                let card = Card {
                    staging: Some(buffer),
                    before: Mutex::default(),
                    dirty: Mutex::default(),
                    sent: Mutex::default(),
                touched: Default::default(),
                    size,
                };
                (on_card, Some(card), used)
            }
            None => (buffer, None, false),
        };
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if len >= 16 << 20 {
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "large buffer copied to the host"
            );
        } else {
            tracing::debug!(
                start = format_args!("{:#x}", key.0),
                len,
                "buffer copied to the host"
            );
        }
        let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
        shadow.card = card;
        let shadow = Arc::new(shadow);
        if shadow.card.is_some() {
            note_carded(&shadow);
        }
        if used {
            // The card side as the CPU's (zeros where nothing was taken yet).
            shadow.resend(0, size as usize);
        }
        entry.shadow = Some(shadow);
    }
    entry.shadow.clone()
}

/// Titles also use memory outside any buffer object as GPU memory (
/// the title's interface vertices, from its own allocator). Such memory
/// gets copies of the aligned windows it touches.
/// A window nothing names any more is let go ([`let_go_idle`]).
/// shortcut: a window is 4 MiB however little of it is read (the memory
/// line says how much was ever asked for, and how much was ever copied);
/// [`window`] cuts the windows of asks that give a length on a finer grid.
pub(super) const WINDOW: u64 = 4 << 20;

/// The grid the windows of asks with a length are cut on, in bytes: 4 MiB
/// unless `VICTORY_WINDOW_KB` names a smaller power of two (64 at least).
/// A window is the PC's memory, all of it, however little of it is read:
/// 803 windows held 3.3 GB in run 60's gameplay, and all that was ever
/// asked for in them lay within 1.6 GB. On a grid of 1 MiB or 256 KiB a
/// window ends nearer to what is read. An ask without a length keeps the
/// 4 MiB grid whatever is set: a root view reads from its address to its
/// window's end, and mesh streams bound that way reach megabytes.
/// shortcut: the default stays 4 MiB until a run with the memory line's
/// window counts has shown what the finer grids give; the same memory
/// asked for with different ranges then lies in more than one window.
pub(super) fn window() -> u64 {
    static GRID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *GRID.get_or_init(|| {
        let kb = std::env::var("VICTORY_WINDOW_KB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        grid(kb)
    })
}

/// The window grid in bytes for a setting in KiB: a power of two from
/// 64 KiB to 4 MiB, 4 MiB for anything else.
pub(super) fn grid(kb: Option<u64>) -> u64 {
    match kb {
        Some(kb) if kb.is_power_of_two() && (64..=4096).contains(&kb) => kb << 10,
        _ => WINDOW,
    }
}

/// The window (start, bytes) of title memory for an ask of `[address,
/// end)` on a grid of `grid` bytes.
pub(super) fn window_of(address: u64, end: u64, grid: u64) -> (u64, u64) {
    let start = address & !(grid - 1);
    (start, end.next_multiple_of(grid) - start)
}

/// Whether the window of an ask without a length begins at the ask instead
/// of at the 4 MiB line below it. Such an ask (a root view) reads from its
/// address to the end of its 4 MiB cell; what lies below the lowest
/// address ever asked for in the cell is memory the host zeroed and nothing
/// reads (513 of run 65's 782 windows were asked for that way, 2,052 MB;
/// of all windows' 3,236 MB, 1,988 MB were ever copied). With this on, the
/// window is the cell's tail from the ask's step on ([`TAIL_STEP`]); an ask
/// lower in the cell later makes a longer tail, which every ask from then
/// on takes, and the shorter one goes when nothing holds it any more.
/// shortcut: off unless `VICTORY_WINDOW_TAILS=1`. A longer tail is another
/// host buffer than the shorter one: what was bound to the shorter stays
/// right only because every list brings up to date the copy it bound
/// (`draw.rs` keeps a root view's copy with its slot). It pays only
/// together with `VICTORY_WINDOW_KB` below 4096: on the 4 MiB grid an ask
/// with a length in the same cell makes the whole cell's window, and the
/// tail is that.
pub(super) fn tails() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOW_TAILS").is_some_and(|v| v == "1"))
}

/// Tails begin on multiples of this. A longer tail is a new host buffer,
/// filled from title memory from its first byte to its last: begun on the
/// 64 KiB page of each ask, a cell whose asks came from the top down made
/// up to 63 of them, one after the other (part of run 71's copies). On
/// this step it is 15 at most, and a tail holds up to 192 KiB it did not
/// need.
pub(super) const TAIL_STEP: u64 = 256 << 10;

/// The window (start, bytes) a tail ask at `address` makes: from the ask's
/// step ([`TAIL_STEP`]) to the end of its 4 MiB cell.
pub(super) fn tail_of(address: u64, end: u64) -> (u64, u64) {
    let (cell, len) = window_of(address, end, WINDOW);
    let start = address & !(TAIL_STEP - 1);
    (start, cell + len - start)
}

/// Of `windows` (start, bytes), the one an ask of `[address, end)` that
/// may take any window takes ([`find_any`]): the longest that holds the
/// whole range.
pub(super) fn holder(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64) -> Option<(u64, u64)> {
    windows
        .filter(|&(start, bytes)| start <= address && start + bytes >= end)
        .max_by_key(|&(start, bytes)| (bytes, std::cmp::Reverse(start)))
}

/// Whether windows may be smaller than their 4 MiB cell (a finer grid, or
/// tails): only then is there more than one window to choose from.
pub(super) fn fine() -> bool {
    tails() || window() < WINDOW
}

/// For the memory line: the bytes of title memory the windows alive lie
/// over (each byte once), beside the windows' own bytes in
/// [`memory`]: the difference is memory that is in more than one window,
/// which is copied once for each.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    cover(loose.keys().copied())
}

/// The bytes `windows` (start, bytes; in order of start) lie over, each
/// byte once.
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
pub(super) fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

/// Of `windows` (start, bytes; in order), the longest tail a tail ask at
/// `address` can take: the first that begins in the ask's cell at or below
/// the ask's page and ends where the cell ends.
pub(super) fn longest_tail(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64) -> Option<(u64, u64)> {
    let (cell, len) = window_of(address, end, WINDOW);
    let step = address & !(TAIL_STEP - 1);
    windows
        .filter(|&(start, bytes)| start >= cell && start <= step && start + bytes == cell + len)
        .min()
}

/// Whether `[address, address + len)` lies in one title buffer.
pub(crate) fn in_buffer(address: u64, len: u64) -> Option<(u64, u64)> {
    let end = address.checked_add(len)?;
    let map = buffers_read();
    let found = map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end);
    found.map(|(k, e)| (k.0, e.end - k.0))
}

/// Whether a title buffer of at most `most` bytes lies in `[address, address
/// + len)`, all of it or in part.
pub(crate) fn small_buffer_in(address: u64, len: u64, most: u64) -> bool {
    let map = buffers_read();
    map.range((address.saturating_sub(most), 0)..(address + len, 0))
        .any(|(key, entry)| entry.end > address && entry.end - key.0 <= most)
}

/// Whether a copy by address of memory of ours that is fresh and zeroed
/// (an arena of [`crate::memory`]'s and its directory) starts with every
/// page noted as taken ([`Shadow::start_fresh`]), so that its first refresh
/// takes only the pages written since it was made, not all of it
/// (`VICTORY_MEMORY_FRESH=1`, off by default).
///
/// Without it the first refresh of a new arena finds all 1,024 pages never
/// taken and sends 64 MiB of zeros up: read from the arena, written to the
/// CPU's side, copied into the submission's send memory and over the bus
/// (16 MiB for the directory, once a run). With it those four hops carry
/// only the pages the module wrote; a page it holds is sent whole the first
/// time anyway (`resend` in `Memory::bring`, `land` and `place`).
///
/// It acts only where arenas are made, that is with the title's ray tracing
/// on (`VICTORY_RT_NATIVE=1`); a run without it has one arena and the
/// directory for the whole run. It saves bytes and time of the submitting
/// thread in the seconds arenas are made (13 or 14 in the first ten seconds
/// after memory by address began in the runs of 2026-11-26, then up to 25),
/// not frame time of the 300-450 ms streaming frames, and about 100 MB of
/// RAM never touched at 25 arenas.
pub(super) fn fresh_memory() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_FRESH").is_some_and(|v| v == "1"))
}

/// The asking every page of a copy of fresh memory is noted as taken at
/// ([`Shadow::start_fresh`]). What it rests on:
///
/// - no write to such memory can be noted under asking 1: askings are
///   numbered from 1 at the start of the run, the title's memory has been
///   asked about many times before the first arena is made, and a page of
///   an arena or of the directory is stored to only after
///   `Memory::possible` asked the watch (or at a submission whose asking
///   stands); so every write ever made to it is noted 2 or higher and is
///   found as a write after the page was taken;
/// - both sides of the copy begin as zeros: the CPU's side and the card's
///   are fresh committed buffers made without the not-zeroed flag (as the
///   compare against never-taken pages already assumes, see
///   [`Shadow::take`]), and the memory is a fresh reservation;
/// - the memory's only writers are `crate::memory`'s own stores, which the
///   kernel's write watch or `crate::watch::wrote` reports.
pub(super) const FRESH_TAKEN: u64 = 1;

/// A copy of the memory `[start, start + len)` (an arena of
/// [`crate::memory`]'s, its directory, title memory around a small buffer)
/// for the programs that find memory by address, on the card: the structures
/// rays are traced through, read with every step of every ray.
///
/// What shaders write there by address is not brought back, so the copy is
/// the only place that has it. The CPU's side holds the bytes as they were
/// last taken, and only dwords that changed since go up.
///
/// `fresh`: the memory at `start` is a fresh write-watched reservation of
/// ours that nothing wrote before this call, and both buffers made here are
/// fresh committed resources made without the not-zeroed flag; with
/// [`fresh_memory`] its pages start as taken ([`FRESH_TAKEN`]). Pooling
/// `shared_buffer` or `uav_buffer` later would void that, as it would the
/// compare against never-taken pages. Windows of title memory itself hold
/// the title's bytes and are never fresh.
pub(crate) fn by_address(start: u64, len: u64, fresh: bool) -> Option<Arc<Shadow>> {
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    // At most so much on the card's own memory, and while it has room; past
    // that the side shaders see is in the PC's memory. `VICTORY_MEMORY_CARD_MB`
    // says how much; unset it is 4 GiB, or a quarter of the card's budget
    // where that is more (the share the card copies of title buffers have,
    // [`card_limits`]): a card with 31 GiB was held to the 4 GiB a card with
    // 11 could spare, and what did not fit was traced through the bus.
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static USED: AtomicU64 = AtomicU64::new(0);
    let most = *MOST.get_or_init(|| {
        let mb = std::env::var("VICTORY_MEMORY_CARD_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let budget = host.video_memory().map_or(0, |[budget, ..]| budget);
        mb.map_or((4096 << 20).max(budget / 4), |mb| mb << 20)
    });
    let room = host.video_memory().is_none_or(|[budget, used, ..]| used + len < budget / 100 * 97);
    let (staging, data) = host.copy_buffer(len)?;
    let on_card = if room && USED.fetch_add(len, Ordering::Relaxed) + len <= most {
        host.card_buffer(len)
    } else {
        None
    };
    let (buffer, used) = match on_card {
        Some(made) => made,
        None => (host.copy_buffer(len)?.0, false),
    };
    crate::host::name(&staging, || format!("title memory {start:#x}+{len:#x} by address, the CPU's side"));
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} by address"));
    // (Counted down with the windows' on the card when it goes.)
    WINDOW_CARD_BYTES.fetch_add(len, Ordering::Relaxed);
    ARENA_CARD_BYTES.fetch_add(len, Ordering::Relaxed);
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.arena = true;
    shadow.changes_only.store(true, Ordering::Relaxed);
    if fresh && fresh_memory() {
        shadow.start_fresh();
    }
    shadow.card = Some(Card {
        staging: Some(staging),
        before: Mutex::default(),
        dirty: Mutex::default(),
        sent: Mutex::default(),
        touched: Default::default(),
        size: len,
    });
    let shadow = Arc::new(shadow);
    note_carded(&shadow);
    if used {
        shadow.resend(0, len as usize);
    }
    Some(shadow)
}

/// Wraps a GPU `buffer` and plain CPU backing memory `data` (no
/// `MEM_WRITE_WATCH`, no D3D12 staging buffer) as a card copy for
/// [`crate::memory`] (`VICTORY_BVH_ONE_ARENA=1`). Dirty ranges are pushed
/// explicitly via [`Shadow::resend`] and uploaded by `send::Own`.
pub(crate) fn by_address_direct(
    buffer: ID3D12Resource,
    data: *mut u8,
    start: u64,
    len: u64,
    count_bytes: u64,
) -> Arc<Shadow> {
    WINDOW_CARD_BYTES.fetch_add(count_bytes, Ordering::Relaxed);
    ARENA_CARD_BYTES.fetch_add(count_bytes, Ordering::Relaxed);
    // SAFETY: a live buffer (committed or reserved).
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.arena = true;
    // Not a title-memory copy tracked by write-watching.
    LIVE[0].fetch_sub(1, Ordering::Relaxed);
    LIVE[1].fetch_sub(len, Ordering::Relaxed);
    *shadow.watched.get_mut() = NOT_WATCHED;
    shadow.window = true;
    shadow.changes_only.store(true, Ordering::Relaxed);
    shadow.card = Some(Card {
        staging: None,
        before: Mutex::default(),
        dirty: Mutex::default(),
        sent: Mutex::default(),
        touched: Default::default(),
        size: len,
    });
    let shadow = Arc::new(shadow);
    note_carded(&shadow);
    shadow
}

/// Accounts for card memory committed to a reserved by-address arena.
pub(crate) fn add_window_card_bytes(bytes: u64) {
    WINDOW_CARD_BYTES.fetch_add(bytes, Ordering::Relaxed);
    ARENA_CARD_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

/// For device-removed reports: the copy of title memory whose host range
/// starts closest below host GPU address `va`, and where `va` is in it.
pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers()
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}

#[cfg(test)]
mod window_tests {
    use super::{
        WINDOW, cover, default_card_limits_mb, grid, holder, longest_tail, mapped_room, resolve_card_limits,
        tail_of, window_of,
    };

    /// Mapped windows are given while a fifth of the budget stays free.
    #[test]
    fn mapped_windows_leave_a_fifth_of_the_budget_free() {
        const MIB: u64 = 1 << 20;
        // Below 10 GiB the small-card policy keeps a quarter free instead.
        let budget = 12_000 * MIB;
        assert!(mapped_room(None, 64 * MIB), "unknown: the explicit most decides");
        assert!(mapped_room(Some((budget, 7_000 * MIB)), 64 * MIB));
        assert!(mapped_room(Some((budget, 9_536 * MIB)), 64 * MIB), "up to the line");
        assert!(!mapped_room(Some((budget, 9_537 * MIB)), 64 * MIB), "a byte over");
        assert!(!mapped_room(Some((budget, 10_500 * MIB)), MIB), "already past the budget");
        assert!(!mapped_room(Some((budget, u64::MAX)), MIB), "no overflow");
        let small = 10_000 * MIB;
        assert!(mapped_room(Some((small, 7_436 * MIB)), 64 * MIB), "small card's quarter");
        assert!(!mapped_room(Some((small, 7_437 * MIB)), 64 * MIB), "small card's limit");
    }

    #[test]
    fn card_limits_scale_with_local_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        // Unknown (WARP / query failure): the old baseline. <= 12 GiB: 18% of
        // the budget, 512 to 2048 MiB.
        assert_eq!(default_card_limits_mb(None), (16, 512));
        assert_eq!(default_card_limits_mb(Some(2 * GIB)), (16, 512));
        assert_eq!(default_card_limits_mb(Some(8 * GIB)), (16, 1474));
        assert_eq!(default_card_limits_mb(Some(11229 * MIB)), (16, 2021));
        assert_eq!(default_card_limits_mb(Some(12 * GIB)), (16, 2048));

        // 16 GB tier (> 12 GiB, < 20 GiB), including WDDM budgets around 13.5–15 GiB.
        assert_eq!(default_card_limits_mb(Some(13 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(14 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(15 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(16 * GIB)), (4, 2048));

        // 24–32+ GB tier (>= 20 GiB): 1 MiB min, 25% of budget capped at 8192 MiB.
        assert_eq!(default_card_limits_mb(Some(20 * GIB)), (1, 5120));
        assert_eq!(default_card_limits_mb(Some(24 * GIB)), (1, 6144));
        assert_eq!(default_card_limits_mb(Some(32 * GIB)), (1, 8192));
        assert_eq!(default_card_limits_mb(Some(48 * GIB)), (1, 8192));

        // Explicit env overrides always win, clamp min to >= 1 MiB, and saturate on overflow.
        assert_eq!(resolve_card_limits(Some(32 * GIB), Some(8), Some(4096)), (8 * MIB, 4096 * MIB));
        assert_eq!(resolve_card_limits(Some(12 * GIB), Some(0), Some(1024)), (MIB, 1024 * MIB));
        assert_eq!(resolve_card_limits(None, Some(u64::MAX), Some(u64::MAX)), (u64::MAX, u64::MAX));
        assert_eq!(resolve_card_limits(None, None, None), (16 * MIB, 512 * MIB));
    }

    #[test]
    fn window_room_follows_the_budget() {
        const GIB: u64 = 1 << 30;
        assert_eq!(super::default_window_card_mb(None), 0);
        assert_eq!(super::default_window_card_mb(Some(6 * GIB)), 0);
        assert_eq!(super::default_window_card_mb(Some(8 * GIB)), 737);
        assert_eq!(super::default_window_card_mb(Some(11229 << 20)), 1010);
        assert_eq!(super::default_window_card_mb(Some(24 * GIB)), 1024);
    }

    /// An ask that may take any window takes the longest that holds all of
    /// it, and none that holds only a part.
    #[test]
    fn an_ask_takes_the_longest_window_that_holds_it() {
        let cell = 0xd_1200_0000u64;
        let (ask, end) = (cell + 0x9_0000, cell + 0xb_0000);
        assert_eq!(holder([].into_iter(), ask, end), None);
        let there = [
            (cell, 0x4_0000),            // ends below the ask
            (cell + 0x8_0000, 0x2_0000), // holds its first half only
            (cell + 0x8_0000, 0x4_0000), // holds it
            (cell + 0x4_0000, 0x10_0000), // holds it, longer
            (cell + 0xa_0000, 0x40_0000), // begins above it
        ];
        assert_eq!(holder(there.into_iter(), ask, end), Some((cell + 0x4_0000, 0x10_0000)));
        // Of two as long, the one that begins lower.
        let two = [(cell + 0x8_0000, 0x8_0000), (cell + 0x4_0000, 0x8_0000)];
        assert_eq!(holder(two.into_iter(), ask, end), Some((cell + 0x4_0000, 0x8_0000)));
    }

    /// What windows lie over counts each byte once.
    #[test]
    fn overlapping_windows_cover_their_memory_once() {
        assert_eq!(cover([].into_iter()), 0);
        let apart = [(0x10_0000u64, 0x4_0000u64), (0x20_0000, 0x4_0000)];
        assert_eq!(cover(apart.into_iter()), 0x8_0000);
        // One inside another, one overlapping its end, one touching.
        let over = [
            (0x10_0000u64, 0x10_0000u64),
            (0x14_0000, 0x4_0000),
            (0x1c_0000, 0x8_0000),
            (0x24_0000, 0x4_0000),
        ];
        assert_eq!(cover(over.into_iter()), 0x18_0000);
    }

    /// A tail runs from the ask's page to the end of its 4 MiB cell, and an
    /// ask takes the longest tail there is that holds it.
    #[test]
    fn tails_run_to_the_cells_end_and_the_longest_is_taken() {
        let cell = 0xd_1200_0000u64;
        let ask = cell + 0x12_3456;
        assert_eq!(tail_of(ask, ask + 1), (cell + 0x10_0000, WINDOW - 0x10_0000));
        // The cell's first page: the whole cell, the window there always was.
        assert_eq!(tail_of(cell + 0xffff, cell + 0x1_0000), (cell, WINDOW));
        let end = cell + WINDOW;
        let tail = |from: u64| (cell + from, WINDOW - from);
        // Nothing there, or only tails that begin above the ask.
        assert_eq!(longest_tail([].into_iter(), ask, ask + 1), None);
        assert_eq!(longest_tail([tail(0x20_0000)].into_iter(), ask, ask + 1), None);
        // The longest of those that hold the ask; windows that do not reach
        // the cell's end (cut on a finer grid for asks with a length) and
        // windows of other cells are not tails.
        let there = [
            (cell - WINDOW, WINDOW),
            (cell, 0x4_0000),
            tail(0x8_0000),
            tail(0x10_0000),
            (cell + 0x10_0000, 0x4_0000),
            tail(0x20_0000),
        ];
        assert_eq!(longest_tail(there.into_iter(), ask, ask + 1), Some(tail(0x8_0000)));
        let (start, bytes) = tail(0x8_0000);
        assert!(start <= ask && start + bytes == end);
        // The whole cell's window is the longest tail of all.
        let with_whole = [(cell, WINDOW), tail(0x8_0000)];
        assert_eq!(longest_tail(with_whole.into_iter(), ask, ask + 1), Some((cell, WINDOW)));
    }

    /// The setting takes powers of two from 64 KiB to 4 MiB; anything else
    /// leaves the grid as it was.
    #[test]
    fn the_grid_is_a_power_of_two_or_the_default() {
        assert_eq!(grid(None), WINDOW);
        assert_eq!(grid(Some(4096)), WINDOW);
        assert_eq!(grid(Some(1024)), 1 << 20);
        assert_eq!(grid(Some(256)), 256 << 10);
        assert_eq!(grid(Some(64)), 64 << 10);
        for bad in [0, 32, 100, 1000, 8192] {
            assert_eq!(grid(Some(bad)), WINDOW, "{bad}");
        }
    }

    /// A window holds its ask and is cut on the grid; on the default grid
    /// it is the window there always was.
    #[test]
    fn windows_hold_their_ask_on_the_grid() {
        let (address, end) = (0xd_1234_5678u64, 0xd_1234_5678u64 + 0x9000);
        assert_eq!(window_of(address, end, WINDOW), (0xd_1200_0000, 4 << 20));
        assert_eq!(window_of(address, end, 1 << 20), (0xd_1230_0000, 1 << 20));
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 256 << 10));
        // An ask across a grid line takes both cells.
        let end = address + 0x4_0000;
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 512 << 10));
        for g in [64u64 << 10, 256 << 10, 1 << 20, WINDOW] {
            let (start, len) = window_of(address, end, g);
            assert!(start <= address && start + len >= end);
            assert!(start % g == 0 && len % g == 0);
        }
    }
}
