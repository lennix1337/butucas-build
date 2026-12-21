//! How much card memory textures and targets may take: the room rule, the targets kept, the terms and
//! the line of it in the stats (`room`, `blocks_room`, `targets_room_kept`, `room_terms`).
//! Runs on the list threads, the submit thread and the aside sweep.
//! Must not allocate; it only answers whether there is room.
//! Neighbours: `census.rs`, `hosted.rs`, `crate::cardmem`.

use super::*;

/// Unconditional host-texture floor for a given local VRAM budget (`None` when
/// the adapter does not report one): up to 2 GiB, capped at a quarter of the
/// reported budget so 4–6 GiB cards do not bypass the budget check early.
#[cfg(any(windows, test))]
pub(super) fn texture_floor_bytes(vram_budget: Option<u64>) -> u64 {
    const MAX_FLOOR: u64 = 2 << 30;
    match vram_budget {
        Some(budget) => MAX_FLOOR.min(budget / 4),
        None => MAX_FLOOR,
    }
}

/// Whether more host copies of textures the title fills may be made for
/// shaders that pick textures by index (`draw.rs` `heap_textures`): always
/// up to [`texture_floor_bytes`] bytes of them, beyond that while the card's
/// memory in use by this process is under nine tenths of the budget the system
/// gives it ([`room_percent`] says another share; `VICTORY_TEXTURE_BUDGET_MB`
/// sets a limit on those copies' bytes instead). Past the budget the system moves the card's memory into the PC's,
/// which ended runs 20 and 24.
#[cfg(windows)]
pub(crate) fn room(memory: Option<[u64; 4]>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    const WITHOUT_BUDGET: u64 = 4 << 30;
    static LIMIT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        let mb = std::env::var("VICTORY_TEXTURE_BUDGET_MB").ok()?;
        mb.trim().parse::<u64>().ok().map(|mb| mb << 20)
    });
    // (With the tiles of the copies made level by level, whose own bytes
    // count as none: `crate::tiles`.)
    let filled = KINDS[1].load(Relaxed) + crate::tiles::given_total();
    if let Some(limit) = limit {
        return filled < limit;
    }
    let floor = texture_floor_bytes(memory.map(|[budget, ..]| budget));
    if filled < floor {
        return true;
    }
    match memory {
        // What is kept for card copies of title buffers not made yet
        // (`crate::shadow::card_room_kept`) and for the render targets a
        // world makes in its first frame ([`targets_room_kept`]) counts as
        // used, and so does what the by-address arena has yet to take
        // (`crate::memory::arena_room_kept`).
        Some([budget, used, ..]) => {
            used.saturating_sub(crate::pool::texture_room()) + kept(budget) < room_line(budget)
        }
        None => filled < WITHOUT_BUDGET,
    }
}

/// Whether the texture queue may make new blocks of textures
/// (`crate::pool::only_holes`), by what is in use of the card with the free
/// bytes of the blocks: the same line as [`room`], which counts those bytes
/// as room (a texture that fits one is no new memory), where a block is new
/// memory. Past it textures picked by index are cut from free ranges only.
#[cfg(windows)]
pub(crate) fn blocks_room(memory: Option<[u64; 4]>) -> bool {
    match memory {
        Some([budget, used, ..]) => blocks_room_for(budget, used, kept(budget), room_percent()),
        None => true,
    }
}

/// What the texture queue and the sweep count as used of a card of `budget`
/// bytes that nothing holds yet: the room of card copies of title buffers,
/// of render targets and of the by-address arena's chunks not made yet.
#[cfg(windows)]
pub(super) fn kept(budget: u64) -> u64 {
    crate::shadow::card_room_kept()
        + crate::shadow::window_room_kept()
        + targets_room_kept(Some(budget))
        + crate::memory::arena_room_kept()
}

pub(crate) fn blocks_room_for(budget: u64, used: u64, kept: u64, percent: u64) -> bool {
    used + kept + crate::pool::texture_block_bytes() <= budget / 100 * percent
}

