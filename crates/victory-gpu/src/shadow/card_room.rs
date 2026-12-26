//! Where a copy's card side comes from: the switches and limits of copies in
//! card memory, the room left for whole copies and for windows, and the
//! registry of copies that have a card side.
//! Called from the list threads (first use) and the submit thread; limits
//! are read from the budget and cached. Guards rule 3: a byte goes to the
//! card once. Neighbours: `lookup`, `card_sent`, `host::memory_pools`.

use super::*;

/// Whether the host copies of big title buffers are in the card's own
/// memory (on by default since run 75 showed it holds: the BVH skinning
/// list went from 50.5 to 4.5 ms on the card; `VICTORY_CARD_BUFFERS=0`
/// keeps every copy in the PC's memory, as before. Read when a copy is
/// made, so it takes a fresh start).
///
/// Every host copy was a buffer in the PC's memory that the card reads
/// and writes over the bus, so that our code can fill it and compare it.
/// The title's shaders read almost all their buffer data from a few big
/// title buffers (in the gameplay frame of run 69, 190-330 MB of distinct
/// ranges of the 174 MB heap per list against 0-13 MB elsewhere), and a
/// skinning dispatch of ONE group of 32 threads took 1.8 ms on the card
/// (run 70): the time of some 170 loads one after the other, not of the
/// arithmetic.
///
/// With the switch, a title buffer of [`card_limits`]' size or more has two
/// sides. Shaders see `Shadow::buffer`, in the card's memory. The CPU's
/// side (`Card::staging`, what `Shadow::data` maps) takes title memory as
/// before, and the ranges that changed in it are copied to the card's side
/// before each submission (`Host::card_before`). What shaders wrote is
/// found on the card: after the submission's lists a compute pass of ours
/// compares each declared range, by 64 KiB piece, with the card side's
/// bytes from before (`Card::before`), and only the pieces that differ are
/// fetched and merged into title memory, byte by byte as
/// [`Shadow::copy_back`] does (`Host::card_back`, [`Shadow::card_merge`]).
/// No snapshot is taken and nothing is compared on the CPU for such a copy.
///
/// What it assumes is what [`keeps`] assumes: shaders write a copy only in
/// ranges declared as written. A write outside them is seen by later
/// shaders, as before, and goes back to the title the next time a declared
/// range holds its piece (before: never).
pub(crate) fn cards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BUFFERS").is_none_or(|v| v != "0"))
}

/// Default `(min_mb, max_mb)` for [`card_limits`] chosen from the adapter's
/// local VRAM budget (`DXGI_QUERY_VIDEO_MEMORY_INFO.Budget`), in bytes.
///
/// - Unknown (`None`, e.g. WARP): `(16, 512)` MiB.
/// - `<= 12 GiB` (8–12 GB cards, whose WDDM budget is below 12 GiB): 16 MiB,
///   and 18% of the budget between 512 and 2048 MiB. At 512 an RTX 4070
///   SUPER (budget 11,229 MB) kept 592 MB of copies on the card and 5.7 GB in
///   the PC's memory, which its shaders read over the bus: the opening
///   cutscene's six heaviest compute passes took 42, 32, 27, 22, 19 and 19 ms
///   and the card was 97% busy at 3 fps; at 2048 (1,979 MB on the card) the
///   three heaviest took 0.19, 0.25 and 0.41 ms, all of the title's commands
///   27-44 ms a frame, and the release build ran gameplay at 21-25 fps
///   (2026-11-26, logs coolfox-20261126-134258 / -140021 / -140546).
/// - `> 12 GiB` and `< 20 GiB` (16 GB cards, whose WDDM budget is typically
///   ~13.5–15.2 GiB): `(4, 2048)` MiB.
/// - `>= 20 GiB` (24–32+ GB cards): `(1, (budget_mb / 4).min(8192))` MiB,
///   capping at 25% of local budget (at most 8 GiB) so "before" twins (up to 2x)
///   still leave headroom for textures and render targets.
pub(super) fn default_card_limits_mb(local_vram_budget: Option<u64>) -> (u64, u64) {
    let Some(budget_bytes) = local_vram_budget else {
        return (16, 512);
    };
    let budget_mb = budget_bytes >> 20;
    const TWELVE_GIB_MB: u64 = 12 * 1024;
    const TWENTY_GIB_MB: u64 = 20 * 1024;
    if budget_mb <= TWELVE_GIB_MB {
        (16, (budget_mb * 18 / 100).clamp(512, 2048))
    } else if budget_mb < TWENTY_GIB_MB {
        (4, 2048)
    } else {
        (1, (budget_mb / 4).min(8192))
    }
}

