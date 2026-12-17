//! Giving back what copies hold when idle: the counters of windows in use,
//! `let_go_idle` and the batching of the shadows it frees.
//! Runs on the sweep once a second (submit thread). Guards the memory budget
//! (docs/render/07). Neighbours: `shadow_keep`, `lookup`, `host::retire_queue`.

use super::*;

/// Copies of windows outside buffers let go since the start, and their
/// bytes.
pub(super) static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory line: the windows let go since the start and their
/// bytes, and of the bytes of the windows alive, how many lie between the
/// lowest and the highest address ever asked for in each.
#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

/// For the memory line, of the windows alive: the bytes of their pages
/// ever copied from title memory (the rest of each window is memory the
/// host zeroed and nothing read: what a window made no bigger than what is
/// read would not hold); the windows a descriptor slot shows and their
/// bytes (they stay until the title writes the slot again); the windows a
/// list or a pass over the heap holds and their bytes; the windows asked
/// for without a length (root views, which keep the 4 MiB grid) and their
/// bytes; the window grid in bytes ([`window`]); the windows no page of
/// which was ever copied, their bytes, and the bytes of the pages never
/// copied of the other windows.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 11] {
    let mut out = [0u64; 11];
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let copied = s.copied.lock().unwrap_or_else(|e| e.into_inner());
        let pages = copied.iter().filter(|&&at| at != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        // Windows nothing was ever copied into (a view made, nothing read
        // through it), and the pages never copied of the others.
        if pages == 0 {
            out[8] += 1;
            out[9] += s.len;
        } else {
            out[10] += s.len.saturating_sub(pages * PAGE as u64);
        }
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out[7] = window();
    out
}

/// Where the windows outside buffers live now, by the side shaders read
/// (diagnostics line "windows by where shaders read them", `copystat`):
/// count and bytes of windows with a card side, of windows whose only side is
/// in the PC's memory (shaders read these over the bus), of windows in place
/// in title memory (`port`, `inplace`: also over the bus), of windows in card
/// memory the CPU maps; then the copies of single views' own bytes ([`exact`]),
/// which never get a card side, and the cap of card sides with what is held.
/// Read from the table under its write lock, as [`window_use`] does.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_places() -> [u64; 12] {
    let mut out = [0u64; 12];
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let slot = if s.in_place() {
            4
        } else if s.mapped {
            6
        } else if s.carded() {
            0
        } else {
            2
        };
        out[slot] += 1;
        out[slot + 1] += s.len;
    }
    drop(loose);
    let exact = EXACT.lock().unwrap_or_else(|e| e.into_inner());
    out[8] = exact.1.len() as u64;
    out[9] = exact.1.keys().map(|&(_, len)| len).sum();
    drop(exact);
    out[10] = window_card_most();
    out[11] = WINDOW_CARD_BYTES.load(Ordering::Relaxed);
    out
}

/// Lets go of the copies of windows outside buffers that nothing names any
/// more. They were never freed, and the world's streaming keeps asking for
/// new ones: 648 windows (2.8 GB) when the cutscene began, 974 (4.3 GB)
/// eight minutes later (run 24). A window goes when
/// - only the table of windows holds its copy: no list not yet reset reads
///   or writes it, no pass over the heap keeps its range, no submission is
///   comparing it;
/// - only the copy holds its host buffer: no descriptor slot views it (a
///   slot keeps the buffer it views, `HostHeap::kept`), so no draw can read
///   it through a slot made earlier;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next read of that memory makes a new copy and copies the window
/// again. Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    const IDLE_FRAMES: u64 = 4;
    sweep_snapshot_pool();
    if hot_on() {
        rebalance_hot();
    }
    // The RAM query calls the OS; existing window lookups need not wait.
    // Recheck ownership under the exclusive lock before removing anything.
    if LOOSE.read().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
    let gone: Vec<Arc<Shadow>> = {
        // Held from the look to the removal: `loose` hands a copy out
        // under the same lock, so none is handed out in between.
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return;
        }
        let idle: Vec<(u64, u64)> = map
            .iter()
            .filter(|(_, s)| {
                Arc::strong_count(s) == 1
                    && crate::host::long_ago(s.used.load(Ordering::Relaxed), idle_ms, IDLE_FRAMES)
                    && crate::host::references(&s.buffer) == 1
            })
            .map(|(key, _)| *key)
            .collect();
        let gone: Vec<Arc<Shadow>> = idle.into_iter().filter_map(|key| map.remove(&key)).collect();
        if !gone.is_empty() {
            LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
        }
        gone
    };
    if !gone.is_empty() {
        let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
        crate::host::trail_sweep(|| {
            format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
        });
    }
    for shadow in &gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
    }
    // VICTORY_SHADOW_IDLE_BATCH=1 (off until measured): amortize the
    // retirement lock without changing which windows may leave the map.
    // Each chunk uses the same existing burial boundary as an individual
    // window; a later stamp may hold it longer, never release it earlier.
    if crate::asked_for!("VICTORY_SHADOW_IDLE_BATCH") {
        idle_shadow_batches(gone, |s| s.len, crate::host::retire);
    } else {
        for shadow in gone {
            crate::host::retire(shadow);
        }
    }
}

/// Limit a retirement batch by logical window bytes and owner count. A
/// single oversized window still retires alone; no window is split.
pub(super) fn idle_shadow_batches<T>(items: Vec<T>, len_of: impl Fn(&T) -> u64, mut emit: impl FnMut(Vec<T>)) {
    const BYTES: u64 = 16 << 20;
    const COUNT: usize = 256;
    let mut batch = Vec::new();
    let mut bytes = 0u64;
    for item in items {
        let len = len_of(&item);
        if !batch.is_empty() && (batch.len() >= COUNT || bytes.saturating_add(len) > BYTES) {
            emit(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes = bytes.saturating_add(len);
        batch.push(item);
    }
    if !batch.is_empty() {
        emit(batch);
    }
}

#[cfg(test)]
mod idle_shadow_batch_tests {
    #[test]
    fn batches_preserve_order_and_keep_large_windows_whole() {
        let mib = 1 << 20;
        let mut out = Vec::new();
        super::idle_shadow_batches(vec![4 * mib, 12 * mib, 20 * mib, mib, 2 * mib], |n| *n, |batch| out.push(batch));
        assert_eq!(out, vec![vec![4 * mib, 12 * mib], vec![20 * mib], vec![mib, 2 * mib]]);
        out.clear();
        super::idle_shadow_batches(vec![0; 257], |n| *n, |batch| out.push(batch));
        assert_eq!(out.iter().map(Vec::len).collect::<Vec<_>>(), vec![256, 1]);
        out.clear();
        super::idle_shadow_batches(Vec::new(), |n| *n, |batch| out.push(batch));
        assert!(out.is_empty());
    }
}
