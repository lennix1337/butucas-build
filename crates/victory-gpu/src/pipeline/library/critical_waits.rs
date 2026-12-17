//! Bounded hints for the next process, learned from actual world waits. The
//! exact book/container/state checks still decide whether a hint is usable.

use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

const FILE: &str = "critical-waits.txt";
const LIMIT: u64 = 32 * 1024;
pub(in crate::pipeline) const COMPUTE_CAP: usize = 16;
pub(in crate::pipeline) const GRAPHICS_CAP: usize = 256;
const MIN_WAIT_MS: u64 = 50;
const SHORT_WAIT_MS: u64 = 20;
const SHORT_WINDOW_MS: u64 = 5_000;
const SHORT_CAP: usize = GRAPHICS_CAP;
static DIRTY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hint {
    key: String,
    compute: bool,
    /// Ranking score: a single observed wait, or a qualifying sum of
    /// short graphics waits. Never a frame duration or wall-time estimate.
    ms: u64,
}

/// VICTORY_CRITICAL_PSO_LEARN=1 (off by default, fixed for the process):
/// retain exact candidates from observed waits, within the existing seed
/// caps. Only the existing cache writer publishes the external hints.
pub(in crate::pipeline) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CRITICAL_PSO_LEARN").is_some_and(|v| v == "1"))
}

/// Separate opt-in, also requires the existing learner switch.
pub(in crate::pipeline) fn sum_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_CRITICAL_GRAPHICS_WAIT_SUM").is_some_and(|v| v == "1");
        crate::flight::read("VICTORY_CRITICAL_GRAPHICS_WAIT_SUM", if on { "on" } else { "off" });
        on
    })
}

/// One bounded, process-local accumulation per exact key. Calls enter this
/// tracker once per returned wait, not once per condvar wake or diagnostic
/// report. Overlapping callers are distinct waits, not additive frame time.
struct ShortWait {
    key: String,
    began: u64,
    sum: u64,
    count: u32,
}

#[derive(Default)]
struct ShortWaits {
    pending: Vec<ShortWait>,
}

impl ShortWaits {
    /// The completion timestamp is sampled under the tracker lock. A window
    /// is anchored at its first observed completion, never extended by later
    /// short waits. A group that qualifies is consumed, not counted twice.
    fn note(&mut self, key: &str, ms: u64, now: u64) -> Option<(u64, u32)> {
        if !valid(key) || !(SHORT_WAIT_MS..MIN_WAIT_MS).contains(&ms) {
            return None;
        }
        self.pending.retain(|p| now.checked_sub(p.began).is_some_and(|age| age < SHORT_WINDOW_MS));
        let index = match self.pending.iter().position(|p| p.key == key) {
            Some(index) => index,
            None if self.pending.len() < SHORT_CAP => {
                self.pending.push(ShortWait { key: key.into(), began: now, sum: 0, count: 0 });
                self.pending.len() - 1
            }
            // Never evict an active candidate to admit a new key, and never
            // manufacture a wait from an evicted/expired partial group.
            None => return None,
        };
        let pending = &mut self.pending[index];
        pending.sum += ms;
        pending.count += 1;
        if pending.sum < MIN_WAIT_MS {
            return None;
        }
        let complete = self.pending.swap_remove(index);
        Some((complete.sum, complete.count))
    }
}

fn valid(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn insert(hints: &mut Vec<Hint>, key: &str, compute: bool, ms: u64) -> bool {
    if ms < MIN_WAIT_MS || !valid(key) { return false; }
    if let Some(h) = hints.iter_mut().find(|h| h.compute == compute && h.key == key) {
        if h.ms >= ms { return false; }
        h.ms = ms;
    } else {
        let cap = if compute { COMPUTE_CAP } else { GRAPHICS_CAP };
        if hints.iter().filter(|h| h.compute == compute).count() >= cap {
            let Some((i, least)) = hints.iter().enumerate().filter(|(_, h)| h.compute == compute)
                .min_by(|(_, a), (_, b)| a.ms.cmp(&b.ms).then_with(|| b.key.cmp(&a.key))) else { return false; };
            if (ms, std::cmp::Reverse(key)) <= (least.ms, std::cmp::Reverse(least.key.as_str())) { return false; }
            hints.swap_remove(i);
        }
        hints.push(Hint { key: key.into(), compute, ms });
    }
    true
}

fn parse(value: &str) -> Vec<Hint> {
    let mut hints = Vec::new();
    for line in value.lines() {
        let mut words = line.split_whitespace();
        let (Some(kind), Some(key), Some(ms), None) = (words.next(), words.next(), words.next(), words.next()) else { continue; };
        let compute = match kind { "c" => true, "g" => false, _ => continue };
        if let Ok(ms) = ms.parse() { insert(&mut hints, key, compute, ms); }
    }
    hints
}

fn ordered(hints: &mut [Hint]) {
    hints.sort_unstable_by(|a, b| b.ms.cmp(&a.ms).then_with(|| a.key.cmp(&b.key)).then_with(|| a.compute.cmp(&b.compute)));
}

fn load(dir: &Path) -> Vec<Hint> {
    let mut value = String::new();
    if std::fs::File::open(dir.join(FILE)).and_then(|f| f.take(LIMIT + 1).read_to_string(&mut value)).is_err()
        || value.len() as u64 > LIMIT { return Vec::new(); }
    parse(&value)
}

fn hints() -> &'static Mutex<Vec<Hint>> {
    static HINTS: OnceLock<Mutex<Vec<Hint>>> = OnceLock::new();
    HINTS.get_or_init(|| Mutex::new(super::DIR.get().map_or_else(Vec::new, |d| load(d))))
}