/// Resolve `(min_bytes, max_bytes)` from the adapter's local VRAM budget and
/// optional explicit MiB overrides from `VICTORY_CARD_BUFFERS_MIN_MB` /
/// `VICTORY_CARD_BUFFERS_MB`.
pub(super) fn resolve_card_limits(
    local_vram_budget: Option<u64>,
    min_mb_override: Option<u64>,
    max_mb_override: Option<u64>,
) -> (u64, u64) {
    const MIB: u64 = 1 << 20;
    let (default_min_mb, default_max_mb) = default_card_limits_mb(local_vram_budget);
    let min_bytes = min_mb_override.unwrap_or(default_min_mb).saturating_mul(MIB).max(MIB);
    let max_bytes = max_mb_override.unwrap_or(default_max_mb).saturating_mul(MIB);
    (min_bytes, max_bytes)
}

/// The smallest title buffer whose copy goes to the card's memory, and the
/// most bytes of such copies (their "before" twins not counted: a copy
/// shaders write takes its size twice), both in bytes:
/// `VICTORY_CARD_BUFFERS_MIN_MB` and `VICTORY_CARD_BUFFERS_MB`.
/// Defaults scale with the adapter's local VRAM budget (16 MiB / 512 MiB on
/// `<= 12 GiB` budgets, 4 MiB / 2048 MiB on 16 GB cards, 1 MiB / up to 8192 MiB
/// on `>= 20 GiB` budgets), and explicit env vars always override.
pub(super) fn card_limits() -> (u64, u64) {
    static LIMITS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *LIMITS.get_or_init(|| {
        let env_mb = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let vram_budget = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let (mut min_bytes, mut max_bytes) = resolve_card_limits(
            vram_budget,
            env_mb("VICTORY_CARD_BUFFERS_MIN_MB"),
            env_mb("VICTORY_CARD_BUFFERS_MB"),
        );
        // On 8-10 GB cards (`small_card`), cap card buffers to 1/12 of the
        // local VRAM budget (~600 MiB on 8 GB) so `play-defaults.txt`'s 12 GB
        // defaults do not starve textures and force WDDM spill/paging.
        if let Some(budget) = vram_budget
            && crate::residency::small_card(budget)
        {
            max_bytes = max_bytes.min(budget / 12);
        }
        // `VICTORY_CARD_BUFFERS_MIN_KB` (after fxceless c36971b2) says the
        // least size in KiB, so that it can go under 1 MiB: 64 is every title
        // buffer. Copies under 1 MiB are nearly all there are and few bytes;
        // in the PC's memory every load, store and atomic a shader does on
        // them crosses the bus.
        if let Some(kib) = std::env::var("VICTORY_CARD_BUFFERS_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok())
            && kib > 0
        {
            min_bytes = kib << 10;
        }
        if card_all() {
            min_bytes = 0;
        }
        tracing::info!(
            vram_budget_mb = vram_budget.map(|b| b >> 20),
            card_buffers_min_kb = min_bytes >> 10,
            card_buffers_max_mb = max_bytes >> 20,
            "card buffer limits"
        );
        (min_bytes, max_bytes)
    })
}

/// Bytes alive of copies' card sides, and of their "before" twins.
pub(super) static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether the texture queue leaves room on the card for the card copies
/// of title buffers that are not made yet
/// (`VICTORY_CARD_ROOM_FOR_BUFFERS=1`; off by default).
///
/// The copies are made in one burst when the world loads (run 189: 94 of
/// its 95 within two seconds, right before the first world frame), and
/// [`card_for`] makes one only while the card is under eight tenths of its
/// budget. That held as long as the textures picked by index filled the
/// card after the burst. Since the texture queue keeps packed neighbours
/// (52b8060) it fills the card while the world loads: 85% and more at the
/// burst in runs 190 to 192, so one copy of 95 was made, the CPU looked
/// for shader writes in 600 to 720 MB a frame where it had been 30, and
/// the frame went from about 240 to 370-470 ms.
///
/// With the switch, the texture queue's rule (`resource::room`) counts the
/// part of [`card_limits`]' second number that no copy has taken yet as
/// used, and a copy may be made up to nine tenths of the budget: the room
/// it takes was kept for it. After the burst what is kept is what the
/// burst left of the limit (87 MB of 1,024 in run 189).
///
/// On by default from the build after run 199
/// (`VICTORY_CARD_ROOM_FOR_BUFFERS=0`: off, as before). Run 193 had it on and still made 31 copies of 95: the copies
/// and the world's render targets (+1,603 MB) arrive in the same first
/// world frame and raced for the 448 MB left under the line, and a copy
/// turned down is not asked for again (`lookup` asks once), while its room
/// went on being kept (616 MB to the end of the run). So now: the texture
/// queue also keeps room for the targets (`resource::targets_room_kept`),
/// a copy is made up to 97 hundredths of the budget (its room was kept),
/// and the room of a copy turned down is given up ([`CARD_REFUSED`]).
pub(super) fn card_room_kept_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ROOM_FOR_BUFFERS").is_none_or(|v| v != "0"))
}

