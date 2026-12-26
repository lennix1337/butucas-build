//! Copies the host makes between formats of one texel width (the depth
//! texture's colour twin, [`crate::resource::Twin`], and the views placed
//! in the memory of a texture the host writes, [`crate::texture::alias`]),
//! and two switches about them.
//!
//! `VICTORY_STALL_LOG=1` times each `CopyTextureRegion` and `CopyResource`
//! of those two sites. In a trace (stutter60e-1128-0154) 16 of 68 long
//! frames had a thread of ours 40 to 80 ms inside such a call, blocked in
//! `dxgkrnl!WaitForSynchronizationObjectFromCpu`, for a copy of about one
//! megabyte: a wait on the kernel's side, not bandwidth. A call over 2 ms is
//! logged (rate limited) with the site, thread, formats, sizes, the buffer
//! it went through and where that lives, the card's memory use and budget,
//! and how many `MakeResident` calls the last second made. Read at each
//! call, so a diagnostics build flips it with `VICTORY_AB`.
//!
//! `VICTORY_COPY_SKIP=1` leaves out copies whose source was not written
//! since the last copy into the same destination. Read once at load, not
//! with `VICTORY_AB`: the ledger below only learns of writes while the
//! switch is on, so turning it on again after a stretch off would trust
//! a record that missed them.
//!
//! What counts as written, and why it is sound:
//!
//! * Twin of a depth texture: the twin's own `behind` bits already say which
//!   side lacks what the other was written last, kept in submission order at
//!   each list's prelude. The over-copy was upstream: every depth target a
//!   draw binds counted as a write of the depth texture, also when the view
//!   is read-only in both planes (the title's read-only flags, which D3D12
//!   promises writes nothing). With the switch such a draw only reads
//!   ([`depth_use_writes`]). Clears, copies, resolves, the pass and
//!   unordered access through the twin still count, as before.
//! * Alias: a copy was recorded wherever a list first read the view. It is
//!   now recorded in the list's prelude, in submission order, and left out
//!   when neither texture changed since the last copy ([`Seen`]). A
//!   texture's stamp changes (at the prelude of the list that did it) when
//!   a list took it to a state a shader or copy writes in
//!   ([`writes`]: render target, unordered access, depth write,
//!   stream out, copy and resolve destination) and when an upload went
//!   into it. A source that is in such a state when the prelude looks is
//!   always copied: a shader may write it through a view picked from the
//!   heap by a computed index, which no list sees, and a texture in a write
//!   state at rest is where such a write would go.
//!   The cases that stay as they were, recorded in the list: the source
//!   was written earlier in the same list; the destination is made level
//!   by level on demand ([`crate::tiles`]), whose first writes are
//!   recorded in the list.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether the list prelude copies for aliases and the depth use stops
/// counting a read-only view as a write (`VICTORY_COPY_SKIP=0` turns it off;
/// on by default, read once).
pub(crate) fn skip_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPY_SKIP").is_none_or(|v| v != "0"))
}

/// Whether copies are timed and the slow ones logged (`VICTORY_STALL_LOG=1`).
pub(crate) fn stall_log_on() -> bool {
    crate::asked_for!("VICTORY_STALL_LOG")
}

/// The next stamp: unique over all textures, so that two textures never
/// share one, and a texture made at the address of a released one never
/// matches what the old one's ledger held.
pub(crate) fn next_stamp() -> u64 {
    static STAMP: AtomicU64 = AtomicU64::new(0);
    STAMP.fetch_add(1, Relaxed) + 1
}

/// Whether a host state is one a shader or a copy writes in: render
/// target (0x4), unordered access (0x8), depth write (0x10), stream out
/// (0x100), copy destination (0x400), resolve destination (0x1000).
pub(crate) const fn writes(state: u32) -> bool {
    state & (0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000) != 0
}

/// Whether a draw's depth target counts as written (so that the depth
/// texture's twin is behind afterwards): always, unless the switch is on
/// and the view is read-only in every plane the format has.
pub(crate) fn depth_use_writes(read_only_view: bool) -> bool {
    depth_use_writes_with(skip_on(), read_only_view)
}

fn depth_use_writes_with(skip: bool, read_only_view: bool) -> bool {
    if skip && read_only_view {
        NOT_WRITTEN.fetch_add(1, Relaxed);
        return false;
    }
    true
}

/// What the last copy into a destination saw: the stamps of the source and
/// of the destination right after it.
#[derive(Default)]
pub(crate) struct Seen(Mutex<Option<(u64, u64)>>);

impl Seen {
    /// Notes a copy made when the source and the destination had these
    /// stamps.
    pub(crate) fn copied(&self, source: u64, own: u64) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((source, own));
    }

    /// Whether a copy now would write what the destination holds: nothing
    /// was written to either since the last copy, and the source is not in a
    /// state where a write may go unseen.
    pub(crate) fn current(&self, source: u64, own: u64, source_state: u32) -> bool {
        !writes(source_state) && *self.0.lock().unwrap_or_else(|e| e.into_inner()) == Some((source, own))
    }
}

