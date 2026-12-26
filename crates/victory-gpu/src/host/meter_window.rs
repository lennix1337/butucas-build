//! The title's window and the meter drawn on it: window creation and its
//! message pump, the presenter state and `Meter::frame` that paces and
//! counts presented frames.
//! Runs on `victory-window` (the message pump) and on the thread that
//! presents (`Meter::frame`, stage 7 of the frame, docs/render/09).
//! Neighbours: `present`, `fps`, `screen`, `menu`.

use super::*;

/// The swap chain formats a presented texture can be copied into: its own
/// family's.
pub(crate) fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

pub(super) const BUFFERS: u32 = 2;

pub(super) struct Presenter {
    /// The frame pacer's queue and pictures, with a swap chain made on that queue
    /// (`pace_thread.rs`). First, so that what it holds is presented before the rest goes.
    pub(super) pace: Option<pace_thread::Chain>,
    pub(super) swap_chain: IDXGISwapChain3,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: DXGI_FORMAT,
    pub(super) copy: HostList,
    /// With presents sent ahead ([`late_free_present`]): a list for each
    /// present in the air, and the submission it last flew as (it is used
    /// again once that one has finished).
    pub(super) ahead: Vec<(HostList, u64)>,
    pub(super) hwnd: HWND,
    pub(super) meter: Meter,
    pub(super) composer: Option<crate::compose::Composer>,
    /// The numbers panel (F3), in every build.
    pub(super) panel: panel::Panel,
    /// The F1 settings menu.
    pub(super) menu: menu::Menu,
    /// Drop after the proxy swap chain and any lists holding its buffers.
    pub(super) xess: Option<crate::xess::Session>,
}

/// The frame rate, shown in the window's caption every second and logged
/// every few seconds.
/// The frame rate the meter last counted, in tenths of a frame a second (0: none yet): for the
/// line at the top of the picture (`menu.rs`).
pub(crate) static METER_FPS_TENTHS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub(super) struct Meter {
    pub(super) since: std::time::Instant,
    pub(super) frames: u32,
    /// Frames since the lines of the five-second block were last written.
    pub(super) logged_frames: u64,
    pub(super) drawn: u64,
    /// Draws counted at the frame before, for the per-frame count the warm
    /// pass reads (`VICTORY_HEAP_PASS_WARM`).
    pub(super) drawn_before: u64,
    pub(super) logged: std::time::Instant,
    /// Last actual QPC presentation boundary at which this meter took its
    /// counters. The release frame batch has a different publication cadence.
    qpc_previous: Option<u64>,
    /// The caption the window had, once read.
    pub(super) caption: Option<Vec<u16>>,
}

impl Meter {
    pub(super) fn new() -> Self {
        let now = std::time::Instant::now();
        Meter {
            since: now,
            frames: 0,
            logged_frames: 0,
            drawn: crate::draw::drawn(),
            drawn_before: crate::draw::drawn(),
            logged: now,
            qpc_previous: None,
            caption: None,
        }
    }

    /// Whether the next frame counted makes the frame-rate line.
    pub(super) fn line_due(&self) -> bool {
        self.since.elapsed() >= std::time::Duration::from_secs(1)
    }