/// Title buffers big enough for a copy in the card's memory that were
/// turned down for want of room, since the start, and their bytes: their
/// copies stay in the PC's memory for as long as the title keeps the
/// buffers, so no room is kept for them any more.
pub(super) static CARD_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The bytes of the card's memory the texture queue leaves free for card
/// copies of title buffers not made yet ([`card_room_kept_on`]): 0 with
/// the switch off or without card copies.
pub(crate) fn card_room_kept() -> u64 {
    if !card_room_kept_on() || !cards() {
        return 0;
    }
    // Not more than such copies came to in any session, whatever they may
    // come to: on a card of 24 GB a quarter of its budget was kept for them,
    // 5 GB that never came (941 MB in 97 copies after fifteen minutes), and
    // no texture was made any more with 5 GB of the card free (session
    // play-1125-0127: 1,453 passes refused, the ground and people black).
    const SEEN: u64 = 1 << 30;
    card_limits().1.min(SEEN).saturating_sub(CARD_BYTES[0].load(Ordering::Relaxed) + CARD_REFUSED[1].load(Ordering::Relaxed))
}

/// The copies that have a range shaders may be writing (`Shadow::pending` is
/// not empty), by address, kept up to date inside the lock of each copy's
/// `pending`. A copy that is let go with a range left stays: the answer
/// "maybe" costs a look and nothing else, and it is never "no" for a copy
/// that has one.
pub(super) static PENDING_COPIES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// `shadow` has a range shaders may write now (`yes`), or has none.
pub(super) fn note_pending(shadow: &Shadow, yes: bool) {
    let at = shadow as *const Shadow as usize;
    let mut all = PENDING_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    match (all.binary_search(&at), yes) {
        (Err(i), true) => all.insert(i, at),
        (Ok(i), false) => {
            all.remove(i);
        }
        _ => {}
    }
}

