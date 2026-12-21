//! Card accounting and the idle sweep: what was never used or is gone, letting idle host textures
//! go, relocating sparse blocks, and the censuses of kept textures and targets.
//! Runs on the aside thread and the submit thread; counters are read by the stats line.
//! Must not stall the title: the sweep is bounded per frame.
//! Neighbours: `room.rs`, `host_texture.rs`, `crate::memcensus`.

use super::*;

/// For the card accounting line: whether title texture `this` has a host
/// copy now (2), had one that was let go and not made again (1), or never
/// had one (0); the bytes (its host copy's on the card, or without one
/// what its console layout takes in title memory); and where its title
/// memory is. `None` for buffers. Not a use of the texture.
#[cfg(windows)]
pub(crate) fn copy_state(this: This) -> Option<(u8, u64, u64)> {
    use std::sync::atomic::Ordering::Relaxed;
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER {
        return None;
    }
    let memory = r.data() as u64;
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    Some(match made.as_ref() {
        Some((host, _)) => (2, host.bytes, memory),
        None => (u8::from(r.host.gone.load(Relaxed)), footprint(&r.desc).map_or(0, |f| f.size), memory),
    })
}

/// One line of where the card's memory is and what the queue of textures
/// picked by index would need (`VICTORY_CARD_ACCOUNTING=1`; `draw.rs`
/// `card_accounting` says when, and hands over the queue's side: `room`
/// as the pass found it, `due` its counts, `never` and `gone` the memory
/// of the due textures without a host copy). The line holds
/// - the host copies of textures the title fills that are alive: how
///   many, their bytes, and the bytes of the levels whose title memory is
///   not mapped (a host copy is made with every level of the description;
///   a texture streaming in has its small levels only). A copy's bytes
///   are shared out to its levels by their texels, so that part is an
///   estimate;
/// - the due slots: how many, and their textures by what they have on
///   the card (a host copy alive: no card memory needed; never one; one
///   that was let go), with the bytes the last two would need and how
///   much of their memory is mapped now;
/// - the host copies let go, made again and made since the line before.
///
/// The textures are noted under the table's lock (their memory, their
/// description, their copy's bytes: about a millisecond for 18,000) and
/// the kernel is asked about their memory on a thread of its own, after
/// the lock is given back: one question for a texture that is all there
/// (up to 256 pages each; 18,000 textures of 5.5 GB are 1.4 million
/// pages, some 20,000 questions), one per level and array slice more for
/// one that is not. Not measured: a tenth to half a second is expected,
/// and the line says what it took. No line is begun while one is walking.
#[cfg(windows)]
pub(crate) fn card_accounting(room: bool, due: [u64; 5], never: Vec<(u64, u64)>, gone: Vec<(u64, u64)>) {
    use std::sync::atomic::Ordering::Relaxed;
    static WALKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    // Host copies let go and their bytes, made again and their bytes, and
    // made in all, at the line before.
    static BEFORE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
    if WALKING.swap(true, Relaxed) {
        return;
    }
    let began = std::time::Instant::now();
    // (The last: made level by level, its bytes are those of its tiles.)
    let mut copies: Vec<(usize, ResourceDesc, u64, bool)> = Vec::new();
    // Textures the title fills without a host copy: never one, one let go.
    let mut without = [0u64; 2];
    {
        let all = textures();
        for &at in all.iter() {
            // SAFETY: as in `let_go_idle`.
            let r = unsafe { &*(at as *const Resource) };
            if !fills(&r.desc) {
                continue;
            }
            let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
            match made.as_ref() {
                Some((host, _)) => copies.push(match &host.tiled {
                    Some(tiled) => (r.data() as usize, r.desc, tiled.given_bytes(), true),
                    None => (r.data() as usize, r.desc, host.bytes, false),
                }),
                None => without[usize::from(r.host.gone.load(Relaxed))] += 1,
            }
        }
    }
    let kinds = KINDS.each_ref().map(|k| k.load(Relaxed));
    let mut since = [0u64; 5];
    for ((slot, now), before) in since.iter_mut().zip([kinds[2], kinds[3], kinds[4], kinds[5], kinds[6]]).zip(&BEFORE) {
        *slot = now.saturating_sub(before.swap(now, Relaxed));
    }
    let video = crate::host::host().and_then(|h| h.video_memory());
    let noted_us = began.elapsed().as_micros() as u64;
    let walk = move || {
        fn texels(m: &texture::Mip) -> u64 {
            u64::from(m.width) * u64::from(m.height) * u64::from(m.depth)
        }
        let began = std::time::Instant::now();
        // Copies; their bytes; the bytes of levels not mapped; copies with
        // a level not mapped; with the largest level not mapped; with no
        // level mapped; copies without a console layout (not asked).
        let mut c = [0u64; 7];
        // Of the copies: made level by level, and the bytes of their tiles.
        let mut on_demand = [0u64; 2];
        for &(memory, desc, bytes, by_level) in &copies {
            c[0] += 1;
            c[1] += bytes;
            if by_level {
                on_demand[0] += 1;
                on_demand[1] += bytes;
                continue;
            }
            let Some(layout) = texture_layout(&desc).map(|t| t.planes[0].layout.clone()) else {
                c[6] += 1;
                continue;
            };
            if layout.size == 0 || crate::texture::committed(memory as *const u8, layout.size as usize) {
                continue;
            }
            c[3] += 1;
            // Every slice holds the whole chain: the levels of the tail in
            // its first block, the others after it from the smallest up
            // (`victory_formats::texture::Layout`).
            let mips = &layout.mips;
            let tail = (layout.first_tail_mip as usize).min(mips.len());
            let there = |from: u64, to: u64| {
                (0..u64::from(layout.slices)).all(|slice| {
                    let at = memory as u64 + slice * layout.slice_size + from;
                    crate::texture::committed(at as *const u8, (to - from) as usize)
                })
            };
            let all: u64 = mips.iter().map(texels).sum::<u64>().max(1);
            let (mut missing, mut any) = (0u64, false);
            for (level, m) in mips.iter().enumerate().take(tail) {
                let end = if level == 0 { layout.slice_size } else { mips[level - 1].offset };
                if end <= m.offset {
                    continue;
                }
                if there(m.offset, end) {
                    any = true;
                } else {
                    missing += texels(m);
                    c[4] += u64::from(level == 0);
                }
            }
            if tail < mips.len() {
                if there(0, layout.alignment.min(layout.slice_size).max(1)) {
                    any = true;
                } else {
                    missing += mips[tail..].iter().map(texels).sum::<u64>();
                }
            }
            c[2] += (u128::from(bytes) * u128::from(missing) / u128::from(all)) as u64;
            c[5] += u64::from(!any);
        }
        // Of the due textures without a host copy: how many; the bytes of
        // their memory; with all of it mapped, and those bytes; with part
        // of it mapped, and the bytes that are; with none of it mapped.
        let mapped = |list: &[(u64, u64)]| {
            let mut n = [0u64; 7];
            for &(at, len) in list {
                n[0] += 1;
                n[1] += len;
                let there = crate::texture::mapped_bytes(at as *const u8, len as usize);
                if len > 0 && there >= len {
                    n[2] += 1;
                    n[3] += len;
                } else if there > 0 {
                    n[4] += 1;
                    n[5] += there;
                } else {
                    n[6] += 1;
                }
            }
            n
        };
        let (never, gone) = (mapped(&never), mapped(&gone));
        let [budget_mb, used_mb] = video.map_or([0, 0], |v| [v[0] >> 20, v[1] >> 20]);
        let [copies_n, copies_mb, unmapped_mb, partly, largest, nothing, unknown] =
            [c[0], c[1] >> 20, c[2] >> 20, c[3], c[4], c[5], c[6]];
        let [without_never, without_gone] = without;
        let [due_slots, due_uploaded, due_other, alive_n, alive_mb] = [due[0], due[1], due[2], due[3], due[4] >> 20];
        let [never_n, never_mb, never_whole, never_whole_mb, never_part, never_part_mb, never_none] =
            [never[0], never[1] >> 20, never[2], never[3] >> 20, never[4], never[5] >> 20, never[6]];
        let [gone_n, gone_mb, gone_whole, gone_whole_mb, gone_part, gone_part_mb, gone_none] =
            [gone[0], gone[1] >> 20, gone[2], gone[3] >> 20, gone[4], gone[5] >> 20, gone[6]];
        let [let_go, let_go_mb, again, again_mb, made] = [since[0], since[1] >> 20, since[2], since[3] >> 20, since[4]];
        let walk_ms = began.elapsed().as_millis() as u64;
        let [by_level_n, by_level_mb] = [on_demand[0], on_demand[1] >> 20];
        tracing::info!(
            "card accounting: room {room}, the card {used_mb} MB in use of a budget of {budget_mb} MB; host copies of textures the title \
             fills: {copies_n} alive {copies_mb} MB, of which {unmapped_mb} MB are levels whose title memory is not mapped ({partly} copies \
             with such a level, {largest} of them the largest level, {nothing} with no level mapped; {unknown} without a console layout, not \
             asked); title textures without a host copy: {without_never} never had one, {without_gone} had one let go; due slots: \
             {due_slots} ({due_uploaded} uploaded before, {due_other} of nothing the title fills), their textures: {alive_n} with a host \
             copy alive ({alive_mb} MB, no card memory needed); {never_n} that never had one ({never_mb} MB of title memory: {never_whole} \
             all mapped {never_whole_mb} MB, {never_part} in part {never_part_mb} MB mapped, {never_none} not mapped); {gone_n} whose host \
             copy was let go ({gone_mb} MB: {gone_whole} all mapped {gone_whole_mb} MB, {gone_part} in part {gone_part_mb} MB mapped, \
             {gone_none} not mapped); since the line before: {let_go} host copies let go {let_go_mb} MB, {again} made again {again_mb} MB, \
             {made} made in all; noting took {noted_us} us on the frame's thread, the walk {walk_ms} ms on its own; of the host \
             copies {by_level_n} are made level by level and hold {by_level_mb} MB of tiles (in the MB alive, not in the levels not mapped)"
        );
        WALKING.store(false, Relaxed);
    };
    if std::thread::Builder::new().name("card accounting".into()).spawn(walk).is_err() {
        WALKING.store(false, Relaxed);
    }
}

