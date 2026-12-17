//! Immutable preparation metadata for the actual front-refresh join. Bind
//! each ordered touch to its existing Arc once, at close; do not retain a
//! second owner or any answer about freshness, writes or staging.

use super::*;
use std::sync::atomic::{AtomicUsize, AtomicU64, Ordering::Relaxed};

#[cfg(test)]
mod bench;

pub(super) const MOST_LIST: usize = 4096;
const MOST_GROUP: usize = 16384;
const MOST_BYTES: usize = 8 * 1024 * 1024;
pub(super) const NO_SHADOW: u16 = u16::MAX;
static BYTES: AtomicUsize = AtomicUsize::new(0);
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `VICTORY_PREP_FRONT_PLAN=1` (default off): bind ordered touches at close.
pub(in crate::host) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PREP_FRONT_PLAN"))
}

/// One index per existing ordered touch; a write-only touch can have none.
/// These indices are valid only for the immutable ListFront beside this plan.
pub(super) struct FrontPlan {
    indices: Box<[u16]>,
}

impl Drop for FrontPlan {
    fn drop(&mut self) {
        BYTES.fetch_sub(self.indices.len() * std::mem::size_of::<u16>(), Relaxed);
    }
}

impl FrontPlan {
    #[cfg(test)]
    pub(super) fn of(front: &refresh::ListFront) -> Option<Self> {
        let n = front.copies().len();
        if n > MOST_LIST || front.shadows().len() > MOST_LIST {
            return None;
        }
        // Build before publishing the reservation. Temporary work is bounded
        // by MOST_LIST as well; the Arc owners remain solely in ListFront.
        let mut by_key: ByCopy<u16> = ByCopy::default();
        for (i, (key, shadow)) in front.shadows().iter().enumerate() {
            if Arc::as_ptr(shadow) as usize != *key || by_key.insert(*key, i as u16).is_some() {
                return None;
            }
        }
        let mut indices = Vec::with_capacity(n);
        for &(key, from, to, _) in front.copies() {
            let i = by_key.get(&key).copied().unwrap_or(NO_SHADOW);
            if i == NO_SHADOW && from < to {
                return None;
            }
            indices.push(i);
        }
        Self::from_indices(front, indices)
    }

    /// The combined close-time fold already knows the owner of each touch.
    /// Verify its indices without constructing another lookup table, then
    /// apply the same bounds and process-wide reservation as the old path.
    pub(super) fn from_indices(front: &refresh::ListFront, indices: Vec<u16>) -> Option<Self> {
        let n = front.copies().len();
        if n > MOST_LIST || front.shadows().len() > MOST_LIST || indices.len() != n {
            return None;
        }
        for (&(key, from, to, _), &i) in front.copies().iter().zip(indices.iter()) {
            if i == NO_SHADOW {
                if from < to {
                    return None;
                }
            } else if !front.shadows().get(usize::from(i)).is_some_and(|(k, s)| *k == key && Arc::as_ptr(s) as usize == key) {
                return None;
            }
        }
        let bytes = n * std::mem::size_of::<u16>();
        BYTES.fetch_update(Relaxed, Relaxed, |held| held.checked_add(bytes).filter(|&n| n <= MOST_BYTES)).ok()?;
        let plan = Self { indices: indices.into_boxed_slice() };
        #[cfg(debug_assertions)]
        debug_assert!(plan.valid_for(front));
        Some(plan)
    }

    #[cfg(debug_assertions)]
    pub(super) fn valid_for(&self, front: &refresh::ListFront) -> bool {
        self.indices.len() == front.copies().len()
            && front.copies().iter().zip(self.indices.iter()).all(|(&(key, from, to, _), &i)| {
                if i == NO_SHADOW {
                    from >= to && !front.shadows().iter().any(|(k, _)| *k == key)
                } else {
                    front.shadows().get(usize::from(i)).is_some_and(|(k, s)| *k == key && Arc::as_ptr(s) as usize == key)
                }
            })
    }
}

pub(in crate::host) type Span = (Arc<crate::shadow::Shadow>, usize, usize);
pub(in crate::host) type Done = (usize, usize, usize);
pub(in crate::host) type Joined = (Vec<Span>, Vec<Done>);