/// Counters since the last stats line: copies timed, their nanoseconds, the
/// longest, those over 2 ms.
static STALL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Depth uses not counted as writes, alias copies left out, alias copies
/// recorded in preludes.
static NOT_WRITTEN: AtomicU64 = AtomicU64::new(0);
static ALIAS_SKIPPED: AtomicU64 = AtomicU64::new(0);
static ALIAS_PRELUDE: AtomicU64 = AtomicU64::new(0);

/// An alias copy was left out.
pub(crate) fn alias_skipped() {
    ALIAS_SKIPPED.fetch_add(1, Relaxed);
}

/// An alias copy was recorded in a prelude.
pub(crate) fn alias_recorded() {
    ALIAS_PRELUDE.fetch_add(1, Relaxed);
}

/// The line for the periodic stats, over `frames`, if either switch is on.
pub(crate) fn stats_line(frames: f64) -> Option<String> {
    let timing = stall_log_on();
    let skipping = skip_on();
    if !timing && !skipping {
        return None;
    }
    let per_frame = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / frames;
    let [copies, total_ns, over] = [&STALL[0], &STALL[1], &STALL[3]].map(|c| c.swap(0, Relaxed));
    let max_ns = STALL[2].swap(0, Relaxed);
    let mut line = String::from("twin and alias copies");
    if timing {
        line += &format!(
            " (VICTORY_STALL_LOG): {:.1} per frame, {:.2} ms per frame, the longest {:.2} ms, {over} over 2 ms in the window",
            copies as f64 / frames,
            total_ns as f64 / 1e6 / frames,
            max_ns as f64 / 1e6
        );
    }
    if skipping {
        line += &format!(
            " (VICTORY_COPY_SKIP): {:.1} depth uses per frame not counted as writes, {:.1} alias copies per frame left out, {:.1} recorded at submission; of all recorded {:.1} straight between two textures of one format (VICTORY_ALIAS_CAST), {:.1} through a buffer",
            per_frame(&NOT_WRITTEN),
            per_frame(&ALIAS_SKIPPED),
            per_frame(&ALIAS_PRELUDE),
            per_frame(&crate::texture::ALIAS_COPIES[0]),
            per_frame(&crate::texture::ALIAS_COPIES[1])
        );
    }
    Some(line)
}

#[cfg(windows)]
pub(crate) use timing::{describe_texture, describe_through, note_resident, start, stop};

#[cfg(windows)]
mod timing {
    use super::{STALL, stall_log_on};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use windows::Win32::Graphics::Direct3D12::*;

    /// Calls over this long are logged.
    const SLOW_NS: u64 = 2_000_000;
    /// At most one line per this many milliseconds, and this many in all.
    const EVERY_MS: u64 = 250;
    const MOST_LINES: u64 = 400;

    /// Starts timing a copy call, if timing is on.
    pub(crate) fn start() -> Option<std::time::Instant> {
        stall_log_on().then(std::time::Instant::now)
    }

    /// Ends the timing [`start`] began: counted, and logged with `what` if
    /// slow.
    pub(crate) fn stop(started: Option<std::time::Instant>, site: &str, what: impl FnOnce() -> String) {
        let Some(started) = started else { return };
        let ns = started.elapsed().as_nanos() as u64;
        STALL[0].fetch_add(1, Relaxed);
        STALL[1].fetch_add(ns, Relaxed);
        STALL[2].fetch_max(ns, Relaxed);
        if ns < SLOW_NS {
            return;
        }
        STALL[3].fetch_add(1, Relaxed);
        static LAST_MS: AtomicU64 = AtomicU64::new(0);
        static LINES: AtomicU64 = AtomicU64::new(0);
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let now = ORIGIN.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
        let last = LAST_MS.load(Relaxed);
        if now.saturating_sub(last) < EVERY_MS
            || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err()
            || LINES.fetch_add(1, Relaxed) >= MOST_LINES
        {
            return;
        }
        let thread = std::thread::current();
        let memory = crate::host::host()
            .and_then(|h| h.video_memory_groups())
            .map_or_else(
                || "unknown".to_string(),
                |[own, shared]| {
                    let mb = |v: u64| v >> 20;
                    format!(
                        "card's own use {} of {} MB, shared use {} of {} MB",
                        mb(own[1]),
                        mb(own[0]),
                        mb(shared[1]),
                        mb(shared[0])
                    )
                },
            );
        tracing::warn!(
            id = "E-GPU-COPYSKIP-COPY-TOOK-MS-THREAD",
            "a copy took {:.1} ms at {site} on thread {}: {}; video memory: {memory}; MakeResident calls in the last second: {}",
            ns as f64 / 1e6,
            thread.name().unwrap_or("unnamed"),
            what(),
            residents_last_second()
        );
    }