/// Lets go of the host copies of textures the title fills that nothing
/// names any more: placed textures were never released (one host texture
/// per address and description ever viewed: 18,639 of them, 2.5 GB, after
/// nine minutes of run 24), nor those of texture objects before the title
/// released them. A host copy goes when
/// - the title fills the texture ([`fills`]) and the host never copied
///   into it: its contents are in title memory;
/// - only the resource holds it: no list not yet reset names it (a list
///   holds the copies of the textures it uses, `HostList::transition`);
/// - only the host copy holds the host texture: no descriptor slot views
///   it (a slot keeps what it views, `HostHeap::kept`), so no shader can
///   read it through a slot made earlier, by a table or by an index;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next use makes the host copy anew and uploads the title's memory
/// again (its staging state goes with it). The title resource stays: its
/// address is what views and lists name.
/// shortcut: [`host_resource`] hands out the host texture without holding
/// it; a thread that asked for it and has not yet recorded its use (which
/// makes the list or the slot hold it) is protected by that idle time alone.
/// Every caller uses it at once, within the title's call.
/// Called before a submission starts, by the thread that submits.
/// `VICTORY_TEXTURE_SWEEP=0` lets nothing go.
#[cfg(windows)]
pub(crate) fn let_go_idle() {
    use std::sync::atomic::Ordering::Relaxed;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_SWEEP").is_none_or(|v| v != "0")) {
        return;
    }
    // Copies replaced by ones with more levels, as any let go.
    {
        let mut replaced = REPLACED.lock().unwrap_or_else(|e| e.into_inner());
        let (gone, keep): (Vec<_>, Vec<_>) =
            replaced.drain(..).partition(|(at, _)| crate::host::long_ago(*at, 1000, IDLE_FRAMES));
        *replaced = keep;
        drop(replaced);
        for (_, made) in gone {
            crate::host::retire(made);
        }
    }
    // `VICTORY_SWEEP_SLOT_SHOWN=1` (off): first, the free dynamic slots of the
    // view heap let go of the textures they still show, so that the copies
    // below are held by their title slots alone (`descriptor::host`
    // `sweep_free_slots_on` says why title slots are not touched). Its look is
    // in the memory line (`copystat`); a copy let go that is needed again is
    // counted by "made again" there, as any other.
    if crate::descriptor::host::sweep_free_slots() {
        let _ = crate::descriptor::with_view_heap(|h| h.let_go_free_slots());
    }
    crate::descriptor::host::dynamic_line();
    relocate_from_sparse_blocks();
    let (idle_ms, most) = sweep_line(crate::host::host().and_then(|h| h.video_memory()));
    // For the trail (`crate::host::trail`): how many went, their bytes,
    // and the first one.
    let (mut went, mut bytes, mut first) = (0u64, 0u64, None);
    let unlocked = crate::texture::retire_unlocked();
    let mut retiring = Vec::new();
    let all = textures();
    // With a limit, the longest idle first.
    let mut by_age: Vec<(u64, usize)> = Vec::new();
    if most != u64::MAX {
        for &at in all.iter() {
            // SAFETY: as below.
            let r = unsafe { &*(at as *const Resource) };
            let used = r.host.used.load(Relaxed);
            if used != 0 && fills(&r.desc) && crate::host::long_ago(used, idle_ms, IDLE_FRAMES) {
                by_age.push((used & 0xffff_ffff, at));
            }
        }
        // From the emptiest blocks first, so that blocks empty and go back
        // to the system (`crate::pool::blocks_held`); the longest idle first
        // within each.
        let placed: Vec<usize> = by_age
            .iter()
            .map(|&(_, at)| {
                use windows::core::Interface;
                // SAFETY: as below.
                let r = unsafe { &*(at as *const Resource) };
                let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                made.as_ref().map_or(0, |(host, _)| host.texture.as_raw() as usize)
            })
            .collect();
        let mut keyed: Vec<(u64, u64, usize)> = crate::pool::blocks_held(&placed)
            .into_iter()
            .zip(&by_age)
            .map(|(held, &(used, at))| (held, used, at))
            .collect();
        keyed.sort_unstable();
        by_age = keyed.into_iter().map(|(_, used, at)| (used, at)).collect();
    }
    // Without one, while textures are kept for minutes, a part of them at
    // each look, the next one at the next: a play has over 100,000
    // (`VICTORY_TEXTURE_SWEEP=whole`: all each time, as before).
    const PART: usize = 8192;
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static WHOLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let whole = *WHOLE.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_SWEEP").is_some_and(|v| v == "whole"));
    let part = if most != u64::MAX {
        0
    } else if whole || idle_ms < 60_000 {
        usize::MAX
    } else {
        PART
    };
    let from = if part == PART { FROM.load(Relaxed) } else { 0 };
    let mut looked = 0;
    let began = std::time::Instant::now();
    for at in all.range(from..).take(part).copied().chain(by_age.iter().map(|&(_, at)| at)) {
        if bytes >= most {
            break;
        }
        looked += 1;
        if part == PART {
            FROM.store(if looked == PART { at + 1 } else { 0 }, Relaxed);
        }
        // SAFETY: a texture leaves the table before it is freed, under the
        // lock held here (`Drop for Resource`).
        let r = unsafe { &*(at as *const Resource) };
        // (Without its lock first: most were used lately or have none.)
        let used = r.host.used.load(Relaxed);
        if used == 0 || !fills(&r.desc) || !crate::host::long_ago(used, idle_ms, IDLE_FRAMES) || crate::texture::host_wrote(at) {
            continue;
        }
        let mut staging = None;
        let gone = {
            let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
            let idle = made.as_ref().is_some_and(|(host, _)| {
                crate::host::long_ago(r.host.used.load(Relaxed), idle_ms, IDLE_FRAMES)
                    && std::sync::Arc::strong_count(host) == 1
                    && crate::host::references(&host.texture) == 1
            });
            if idle {
                // Under the lock: the next use must not find the staging
                // state of the texture let go (it says "uploaded").
                if unlocked {
                    staging = crate::texture::unstage(at as This);
                } else {
                    crate::texture::unstage(at as This);
                }
                r.host.wanted.store(u32::MAX, Relaxed);
                note_texture_changed();
                made.take()
            } else {
                None
            }
        };
        if let Some((host, _)) = gone {
            r.host.gone.store(true, Relaxed);
            KINDS[2].fetch_add(1, Relaxed);
            KINDS[3].fetch_add(host.bytes, Relaxed);
            went += 1;
            bytes += host.bytes;
            if first.is_none() {
                first = Some(at);
            }
            if unlocked {
                retiring.push((staging, host));
            } else {
                crate::host::retire(host);
            }
        }
    }
    if unlocked {
        // No title resource pointer is used from here on. The detached
        // owners remain alive and enter the same retirement path in sweep
        // order, after releasing the registry's lock.
        drop(all);
        for (staging, host) in retiring {
            drop(staging);
            crate::host::retire(host);
        }
    }
    SWEPT_US[0].fetch_add(1, Relaxed);
    SWEPT_US[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    SWEPT_US[2].fetch_max(began.elapsed().as_micros() as u64, Relaxed);
    if went > 0 {
        crate::host::trail_sweep(|| {
            format!(
                "sweep: {went} host copies of textures the title fills let go ({} KiB), each held by its title texture alone (no list, no slot); the first: title texture {:#x}",
                bytes >> 10,
                first.unwrap_or(0)
            )
        });
    }
}

