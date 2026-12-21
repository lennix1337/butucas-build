//! Full-snapshot transport sizing, independent of CPU held bytes. Only the
//! exact physical ranges of a completed relay fetch are observed. This does
//! not grant ownership or alter which bytes are fetched, merged or retired.

use super::torn::Landed;
use crate::land::snapshot_codec;
use std::cell::Cell;
use std::sync::{Mutex, OnceLock};

const TILE: usize = 4096;
const EVERY: u64 = 64;
const SCAN_LIMIT: u64 = 1 << 20;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SNAPSHOT_PROBE").is_some_and(|v| v == "1"))
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(0x9e37_79b9_7f4a_7c15) };
}

fn sampled() -> bool {
    NEXT.with(|n| {
        let mut i = n.get();
        i ^= i << 13;
        i ^= i >> 7;
        i ^= i << 17;
        n.set(i);
        i.is_multiple_of(EVERY)
    })
}

#[derive(Default)]
struct Counts {
    fetches: u64,
    physical_bytes: u64,
    tiles: u64,
    samples: u64,
    sample_bytes: u64,
    vsr_packet_bytes: u64,
    vsp_packet_bytes: u64,
    vsr_packed: u64,
    vsp_packed: u64,
    unsupported_tiles: u64,
    capped: u64,
    invalid_fetches: u64,
    scan_ns: u64,
}

static TOTALS: Mutex<Counts> = Mutex::new(Counts {
    fetches: 0, physical_bytes: 0, tiles: 0, samples: 0, sample_bytes: 0,
    vsr_packet_bytes: 0, vsp_packet_bytes: 0, vsr_packed: 0, vsp_packed: 0,
    unsupported_tiles: 0, capped: 0, invalid_fetches: 0, scan_ns: 0,
});

impl Counts {
    fn add(&mut self, c: Self) {
        self.fetches += c.fetches;
        self.physical_bytes += c.physical_bytes;
        self.tiles += c.tiles;
        self.samples += c.samples;
        self.sample_bytes += c.sample_bytes;
        self.vsr_packet_bytes += c.vsr_packet_bytes;
        self.vsp_packet_bytes += c.vsp_packet_bytes;
        self.vsr_packed += c.vsr_packed;
        self.vsp_packed += c.vsp_packed;
        self.unsupported_tiles += c.unsupported_tiles;
        self.capped += c.capped;
        self.invalid_fetches += c.invalid_fetches;
        self.scan_ns += c.scan_ns;
    }
}

/// VSP1: 32-byte header, two bits per complete 32-byte cell, aligned tag
/// plane, zero/repeated-word/raw payload, raw tail. Dense fallback includes
/// header and padding. The first GPU experiment uses dword-aligned tiles;
/// unsupported tails are conservatively costed as raw, not admitted.
fn vsp_size(bytes: &[u8], aligned: bool) -> (bool, usize) {
    let raw = 32 + bytes.len().next_multiple_of(4);
    if !aligned || !bytes.len().is_multiple_of(4) {
        return (false, raw);
    }
    let (cells, rest) = bytes.as_chunks::<32>();
    let mut payload = rest.len();
    for c in cells {
        let word = &c[..4];
        payload += if c.as_chunks::<4>().0.iter().all(|w| w == word) {
            if word == [0; 4] { 0 } else { 4 }
        } else {
            32
        };
    }
    let tags = (bytes.len() / 32).div_ceil(4).next_multiple_of(4);
    let packed = (32 + tags + payload).next_multiple_of(4);
    if packed < raw { (true, packed) } else { (false, raw) }
}

fn valid(data: usize, total: u64, capacity: u64, completed: u64, wanted: u64, ranges: impl Iterator<Item = (usize, usize, u64)>) -> bool {
    if wanted == 0 || completed == u64::MAX || completed < wanted || data == 0 || total == 0 || total > capacity
        || total > isize::MAX as u64 || data.checked_add(total as usize).is_none() {
        return false;
    }
    let mut end = 0u64;
    for (lo, hi, at) in ranges {
        if hi <= lo || at != end { return false; }
        let Some(next) = end.checked_add((hi - lo) as u64) else { return false };
        if next > total { return false; }
        end = next;
    }
    end == total
}