    /// A texture as the log says it: size, format, levels, layers.
    pub(crate) fn describe_texture(texture: &ID3D12Resource) -> String {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "{}x{} f{} {} levels {} layers",
            d.Width, d.Height, d.Format.0, d.MipLevels, d.DepthOrArraySize
        )
    }

    /// A buffer as the log says it: bytes and the heap it lives in.
    pub(crate) fn describe_through(buffer: &ID3D12Resource) -> String {
        let mut props = D3D12_HEAP_PROPERTIES::default();
        let mut flags = D3D12_HEAP_FLAGS::default();
        // SAFETY: a live committed resource; plain outputs.
        let heap = unsafe { buffer.GetHeapProperties(Some(&mut props), Some(&mut flags)) };
        // SAFETY: a live resource.
        let d = unsafe { buffer.GetDesc() };
        match heap {
            Ok(()) => format!("buffer of {} bytes in heap type {} pool {} flags {:#x}", d.Width, props.Type.0, props.MemoryPoolPreference.0, flags.0),
            Err(_) => format!("buffer of {} bytes in a heap of another kind", d.Width),
        }
    }

    /// Eight buckets of 125 ms: (tick << 32) | calls.
    static BUCKETS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

    fn tick() -> u64 {
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        ORIGIN.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 / 125 + 1
    }

    /// A `MakeResident` call was made (counted only with timing on).
    pub(crate) fn note_resident() {
        if !stall_log_on() {
            return;
        }
        let tick = tick();
        let bucket = &BUCKETS[(tick % 8) as usize];
        let mut seen = bucket.load(Relaxed);
        loop {
            let next = if seen >> 32 == tick { seen + 1 } else { (tick << 32) | 1 };
            match bucket.compare_exchange_weak(seen, next, Relaxed, Relaxed) {
                Ok(_) => return,
                Err(now) => seen = now,
            }
        }
    }

    fn residents_last_second() -> u64 {
        let tick = tick();
        BUCKETS
            .iter()
            .map(|b| b.load(Relaxed))
            .filter(|b| (b >> 32) > tick.saturating_sub(8) && (b >> 32) <= tick)
            .map(|b| b & 0xffff_ffff)
            .sum()
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_unique_and_rise() {
        let (a, b) = (next_stamp(), next_stamp());
        assert!(b > a);
    }

    #[test]
    fn write_states() {
        // render target, unordered access, depth write, stream out, copy and resolve destinations
        for s in [0x4, 0x8, 0x10, 0x100, 0x400, 0x1000, 0x4 | 0x40] {
            assert!(writes(s), "{s:#x}");
        }
        // common, shader reads, depth read, indirect, copy and resolve sources
        for s in [0, 0x1, 0x2, 0x40, 0x80, 0x40 | 0x80, 0x20, 0x20 | 0x80, 0x200, 0x800, 0x2000] {
            assert!(!writes(s), "{s:#x}");
        }
    }

    #[test]
    fn a_depth_view_read_only_in_every_plane_is_not_a_write_only_with_the_switch() {
        assert!(depth_use_writes_with(false, true), "off: as before");
        assert!(depth_use_writes_with(false, false));
        assert!(depth_use_writes_with(true, false), "a view that may write counts");
        assert!(!depth_use_writes_with(true, true));
    }

    #[test]
    fn no_copy_seen_never_skips() {
        let seen = Seen::default();
        assert!(!seen.current(5, 6, 0x80));
    }

    #[test]
    fn unchanged_stamps_skip() {
        let seen = Seen::default();
        seen.copied(5, 6);
        assert!(seen.current(5, 6, 0x80));
        assert!(seen.current(5, 6, 0x800), "a source at rest for reading");
    }

    #[test]
    fn a_write_to_either_texture_makes_the_next_copy_due() {
        let seen = Seen::default();
        seen.copied(5, 6);
        assert!(!seen.current(7, 6, 0x80), "source written since");
        assert!(!seen.current(5, 8, 0x80), "destination written since (another copy, an upload)");
    }

    #[test]
    fn a_source_resting_in_a_write_state_is_always_copied() {
        let seen = Seen::default();
        seen.copied(5, 6);
        for state in [0x4, 0x8, 0x10, 0x400] {
            assert!(!seen.current(5, 6, state), "{state:#x}");
        }
    }

    /// The prelude's order of work for two lists of one submission, with
    /// stamps as it bumps them: decide on the stamps left by the lists
    /// before, note the copy, then bump what the list wrote.
    #[test]
    fn lists_in_submission_order() {
        let (mut source, view) = (next_stamp(), next_stamp());
        let seen = Seen::default();
        let mut copies = 0;
        // Each list: (reads the view, writes the source, the source's state at rest before it).
        for (reads, writes_source, state) in [
            (true, false, 0x80),  // first read: copied
            (true, false, 0x80),  // nothing written: left out
            (true, true, 0x80),   // reads, then writes the source: the read is left out, the write counts
            (true, false, 0x8),   // the writer left it in unordered access: copied
            (true, false, 0x800), // read at rest by that copy: left out
        ] {
            if reads && !seen.current(source, view, state) {
                copies += 1;
                seen.copied(source, view);
            }
            if writes_source {
                source = next_stamp();
            }
        }
        // The first, and the one after the write; the second and third find
        // the stamps as the first left them, the fifth as the fourth did.
        assert_eq!(copies, 2);
    }
}