/// Since the start: host copies made again to leave a sparse block of the
/// pool, their bytes, and the looks that found sparse blocks.
#[cfg(windows)]
pub(crate) static RELOCATED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// `VICTORY_POOL_RELOCATE=<percent>` (off by default, read once in
/// `crate::pool::relocate_line`): the host copies of textures the title fills
/// that lie in a block of textures holding under that share of it are let go
/// of by the texture, and made again where the pool puts them (a fuller
/// block, `Pool::avoid_below`), so that the sparse blocks empty and go back
/// to the system. The sweep cannot do this for a copy a title slot shows (the
/// census of runs vram2 and sweep1: all but a few of the copies held by a
/// slot, 1.9 to 2.1 GB of holes in 64 MiB blocks, 29 blocks under half full
/// holding 0.47 GB of textures): the old copy goes into [`REPLACED`], the
/// slots keep showing it, and once the new copy's upload has run they are
/// made from it (the path of a copy with more levels: `grown`,
/// `crate::descriptor::host::levels_changed_after`). The slots are asked for
/// again through `levels_waiting`, which runs only while the card has room,
/// so it is not done while it has none.
///
/// Bytes: each moved copy is read from title memory and uploaded once more
/// (over the bus, as when the texture was first made), 32 MiB a look at
/// most, a look every 250 ms and only while a sparse block exists; none
/// twice in a minute. Runs on the thread that sweeps. Copies a list holds, a
/// host write into, or with levels left out ([`HostTexture::base`]) are left
/// alone, and so are copies nothing but the texture holds (the sweep's).
#[cfg(windows)]
pub(crate) fn relocate_from_sparse_blocks() {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::core::Interface;
    const PART: usize = 8192;
    const BYTES_A_LOOK: u64 = 32 << 20;
    const AGAIN_MS: u64 = 60_000;
    let line = crate::pool::relocate_line();
    if line == 0 {
        return;
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let now = crate::host::now_ms();
    if now < NEXT.load(Relaxed) {
        return;
    }
    NEXT.store(now + 250, Relaxed);
    if crate::pool::sparse_blocks().0 == 0 || !room(crate::host::host().and_then(|h| h.video_memory())) {
        return;
    }
    RELOCATED[2].fetch_add(1, Relaxed);
    let all = textures();
    let (mut looked, mut last) = (0, 0);
    // The title texture and the host copy's address, of those that may go.
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for &at in all.range(FROM.load(Relaxed)..).take(PART) {
        looked += 1;
        last = at;
        // SAFETY: a texture leaves the table before it is freed, under the
        // lock held here (`Drop for Resource`).
        let r = unsafe { &*(at as *const Resource) };
        let moved = r.host.moved.load(Relaxed);
        if !r.host.placed.load(Relaxed)
            || r.host.used.load(Relaxed) == 0
            || !fills(&r.desc)
            || (moved != 0 && !crate::host::long_ago(moved, AGAIN_MS, 1))
            || crate::texture::host_wrote(at)
        {
            continue;
        }
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((host, _)) = made.as_ref()
            && host.base == 0
            && host.filled
            && host.tiled.is_none()
            && std::sync::Arc::strong_count(host) == 1
            // Held by a slot (else the sweep's).
            && crate::host::references(&host.texture) > 1
        {
            candidates.push((at, host.texture.as_raw() as usize));
        }
    }
    FROM.store(if looked == PART { last + 1 } else { 0 }, Relaxed);
    let raws: Vec<usize> = candidates.iter().map(|c| c.1).collect();
    let mut bytes = 0u64;
    for ((at, raw), held) in candidates.into_iter().zip(crate::pool::blocks_held(&raws)) {
        if held == 0 || held >= line {
            continue;
        }
        if bytes >= BYTES_A_LOOK {
            break;
        }
        // SAFETY: as above.
        let r = unsafe { &*(at as *const Resource) };
        let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        let same = made
            .as_ref()
            .is_some_and(|(host, _)| host.texture.as_raw() as usize == raw && std::sync::Arc::strong_count(host) == 1);
        if !same {
            continue;
        }
        // Under the lock, as in `want_level`: the next use must not find the
        // staging state of the copy let go (it says "uploaded").
        crate::texture::unstage(at as This);
        r.host.grown.store(true, Relaxed);
        r.host.moved.store(crate::host::moment(), Relaxed);
        if let Some(old) = made.take() {
            note_texture_changed();
            bytes += old.0.bytes;
            RELOCATED[0].fetch_add(1, Relaxed);
            RELOCATED[1].fetch_add(old.0.bytes, Relaxed);
            REPLACED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::host::moment(), old));
        }
        drop(made);
        crate::descriptor::host::levels_waiting(r.data() as u64);
    }
}