/// The bytes of the card's memory the texture queue leaves free for
/// render targets and other host copies the host itself writes that are
/// not made yet: `VICTORY_CARD_ROOM_FOR_TARGETS_MB` (3,072; 0: none, as
/// before) less what such copies hold now.
///
/// Measured (runs 193, 197, 198): 652 MB of them before the world, 2,255
/// to 2,352 MB right after its first frame, 2,800 to 3,100 MB two minutes
/// on, none of them idle (run 198's census). They are made with no room
/// test, in the same frame as the card copies of title buffers (762 MB),
/// after the texture queue has filled the card to its line with textures
/// written while the world loaded (7.3 GB of them at the first world frame
/// of run 193, of which 2.3 GB were let go again within 13 seconds). The
/// card then stood at 99 to 100.5 % of its budget, buffer copies were
/// turned down for good (31 of 95 made: the frame 355 ms where 95 give
/// 238), and the queue was refused from the first world frame on. With
/// their room kept, the queue stops that much earlier while the world
/// loads and gets it back as the targets are made.
///
/// On a small card ([`crate::residency::small_card`]) the default is 15 %
/// of `budget` (the card's, in bytes) instead, at most the 3,072 MB: with
/// DLSS the targets hold 1,037 MB (arrbase2-1126-2004, 960x540 to
/// 1920x1080), so 2,035 MB of a 12 GB card were kept for targets that never
/// came, and a fixed 3,072 MB would be 44 % of an 8 GB card's budget, every
/// byte of it counted as used by the texture queue ([`room`],
/// [`blocks_room`]) and by the sweep ([`let_go_idle`]).
#[cfg(windows)]
pub(crate) fn targets_room_kept(budget: Option<u64>) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    static ASKED: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        std::env::var("VICTORY_CARD_ROOM_FOR_TARGETS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
    });
    let small = budget.is_some_and(crate::residency::small_card);
    // Every host texture's bytes less those of the copies the title fills.
    let targets = HOST_TEXTURES[1].load(Relaxed).saturating_sub(KINDS[1].load(Relaxed));
    let most = targets_room_most(budget, asked, small);
    let settle = targets_settle_ms();
    if settle == 0 {
        return most.saturating_sub(targets);
    }
    // The targets' bytes at their last change of 64 MiB or more, and when
    // they last grew by that much.
    static GREW: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
    let now = crate::host::now_ms();
    let (last, since) = (GREW[0].load(Relaxed), GREW[1].load(Relaxed));
    let (last, since) = targets_seen(last, since, targets, now);
    GREW[0].store(last, Relaxed);
    GREW[1].store(since, Relaxed);
    targets_kept(most, targets, now.saturating_sub(since), settle)
}

/// `VICTORY_CARD_ROOM_FOR_TARGETS_SETTLE_MS=<ms>` (0, off, unless set): once
/// the world's targets are made (half of the reserve or more) and have not
/// grown by 64 MiB for that long, nothing is kept for them: at 1440p the
/// targets level off at 2.1-2.9 GB, and the rest of the 3,072 MB (990 MB at
/// the first world frame, 160-640 MB in play) stayed reserved for targets
/// that never came while thousands of textures waited for room (their
/// 2026-11-26 diag run 10:59:54: 8,722 MB in use + 836 MB kept for targets
/// against a line of 9,527 MB). The reserve comes back when the targets grow
/// by 64 MiB again. Their default is 20,000; here it is 0 until an A/B shows
/// it does not cost our own measured path anything.
#[cfg(any(windows, test))]
fn targets_settle_ms() -> u64 {
    static SETTLE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SETTLE.get_or_init(|| {
        std::env::var("VICTORY_CARD_ROOM_FOR_TARGETS_SETTLE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0)
    })
}

/// The bytes [`targets_room_kept`] keeps before any target is made: `asked`
/// MB (`VICTORY_CARD_ROOM_FOR_TARGETS_MB`, at most 8,192), else 3,072 MB, or
/// on a `small` card 15 % of `budget` if that is less.
#[cfg(any(windows, test))]
pub(super) fn targets_room_most(budget: Option<u64>, asked: Option<u64>, small: bool) -> u64 {
    const MOST: u64 = 3072 << 20;
    match (asked, budget) {
        (Some(mb), _) => mb.min(8192) << 20,
        (None, Some(budget)) if small => MOST.min(budget / 100 * 15),
        _ => MOST,
    }
}

/// [`targets_room_kept`]'s record of the targets' bytes (`last`) and of
/// when they last grew by 64 MiB (`since`, ms), with `targets` now: a fall
/// of 64 MiB lowers the record (so that growing back counts as growth), a
/// growth of 64 MiB raises it and restarts the clock.
#[cfg(any(windows, test))]
pub(super) fn targets_seen(last: u64, since: u64, targets: u64, now: u64) -> (u64, u64) {
    const STEP: u64 = 64 << 20;
    if targets >= last.saturating_add(STEP) {
        (targets, now)
    } else if targets.saturating_add(STEP) <= last {
        (targets, since)
    } else {
        (last, since)
    }
}

/// What [`targets_room_kept`] keeps of `most`: what the targets do not
/// hold yet, or nothing once they hold half of it or more and have not
/// grown for `settle` ms (`still_ms`; `settle` 0: always kept).
#[cfg(any(windows, test))]
pub(super) fn targets_kept(most: u64, targets: u64, still_ms: u64, settle: u64) -> u64 {
    if settle > 0 && targets >= most / 2 && still_ms >= settle {
        0
    } else {
        most.saturating_sub(targets)
    }
}

/// What [`room`] weighs now, in MB, for the log: the card's budget, its
/// use, the free part of the texture blocks, what is kept for card copies
/// of title buffers and for render targets, and the line. `None` without
/// the system's numbers, or under `VICTORY_TEXTURE_BUDGET_MB` (which
/// weighs the textures' own bytes instead).
#[cfg(windows)]
pub(crate) fn room_terms(memory: Option<[u64; 4]>) -> Option<[u64; 6]> {
    if std::env::var_os("VICTORY_TEXTURE_BUDGET_MB").is_some() {
        return None;
    }
    let [budget, used, ..] = memory?;
    Some(
        [
            budget,
            used,
            crate::pool::texture_room(),
            crate::shadow::card_room_kept(),
            targets_room_kept(Some(budget)),
            room_line(budget),
        ]
        .map(|bytes| bytes >> 20),
    )
}

/// [`room`] as it was at most a tenth of a second ago, for a question
/// asked of many textures a frame ([`room`] asks the system each time).
#[cfg(windows)]
pub(crate) fn room_lately() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    // The tenth of a second of the last asking, counted from 1, and its
    // answer in the lowest bit.
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tenth = crate::host::now_ms() / 100 + 1;
    let last = LAST.load(Relaxed);
    if last >> 1 == tenth {
        return last & 1 != 0;
    }
    let room = room(crate::host::host().and_then(|h| h.video_memory()));
    LAST.store((tenth << 1) | u64::from(room), Relaxed);
    room
}

