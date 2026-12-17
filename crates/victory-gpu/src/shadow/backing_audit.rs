//! Bounded, opt-in census of the CPU backing used by two-sided shadows.
//! A shadow id is a lifetime identity, not a physical-section or content
//! certificate. No reader is inferred absent, and no bytes, locks or fences
//! are removed by this observer. Counts are logical extents, not OS commit.
use super::Shadow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};

const MIN: u64 = 4 << 20;
const BIG: u64 = 64 << 20;
const SLOTS: usize = 32;
const PROBES: usize = 8;
const RESERVED: u64 = u64::MAX;

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Use {
    RefreshCompare,
    UnderCompare,
    EchoCompare,
    RefreshFill,
    LandingReference,
    OwnUpload,
    StagingPlan,
    LazyReference,
    LazyWrite,
    ArenaSameAddressCompare,
    ArenaOtherCompare,
    OtherRead,
}
const N: usize = 12;
const NAMES: [&str; N] = [
    "refresh_compare_extent", "under_compare_extent", "echo_compare_extent",
    "refresh_fill_extent", "landing_reference_extent", "own_upload_source_bytes",
    "staging_send_planned_extent", "lazy_reference_attempt_extent", "lazy_side_write_bytes",
    "arena_same_address_compare_extent", "arena_other_compare_extent", "other_read_extent",
];

struct Slot {
    id: AtomicU64,
    span: AtomicU64,
    card_span: AtomicU64,
    kind: AtomicU64,
    retired: AtomicU64,
    calls: [AtomicU64; N],
    bytes: [AtomicU64; N],
}

impl Slot {
    const fn new() -> Self {
        Self {
            id: AtomicU64::new(0),
            span: AtomicU64::new(0),
            card_span: AtomicU64::new(0),
            kind: AtomicU64::new(0),
            retired: AtomicU64::new(0),
            calls: [const { AtomicU64::new(0) }; N],
            bytes: [const { AtomicU64::new(0) }; N],
        }
    }

    fn record(&self, site: Use, n: usize) {
        self.calls[site as usize].fetch_add(1, Relaxed);
        self.bytes[site as usize].fetch_add(n as u64, Relaxed);
    }
}

// Separate cohorts keep a flood of small windows from excluding the large
// heaps. No reuse: even a delayed event cannot be attributed to a new copy.
static SMALL: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
static LARGE: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
static ELIGIBLE: AtomicU64 = AtomicU64::new(0);
static EXCLUDED: AtomicU64 = AtomicU64::new(0);
static LINES: AtomicU64 = AtomicU64::new(0);

/// VICTORY_SHADOW_BACKING_AUDIT=1 (off, read once): lifetime census of at
/// most 32 carded shadows in each size cohort. No address-space scan,
/// resource query, allocation or retained Shadow/COM reference.
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SHADOW_BACKING_AUDIT"))
}

fn table(len: u64) -> &'static [Slot; SLOTS] {
    if len >= BIG { &LARGE } else { &SMALL }
}

fn probes(id: u64) -> impl Iterator<Item = usize> {
    let first = (id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 59) as usize;
    (0..PROBES).map(move |n| (first + n) & (SLOTS - 1))
}

fn find(slots: &[Slot; SLOTS], id: u64) -> Option<&Slot> {
    if id == 0 || id == RESERVED {
        return None;
    }
    probes(id).map(|i| &slots[i]).find(|s| s.id.load(Acquire) == id)
}

fn claim(slots: &[Slot; SLOTS], id: u64, span: u64, card_span: u64, kind: u64) -> bool {
    if id == 0 || id == RESERVED {
        return false;
    }
    for i in probes(id) {
        let s = &slots[i];
        if s.id.compare_exchange(0, RESERVED, Acquire, Relaxed).is_err() {
            continue;
        }
        s.span.store(span, Relaxed);
        s.card_span.store(card_span, Relaxed);
        s.kind.store(kind, Relaxed);
        // Immutable identity and extent precede publication to readers.
        s.id.store(id, Release);
        return true;
    }
    false
}