/// Frames a host copy [`let_go_idle`] lets go must have been idle for,
/// beside its milliseconds ([`sweep_line`]).
#[cfg(windows)]
const IDLE_FRAMES: u64 = 4;

/// How long a host copy of a texture the title fills must have been idle
/// for [`let_go_idle`] to let it go (ms), and how many bytes go at most in
/// one look, by the card's memory (`memory`: `Host::video_memory`).
#[cfg(windows)]
fn sweep_line(memory: Option<[u64; 4]>) -> (u64, u64) {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let keep = *KEEP
        .get_or_init(|| !matches!(std::env::var("VICTORY_TEXTURE_KEEP").as_deref(), Ok("0") | Ok("1")));
    match memory {
        Some([budget, used, ..]) if keep => {
            // The holes in the blocks of textures count: neither targets nor
            // buffers can use them, and while they were taken off a card of
            // 12 GB stood at its budget, paging, with 3 GB of them.
            if room_line(budget) != budget / 100 * room_percent() {
                // Their rule (`VICTORY_ROOM_LINE=1`): around the queue's line.
                let used = used.saturating_sub(crate::pool::texture_room()) + kept(budget);
                crate::host::vram_keep_below(budget, used, room_line(budget))
            } else {
                crate::host::vram_keep(budget, used + kept(budget))
            }
        }
        _ => (crate::host::vram_idle_ms(memory), u64::MAX),
    }
}