/// # Safety
/// `data` is the relay's persistent mapping of a live destination resource;
/// these ranges were written by its completed copy and remain immutable
/// throughout the call. No source, title, held or excluded memory is read.
pub(super) unsafe fn record(data: usize, total: u64, capacity: u64, completed: u64, wanted: u64, ranges: &[Landed]) {
    let mut c = Counts::default();
    if !valid(data, total, capacity, completed, wanted, ranges.iter().map(|r| (r.1, r.2, r.3))) {
        c.invalid_fetches = 1;
    } else {
        let start = std::time::Instant::now();
        c.fetches = 1;
        c.physical_bytes = total;
        for (_, lo, hi, at) in ranges {
            for offset in (0..hi - lo).step_by(TILE) {
                let len = (hi - lo - offset).min(TILE);
                c.tiles += 1;
                if !sampled() { continue; }
                if c.sample_bytes + len as u64 > SCAN_LIMIT {
                    c.capped += 1;
                    continue;
                }
                let addr = data + *at as usize + offset;
                // SAFETY: checked contiguous physical layout and exact
                // completed fence; only this selected tile is borrowed.
                let bytes = unsafe { std::slice::from_raw_parts(addr as *const u8, len) };
                let Ok((mode, vsr)) = snapshot_codec::encoded_len(bytes) else { continue };
                let aligned = addr.is_multiple_of(4);
                let (packed, vsp) = vsp_size(bytes, aligned);
                c.samples += 1;
                c.sample_bytes += len as u64;
                c.vsr_packet_bytes += vsr as u64;
                c.vsp_packet_bytes += vsp as u64;
                c.vsr_packed += u64::from(mode == snapshot_codec::Mode::Runs);
                c.vsp_packed += u64::from(packed);
                c.unsupported_tiles += u64::from(!aligned || !len.is_multiple_of(4));
            }
        }
        c.scan_ns = start.elapsed().as_nanos() as u64;
    }
    // One coherent update per fetch; never lock during the scan.
    TOTALS.lock().unwrap_or_else(|e| e.into_inner()).add(c);
}

pub(super) fn log() {
    if !on() { return; }
    let c = std::mem::take(&mut *TOTALS.lock().unwrap_or_else(|e| e.into_inner()));
    if c.fetches + c.invalid_fetches == 0 { return; }
    tracing::info!("snapshot transport probe 1/{EVERY}: fetches={} physical_bytes={} tiles={} samples={} sample_bytes={} vsr_packet_bytes={} vsp_packet_bytes={} vsr_packed={} vsp_packed={} unsupported_tiles={} capped={} invalid_fetches={} scan_ns={}",
        c.fetches, c.physical_bytes, c.tiles, c.samples, c.sample_bytes, c.vsr_packet_bytes, c.vsp_packet_bytes, c.vsr_packed, c.vsp_packed, c.unsupported_tiles, c.capped, c.invalid_fetches, c.scan_ns);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_layout_and_completed_fence_required() {
        let ok = [(1, 7, 0), (20, 30, 6)];
        assert!(valid(4096, 16, 32, 9, 9, ok.into_iter()));
        assert!(!valid(4096, 16, 32, u64::MAX, 9, ok.into_iter()));
        assert!(!valid(4096, 16, 32, 8, 9, ok.into_iter()));
        assert!(!valid(4096, 16, 15, 9, 9, ok.into_iter()));
        assert!(!valid(usize::MAX - 8, 16, 32, 9, 9, ok.into_iter()));
        assert!(!valid(4096, 16, 32, 9, 9, [(1, 7, 0), (20, 30, 5)].into_iter()));
        assert!(!valid(4096, 17, 32, 9, 9, ok.into_iter()));
    }

    #[test]
    fn vsp_models_zero_repeat_dense_and_unsupported_tails() {
        assert_eq!(vsp_size(&[0; 4096], true), (true, 64));
        assert_eq!(vsp_size(&[7; 4096], true), (true, 576));
        let dense: Vec<u8> = (0..4096).map(|n| (n % 251) as u8).collect();
        assert_eq!(vsp_size(&dense, true), (false, 4128));
        assert_eq!(vsp_size(&[0; 4095], true), (false, 4128));
        assert_eq!(vsp_size(&[0; 4096], false), (false, 4128));
        assert_eq!(vsp_size(&[0; 28], true), (false, 60));
    }
}
