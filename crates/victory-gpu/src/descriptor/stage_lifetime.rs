//! Recording lifetime boundary for shared, immutable descriptor views.
//!
//! Observe existing recording lifetimes. The optional native stage cache
//! uses the ended-owner prefix only as an additional retention condition,
//! never as a replacement for the existing retirement/fence protocol. A view
//! must be removed from lookup before taking its retirement stamp under the
//! same ordering lock as registration.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Default)]
struct Order {
    last: u64,
    live: BTreeMap<u64, Instant>,
    peak: usize,
    completion_ends: u64,
    other_ends: u64,
}

impl Order {
    fn begin(&mut self, now: Instant) -> Option<u64> {
        let serial = self.last.checked_add(1)?;
        self.last = serial;
        self.live.insert(serial, now);
        self.peak = self.peak.max(self.live.len());
        Some(serial)
    }

    fn end(&mut self, serial: u64, completion: bool) {
        if self.live.remove(&serial).is_some() {
            let count = if completion { &mut self.completion_ends } else { &mut self.other_ends };
            *count = count.saturating_add(1);
        }
    }

    // all recorded owners at or before this serial have ended. This is
    // not a proof of GPU completion: legacy reset/drop also ends owners.
    fn ended_prefix(&self) -> u64 {
        self.live.first_key_value().map_or(self.last, |(&oldest, _)| oldest - 1)
    }
}

static ORDER: OnceLock<Mutex<Order>> = OnceLock::new();

fn order() -> &'static Mutex<Order> {
    ORDER.get_or_init(|| Mutex::new(Order::default()))
}

/// `VICTORY_STAGE_LIFETIME=1` (off by default, read once): collect the
/// recording serials and oldest live recording for the shared descriptor
/// stage design. Does not change the existing allocation or fence path.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| native_epoch() || std::env::var("VICTORY_STAGE_LIFETIME").as_deref() == Ok("1"))
}

/// `VICTORY_NATIVE_STAGE_EPOCH=1` (off, read once): retain unpublished
/// native kept views until every earlier recording has ended, in addition
/// to the existing age and submission retirement conditions.
pub(crate) fn native_epoch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_NATIVE_STAGE_EPOCH").as_deref() == Ok("1"))
}

/// Call only after unpublishing the lookup entry. Registration and the stamp
/// share a mutex, so a new owner registered after this stamp cannot have
/// observed the unpublished entry. The stamp alone cannot authorize reuse.
pub(crate) fn unpublished_stamp() -> u64 {
    order().lock().unwrap_or_else(|e| e.into_inner()).last
}

pub(crate) fn ended_prefix() -> u64 {
    order().lock().unwrap_or_else(|e| e.into_inner()).ended_prefix()
}

/// Owned by the draw state. Moving that state into the final detached part
/// moves the lease with it, including over cuts and queue waits.
#[derive(Default)]
pub(crate) struct Live(Option<Active<'static>>);

struct Active<'a> {
    registry: &'a Mutex<Order>,
    serial: u64,
}

impl<'a> Active<'a> {
    fn begin(registry: &'a Mutex<Order>) -> Option<Self> {
        let serial = registry.lock().unwrap_or_else(|e| e.into_inner()).begin(Instant::now())?;
        Some(Self { registry, serial })
    }

    fn end(&mut self, completion: bool) {
        if self.serial != 0 {
            self.registry.lock().unwrap_or_else(|e| e.into_inner()).end(self.serial, completion);
            self.serial = 0;
        }
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.end(false);
    }
}

impl Live {
    pub(crate) fn begin(&mut self) {
        if self.0.is_none() && enabled() {
            self.0 = Active::begin(order());
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.0.is_some()
    }

    /// Exact recording identity for local caches under this live lease.
    pub(crate) fn serial(&self) -> Option<u64> {
        self.0.as_ref().map(|active| active.serial)
    }

    /// The existing owner calls its normal completion path. Some legacy
    /// synchronous callers do not propagate submission errors; this is
    /// observational evidence, not an independently verified fence value.
    pub(crate) fn completed(&mut self) {
        if let Some(mut active) = self.0.take() {
            active.end(true);
        }
    }

    pub(crate) fn abandon(&mut self) {
        drop(self.0.take());
    }
}

pub(crate) fn line() {
    if !enabled() {
        return;
    }
    let (last, prefix, live, peak, oldest_ms, completion, other) = {
        let order = order().lock().unwrap_or_else(|e| e.into_inner());
        (
            order.last,
            order.ended_prefix(),
            order.live.len(),
            order.peak,
            order.live.first_key_value().map_or(0, |(_, at)| at.elapsed().as_millis() as u64),
            order.completion_ends,
            order.other_ends,
        )
    };
    tracing::info!(last, prefix, live, peak, oldest_ms, completion, other, "descriptor stage recording lifetimes (cumulative, observational only)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_order_completion_cannot_advance_past_old_recording() {
        let mut order = Order::default();
        let now = Instant::now();
        let a = order.begin(now).unwrap();
        let b = order.begin(now).unwrap();
        let cut = order.last;
        let c = order.begin(now).unwrap();
        order.end(b, true);
        assert_eq!(order.ended_prefix(), 0);
        order.end(a, true);
        assert_eq!(order.ended_prefix(), cut);
        assert!(order.ended_prefix() < c);
        order.end(c, true);
        assert_eq!(order.ended_prefix(), c);
    }

    #[test]
    fn reset_and_duplicate_end_do_not_disturb_other_recordings() {
        let mut order = Order::default();
        let a = order.begin(Instant::now()).unwrap();
        let b = order.begin(Instant::now()).unwrap();
        order.end(a, false);
        order.end(a, true);
        assert_eq!(order.other_ends, 1);
        assert_eq!(order.completion_ends, 0);
        assert_eq!(order.ended_prefix(), a);
        assert_eq!(order.peak, 2);
        order.end(b, true);
        assert_eq!(order.ended_prefix(), b);
    }

    #[test]
    fn serial_never_wraps_to_a_live_identity() {
        let mut order = Order { last: u64::MAX, ..Order::default() };
        assert!(order.begin(Instant::now()).is_none());
        assert_eq!(order.ended_prefix(), u64::MAX);
        assert!(order.live.is_empty());
    }

    #[test]
    fn moving_a_lease_keeps_it_live_and_completion_counts_once() {
        let registry = Mutex::new(Order::default());
        let active = Active::begin(&registry).unwrap();
        let mut detached = active;
        assert_eq!(registry.lock().unwrap().live.len(), 1);
        detached.end(true);
        drop(detached);
        let order = registry.lock().unwrap();
        assert_eq!((order.completion_ends, order.other_ends, order.live.len()), (1, 0, 0));
    }

    #[test]
    fn dropping_unsubmitted_lease_does_not_end_later_owner() {
        let registry = Mutex::new(Order::default());
        let abandoned = Active::begin(&registry).unwrap();
        let live = Active::begin(&registry).unwrap();
        drop(abandoned);
        assert_eq!(registry.lock().unwrap().ended_prefix(), 1);
        drop(live);
        let order = registry.lock().unwrap();
        assert_eq!((order.other_ends, order.ended_prefix()), (2, 2));
    }
}