/// The share of the card's budget, in percent, up to which host copies of
/// textures picked by index are made ([`room`]): 90 unless
/// `VICTORY_TEXTURE_ROOM_PERCENT` says another (50 to 97). At 90 about a
/// tenth of the budget, 1,020 MB of 10,200, stays unused while thousands of
/// textures wait (runs 170-174); the card copies of title buffers from
/// 1 MiB up take 449 MB more of the card than before (941 against 492),
/// and 94 gives the textures about that much back.
///
/// Unless that switch is set the line is [`line_for`] the budget instead.
#[cfg(windows)]
pub(crate) fn room_percent() -> u64 {
    static PERCENT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PERCENT.get_or_init(|| {
        std::env::var("VICTORY_TEXTURE_ROOM_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(90, |percent| percent.clamp(50, 97))
    })
}

/// The line [`room`] weighs the card's use against, in bytes of a budget
/// of `budget`: `VICTORY_TEXTURE_ROOM_PERCENT`'s share of it (90 % unless set),
/// or, with `VICTORY_ROOM_LINE=1` (their default, off here until an A/B),
/// [`line_for`] it: the budget less 768 MiB or 5 %, never under 90 %.
#[cfg(windows)]
pub(crate) fn room_line(budget: u64) -> u64 {
    static LINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *LINE.get_or_init(|| std::env::var_os("VICTORY_ROOM_LINE").is_some_and(|v| v == "1"))
        && std::env::var_os("VICTORY_TEXTURE_ROOM_PERCENT").is_none()
    {
        line_for(budget)
    } else {
        budget / 100 * room_percent()
    }
}

/// The budget less what is left free for the host's own needs that are
/// made with no room test (render target bursts, buffer copies, upload
/// buffers): 768 MiB or a twentieth of the budget, whichever is more; never
/// under 90 % of it. A flat 90 % left 1,060 MB of a 10,600 MB budget unused
/// while new textures waited (2026-11-26 16:52 run: "no room" at 9,526 to
/// 9,881 MB weighed against 9,519 to 9,583); this gives about 290 MB of it
/// to textures there, and keeps 90 % on cards of 7.5 GB or less.
#[cfg(any(windows, test))]
pub(super) fn line_for(budget: u64) -> u64 {
    budget.saturating_sub((768u64 << 20).max(budget / 20)).max(budget / 100 * 90)
}

/// For the card accounting line ([`card_accounting`]): the title texture
/// made for a view of memory at `address` with the resource description
/// `desc`, if there is one ([`texture_at`] makes it; this does not).
#[cfg(windows)]
pub(crate) fn placed_known(address: u64, desc: &[u32; 14]) -> Option<This> {
    // Without the filler words and with them: whichever `texture_at` keeps.
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    let map = PLACED_TEXTURES.read().unwrap_or_else(|e| e.into_inner());
    map.get(&(address, key)).or_else(|| map.get(&(address, *desc))).map(|&r| r as This)
}