pub(super) fn register(shadow: &Shadow) {
    if !on() || shadow.len < MIN {
        return;
    }
    let Some(card) = &shadow.card else { return };
    // Direct arenas can already have exactly one CPU address range. The
    // equality is of virtual addresses only; it says nothing about title
    // aliases, physical pages or whether the GPU uses another backing.
    let kind = if card.staging.is_some() {
        if shadow.arena { 1 } else { 0 }
    } else if shadow.data as u64 == shadow.start {
        2
    } else {
        3
    };
    ELIGIBLE.fetch_add(1, Relaxed);
    if !claim(table(shadow.len), shadow.id, shadow.len, card.size, kind) {
        EXCLUDED.fetch_add(1, Relaxed);
    }
}

#[inline]
pub(crate) fn record(shadow: &Shadow, site: Use, n: usize) {
    if n != 0 && on() && shadow.card.is_some() && shadow.len >= MIN
        && let Some(s) = find(table(shadow.len), shadow.id) {
        s.record(site, n);
    }
}

pub(super) fn retire(shadow: &Shadow) {
    if on() && shadow.card.is_some() && shadow.len >= MIN
        && let Some(s) = find(table(shadow.len), shadow.id) {
        s.retired.store(1, Release);
    }
}

pub(super) fn line() {
    if !on() || !LINES.fetch_add(1, Relaxed).is_multiple_of(10) {
        return;
    }
    tracing::info!(
        eligible = ELIGIBLE.load(Relaxed),
        excluded = EXCLUDED.load(Relaxed),
        sites = ?NAMES,
        "shadow backing audit (cumulative sampled lifetimes; compare/plan extents are not measured traffic)"
    );
    for s in SMALL.iter().chain(LARGE.iter()) {
        let id = s.id.load(Acquire);
        if id == 0 || id == RESERVED {
            continue;
        }
        let retired = s.retired.load(Acquire) != 0;
        let kind = match s.kind.load(Relaxed) {
            0 => "staging",
            1 => "arena staging",
            2 => "direct same address",
            _ => "direct other address",
        };
        let calls = std::array::from_fn::<_, N, _>(|i| s.calls[i].load(Relaxed));
        let bytes = std::array::from_fn::<_, N, _>(|i| s.bytes[i].load(Relaxed));
        tracing::info!(
            shadow_id = id,
            kind,
            retired,
            logical_span = s.span.load(Relaxed),
            logical_card_span = s.card_span.load(Relaxed),
            ?calls,
            ?bytes,
            "shadow backing sample"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifetime_identity_and_counters_do_not_follow_reused_addresses() {
        let slots = [const { Slot::new() }; SLOTS];
        assert!(claim(&slots, 1, MIN, MIN, 0));
        let s = find(&slots, 1).unwrap();
        s.record(Use::OwnUpload, 100);
        s.record(Use::OwnUpload, 20);
        s.record(Use::LandingReference, 9);
        s.retired.store(1, Release);
        assert!(claim(&slots, 2, MIN, MIN, 0));
        let other = find(&slots, 2).unwrap();
        assert_eq!(other.calls[Use::OwnUpload as usize].load(Relaxed), 0);
        assert_eq!(other.bytes[Use::LandingReference as usize].load(Relaxed), 0);
        assert_eq!(s.calls[Use::OwnUpload as usize].load(Relaxed), 2);
        assert_eq!(s.bytes[Use::OwnUpload as usize].load(Relaxed), 120);
        assert_eq!(s.bytes[Use::LandingReference as usize].load(Relaxed), 9);
        assert!(find(&slots, 0).is_none());
        assert!(find(&slots, RESERVED).is_none());
    }

    #[test]
    fn saturated_cohort_never_replaces_an_older_lifetime() {
        let slots = [const { Slot::new() }; SLOTS];
        for (i, s) in slots.iter().enumerate() {
            s.id.store(i as u64 + 1, Release);
        }
        assert!(!claim(&slots, 999, MIN, MIN, 1));
        assert!(find(&slots, 999).is_none());
        assert!(slots.iter().enumerate().all(|(i, s)| s.id.load(Acquire) == i as u64 + 1));
    }
}