/// The copies that have such a range, as they were a moment ago, by address
/// and in order (`crate::host::stale_under_flights` looks through some
/// 20,000 refreshes a frame for copies of that kind, and asking each copy
/// itself, whichever of thousands, was a lock and a cache miss a time).
/// `None` with `VICTORY_UNDER_LISTED=0`.
pub(crate) fn pending_copies() -> Option<Vec<usize>> {
    crate::toggled!("VICTORY_UNDER_LISTED").then(|| PENDING_COPIES.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

/// The copies in the card's memory.
pub(super) static CARDED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

/// The same copies by their [`Shadow::id`], and the ids of those whose CPU
/// side changed since [`card_dirty`] last took them (`touched`). With
/// [`touched_only`] the taking looks at these alone: of some 3,700 copies a
/// frame changes a few hundred, and walking all of them (a weak reference
/// upgraded, three pointers followed to a flag) cost 1.4 ms a frame on the
/// submitting thread.
pub(super) static CARDED_BY_ID: Mutex<
    Option<std::collections::HashMap<u64, std::sync::Weak<Shadow>, std::hash::BuildHasherDefault<crate::host::AddressHash>>>,
> = Mutex::new(None);
pub(super) static TOUCHED_IDS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Whether [`card_dirty`] visits only the copies that were touched
/// (`VICTORY_CARD_TOUCHED=0`: all of them, as before).
pub(super) fn touched_only() -> bool {
    crate::toggled!("VICTORY_CARD_TOUCHED")
}

/// A copy in the card's memory was made: [`card_dirty`] knows it.
pub(super) fn note_carded(shadow: &Arc<Shadow>) {
    backing_audit::register(shadow);
    CARDED.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(shadow));
    CARDED_BY_ID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(shadow.id, Arc::downgrade(shadow));
}

/// Since the last frame line: bytes copied to card sides and the ranges
/// they were; pieces compared on the card, pieces fetched and their
/// bytes; the waits for the card the fetches added and their microseconds.
pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(crate) fn live_span_bytes() -> u64 {
    CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed)
}

/// Since the last frame line, [`send_copied`]'s calls, its nanoseconds and
/// the copies it found holding the destination.
pub(crate) static SEND_COPIED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`CARD_STATS`], taken; then the copies in the card's memory, their
/// bytes and their "before" twins' bytes; then [`SEND_COPIED`], taken.
pub(crate) fn card_stats() -> [u64; 13] {
    let mut out = [0u64; 13];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    for (i, stat) in SEND_COPIED.iter().enumerate() {
        out[10 + i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|w| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out
}

/// Digest storage for each 64 KiB piece (a copy that does not start on a
/// piece boundary has one piece more). The subpage layout also uses the
/// same allocation/accounting on the before, send and release paths.
pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * crate::host::subpage::hash_bytes()
}

/// A buffer of `size` bytes in the card's memory for a title buffer's
/// copy, if the copy is to be there: [`cards`] is on, the size is within
/// [`card_limits`] and below 1 GiB (the compare counts in 32 bits), and the
/// host has what it takes (`Host::card_ready`); true: its memory was used
/// before (`crate::pool::card_buffer`), and the copy is sent up whole.
pub(super) fn card_for(size: u64) -> Option<(ID3D12Resource, bool)> {
    let there = card_room_for(size);
    if there.is_some() || !card_all() || size >= 1 << 30 {
        return there;
    }
    // Two sides all the same, the card's in the PC's memory.
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.copy_buffer(size)?;
    CARD_BYTES[0].fetch_add(size, Ordering::Relaxed);
    Some((buffer, false))
}

/// Whether every title buffer's copy has two sides, however small
/// (`VICTORY_CARD_ALL=1`; off by default).
///
/// A copy with one side, in the PC's memory, is what the card reads while
/// our refreshes write it: a submission that is prepared changes it under
/// the ones in the air ahead of it. The title's CPU does not write what they
/// still read, but its own buffer copies are done by us at preparing
/// (`crate::host::send` has the order of those right for copies with two
/// sides), and so are the bytes put in beside shaders' writes.
pub(super) fn card_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ALL").is_some_and(|v| v == "1"))
}

/// `VICTORY_HOST_RAM_FLOOR_MB`: a fixed floor in MiB, or `auto` for one
/// eighth of installed RAM, clamped to 768–4096 MiB. Unset, invalid and
/// zero values disable the gate (including both OS queries).
pub(super) fn host_ram_floor_from(value: Option<&str>, total: impl FnOnce() -> Option<u64>) -> u64 {
    match value.map(str::trim) {
        Some("auto") => total().map_or(768, |bytes| (bytes / (8 << 20)).clamp(768, 4096)),
        value => value.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0).min(1 << 26),
    }
}