struct Place {
    key: usize,
    from: usize,
    to: usize,
    given: usize,
    early: bool,
    // (summary index, owner index): no borrowed or owned Arc in retained room.
    shadow: Option<(usize, u16)>,
}

type Room = (ByCopy<usize>, Vec<Place>);
thread_local! {
    // The existing flat join already reuses scratch. Do not replace that
    // benefit with fresh allocations at every multi-list submission.
    static ROOM: std::cell::Cell<Option<Room>> = const { std::cell::Cell::new(None) };
}

/// The current group is ordered exactly as the original join, including
/// write-only first touches and per-part resets. Early bits are read at the
/// original point in the fold, after the caller closes the early work; no
/// early decision is cached. All outputs own precisely the surviving Arcs.
pub(in crate::host) fn join_prepared(summaries: &[Arc<Summary>], parts: &[usize], early: bool) -> Option<Joined> {
    if !on() {
        return None;
    }
    let result = join(summaries, parts, early, |s, k| summaries[s].early.done(k));
    COUNTS[usize::from(result.is_none())].fetch_add(1, Relaxed);
    if let Some((todo, done)) = &result {
        COUNTS[2].fetch_add((todo.len() + done.len()) as u64, Relaxed);
    }
    result
}

pub(super) fn join(summaries: &[Arc<Summary>], parts: &[usize], early: bool, mut done_at: impl FnMut(usize, usize) -> bool) -> Option<Joined> {
    // Check all immutable plans before even looking at an early bit. An
    // oversized or unsummarized group takes the exact existing path.
    let touched = summaries.iter().try_fold(0usize, |n, sum| {
        let plan = sum.front_plan.as_ref()?;
        if plan.indices.len() != sum.front.copies().len() {
            return None;
        }
        n.checked_add(plan.indices.len()).filter(|&n| n <= MOST_GROUP)
    })?;

    let (mut todo, mut done) = (Vec::new(), Vec::new());
    if let [sum] = summaries {
        // One closed list needs no cross-list merge or hash table at all.
        let plan = sum.front_plan.as_ref()?;
        for (k, (&(key, from, to, _), &i)) in sum.front.copies().iter().zip(plan.indices.iter()).enumerate() {
            if from >= to {
                continue;
            }
            if early && done_at(0, k) {
                done.push((key, from, to));
            } else if let Some((_, shadow)) = sum.front.shadows().get(usize::from(i)) {
                todo.push((shadow.clone(), from, to));
            }
        }
        return Some((todo, done));
    }

    let (mut at, mut places) = ROOM.take().unwrap_or_default();
    at.reserve(touched);
    places.reserve(touched);
    let mut part = 1;
    for (n, sum) in summaries.iter().enumerate() {
        if parts.contains(&n) {
            part += 1;
        }
        let plan = sum.front_plan.as_ref()?;
        for (k, (&(key, from, to, written), &i)) in sum.front.copies().iter().zip(plan.indices.iter()).enumerate() {
            let p = *at.entry(key).or_insert_with(|| {
                places.push(Place { key, from: usize::MAX, to: 0, given: 0, early, shadow: None });
                places.len() - 1
            });
            let p = &mut places[p];
            if p.given != part && from < to {
                (p.from, p.to) = (p.from.min(from), p.to.max(to));
                if early {
                    p.early &= done_at(n, k);
                }
            }
            if written {
                p.given = part;
            }
            if !p.early && p.shadow.is_none() && i != NO_SHADOW {
                p.shadow = Some((n, i));
            }
        }
    }
    for p in places.drain(..) {
        if p.from >= p.to {
            continue;
        }
        if p.early {
            done.push((p.key, p.from, p.to));
        } else if let Some((n, i)) = p.shadow {
            let (_, shadow) = &summaries[n].front.shadows()[usize::from(i)];
            todo.push((shadow.clone(), p.from, p.to));
        }
    }
    at.clear();
    if at.capacity() <= MOST_GROUP && places.capacity() <= MOST_GROUP {
        ROOM.set(Some((at, places)));
    }
    Some((todo, done))
}

pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [used, fallback, spans] = COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    if used + fallback != 0 {
        let bytes = BYTES.load(Relaxed);
        tracing::info!(used = used as f64 / frames, fallback = fallback as f64 / frames, spans = spans as f64 / frames, bytes, "prepared front joins per frame (immutable close-time bindings)");
    }
}