/// For the memory line: the host copies of textures the title fills that
/// are on the card, by the first thing of these that keeps [`let_go_idle`]
/// from letting them go (a count and the bytes of each): a list holds the
/// copy; a descriptor slot (or another holder) holds its host texture;
/// it was used within the sweep's idle time ([`sweep_line`]); the host
/// copied into it (never let go); nothing (the sweep lets it go when the
/// card is over its line). Then the sweep's idle time in ms and the bytes
/// it lets go at most in one look (`u64::MAX`: as many as are idle).
/// The sweep cannot take the first four, so a card of 8 GB comes down no
/// lower than they and the holes in their blocks: a block of textures goes
/// back to the system only once every texture in it has gone.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn kept_census() -> ([[u64; 2]; 5], u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let (idle_ms, most) = sweep_line(crate::host::host().and_then(|h| h.video_memory()));
    let mut by = [[0u64; 2]; 5];
    let all = textures();
    for &at in all.iter() {
        // SAFETY: as in `let_go_idle`.
        let r = unsafe { &*(at as *const Resource) };
        if !fills(&r.desc) {
            continue;
        }
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        let Some((host, _)) = made.as_ref() else {
            continue;
        };
        let why = if std::sync::Arc::strong_count(host) > 1 {
            0
        } else if crate::host::references(&host.texture) > 1 {
            1
        } else if r.host.used.load(Relaxed) == 0 || !crate::host::long_ago(r.host.used.load(Relaxed), idle_ms, IDLE_FRAMES)
        {
            2
        } else if crate::texture::host_wrote(at) {
            3
        } else {
            4
        };
        by[why][0] += 1;
        by[why][1] += host.bytes;
    }
    (by, idle_ms, most)
}

