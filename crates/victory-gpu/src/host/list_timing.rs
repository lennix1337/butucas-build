//! Timestamps a list writes around its work: the timing switches, the query
//! heap of a list and the slowest-list report built from them.
//! Recorded on the list threads, read back by the stats code on the send
//! thread. Measures only; it moves no bytes. Neighbours: `card_time`, `stamps`.

use super::*;

/// Whether each list of a submission runs and is timed on its own, slow
/// ones logged with their commands (`VICTORY_GPU_TIMING`, diagnostics
/// builds; the commands are noted with `VICTORY_D3D12_DRED` on), from
/// `VICTORY_GPU_TIMING_AT` seconds on (0). With `VICTORY_GPU_TIMING_SYNC=1`
/// every list waits for the card; without, lists run in flights and their
/// times are read as they land.
#[cfg(feature = "diagnostics")]
pub(super) fn timing_full() -> bool {
    static ON: OnceLock<(bool, u64)> = OnceLock::new();
    let (on, at) = *ON.get_or_init(|| {
        let at = std::env::var("VICTORY_GPU_TIMING_AT").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
        (crate::switch::on("VICTORY_GPU_TIMING"), (at * 1e3) as u64)
    });
    on && now_ms() >= at
}

/// `VICTORY_GPU_TIMING_LITE=1` (diagnostics builds, off by default, live
/// through `VICTORY_AB`): the card's time per command at a cost a capture
/// can carry. A timestamp before each noted command and one resolve per
/// host list, as `VICTORY_GPU_TIMING`, but each command is named by its
/// kind and pipeline only (not the targets, views and bound words of every
/// draw, which made a timed frame twice as long), the lists of a submission
/// are not split to run one by one, and slow lists are not logged. The sums
/// are the same lines (`the card's time by command ...`) the capture report
/// reads. Where the bytes are: the card writes the stamps (8 bytes a
/// command) into a read-back buffer of the list, resolved once when the
/// list closes, and the PC reads them when the flight has landed; nothing
/// goes back to the card.
#[cfg(feature = "diagnostics")]
pub(super) fn timing_lite() -> bool {
    crate::asked_for!("VICTORY_GPU_TIMING_LITE")
}

/// Whether a timestamp goes before each noted command (either mode).
#[cfg(feature = "diagnostics")]
pub(super) fn timing() -> bool {
    timing_full() || timing_lite()
}

/// Whether commands are named briefly: lite, and not the full timing.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_light() -> bool {
    timing_lite() && !timing_full() || marks()
}

/// `VICTORY_MARKS=1` (diagnostics builds, off by default, read once): each command of the title
/// is in an event named by its kind and programs, from where it is recorded to the next one, so a
/// GPU profiler outside (Nsight's GPU Trace) has the card's time by program.
#[cfg(feature = "diagnostics")]
pub(super) fn marks() -> bool {
    crate::asked_for!("VICTORY_MARKS")
}

impl HostList {
    /// The timestamp heap and its read-back buffer (diagnostics, timing on).
    #[cfg(feature = "diagnostics")]
    pub(super) fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                // SAFETY: plain object creation.
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                Some((heap?, back?))
            })
            .as_ref()
    }

    /// Adds the times of this list's commands to the sums by pipeline
    /// (diagnostics, timing on, after the list ran): for lists that ran in
    /// flights, which nothing waited for one by one.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn report_times(&self) {
        if !timing() {
            return;
        }
        let Some(host) = host() else { return };
        // SAFETY: a plain query.
        let frequency = unsafe { host.queue.GetTimestampFrequency() }.unwrap_or(1);
        for (ms, op) in self.slowest(frequency, usize::MAX) {
            crate::copystat::command_took(&op, ms);
        }
    }

    /// The noted commands that took longest on the GPU, longest first, as
    /// (milliseconds, text) (diagnostics, timing on, after the list ran).
    #[cfg(feature = "diagnostics")]
    pub(super) fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        // A list not resolved in its last recording (timing switched on or
        // off while it was recorded) has no stamps of its own.
        if !self.resolved.load(Ordering::Acquire) {
            return Vec::new();
        }
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        // SAFETY: a read-back buffer the finished list resolved into.
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                (ticks as f64 * 1e3 / frequency.max(1) as f64, notes[i].0.chars().take(300).collect())
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }
}