pub(super) fn host_ram_admits(floor_mib: u64, available: impl FnOnce() -> Option<u64>) -> bool {
    floor_mib == 0 || available().is_none_or(|bytes| bytes >> 20 >= floor_mib)
}

pub(super) fn host_ram_floor_ok() -> bool {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let floor = *FLOOR.get_or_init(|| host_ram_floor_from(std::env::var("VICTORY_HOST_RAM_FLOOR_MB").ok().as_deref(), crate::residency::total_physical_ram));
    host_ram_admits(floor, crate::host::available_physical_ram)
}

/// [`card_for`] in the card's own memory.
pub(super) fn card_room_for(size: u64) -> Option<(ID3D12Resource, bool)> {
    if !cards() {
        return None;
    }
    let (least, most) = card_limits();
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // Optional card-local copies only: CARD_ALL's two-sided host fallback
    // and mandatory uploads must not be refused by physical RAM admission.
    if !host_ram_floor_ok() {
        return None;
    }
    // Only while the card has room: with this copy on it, a fifth of the
    // budget the system gives us must still be free. Copies are made when
    // the world loads, before the textures fill the card; the texture
    // queue's own rule (`resource::room`: nine tenths of the budget) counts
    // them, so the card's use stays where it was and the textures' share
    // shrinks by the copies' bytes, at most `card_limits`' second number.
    // (With `card_room_kept_on` the texture queue kept this copy's room
    // free, and the copy may go up to the queue's own line.)
    let hundredths = if card_room_kept_on() { 97 } else { 80 };
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 100 * hundredths
    {
        // Said, with the numbers it was decided by: run 193 made 31 copies
        // of 95 and no line named the others. The first 64, then every
        // 32nd.
        let n = CARD_REFUSED[0].fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = CARD_REFUSED[1].fetch_add(size, Ordering::Relaxed) + size;
        if n <= 64 || n.is_multiple_of(32) {
            tracing::info!(
                "no card copy for a title buffer of {} KiB: the card has {} MB in use of a budget of {} MB and a copy is made up to \
                 {} MB; the copies made hold {} MB of at most {} MB; {} buffers turned down so far ({} MB), frame {}",
                size >> 10,
                used >> 20,
                budget >> 20,
                (budget / 100 * hundredths) >> 20,
                CARD_BYTES[0].load(Ordering::Relaxed) >> 20,
                most >> 20,
                n,
                bytes >> 20,
                crate::frame::current()
            );
        }
        return None;
    }
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        let held = CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed) - size;
        // Said too: with the launcher's 64 KiB least size the small copies
        // filled 512 MB first, and the 21 MB buffer that ten screen-wide
        // passes write stayed in the PC's memory with no line naming it
        // (230 of 290 ms of the card's frame).
        let n = CARD_REFUSED[0].fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = CARD_REFUSED[1].fetch_add(size, Ordering::Relaxed) + size;
        if size >= 1 << 20 && (n <= 64 || n.is_multiple_of(32)) {
            tracing::info!(
                "no card copy for a title buffer of {} KiB: the copies made hold {} MB of at most {} MB \
                 (VICTORY_CARD_BUFFERS_MB); {} buffers turned down so far ({} MB), frame {}",
                size >> 10,
                held >> 20,
                most >> 20,
                n,
                bytes >> 20,
                crate::frame::current()
            );
        }
        return None;
    }
    let buffer = host.card_buffer(size);
    if buffer.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    buffer
}