/// Since the start: looks of [`let_go_idle`], their microseconds, and the
/// longest one's.
#[cfg(windows)]
pub(crate) static SWEPT_US: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// For the memory line: the host copies the sweep never lets go
/// ([`let_go_idle`] takes only copies of textures the title fills that the
/// host never copied into), by what would say they are dead weight. A
/// count and the bytes (twins included) of: the copies the host renders to
/// or writes; of them, those whose title memory is not mapped now (its
/// first page); those nothing has used for 30 seconds and 60 frames and
/// that no list and no slot holds; those that are both; the copies of
/// textures the title fills that the host copied into; and, of the first,
/// the placed ones. Render-target copies grew from 2,319 MB at the world's
/// first frame to 3,075 MB 150 s later in run 197 and never shrank, while
/// 26,517 copies of filled textures were let go to stay under the card's
/// line.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn targets_census() -> [u64; 12] {
    use std::sync::atomic::Ordering::Relaxed;
    let mut c = [0u64; 12];
    let all = textures();
    for &at in all.iter() {
        // SAFETY: as in `let_go_idle`.
        let r = unsafe { &*(at as *const Resource) };
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        let Some((host, twin)) = made.as_ref() else {
            continue;
        };
        let copied_into = host.filled && crate::texture::host_wrote(at);
        if host.filled && !copied_into {
            continue;
        }
        let bytes = host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
        let mut add = |i: usize| {
            c[i] += 1;
            c[i + 1] += bytes;
        };
        if copied_into {
            add(8);
            continue;
        }
        add(0);
        let placed = r.host.placed.load(Relaxed);
        // Its first page: what is there of a texture starts there.
        let unmapped = placed && !crate::texture::committed(r.data().cast_const(), 1);
        let idle = crate::host::long_ago(r.host.used.load(Relaxed), 30_000, 60)
            && std::sync::Arc::strong_count(host) == 1
            && crate::host::references(&host.texture) == 1;
        if unmapped {
            add(2);
        }
        if idle {
            add(4);
        }
        if unmapped && idle {
            add(6);
        }
        if placed {
            add(10);
        }
    }
    c
}

