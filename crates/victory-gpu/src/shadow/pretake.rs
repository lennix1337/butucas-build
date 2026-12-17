//! The first whole copy of big buffers while the title loads (`pretake`), the
//! census lines and the candidates the pump may update.
//! Runs on `victory-pretake` and the submit thread once per frame.
//! Guards rule 1 by taking early only what the title has finished writing.
//! Neighbours: `update`, `lookup`.

use super::*;

/// Whether `VICTORY_PRETAKE=1` (off by default, read once): a thread below
/// normal priority takes the first copy of title memory into the copies in the
/// card's memory while the title loads, so that the first world frame's
/// refreshes find those pages taken and copy only what was written since.
/// What it moves is what that frame would have moved (one hop, title memory
/// to the copy's CPU side, and from there to the card by the next
/// submission's send), only earlier and on another thread: pages written
/// again later are copied again, so a wrong guess costs bandwidth, never
/// bytes. Not the steady-state warm (`VICTORY_HEAP_WARM`, findings "Measured
/// and not worth it") that made copies ahead: this takes the bytes of copies
/// that exist, and stops after [`pretake_budget`]. `VICTORY_PRETAKE_MB=<n>`
/// bounds the bytes (default 768), `VICTORY_PRETAKE_MAX_KB=<n>` the longest
/// copy it takes (default 16384).
pub(crate) fn pretake_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRETAKE").is_some_and(|v| v == "1"))
}

/// The size of the pieces [`Shadow::pretake`] takes a copy in, in bytes, with
/// `VICTORY_PRETAKE_PIECES=<kb>` (read once, so not A/B-able; 0 and unset:
/// off, and a copy longer than `VICTORY_PRETAKE_MAX_KB` is left alone as
/// before; `1` is read as 4096). It lets the thread take the first part of the
/// big copies, which a copy-wide limit leaves to the first world frame's
/// refreshes, without a declaration of shader writes ever waiting for more
/// than one piece.
pub(super) fn pretake_pieces() -> usize {
    static KB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *KB.get_or_init(|| match std::env::var("VICTORY_PRETAKE_PIECES").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        None | Some(0) => 0,
        Some(1) => 4096 << 10,
        Some(kb) => kb.clamp(64, 16384) << 10,
    })
}

/// Bytes [`Shadow::pretake`] took of copies found not to be watched.
pub(super) static PRETAKE_UNWATCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The bytes [`pretake_on`]'s thread may take in all.
pub(super) fn pretake_budget() -> u64 {
    static MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MB.get_or_init(|| std::env::var("VICTORY_PRETAKE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(768) << 20)
}

/// Called once a frame by the title's present: starts the pretake thread when
/// the switch is on. The thread walks the copies in the card's memory in the
/// order they were made, takes each once, and sleeps while there are none new.
pub(crate) fn pretake_per_frame() {
    if !pretake_on() {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let made = std::thread::Builder::new().name("victory-pretake".into()).spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};
            let priority = |p| {
                // SAFETY: the calling thread's own priority.
                unsafe { SetThreadPriority(GetCurrentThread(), p) };
            };
            let most_kb = std::env::var("VICTORY_PRETAKE_MAX_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(16384);
            priority(THREAD_PRIORITY_BELOW_NORMAL);
            let (mut seen, mut taken, mut copies, mut ms) = (std::collections::HashSet::<u64>::new(), 0u64, 0u64, 0u128);
            let mut last_said = (0u64, std::time::Instant::now());
            let mut said_full = false;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
                // Weak handles only, by id (the list is compacted from time
                // to time, so a position would skip copies); each is upgraded
                // alone below so that a copy let go is not kept alive here.
                let fresh: Vec<(u64, std::sync::Weak<Shadow>)> = {
                    let all = CARDED.lock().unwrap_or_else(|e| e.into_inner());
                    all.iter().filter_map(|w| w.upgrade().map(|s| (s.id, w.clone()))).filter(|(id, _)| !seen.contains(id)).collect()
                };
                for (id, weak) in fresh {
                    seen.insert(id);
                    if taken >= pretake_budget() {
                        if !said_full {
                            said_full = true;
                            tracing::info!(
                                copies,
                                mb = taken >> 20,
                                ms = ms as u64,
                                "pretake (VICTORY_PRETAKE): the byte budget is used, the first refreshes of later copies are the front's"
                            );
                        }
                        break;
                    }
                    let Some(shadow) = weak.upgrade() else {
                        continue;
                    };
                    // Normal priority for the copy: it holds locks the
                    // submission wants.
                    priority(THREAD_PRIORITY_NORMAL);
                    let began = std::time::Instant::now();
                    let pieces = pretake_pieces();
                    // With pieces the limit is what is left of the budget,
                    // not the longest copy.
                    let most = if pieces == 0 { most_kb << 10 } else { pretake_budget().saturating_sub(taken) as usize };
                    let bytes = shadow.pretake(most, pieces);
                    priority(THREAD_PRIORITY_BELOW_NORMAL);
                    drop(shadow);
                    if bytes > 0 {
                        taken += bytes as u64;
                        copies += 1;
                        ms += began.elapsed().as_millis();
                    }
                }
                // Without a budget ever used the switch would leave no trace:
                // say the totals when they moved, at most every 10 s.
                if taken != last_said.0 && last_said.1.elapsed() >= std::time::Duration::from_secs(10) {
                    last_said = (taken, std::time::Instant::now());
                    tracing::info!(
                        copies,
                        mb = taken >> 20,
                        ms = ms as u64,
                        unwatched_mb = PRETAKE_UNWATCHED.load(Ordering::Relaxed) >> 20,
                        "pretake (VICTORY_PRETAKE): taken so far"
                    );
                }
            }
        });
        if made.is_err() {
            tracing::warn!(id = "E-GPU-PRETAKE-THREAD", "the pretake thread could not be started (VICTORY_PRETAKE)");
        }
    });
}