/// The most bytes of windows outside buffers whose copies go to the card's
/// memory (`VICTORY_CARD_WINDOWS_MB`; 0, the default, none).
///
/// Windows are two thirds of the PC memory the card shares (run 104: 861
/// windows, 3,552 MB of 5,400), and every draw that takes vertices, indices
/// or constants from the title's own allocator reads them over the bus.
/// Shaders write none of them (run 91: "0.0 MB compared in 0 ranges of
/// windows"), so a window on the card needs only what a card copy has
/// already: the CPU's side takes title memory as before, and what changed
/// in it goes up before each submission. No hashes, no compare, no fetch,
/// unless a shader does declare a write to it one day.
///
/// A window goes to the card while there is room under this number and
/// while a fifth of the card's budget is free, as title buffers do
/// (`card_for`): textures keep their room, and once they have filled the
/// card later windows stay where they are. The CPU's side stays in the PC's
/// memory, so the memory shared with the card does not shrink by this
/// alone; what moves is what shaders read.
///
/// Unset, it follows the card's budget ([`default_window_card_mb`]).
pub(super) fn window_card_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_CARD_WINDOWS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let budget = || crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let mb = asked.unwrap_or_else(|| default_window_card_mb(budget()).max(window_room_default_mb(budget())));
        tracing::info!(window_card_mb = mb, asked = asked.is_some(), room_kept = windows_room(), "card room for windows");
        mb << 20
    })
}

/// The default of [`window_card_most`], in MiB, from the card's budget in
/// bytes: none when it is not known; 9% of it, at most 1024 MiB, from 8 GiB
/// on. 1024 on an RTX 4070 SUPER (budget 11,229 MB), with the copies of title
/// buffers at 2048 ([`default_card_limits_mb`]), moved the reads of the
/// title's allocator off the bus: the release build's gameplay went from
/// 3 to 21-25 fps (2026-11-26, log coolfox-20261126-140546).
pub(super) fn default_window_card_mb(local_vram_budget: Option<u64>) -> u64 {
    match local_vram_budget.map(|b| b >> 20) {
        Some(mb) if mb >= 8 * 1024 => (mb * 9 / 100).min(1024),
        _ => 0,
    }
}

/// Bytes alive of windows' card sides ([`window_card_most`]).
pub(super) static WINDOW_CARD_BYTES: AtomicU64 = AtomicU64::new(0);

/// The part of [`WINDOW_CARD_BYTES`] that is the by-address arenas' ([`by_address`],
/// [`by_address_direct`], [`add_window_card_bytes`]). With ray tracing on, 13 or
/// more chunks of 64 MiB (830 MB and up) sat in the count the cap of
/// [`window_card_most`] (1,024 MB) is held against, so title windows had what
/// was left of it (read from the code; no run counted it).
pub(super) static ARENA_CARD_BYTES: AtomicU64 = AtomicU64::new(0);

/// For the memory owners line: the card's bytes of title buffers' copies (with
/// their "before" twins), of windows of title memory, and of the by-address
/// arenas' chunks.
pub(crate) fn card_copies_now() -> [u64; 3] {
    [
        CARD_BYTES[0].load(Ordering::Relaxed) + CARD_BYTES[1].load(Ordering::Relaxed),
        window_title_card_bytes(),
        ARENA_CARD_BYTES.load(Ordering::Relaxed),
    ]
}

/// Windows' card sides that are title memory's own, not the arenas'.
pub(super) fn window_title_card_bytes() -> u64 {
    WINDOW_CARD_BYTES.load(Ordering::Relaxed).saturating_sub(ARENA_CARD_BYTES.load(Ordering::Relaxed))
}

/// Whether windows outside buffers get their card room as title buffers do
/// (`VICTORY_WINDOWS_ROOM=1`; off by default, read once).
///
/// The windows' copies are the PC memory the card reads the most: vertex, index
/// and constant memory of the title's own allocator, 2.0-2.2 GB alive in some
/// 4,400 windows (diag runs gpu1, gpu2, vram1 of 2026-11-27), of which 0.7-0.9 GB
/// had no card side (host copies of title memory 2,571-2,604 MB alive, 1,703-1,941
/// MB of them with a card side). Every draw that reads them crosses the bus
/// (rxpci 4-5 GB/s at 21 fps, 190-240 MB a frame, 36 MB of it the copies' own
/// sends). Three things kept them in the PC's memory, and the switch changes each:
/// - the arenas' chunks counted against the windows' cap: now only title windows
///   count (with ray tracing on the cap was mostly gone before the first window);
/// - the line: a window went to the card only while the card stayed under eight
///   tenths of its budget, which the texture queue passes (it fills to 80-90 %,
///   and windows are made and let go all through a session: 4,978 let go in 150
///   s). Now 97 hundredths, as for buffers, with the room kept
///   ([`window_room_kept`], counted as used by the texture queue);
/// - the cap, 1,024 MB: now 18 % of the budget, at most 2,048 MB, unless
///   `VICTORY_CARD_WINDOWS_MB` says another.
///
/// The CPU's side of each window stays in the PC's memory. The card's memory
/// grows by what windows were left, 0.7-0.9 GB at most, which is that much room
/// the texture queue does not have.
pub(super) fn windows_room() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WINDOWS_ROOM"))
}