/// For the memory line: title textures with a host copy the host renders
/// to or writes and those copies' bytes (twins included); title textures
/// without a host copy and the bytes of title memory they are; host copies
/// of textures the title fills and their bytes; of all title textures,
/// the placed ones with a host copy; the bytes of the twins alone (the
/// layer's own: the console has no second texture for a depth texture
/// shaders write); and, of the host copies of placed textures the title
/// fills, the bytes of those whose title memory is not mapped any more and
/// of those a descriptor slot still shows (the card holds a texture the
/// title has given up for as long as a slot shows it). The last two are
/// estimates from every 16th such texture: asking Windows about the memory
/// of all 16,000 takes too long.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn census() -> [u64; 10] {
    const EVERY: u64 = 16;
    let mut count = [0u64; 10];
    let mut placed_filled = 0u64;
    let all = textures();
    for &at in all.iter() {
        // SAFETY: as in `let_go_idle`.
        let r = unsafe { &*(at as *const Resource) };
        let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        match made.as_ref() {
            Some((host, twin)) => {
                let kind = if host.filled { 4 } else { 0 };
                count[kind] += 1;
                count[kind + 1] += host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes);
                count[7] += twin.as_ref().map_or(0, |t| t.colour.bytes);
                let placed = r.host.placed.load(std::sync::atomic::Ordering::Relaxed);
                if placed {
                    count[6] += 1;
                }
                if placed && host.filled {
                    placed_filled += 1;
                    // Its first page: a texture's smallest mips lie there,
                    // and are mapped first and unmapped last.
                    if placed_filled.is_multiple_of(EVERY) && !crate::texture::committed(r.data().cast_const(), 1) {
                        count[8] += host.bytes * EVERY;
                        if crate::host::references(&host.texture) > 1 {
                            count[9] += host.bytes * EVERY;
                        }
                    }
                }
            }
            None => {
                count[2] += 1;
                count[3] += footprint(&r.desc).map_or(0, |f| f.size);
            }
        }
    }
    count
}