pub(in crate::pipeline) fn note(key: &str, compute: bool, ms: u64) {
    if !enabled() || !crate::freeze::in_world() || !super::writer_held() || !valid(key) { return; }
    let (score, short_count) = if ms >= MIN_WAIT_MS {
        (ms, 0)
    } else if !compute && sum_enabled() {
        static SHORT: OnceLock<Mutex<ShortWaits>> = OnceLock::new();
        let mut pending = SHORT.get_or_init(|| Mutex::new(ShortWaits::default())).lock().unwrap_or_else(|e| e.into_inner());
        let Some(group) = pending.note(key, ms, crate::host::now_ms()) else { return };
        group
    } else {
        return;
    };
    if insert(&mut hints().lock().unwrap_or_else(|e| e.into_inner()), key, compute, score) {
        DIRTY.store(true, Ordering::Release);
        if short_count != 0 {
            tracing::info!(title_key = key, waits = short_count, sum_ms = score,
                "critical graphics hint: distinct short world waits (sum, not frame time)");
        }
    }
}

/// Explicit seeds take priority. Learned candidates never increase the cap
/// or change the exact identity checks of the existing live seed path.
pub(in crate::pipeline) fn extend(keys: &mut Vec<String>, compute: bool) {
    if !enabled() { return; }
    let candidates = hints().lock().unwrap_or_else(|e| e.into_inner()).clone();
    extend_from(keys, compute, candidates);
}

fn extend_from(keys: &mut Vec<String>, compute: bool, mut candidates: Vec<Hint>) {
    let cap = if compute { COMPUTE_CAP } else { GRAPHICS_CAP };
    ordered(&mut candidates);
    for h in candidates.into_iter().filter(|h| h.compute == compute) {
        if keys.len() >= cap { break; }
        if !keys.contains(&h.key) { keys.push(h.key); }
    }
}

fn flush_dirty(dirty: &AtomicBool, publish: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    if !dirty.swap(false, Ordering::AcqRel) { return Ok(()); }
    let result = publish();
    if result.is_err() { dirty.store(true, Ordering::Release); }
    result
}

// Called only by the existing single-flight writer. The hint file is tiny
// and independent of the opaque driver library's serialization budget.
pub(super) fn flush(dir: &Path) {
    if !enabled() { return; }
    if let Err(error) = flush_dirty(&DIRTY, || save(dir)) {
        tracing::warn!(%error, "critical PSO hints not saved; will retry");
    }
}

fn save(dir: &Path) -> std::io::Result<()> {
    let snapshot = hints().lock().unwrap_or_else(|e| e.into_inner()).clone();
    write_hints(dir, snapshot)
}

