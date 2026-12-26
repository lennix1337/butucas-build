//! The frame-rate line's part about the line of flights ([`super::late`]); moved out of `host.rs`
//! to keep the file under the size policy.

use super::*;

/// For the frame-rate line, with [`late`]: what the line of flights did
/// per frame since the last one.
pub(super) fn late_line(frames: f64) {
    crate::native_r2::log(frames);
    crate::table_fill::log(frames);
    crate::copyback::log(frames);
    crate::video_planes::log(frames);
    crate::capacities::log();
    crate::title_tables::log(frames);
    // (Here and not in [`log_blame`]: the build the player runs prints this one.)
    let owed = place::OWED_PAID.swap(0, Ordering::Relaxed);
    if owed > 0 {
        tracing::info!(
            "copies left to the card that a step of the submission needed in title memory (VICTORY_PLACED_OWED): {:.1} a frame",
            owed as f64 / frames
        );
    }
    if !late() {
        return;
    }
    let s: Vec<f64> = LATE_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles ({:.1} flights each time), {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1}, the card had run them {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         a texture {:.1}), a step of ours {:.1}, {} lists in the air {:.1}, \
         bottom-of-pipe writes (VICTORY_LATE_WAIT_WRITES=0) {:.1}, a blocking fence wait {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        if s[1] > 0.0 { s[11] / s[1] } else { 0.0 },
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[WHY_CARD_DONE],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        late_most(),
        s[WHY_MOST],
        s[WHY_WRITES],
        s[WHY_FENCE],
        s[13],
        s[14],
    );
    if host_read_wait() || HOST_READ[0].load(Ordering::Relaxed) > 0 {
        let h: Vec<f64> = HOST_READ.iter().map(|h| h.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "host reads of title memory (VICTORY_HOST_READ_WAIT is {}) that waited for flights, per frame: {:.2}, {:.2} ms waited",
            if host_read_wait() { "on" } else { "off" },
            h[0],
            h[1] / 1000.0
        );
    }
    {
        let w: Vec<f64> = LATE_WAITED.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        tracing::info!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             the card had run them {:.1}, a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, bottom-of-pipe writes {:.1}, a blocking fence wait {:.1}",
            w[WHY_SYNC],
            w[WHY_CARD_DONE],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_WRITES],
            w[WHY_FENCE],
        );
    }
    {
        let h: Vec<u64> = LOCK_HELD.iter().map(|h| h.swap(0, Ordering::Relaxed)).collect();
        if h.iter().any(|&v| v > 0) {
            let part = |kind: usize, name: &str| {
                format!(
                    "{name} {:.1}x {:.1} ms ({:.1} of it waiting for landings or the card)",
                    h[3 * kind] as f64 / frames,
                    h[3 * kind + 1] as f64 / 1000.0 / frames,
                    h[3 * kind + 2] as f64 / 1000.0 / frames
                )
            };
            tracing::info!(
                "the submission lock held per frame, by holder (VICTORY_SETTLE_UNLOCKED is {}): {}; {}; {}; {}; {}; {}",
                if settle_unlocked() { "on" } else { "off" },
                part(HOLD_SUBMIT, "submissions"),
                part(HOLD_SYNC, "settles at presents and syncs"),
                part(HOLD_FENCE, "settles at fence waits"),
                part(HOLD_VALUE, "settles at memory value waits"),
                part(HOLD_OTHER, "other settles"),
                part(HOLD_CARD_DONE, "the helper's settles"),
            );
        }
    }
    if wait_split() {
        let w: Vec<f64> = WAIT_SPLIT.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64).collect();
        let waits = w[0] + w[2];
        if waits > 0.0 {
            tracing::info!(
                "waits for landings over title memory read or changed, per frame (VICTORY_WAIT_SPLIT=1): {:.2} begun after the card had run every flight ({:.1} ms, the landing alone), {:.2} begun with flights still on the card ({:.1} ms), {:.1} flights in the line when a wait began (mean over waits)",
                w[0] / frames,
                w[1] / 1000.0 / frames,
                w[2] / frames,
                w[3] / 1000.0 / frames,
                w[4] / waits,
            );
        }
    }
    if relay() && (land_early() || LAND_EARLY[0].load(Ordering::Relaxed) > 0) {
        let e: Vec<f64> = LAND_EARLY.iter().map(|e| e.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "landings that told the waiters for title memory early (VICTORY_LAND_EARLY is {}), per frame: {:.2} landings,              {:.3} waits released before the landing was over, {:.3} ms of waiting it took out",
            if land_early() { "on" } else { "off" },
            e[0],
            e[1],
            e[2] / 1000.0,
        );
    }
    if relay() {
        let r: Vec<f64> = RELAY_STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "the relay per frame (VICTORY_RELAY=1): {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        crate::memcensus::tick(frames);
        if let Some(line) = send::lean_line(frames) {
            tracing::info!("{line}");
        }
        if send::own() {
            let t: Vec<f64> = send::STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::info!(
                "bytes of submissions' own sent up per frame (VICTORY_SEND_OWN): {:.1} MB in {:.0} runs, {:.0} words in scatters; {:.2} ms \
                 taking them out of the CPU sides",
                t[0] / (1 << 20) as f64,
                t[1],
                t[2],
                t[3] / 1000.0,
            );
            if send::batch() {
                let b: Vec<f64> = send::BATCHED.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
                tracing::info!(
                    "runs of submissions' own sent in tables (VICTORY_COPY_BATCH): {:.0} runs ({:.2} MB) of {:.1} copies in {:.0} dispatches \
                     instead of as many copy commands",
                    b[0],
                    b[3] / (1 << 20) as f64,
                    b[2],
                    b[1],
                );
            }
        }
        let t: Vec<f64> = torn::STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        if t[0] > 0.0 {
            tracing::info!(
                "fetched pieces checked per frame (VICTORY_FETCH_CHECK): {:.1}, of which {:.2} were not what their flight ended                  with (caught while a later flight was at them, or title bytes went up meanwhile); {:.2} were found whole when                  fetched again",
                t[0],
                t[1],
                t[2],
            );
        }
    }
    crate::land::log(frames);
    snapshot_probe::log();
    if place::on() {
        let t: Vec<f64> = place::STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "title buffer copies at their place in the lists, per frame (VICTORY_COPIES_IN_PLACE): {:.1} of {:.1} KB, {:.1} of them out              of what shaders wrote; {:.2} copies into textures out of what shaders wrote",
            t[0],
            t[1] / 1024.0,
            t[2],
            t[3],
        );
    }
    card_steps::log(frames);
    first_part_log(frames);
    crate::port::log(frames);
    crate::watch::port_guard_line(frames);
    crate::port_journal::line(frames);
    crate::port_cbv::log(frames);
    crate::picked::log(frames);
    #[cfg(feature = "diagnostics")]
    log_blame(frames);
    if late_exact() {
        let [pages, runs, bytes, read] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::info!(
            "title bytes put in under flights' shader writes per frame (VICTORY_LATE_WAIT=2): {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB, {:.2} MB of title memory read",
            bytes / (1 << 20) as f64,
            read / (1 << 20) as f64
        );
        stale_beside::log(frames);
        let u = crate::shadow::under_stats().map(|n| n as f64 / frames);
        let ms = |i: usize| u[i] / 1e6;
        tracing::info!(
            "of those, ms a frame: {:.2} finding copies in the lists' refreshes, {:.0} calls: {:.2} asking what was written, {:.2} finding the pages, {:.2} waiting for the locks, {:.2} comparing pages (threads together: {:.2} reading title memory, {:.2} comparing and putting in), {:.2} noting the runs; {:.0} stale pages",
            UNDER_SCAN.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames,
            u[9],
            ms(0),
            ms(1),
            ms(2),
            ms(3),
            ms(5),
            ms(6),
            ms(4),
            u[8],
        );
    }
}