/// What `victory-hle`, which maps the title's physical pages
/// (`XMemMapPhysicalPages`), says is mapped in `[from, to)` now: for each
/// 64 KiB page of title memory there that shows a physical page, its
/// address and that page as two numbers (its section and its place there),
/// the same for one physical page at every address it is mapped at.
/// `false`, with nothing listed, where it cannot say now without waiting.
/// From VODKA ce75e9b (`regions::MappedPages`), GPL-3.0-or-later.
#[cfg(windows)]
pub type MappedPages = fn(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool;

#[cfg(windows)]
static MAPPED_PAGES: std::sync::OnceLock<MappedPages> = std::sync::OnceLock::new();

/// `victory-hle` gives the way to ask what physical pages are mapped where
/// ([`MappedPages`]), for [`alias_census`]. Call before the title runs.
#[cfg(windows)]
pub fn alias_pages_from(pages: MappedPages) {
    let _ = MAPPED_PAGES.set(pages);
}

/// `VICTORY_ALIAS_CENSUS=1` (off: a diagnostic, nothing changes when it is
/// unset; read once): once per 10 s, from the sweep, one line that answers
/// whether host copies of the title's render targets could share memory
/// (the premise of VODKA's alias-pool sharing, `poolheap.rs`, GPL-3.0-or-later):
/// how many textures the host renders to or writes have a host copy, the
/// bytes of those copies (twins included), the 64 KiB pages of title memory
/// under them that show a physical page now, the distinct physical pages
/// among those, their bytes and the ratio of those bytes to the copies'.
/// A ratio well under 1 is what sharing would win; near 1, nothing. The
/// title maps one physical page under several resources whose passes do not
/// overlap, so the same page is counted once however many textures show it.
/// Runs on the thread of the sweep; per texture one query of the mapping
/// table, which is never waited for (a busy table leaves that texture out,
/// counted in `unknown`).
#[cfg(windows)]
pub(crate) fn alias_census() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_ALIAS_CENSUS").is_some_and(|v| v == "1")) {
        return;
    }
    let now = crate::host::now_ms();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now.saturating_add(10_000), Relaxed, Relaxed).is_err() {
        return;
    }
    let Some(pages) = MAPPED_PAGES.get() else {
        tracing::info!("alias census: victory-hle gave no way to ask which physical pages are mapped");
        return;
    };
    const PAGE: u64 = 64 << 10;
    let (mut count, mut bytes, mut unknown, mut shown) = (0u64, 0u64, 0u64, 0u64);
    let mut distinct = std::collections::HashSet::<[usize; 2]>::new();
    let mut found = Vec::new();
    // The addresses and sizes are read under the table's lock and the
    // mapping table asked after it, so the two locks are never held together.
    let spans: Vec<(usize, u64, u64)> = {
        let all = textures();
        all.iter()
            .filter_map(|&at| {
                // SAFETY: as in `let_go_idle`.
                let r = unsafe { &*(at as *const Resource) };
                let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                let (host, twin) = made.as_ref()?;
                if host.filled {
                    return None;
                }
                let span = footprint(&r.desc).map_or(0, |f| f.size);
                Some((r.data() as usize, span, host.bytes + twin.as_ref().map_or(0, |t| t.colour.bytes)))
            })
            .collect()
    };
    for (start, span, host_bytes) in spans {
        count += 1;
        bytes += host_bytes;
        found.clear();
        if span == 0 || !pages(start, start.saturating_add(span as usize), &mut found) {
            unknown += 1;
            continue;
        }
        shown += found.len() as u64;
        distinct.extend(found.iter().map(|&(_, page)| page));
    }
    let physical = distinct.len() as u64 * PAGE;
    tracing::info!(
        textures = count,
        unknown,
        target_mb = bytes >> 20,
        title_pages_shown = shown,
        title_pages_mb = (shown * PAGE) >> 20,
        distinct_physical_pages = distinct.len(),
        distinct_physical_mb = physical >> 20,
        ratio = format_args!("{:.3}", if bytes == 0 { 0.0 } else { physical as f64 / bytes as f64 }),
        frame = crate::frame::current(),
        "alias census: host copies of targets against the distinct physical title pages under them (VICTORY_ALIAS_CENSUS)"
    );
}