/// The memory census (`VICTORY_MEM_CENSUS`): host copies by kind, with recorded reads of their CPU side. Kinds: "two-sided" (the
/// CPU side in the PC's memory, the card side in the card's), "BAR window" (card memory the CPU maps: commit, not RAM),
/// "in place" (no copy), "window", "buffer" (the copy is PC memory the card reads over the bus).
/// Only note_read sites are counted; readers through card_data and GPU reads are not, so zero is not proof of no use.
pub(crate) fn census_lines() -> Vec<String> {
    let mut all: Vec<Arc<Shadow>> = Vec::new();
    all.extend(BUFFERS.read().unwrap_or_else(|e| e.into_inner()).values().filter_map(|e| e.shadow.clone()));
    all.extend(LOOSE.read().unwrap_or_else(|e| e.into_inner()).values().cloned());
    all.extend(EXACT.lock().unwrap_or_else(|e| e.into_inner()).1.values().map(|(s, _)| s.clone()));
    all.sort_unstable_by_key(|s| Arc::as_ptr(s) as usize);
    all.dedup_by_key(|s| Arc::as_ptr(s) as usize);
    let kind = |s: &Shadow| -> &'static str {
        if s.place.is_some() {
            "in place"
        } else if s.card.is_some() {
            "two-sided"
        } else if s.mapped {
            "BAR window"
        } else if s.window {
            "window"
        } else {
            "buffer"
        }
    };
    // kind -> (copies, bytes, CPU read recorded (copies, bytes), recorded after 30 s (copies, bytes), no read recorded and older than 30 s (copies, bytes))
    #[derive(Default)]
    struct Row {
        n: u64,
        bytes: u64,
        read: (u64, u64),
        late: (u64, u64),
        quiet: (u64, u64),
    }
    let mut rows: std::collections::BTreeMap<&str, Row> = Default::default();
    let mut by_site = [(0u64, 0u64); 12];
    let mut big = Vec::new();
    for s in &all {
        let row = rows.entry(kind(s)).or_default();
        let (reads, late) = (s.reads.load(Ordering::Relaxed), s.late_reads.load(Ordering::Relaxed));
        let old = crate::host::long_ago(s.born, 30_000, 0);
        row.n += 1;
        row.bytes += s.len;
        if reads != 0 {
            row.read.0 += 1;
            row.read.1 += s.len;
        }
        if late != 0 {
            row.late.0 += 1;
            row.late.1 += s.len;
        }
        if old && reads == 0 {
            row.quiet.0 += 1;
            row.quiet.1 += s.len;
        }
        for (i, site) in by_site.iter_mut().enumerate() {
            if reads & 1 << i != 0 {
                site.0 += 1;
                site.1 += s.len;
            }
        }
        if s.len >= 64 << 20 {
            let names: Vec<&str> = (0..12).filter(|i| reads & 1 << i != 0).map(|i| crate::memcensus::SITES[i]).collect();
            big.push(format!("{:#x}+{} MB {}: recorded CPU reads by [{}]", s.start, s.len >> 20, kind(s), names.join(", ")));
        }
    }
    let mb = |b: u64| b >> 20;
    let kinds: Vec<String> = rows
        .iter()
        .map(|(k, r)| {
            format!(
                "{k}: {} copies {} MB, CPU read recorded {} ({} MB), after 30 s of life {} ({} MB), no CPU read recorded and over 30 s old {} ({} MB)",
                r.n, mb(r.bytes), r.read.0, mb(r.read.1), r.late.0, mb(r.late.1), r.quiet.0, mb(r.quiet.1)
            )
        })
        .collect();
    let sites: Vec<String> = by_site
        .iter()
        .enumerate()
        .filter(|(_, s)| s.0 > 0)
        .map(|(i, s)| format!("{}: {} copies {} MB", crate::memcensus::SITES[i], s.0, mb(s.1)))
        .collect();
    let (idle_count, idle_capacity, idle_largest) = snapshot_pool_stats(&POOL.lock().unwrap_or_else(|e| e.into_inner()));
    vec![
        format!("shadow snapshot pool: idle_count={idle_count} idle_capacity_bytes={idle_capacity} idle_largest_bytes={idle_largest} proactive_sweep_dropped_count={} proactive_sweep_dropped_capacity_bytes={} (Vec capacity, not OS commit; excludes live snapshots)", SNAPSHOT_SWEEP[0].load(Ordering::Relaxed), SNAPSHOT_SWEEP[1].load(Ordering::Relaxed)),
        format!("host copies by kind: recorded CPU read sites only, excludes other CPU and GPU reads; {}", kinds.join("; ")),
        format!("host copies with a CPU read recorded by site, ever: {}", sites.join("; ")),
        format!("host copies of 64 MiB and more: {}", big.join("; ")),
    ]
}

/// For the write-behind pump: each window copy of title memory once, cloned
/// under the map's lock (so that [`let_go_idle`], which needs the lock and
/// finds more than one holder, does not let it go meanwhile), those the pump
/// may copy ahead ([`Shadow::pump_view`] later says for which span).
pub(crate) fn pump_candidates() -> Vec<Arc<Shadow>> {
    let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
    let mut all: Vec<Arc<Shadow>> =
        map.values().filter(|s| s.place.is_none() && s.window && !s.written() && !s.declared.load(Ordering::Relaxed)).cloned().collect();
    drop(map);
    all.sort_unstable_by_key(|s| Arc::as_ptr(s) as usize);
    all.dedup_by_key(|s| Arc::as_ptr(s) as usize);
    all
}