fn write_hints(dir: &Path, mut snapshot: Vec<Hint>) -> std::io::Result<()> {
    if snapshot.is_empty() { return Ok(()); }
    ordered(&mut snapshot);
    let text: String = snapshot.iter().map(|h| format!("{} {} {}\n", if h.compute { 'c' } else { 'g' }, h.key, h.ms)).collect();
    super::write_atomically(&dir.join(FILE), text.as_bytes(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_flush_retries_failure_and_preserves_concurrent_dirty() {
        let dirty = AtomicBool::new(true);
        assert!(flush_dirty(&dirty, || Err(std::io::Error::other("failed"))).is_err());
        assert!(dirty.load(Ordering::Acquire));
        assert!(flush_dirty(&dirty, || { dirty.store(true, Ordering::Release); Ok(()) }).is_ok());
        assert!(dirty.load(Ordering::Acquire));
        assert!(flush_dirty(&dirty, || Ok(())).is_ok());
        assert!(!dirty.load(Ordering::Acquire));
        assert!(flush_dirty(&dirty, || panic!("clean hints must not be written")).is_ok());
    }

    #[test]
    fn distinct_short_waits_qualify_once_and_never_cross_window_or_key() {
        let a = format!("{:032x}", 1);
        let b = format!("{:032x}", 2);
        let mut short = ShortWaits::default();
        assert_eq!(short.note(&a, 19, 1), None);
        assert_eq!(short.note("bad", 32, 1), None);
        assert_eq!(short.note(&a, 50, 1), None); // single wait uses old path
        assert_eq!(short.note(&a, 32, 2), None);
        assert_eq!(short.note(&b, 32, 3), None);
        assert_eq!(short.note(&a, 32, 4), Some((64, 2)));
        assert_eq!(short.note(&a, 20, 5), None); // consumed, no double count
        assert_eq!(short.note(&a, 20, 6), None);
        assert_eq!(short.note(&a, 20, 7), Some((60, 3)));
        assert_eq!(short.note(&b, 32, 3 + SHORT_WINDOW_MS), None); // expired
        assert_eq!(short.note(&b, 20, 4 + SHORT_WINDOW_MS), Some((52, 2)));
        assert!(short.pending.is_empty());
    }

    #[test]
    fn partial_waits_and_restart_seed_inventory_are_bounded() {
        let mut short = ShortWaits::default();
        for i in 0..SHORT_CAP {
            assert_eq!(short.note(&format!("{i:032x}"), 32, 10), None);
        }
        let overflow = format!("{SHORT_CAP:032x}");
        assert_eq!(short.note(&overflow, 32, 11), None);
        assert_eq!(short.pending.len(), SHORT_CAP);
        assert_eq!(short.note(&format!("{:032x}", 0), 32, 12), Some((64, 2)));
        assert_eq!(short.note(&overflow, 32, 13), None);
        assert_eq!(short.pending.len(), SHORT_CAP);
        assert_eq!(short.note(&overflow, 32, 10 + SHORT_WINDOW_MS), Some((64, 2)));
        let mut hints = Vec::new();
        for i in 0..GRAPHICS_CAP {
            assert!(insert(&mut hints, &format!("{i:032x}"), false, 50 + i as u64));
        }
        let mut observed = ShortWaits::default();
        assert_eq!(observed.note(&overflow, 32, 1), None);
        let (score, count) = observed.note(&overflow, 32, 2).unwrap();
        assert_eq!((score, count), (64, 2));
        assert!(insert(&mut hints, &overflow, false, score));
        assert!(insert(&mut hints, &overflow, true, 50)); // unchanged single compute wait
        let dir = tempfile::tempdir().unwrap();
        write_hints(dir.path(), hints).unwrap();
        let restarted = load(dir.path());
        assert_eq!(restarted.iter().filter(|h| !h.compute).count(), GRAPHICS_CAP);
        assert_eq!(restarted.iter().filter(|h| h.compute).count(), 1);
        assert!(restarted.iter().any(|h| !h.compute && h.key == overflow && h.ms == score));
        let explicit = format!("{:032x}", 9999);
        let mut graphics = vec![explicit.clone()];
        extend_from(&mut graphics, false, restarted.clone());
        assert_eq!(graphics.len(), GRAPHICS_CAP);
        assert_eq!(graphics[0], explicit);
        assert!(graphics.contains(&overflow));
        let mut compute = Vec::new();
        extend_from(&mut compute, true, restarted);
        assert_eq!(compute, vec![overflow]);
    }

    #[test]
    fn keeps_only_bounded_actual_waits_per_kind() {
        let mut hints = parse("c bad 5000\ng 00000000000000000000000000000001 49\n");
        assert!(hints.is_empty());
        for i in 0..32 {
            assert!(insert(&mut hints, &format!("{i:032x}"), true, 50 + i));
        }
        assert_eq!(hints.len(), COMPUTE_CAP);
        assert!(!insert(&mut hints, &format!("{:032x}", 0), true, 50));
        let key = format!("{:032x}", 31);
        assert!(!insert(&mut hints, &key, true, 70));
        assert!(insert(&mut hints, &key, true, 1000));
        assert!(insert(&mut hints, &key, false, 200));
        ordered(&mut hints);
        assert_eq!(hints[0].ms, 1000);
        assert_eq!(hints[1].ms, 200);
        assert_eq!(hints.len(), COMPUTE_CAP + 1);
    }
}