    /// Counts a presented frame.
    pub(super) fn frame(&mut self, hwnd: HWND) {
        crate::freeze::presented();
        crate::flight::presented();
        crate::pipeline::failures::presented();
        #[cfg(feature = "diagnostics")]
        tracing::debug!(target: "victory_gpu::frame", token = crate::frame::current(), "present");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        let qpc = crate::frames::presented();
        self.frames += 1;
        self.logged_frames += 1;
        if crate::draw::warm_on() {
            // (Switch first: with it off nothing here runs.)
            let now = crate::draw::drawn();
            crate::draw::warm_tick(now - self.drawn_before);
            self.drawn_before = now;
        }
        let elapsed = self.since.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        METER_FPS_TENTHS.store((fps * 10.0).round() as u32, Ordering::Relaxed);
        // the lines under the frame rate (directstorage rate and queue,
        // textures due, uploads in flight) are taken in this same window, so
        // the overlay's text changes at most once a second and its box is not
        // repainted every frame (`crate::loading`).
        crate::loading::sample(elapsed.as_secs_f64());
        crate::draw::warm_log();
        let draw_count = drawn - self.drawn;
        let draws = draw_count as f64 / frames;
        let meter_frames = self.frames;
        let meter_bounds = self.qpc_previous.zip(qpc).filter(|(a, b)| a < b);
        self.qpc_previous = qpc;
        (self.since, self.frames, self.drawn) = (std::time::Instant::now(), 0, drawn);
        // Of a frame, ms preparing submissions and ms waiting for the GPU.
        let [cpu, gpu] = [0, 1].map(|i| {
            SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
        });
        let preparing = PREPARING.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        let [copy_ms, copy_mb, texture_ms, texture_mb] = [0, 1, 2, 3].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            preparing[i] as f64 / scale / frames
        });
        let back = COPY_BACK.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        let [back_ms, back_mb] = [0, 1].map(|i| back[i] as f64 / [1e3, 1e6][i] / frames);
        let drop_count = crate::draw::take_dropped();
        let dropped = drop_count as f64 / frames;
        let indirect = crate::list::take_indirect() as f64 / frames;
        let left_out = crate::pipeline::take_left_out() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_count = MESH_GROUPS[1].swap(0, Ordering::Relaxed);
        let mesh_groups = mesh_count as f64 / frames;
        let refused = BUDGET_NOTES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        let biggest = BUDGET_NOTES[1].swap(0, Ordering::Relaxed);
        if let Some((start, end)) = meter_bounds {
            // Counters are observations at this meter's reset, not a proof
            // that asynchronous worker operations ran within the QPC interval.
            tracing::info!(target: "victory_gpu::host::meter_window", start, end, frames = meter_frames,
                draws = draw_count, dropped = drop_count, mesh_groups = mesh_count,
                copy_bytes = preparing[1], texture_bytes = preparing[3], relay_bytes = back[1],
                "host meter begin");
        }
        tracing::info!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame; {refused:.2} indirect records a frame ran empty for want of their list's budget (2^27), the largest cost of one {biggest} (0: under 2^22)"
        );
        crate::indirect::census_line(frames, refused);
        crate::indirect::merge::line(frames);
        crate::draw::dedupe_line(frames);
        crate::descriptor::stage_lifetime::line();
        crate::shadow::exact_line(frames);
        crate::descriptor::sync_line(frames);
        crate::descriptor::fill_line();
        crate::descriptor::host::key_compact_line();
        late_line(frames);
        // Beside the relay's line: where its fetches and the card-awake
        // waits went, with `VICTORY_CARD_STALL_TIME` (nothing without it).
        stall::report(frames);
        #[cfg(feature = "diagnostics")]
        crate::bvh::report(frames);
        crate::queue::behind_line(frames);
        crate::streamline::line(frames);
        card_clock_line(frames, ms);
        upq::line(frames);
        rec::line(frames);
        super::mesh_compute::line(frames);
        two_queues::line(frames);
        async_compute::line(frames);
        #[cfg(feature = "diagnostics")]
        spans::line(frames);
        crate::shadow::back_line(frames);
        submit_split_line(frames);
        fresh_open_line(frames);
        read_back_line(frames);
        uav_line(frames);
        resident_line(frames);
        waits_line(frames);
        summary::line(frames);
        front_ahead::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::fresh::line();
        prep::line(frames);
        crate::port_journal::line(frames);
        #[cfg(feature = "diagnostics")]
        split_line(frames);
        #[cfg(feature = "diagnostics")]
        rstat::line(frames);
        #[cfg(feature = "diagnostics")]
        card_parts_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            let wc_left = crate::shadow::WC_LEFT.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            let [wc_back_ranges, wc_back_bytes] =
                crate::shadow::WC_RANGE_BACK.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
            if wc_back_ranges > 0.0 {
                tracing::info!(
                    "short gpu-written ranges in write-combined copies sent back per frame: {wc_back_ranges:.1} ranges, {:.3} MB declared (VICTORY_WC_NO_BACK_RANGE_KB)",
                    wc_back_bytes / 1e6
                );
            }
            let [hash_dispatches, compare_dispatches] = [0, 1].map(|i| CARD_DISPATCHES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if card_work::compare_share_census() {
                let [shared, omitted, groups] = card_work::SHARED_COMPARE.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::info!("whole-piece compare sharing per frame: {shared:.1} duplicate piece slots and {omitted:.1} entire runs omitted (planned); {groups:.1} physical compare groups and {compare_dispatches:.1} dispatches recorded, not completion");
            }
            if let Some(line) = crate::marks::line(frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::marks::census_line(frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = marks_plan::blocker_line(frames) {
                tracing::info!("{line}");
            }
            if passes + compares + wc_left > 0.0 {
                tracing::info!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up (VICTORY_CARD_REHASH_RUNS=1 joins them: now {}), {compares:.0} compare passes; sent as \
                     {hash_dispatches:.0} hash and {compare_dispatches:.0} compare dispatches (VICTORY_CARD_PASS_JOIN=1 joins the runs of a copy: now {}); \
                     {wc_left:.1} MB declared written in write-combined memory left on the card (VICTORY_WC_NO_BACK)",
                    if rehash_runs() { "on" } else { "off" },
                    if pass_join() { "on" } else { "off" }
                );
            }
        }
        {
            let [own, asking, still, all] =
                [0, 1, 2, 3].map(|i| crate::texture::REFRESH_WAITS[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
            if all >= 1.0 {
                tracing::info!(
                    "texture refreshes per frame, all threads: {all:.1} ms, of them {own:.1} ms waiting for a texture another thread \
                     is refreshing, {asking:.1} ms asking the write watch and the guards, {still:.1} ms waiting for title memory to \
                     hold still (the runtime remapping it); the rest is reading, hashing and detiling"
                );
            }
            crate::texture::look_once_line(frames);
            crate::texture::ahead::read_ahead_line(frames);
            let [through, left, filled, short] =
                [0, 1, 2, 3].map(|i| crate::texture::UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if through + left + filled > 0.0 {
                tracing::info!(
                    "texture refreshes that did not wait for title memory to hold still, per frame (VICTORY_TEXTURE_NO_WAIT=1): \
                     {through:.1} read through the kernel, {left:.1} left for the next refresh (a page was not there), \
                     {filled:.1} first fillings from the pages there (VICTORY_TEXTURE_FILL=0: left empty), {short:.1} of them \
                     with less than was mapped (looked at again)"
                );
            }
            let [read, waited] =
                [0, 1].map(|i| crate::texture::EXACT_UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if read + waited > 0.0 {
                tracing::info!(
                    "exact texture refreshes (uploads before a bake) that found title memory being remapped, per frame: \
                     {read:.1} read whole through the kernel without waiting, {waited:.1} waited (a page was not there) \
                     (VICTORY_EXACT_NO_WAIT=0: all wait)"
                );
            }
        }
        {
            let [copies, joined] = [0, 1].map(|i| COPIES_JOINED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if copies > 0.0 {
                tracing::info!(
                    "title buffer copies recorded per frame: {copies:.0}, of them {joined:.0} continue the one before \
                     (VICTORY_JOIN_COPIES=1 makes those one copy with it: now {})",
                    if join_copies() { "on" } else { "off" }
                );
            }
        }
        // Passes over the heap's buffer views for shaders that pick them by index.
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        // Copies between depth textures and their colour twins, each way.
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Depth planes drawn from their twins.
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        // Copies in the card's memory (`crate::shadow::cards`).
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        // Over the same frames as the counts above.
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            self.logged = std::time::Instant::now();
            // A count taken only in this block has gathered since its last run, not over the
            // one window `frames` counts: it is divided by the frames of that whole time.
            let logged_frames = std::mem::take(&mut self.logged_frames) as f64;
            crate::pipeline::pieces::stock_flight_line();
            tracing::info!(
                "placed texture views: {} writes of another view of the texture a slot showed (it kept the old view until the new was made)",
                crate::descriptor::host::KEPT_VIEWS.load(Ordering::Relaxed)
            );
            crate::tiles::status();
            {
                let [queued, due, away, partly, oldest, again] =
                    [0, 1, 2, 3, 4, 5].map(|i| crate::draw::HEAP_TEXTURES_QUEUE[i].load(Ordering::Relaxed));
                let [same, parts, tails] =
                    [0, 1, 2].map(|i| crate::draw::HEAP_TEXTURES_PARTLY[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures picked by index, the queue: {queued} slots, {due} of them due (the oldest not uploaded yet written \
                     {oldest} frames ago), {away} waiting for their memory, {partly} uploaded in part, {again} uploaded whole and \
                     waiting to be looked at again; since the start: {} slots found uploaded already by \
                     the draws that read them through tables, {} writes of tables' slots (due some frames later), {} slots taken out \
                     as read through a table, {parts} uploads of textures not all mapped ({tails} of them without their first page), \
                     {same} looks that found no more mapped; {} slots made stale by a newer view of other memory there, \
                     {} ranges of memory mapped, unmapped or written under texture views ({} dropped), {} slots made due by them, \
                     {} made slots found unmapped and made null",
                    crate::draw::HEAP_TEXTURES_TABLED.load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[0].load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[0].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[2].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[3].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[4].load(Ordering::Relaxed)
                );
                // What the queue's room test (`crate::resource::room`) weighs.
                if let Some([budget, used, blocks, buffers, targets, line]) =
                    crate::resource::room_terms(host().and_then(|h| h.video_memory()))
                {
                    let weighed = used.saturating_sub(blocks) + buffers + targets;
                    tracing::info!(
                        "the texture queue's room: {used} MB in use - {blocks} MB free in texture blocks + {buffers} MB kept for \
                         card copies of title buffers + {targets} MB kept for render targets = {weighed} MB against a line of \
                         {line} MB ({:.1} % of a budget of {budget} MB): {}",
                        line as f64 * 100.0 / budget.max(1) as f64,
                        if weighed < line { "room" } else { "no room, new textures wait" }
                    );
                }
                let [looks, mapped, same, staged, all, made, views] =
                    [0, 1, 2, 3, 4, 5, 6].map(|i| crate::draw::HEAP_TEXTURE_NANOS[i].swap(0, Ordering::Relaxed) / 1_000_000);
                let rest = all.saturating_sub(looks + mapped + same + staged + made + views);
                let parts = crate::draw::HEAP_TEXTURE_REST.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let waits = crate::descriptor::LOCK_WAITS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let passes = crate::draw::HEAP_TEXTURE_PASSES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let slots = crate::draw::HEAP_TEXTURE_SLOTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if all > 0 {
                    tracing::info!(
                        "the pass over textures picked by index, in the last 5 seconds: {all} ms in all, of them {looks} ms looking \
                         again at slots uploaded whole, {mapped} ms asking what of a texture's memory is mapped, {same} ms asking \
                         whether a host copy holds what memory holds, {made} ms making host copies (creation and residency), \
                         {views} ms making the slots' views, {staged} ms staging uploads, {} ms the rest; uploaded since the start: \
                         {} textures, {} MB",
                        all.saturating_sub(looks + mapped + same + staged + made + views),
                        crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                        crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20
                    );
                }
                let first = crate::draw::HEAP_TEXTURE_FIRST.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if first[0] > 0 {
                    tracing::info!(
                        "textures picked by index, first uploads before looks again (VICTORY_TEXTURE_FIRST_UPLOAD) in the last \
                         5 seconds: {} passes so ordered, {} looks again left for later by a pass that stopped, {} passes whose \
                         byte budget the commit limit cut, the oldest slot waiting for its first upload {} frames at a pass's start",
                        first[0],
                        first[1],
                        first[2],
                        first[3]
                    );
                }
                crate::texture::staging_zeros_line();
                let rtv_copies = crate::descriptor::RTV_MULTI_COPIES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if rtv_copies[0] > 0 {
                    tracing::info!(
                        "render target view copies of more than one descriptor in the last 5 seconds: {} copies moving {}                          descriptors (stride {})",
                        rtv_copies[0],
                        rtv_copies[1],
                        crate::descriptor::rtv_stride()
                    );
                }
                let served = crate::descriptor::host::SERVED.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if served[0] + served[3] > 0 {
                    tracing::info!(
                        "textures picked by index served for the first time in the last 5 seconds: {} at their first look, \
                         {:.1} frames after they were due ({} at most: the pass's own lateness), {} after their memory was \
                         found not there, {:.1} frames after their write ({} at most)",
                        served[0],
                        served[1] as f64 / served[0].max(1) as f64,
                        served[2],
                        served[3],
                        served[4] as f64 / served[3].max(1) as f64,
                        served[5]
                    );
                }
                if all > 0 || parts[7] > 0 {
                    let [queue, records, prints, ahead, shown, whole, checks, before] = parts;
                    let [n_frame, n_early, n_bake, t_frame, t_early, t_bake, at_time, at_bytes] = passes;
                    tracing::info!(
                        "the pass over textures picked by index, its rest in the last 5 seconds: {queue} ms telling the queue \
                         what came of each slot, {records} ms reading the slots' records, {prints} ms fingerprints after uploads \
                         and looks that found the host copy the same, {ahead} ms handing first uploads to the copy queue ahead, \
                         {shown} ms slots shown after their upload, flipped or made at once, {whole} ms asking whether a staged \
                         texture's memory is all there, {checks} ms other checks, {} ms not told apart; waited for locks: the \
                         queue's {} ms by the pass ({} ms by other threads), the views' {} ms by the pass ({} ms by other threads); \
                         {before} ms before the passes' loops (not in the line above); passes: {n_frame} the frame's ({} ms), \
                         {n_early} early ({} ms), {n_bake} before bakes ({} ms), {at_time} stopped at their time, {at_bytes} at their \
                         bytes; slots taken {}: {} looked at again and unchanged, {} memory not there, {} no more of it there, \
                         {} nothing to bring up to date, {} held back for room, {} the same as their host copy, {} uploaded \
                         ahead, {} uploaded in the pass's list, {} read through tables",
                        rest.saturating_sub(queue + records + prints + ahead + shown + whole + checks),
                        waits[0],
                        waits[1],
                        waits[2],
                        waits[3],
                        t_frame / 1_000_000,
                        t_early / 1_000_000,
                        t_bake / 1_000_000,
                        slots[0],
                        slots[1],
                        slots[2],
                        slots[3],
                        slots[4],
                        slots[5],
                        slots[6],
                        slots[7],
                        slots[8],
                        slots[9],
                    );
                }
                let shown = crate::draw::HEAP_TEXTURE_SHOWN.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let nothing = crate::draw::HEAP_TEXTURE_NOTHING.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let ahead_of = crate::draw::HEAP_TEXTURE_BEFORE.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                if all > 0 || parts[7] > 0 {
                    let [made_ns, after_ns, flipped_ns, made, after, flipped] = shown;
                    let [due_by_memory, remade, due_list] = ahead_of;
                    tracing::info!(
                        "the pass over textures picked by index, its parts in the last 5 seconds: slots shown: {} ms made at \
                         once ({made}), {} ms shown after their upload ({after}), {} ms flipped ({flipped}); nothing to bring \
                         up to date: {} views of textures the host writes, {} without a texture, {} the host's own texture, {} of \
                         them made at once; before the loops: {due_by_memory} ms making slots due, {remade} ms views made again \
                         and slots flipped, {due_list} ms taking the slots due, {} ms the rest",
                        made_ns / 1_000_000,
                        after_ns / 1_000_000,
                        flipped_ns / 1_000_000,
                        nothing[0],
                        nothing[1],
                        nothing[2],
                        nothing[3],
                        parts[7].saturating_sub(due_by_memory + remade + due_list),
                    );
                }
                if crate::descriptor::host::show_new_later() {
                    tracing::info!(
                        "slots of textures made while lists sent before them ran, shown once those had run \
                         (VICTORY_SHOW_NEW_LATER=1), since the start: {}",
                        crate::descriptor::host::NEW_LATER.load(Ordering::Relaxed)
                    );
                }
                // The queue's lock by place (`crate::descriptor::queue_site`).
                let lock = crate::descriptor::QUEUE_LOCK.each_ref().map(|row| row.each_ref().map(|n| n.swap(0, Ordering::Relaxed)));
                let [taken, waited, held, skipped] = lock;
                if taken.iter().sum::<u64>() + skipped.iter().sum::<u64>() > 0 {
                    let ms = |ns: u64| ns / 1_000_000;
                    tracing::info!(
                        "the texture queue's lock in the last 5 seconds: taken {} times ({} by the pass asking of or telling of a \
                         slot, {} taking the slots due, {} making slots due, {} noting a slot's record, {} by table reads, {} for \
                         stale views, {} else); waited for {} ms ({}, {}, {}, {}, {}, {}, {} ms by the same places); held {} ms \
                         taking the slots due, {} ms making slots due, {} ms for stale views; not taken {} times, as nothing would \
                         have changed ({} noting a slot's record, {} by table reads, {} for stale views); since the start, {} slots \
                         taken out by a table read after the first of their frame (VICTORY_TABLED_REREAD=1), {} records of textures \
                         the host writes left out of the queue (VICTORY_QUEUE_HOST_TEXTURES=0); with VICTORY_QUEUE_DEFER=1, since the \
                         start, {} writes of slot records left in a list instead of waiting for the lock, {} of them applied in {} \
                         takings of the list by the threads that held it",
                        taken.iter().sum::<u64>(),
                        taken[0],
                        taken[1],
                        taken[2],
                        taken[3],
                        taken[4],
                        taken[5],
                        taken[6],
                        ms(waited.iter().sum::<u64>()),
                        ms(waited[0]),
                        ms(waited[1]),
                        ms(waited[2]),
                        ms(waited[3]),
                        ms(waited[4]),
                        ms(waited[5]),
                        ms(waited[6]),
                        ms(held[1]),
                        ms(held[2]),
                        ms(held[5]),
                        skipped.iter().sum::<u64>(),
                        skipped[3],
                        skipped[4],
                        skipped[5],
                        crate::descriptor::host::TABLED_WRITES[2].load(Ordering::Relaxed),
                        crate::descriptor::host::HOST_TEXTURES_LEFT_OUT.load(Ordering::Relaxed),
                        crate::descriptor::host::DEFERRED[0].load(Ordering::Relaxed),
                        crate::descriptor::host::DEFERRED[1].load(Ordering::Relaxed),
                        crate::descriptor::host::DEFERRED[2].load(Ordering::Relaxed),
                    );
                }
            }
            if crate::resource::held_only() {
                let [copies, bytes, grown, whole] = [0, 1, 2, 3].map(|i| crate::resource::HELD[i].load(Ordering::Relaxed));
                let [flipped, missed] = [0, 1].map(|i| crate::descriptor::host::FLIPPED[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures from the first level viewed (VICTORY_HELD_LEVELS=0: whole), since the start: {copies} host copies of the \
                     levels viewed alone ({} MB on the card, {} MB of title memory whole), {grown} replaced by one with more levels, \
                     {flipped} slots made from their new view after its upload had run ({missed} written again first); {} uploads left \
                     out as the host copy held those bytes (VICTORY_TEXTURE_SAME=0: made); {} MB of texture blocks free; \
                     {} looks for textures to let go, {:.2} ms each, the longest {:.1}",
                    bytes >> 20,
                    whole >> 20,
                    crate::draw::HEAP_TEXTURES_SAME.load(Ordering::Relaxed),
                    crate::pool::texture_room() >> 20,
                    crate::resource::SWEPT_US[0].load(Ordering::Relaxed),
                    crate::resource::SWEPT_US[1].load(Ordering::Relaxed) as f64
                        / 1e3
                        / crate::resource::SWEPT_US[0].load(Ordering::Relaxed).max(1) as f64,
                    crate::resource::SWEPT_US[2].load(Ordering::Relaxed) as f64 / 1e3
                );
            }
            {
                let mode = crate::watch::page_writes();
                let [writes, bytes, guarded, plain] = [0, 1, 2, 3].map(|i| crate::watch::WRITTEN[i].load(Ordering::Relaxed));
                let [kept, dropped, slots, uploaded] =
                    [0, 1, 2, 3].map(|i| crate::descriptor::host::PAGE_WRITES[i].load(Ordering::Relaxed));
                tracing::info!(
                    "writes behind the guards, since the start: {writes} DirectStorage writes into physical pages at addresses the                      title had mapped ({} MB); {guarded} guarded 64 KiB blocks of host copies lay under them ({}); {plain} reads to                      plain addresses finished ({}); {kept} ranges under texture views kept for the texture pass ({dropped} dropped);                      {slots} slots of placed textures held their bytes, {uploaded} of them uploaded before the write ({})                      (VICTORY_PAGE_WRITES: unset or guards opens the guarded blocks, 0 counts only, 1, slots, all)",
                    bytes >> 20,
                    if mode & 1 != 0 { "opened, taken again" } else { "left as they were" },
                    if mode & 4 != 0 { "told as well" } else { "counted only" },
                    if mode & 2 != 0 { "made due again" } else { "left as they were" }
                );
            }
            {
                use crate::texture::TOLD_LOOKS;
                let [prints, same, changed, hashed] = [0, 1, 2, 3].map(|i| TOLD_LOOKS[i].load(Ordering::Relaxed));
                tracing::info!(
                    "who told of writes under placed texture views, since the start (calls and MB): {}; VICTORY_TEX_TOLD looks at textures through the write watch: {prints} prints, {same} looks found nothing written, {changed} found a write, {hashed} left to the hash",
                    crate::watch::tell_line()
                );
            }
            #[cfg(feature = "diagnostics")]
            tracing::info!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            if crate::shadow::cards() {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::info!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms); title buffer copies done on the CPU \
                     looked for among them {:.1} times ({:.2} ms), {:.1} copies found (VICTORY_SEND_COPIED_FIND)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3,
                    per_frame(10),
                    per_frame(11) / 1e6,
                    per_frame(12)
                );
            }
            if let Some(line) = crate::shadow::hot_line(logged_frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::copyskip::stats_line(logged_frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::texture::alias_cast_census_line(logged_frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::finals::stats_line(logged_frames) {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::resource::console_formats_line() {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::pipeline::patch_line() {
                tracing::info!("{line}");
            }
            if let Some(line) = crate::pipeline::replace_line() {
                tracing::info!("{line}");
            }
            #[cfg(feature = "diagnostics")]
            tracing::info!("{}", crate::prompts::stats_line(logged_frames));
            let [raw_srv, raw_uav] = crate::descriptor::host::raw_view_counts();
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} preparing: copies {copy_ms:.1} ms \
                 {copy_mb:.1} MB, textures {texture_ms:.1} ms {texture_mb:.1} MB; {gpu:.1} on the \
                 GPU; {back_ms:.1} copying back {back_mb:.1} MB), {draws:.0} draws/frame, \
                 dropped {dropped:.0} without a host pipeline ({making} being made) and \
                 {indirect:.0} indirect ({left_out:.0} of all these left out on purpose: \
                 ray-tracing passes without the structure builder); heap buffers {picked:.1} passes {picked_ms:.1} ms;                  texture slots written so far: {placed} placed, {objects} of objects; \
                 textures picked by index: {picked_textures} uploaded so far ({picked_mb} MB), \
                 {picked_waiting} waiting, {picked_away} passed over unmapped; depth textures with                  unordered access: {du0} made, bound as depth {du1}x, cleared as depth {du2}x,                  unordered views refused {du3}x; buffer views left null as the host would refuse them: {refused}; \
                 raw view clamp (past end, shortened, sub-dword, unaligned) since start: SRV {raw_srv:?}, UAV {raw_uav:?}",
                picked_textures = crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                picked_mb = crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20,
                picked_waiting = crate::draw::HEAP_TEXTURES_WAITING.load(Ordering::Relaxed),
                picked_away = crate::draw::HEAP_TEXTURES_AWAY.load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
                refused = format!(
                    "{} ({} copies made of views off their buffer's elements); depth twins: {} alive, {} depth textures left without one; twin copies per frame: {twin_to_depth:.1} into depth textures, {twin_to_colour:.1} into twins; depth planes: {planes:.1} drawn from their twins per frame, {} times not given back to a twin, {} times used before the pass",
                    crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
                    crate::shadow::OWN_MADE.load(Ordering::Relaxed),
                    crate::resource::TWINS[0].load(Ordering::Relaxed),
                    crate::resource::TWINS[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[2].load(Ordering::Relaxed)
                ),
                making = crate::pipeline::making(),
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed)
            );
            #[cfg(feature = "diagnostics")]
            {
                let put = [0, 1, 2, 3].map(|i| crate::shadow::PUT[i].swap(0, Ordering::Relaxed) as f64 / logged_frames);
                tracing::info!(
                    "what shaders wrote put into title memory per frame (VICTORY_EXACT_BACK): {:.0} pieces in {:.0} writes, {:.1} MB; {:.0} pieces joined over gaps",
                    put[0],
                    put[1],
                    put[2] / 1e6,
                    put[3]
                );
                crate::lazy::line(logged_frames);
                super::subpage::log(logged_frames);
                traffic::line(logged_frames);
                card_time::line(logged_frames);
                crate::copystat::log(logged_frames);
                tracing::info!("{}", crate::pipeline::queue_line());
                for (why, n) in drops.iter().take(40) {
                    tracing::info!(
                        id = "E-GPU-HOST-DROPPED-FRAME-WITHOUT-HOST",
                        "dropped {:.1}/frame without a host pipeline: {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        if let Some((_, end)) = meter_bounds {
            tracing::info!(target: "victory_gpu::host::meter_window", end, "host meter end");
        }
        if self.caption.is_none() {
            // The text of `VICTORY_CAPTION` (the app sets it), or the window's own, read without a message.
            if let Some(text) = std::env::var("VICTORY_CAPTION").ok().filter(|t| !t.is_empty()) {
                self.caption = Some(text.encode_utf16().collect());
            }
        }
        if self.caption.is_none() {
            let mut buffer = vec![0u16; 512];
            // SAFETY: a window handle and a buffer of that length.
            let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
            buffer.truncate(n.max(0) as usize);
            self.caption = Some(buffer);
        }
        let Some(caption) = &self.caption else { return };
        // With frame generation showing more frames than are rendered, both rates.
        let text = if crate::present_backend::active() == crate::present_backend::ActivePresentBackend::Xess {
            menu::xess_generated_rate().map_or_else(|| format!(" | {fps:.0} base FPS | SDK gen N/A | {ms:.1} ms"), |rate| format!(" | {fps:.0} base FPS | {rate:.0} SDK gen FPS | {ms:.1} ms"))
        } else { match crate::present_backend::active_backend().shown_multiplier() {
            1 => format!(" | {fps:.0} FPS | {ms:.1} ms{}", crate::fg::caption()),
            per => format!(" | {fps:.0} FPS | frame generation {:.0} FPS | {ms:.1} ms", fps * f64::from(per)),
        } };
        let mut text: Vec<u16> = caption.iter().copied().chain(text.encode_utf16()).collect();
        text.push(0);
        // Setting the text waits for the window's thread (a title thread,
        // which may not pump for a while), so a thread of ours does it and
        // presenting never waits; it takes the newest text when free.
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("victory-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            // SAFETY: a window handle and a NUL-terminated text.
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

/// The window the swap chain is made over: the title's own, else a plausible
/// one of this process.
///
/// Other code in the process (a native mod's menu or overlay, our own
/// tool windows) may make top-level windows too. The title's carry the
/// property `lifecycle::hook` leaves on them (`victory.wndproc`), so those win
/// whatever their shape. A window without it is taken only if it is
/// plausibly a game window (not a tool, no-activate or click-through window,
/// not tiny), and only while the title has made no window at all: when its
/// window exists but is not shown yet, none is taken and the presenter makes
/// its own, as it does without such windows. Idea of hombx's port
/// (skuza-oss/vodka PR 3996, VODKA 9d732b4). `VICTORY_TITLE_WINDOW_FIRST=0`
/// returns to the first visible window that is not a tool window.
pub(crate) fn title_window() -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetClientRect, GetPropW, GetWindowLongW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };
    #[derive(Default)]
    struct Found {
        title: Option<HWND>,
        other: Option<HWND>,
        title_hidden: bool,
        first: Option<HWND>,
    }
    /// The smallest client area a window not made by the title may have.
    const MIN_FOREIGN: (i32, i32) = (320, 200);
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window handle from the enumeration; `found` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process != windows::Win32::System::Threading::GetCurrentProcessId() {
                return true.into();
            }
            let found = &mut *(found.0 as *mut Found);
            let hooked = !GetPropW(hwnd, w!("victory.wndproc")).0.is_null();
            if !IsWindowVisible(hwnd).as_bool() {
                found.title_hidden |= hooked;
                return true.into();
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            // (the black window behind a full screen picture is a tool window: `lifecycle::backdrop`)
            if ex_style & WS_EX_TOOLWINDOW.0 == 0 && found.first.is_none() {
                found.first = Some(hwnd);
            }
            if hooked {
                found.title = Some(hwnd);
                return false.into();
            }
            let mut client = windows::Win32::Foundation::RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let plain = ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) == 0
                && client.right - client.left >= MIN_FOREIGN.0
                && client.bottom - client.top >= MIN_FOREIGN.1;
            if plain && found.other.is_none() {
                found.other = Some(hwnd);
            }
        }
        true.into()
    }
    let mut found = Found::default();
    // SAFETY: the callback only writes `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    static FIRST: OnceLock<bool> = OnceLock::new();
    if !*FIRST.get_or_init(|| std::env::var_os("VICTORY_TITLE_WINDOW_FIRST").is_none_or(|v| v != "0")) {
        return found.first;
    }
    let chosen = found.title.or(if found.title_hidden { None } else { found.other });
    if found.title.is_none() && found.other.is_some() {
        if chosen.is_some() {
            tracing::info!("swap chain: the title made no window yet; using another window of this process");
        } else {
            tracing::info!("swap chain: the title's window is not shown yet; not using another window of this process");
        }
    }
    chosen
}

/// A window of the given client size, owned by its own message thread.
pub(super) fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("victory-window".into())
        .spawn(move || {
            let made = make_window(width, height);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

pub(super) extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the default handling for our window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

pub(super) fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("VIctory");
    // SAFETY: registers our class once and creates a window of it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("VIctory"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

pub(super) fn pump() {
    let mut message = MSG::default();
    // SAFETY: the standard message loop of this thread's window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