/// `VICTORY_INPLACE_CARD=1`: windows that would go in place get a card side
/// when there is room (see the window path of `loose`); read once.
pub(super) fn inplace_card() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_INPLACE_CARD"))
}

/// The default of [`window_card_most`] with [`windows_room`] on, in MiB: 18 % of
/// the card's budget, at most 2,048 (0 with it off or without the budget).
pub(super) fn window_room_default_mb(local_vram_budget: Option<u64>) -> u64 {
    match local_vram_budget.map(|b| b >> 20) {
        Some(mb) if windows_room() => (mb * 18 / 100).min(2048),
        _ => 0,
    }
}

/// The bytes of the card's memory the texture queue leaves free for card sides
/// of windows not made yet ([`windows_room`]; 0 with it off): the cap, at most
/// 1,024 MB (what was kept for buffers that never came once starved the
/// textures, see [`card_room_kept`]), less the title windows' card sides alive.
pub(crate) fn window_room_kept() -> u64 {
    if !windows_room() || !cards() {
        return 0;
    }
    const SEEN: u64 = 1 << 30;
    window_card_most().min(SEEN).saturating_sub(window_title_card_bytes())
}

/// The bytes of card sides the cap of [`window_card_most`] is held against.
pub(super) fn window_counted() -> u64 {
    if windows_room() { window_title_card_bytes() } else { WINDOW_CARD_BYTES.load(Ordering::Relaxed) }
}

thread_local! {
    /// Set while [`rebalance_hot`] makes a window for a swap: the bytes of
    /// card sides it takes from other windows when it is installed.
    /// (credit from victims, room that was free in the cap already.)
    pub(super) static HOT_MAKING: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

/// A buffer in the card's memory for a window of `size` bytes, if it is to
/// be there ([`window_card_most`]), and whether it is to be sent up whole
/// ([`card_for`]).
pub(super) fn window_card_for(size: u64) -> Option<(ID3D12Resource, bool)> {
    let there = window_room_for(size);
    if there.is_some() || !windows_own() || !cards() {
        return there;
    }
    // Two sides all the same, the card's in the PC's memory.
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.copy_buffer(size)?;
    WINDOW_CARD_BYTES.fetch_add(size, Ordering::Relaxed);
    Some((buffer, false))
}

/// The most bytes of windows outside buffers that lie in the card's memory
/// and are filled by the CPU through the bus (`VICTORY_WINDOWS_BAR_MB`; 0, the
/// default, none): one buffer (`D3D12_HEAP_TYPE_GPU_UPLOAD`), no CPU's side, no
/// copy to send and no list of changes, unlike [`window_card_most`]. The CPU
/// only writes them, as no shader is declared to write a window; if one were,
/// its snapshot and compare would read through the bus, right but slow. In a
/// captured frame the lists take 26 ms of the card instead of 29, the frame 32
/// instead of 36; filling them costs the CPU what it did.
///
/// Windows go there while a fifth of the card's budget is free, as with
/// [`window_room_for`], which this comes before.
pub(super) fn window_mapped_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_WINDOWS_BAR_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
            << 20;
        let vram_budget = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        if let Some(budget) = vram_budget
            && crate::residency::small_card(budget)
        {
            // On 8-10 GB cards, cap BAR-mapped windows to 1/8 of the VRAM
            // budget (~900 MiB on 8 GB) so `play-defaults.txt`'s 4096 MiB
            // does not fill the card and starve textures.
            let capped = asked.min(budget / 8);
            if capped < asked {
                tracing::info!(
                    vram_budget_mb = budget >> 20,
                    asked_mb = asked >> 20,
                    capped_mb = capped >> 20,
                    "small card: capping VICTORY_WINDOWS_BAR_MB to leave VRAM for textures"
                );
            }
            return capped;
        }
        asked
    })
}

/// Bytes alive of windows in card memory the CPU maps.
pub(super) static WINDOW_MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Whether the card's memory has room for a mapped window of `size` bytes,
/// given its budget and what is in use (`None`: not known): a fifth of the
/// budget stays free (a quarter on 8-10 GB cards). This is the second limit of
/// the budget of memory the CPU maps; the first is [`window_mapped_most`].
pub(super) fn mapped_room(video_memory: Option<(u64, u64)>, size: u64) -> bool {
    video_memory.is_none_or(|(budget, used)| {
        let share = if crate::residency::small_card(budget) { 75 } else { 80 };
        used.saturating_add(size) <= budget / 100 * share
    })
}

/// A buffer for a window of `size` bytes in card memory the CPU maps, if it is
/// to be there ([`window_mapped_most`]).
pub(super) fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let most = window_mapped_most();
    if most == 0 {
        return None;
    }
    let host = host()?;
    if !mapped_room(host.video_memory().map(|[budget, used, ..]| (budget, used)), size) {
        return None;
    }
    if WINDOW_MAPPED_BYTES.fetch_add(size, Ordering::Relaxed) + size > most {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let made = host.mapped_card_piece(size).or_else(|| host.mapped_card_buffer(size, true));
    if made.is_none() {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
    }
    made
}

/// Whether windows outside buffers have two sides too, so that submissions
/// in the air read the bytes they were prepared with (`VICTORY_WINDOWS_OWN=1`;
/// off by default: it takes the windows' bytes again, 3.3 GB in capture
/// replay2, and what changes in them under submissions in the air is what the
/// title's CPU writes, which it does not while they read it).
pub(super) fn windows_own() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOWS_OWN").is_some_and(|v| v == "1"))
}

/// [`window_card_for`] in the card's own memory.
pub(super) fn window_room_for(size: u64) -> Option<(ID3D12Resource, bool)> {
    let most = window_card_most();
    if most == 0 || !cards() {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // With `windows_room` the line is 97 hundredths of the budget, as for title
    // buffers (their room was kept), and the cap counts title windows only.
    let room = windows_room();
    // `VICTORY_HOT_ON_CARD`: a card side that [`rebalance_hot`] makes for a swap
    // names the bytes of card sides it takes from other windows
    // (`HOT_MAKING`). When they cover it, the swap adds nothing to what
    // windows hold on the card and is let past the room test's fifth (the
    // card sits past it, so none would ever move), but never past 97
    // hundredths of the budget; the card sides already let go and waiting to
    // drop ([`HOT_PENDING`]) are not counted against the cap, which is
    // checked against the windows that are left after the swap. No credit
    // and no pending, so no effect on any other ask, when the switch is off.
    let making = HOT_MAKING.with(|m| m.get());
    // (The room the plan found free in the cap counts as covering it too: a
    // swap paid partly or wholly by room that an earlier swap's victims left
    // adds no bytes to the cap either, and without this it was refused at
    // 80 hundredths where the card always sits.)
    let swap = making.is_some_and(|(credit, spare)| credit + spare >= size);
    let hundredths = if room || swap { 97 } else { 80 };
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 100 * hundredths
    {
        return None;
    }
    let held = window_counted();
    let (pending, credit) = match making {
        Some((credit, _)) => (HOT_PENDING.load(Ordering::Relaxed), credit),
        None => (0, 0),
    };
    if held.saturating_sub(pending + credit) + size > most {
        return None;
    }
    WINDOW_CARD_BYTES.fetch_add(size, Ordering::Relaxed);
    let buffer = host.card_buffer(size);
    if buffer.is_none() {
        WINDOW_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
    }
    buffer
}
