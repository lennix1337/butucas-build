//! Observational commit audit for fresh Windows SEC_RESERVE pool backing.
//!
//! A section owns two monotone bits per physical 4 KiB page, shared by all
//! aliases through its Arc. Mark the entire attempted range BEFORE the OS
//! commit; even a failed attempt leaves its premark. A successful exact
//! commit records positive materialization history. Unmapping a view never
//! clears either mark. A reused OS handle must get a new PoolCommit.
//!
//! This is deliberately NOT an absence certificate. Clear means only that
//! no covered premark was observed; a writer may be missing or racing, and
//! the external view registry may have changed. No caller may skip a title
//! access, fault, or merge based on this result. The global audit revocation
//! is irreversible and allocation-free, including in the alias-pool VEH.

use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const PAGE: usize = 4096;
const WORD_PAGES: usize = u64::BITS as usize;
// At most 1 MiB of combined bitmap storage per section (16 GiB backing).
const MAX_PAGES: usize = 1 << 22;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static REVOKED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static MAPPING_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static EXTERNAL_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);

// Writer enrollment experiment. No runtime lease admission: the isolated
// production-handler fixture alone enables this before starting any writers.
// Unknown section writers use the global exclusive side, so revocation of
// the observational registry cannot bypass an already held fixture lease.
static COMMIT_GATE_FIXTURE: AtomicBool = AtomicBool::new(false);
static COMMIT_GATE_GLOBAL: RwLock<()> = RwLock::new(());
static COMMIT_GATE_WAITING: AtomicUsize = AtomicUsize::new(0);

#[must_use = "hold across the actual OS commit"]
pub struct CommitWriter<'a> {
    _guard: CommitWriterGuard<'a>,
}

enum CommitWriterGuard<'a> {
    Disabled,
    Known { _section: RwLockReadGuard<'a, ()>, _global: RwLockReadGuard<'static, ()> },
    Unknown { _global: RwLockWriteGuard<'static, ()> },
}

impl<'a> CommitWriter<'a> {
    fn new(section: Option<&'a PoolCommit>) -> Self {
        if !COMMIT_GATE_FIXTURE.load(Ordering::Acquire) {
            return Self { _guard: CommitWriterGuard::Disabled };
        }
        COMMIT_GATE_WAITING.fetch_add(1, Ordering::Release);
        let guard = match section {
            Some(section) => {
                let global = COMMIT_GATE_GLOBAL.read().unwrap_or_else(|e| e.into_inner());
                let section = section.commit_gate.read().unwrap_or_else(|e| e.into_inner());
                CommitWriterGuard::Known { _section: section, _global: global }
            }
            None => CommitWriterGuard::Unknown {
                _global: COMMIT_GATE_GLOBAL.write().unwrap_or_else(|e| e.into_inner()),
            },
        };
        COMMIT_GATE_WAITING.fetch_sub(1, Ordering::Release);
        Self { _guard: guard }
    }
}

/// Fixture-only exclusion of enrolled commit calls, NOT a certificate of
/// absence, mapping lifetime or complete external/native writer coverage.
#[must_use]
pub struct CommitGateFixture<'a> {
    _section: RwLockWriteGuard<'a, ()>,
    _global: RwLockReadGuard<'static, ()>,
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let requested = std::env::var_os("VICTORY_POOL_COMMIT_AUDIT").is_some_and(|v| v == "1");
        let enabled = requested && published::initialize();
        if requested && !enabled {
            revoke(&REVOKED);
        }
        ENABLED.store(enabled, Ordering::Release);
        enabled
    })
}

/// A report of the audit marks, NOT a statement about OS memory state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    /// No premark observed anywhere in the requested extent.
    Clear,
    /// At least one physical page was premarked (possibly a failed commit).
    Marked,
    /// No usable audit observation, e.g. invalid extent or unknown writer.
    Unknown,
}

/// Positive history of successful, exact OS commit operations. This is not
/// a claim that a particular virtual view is accessible, nor evidence that
/// an unobserved page is reserved. Incomplete writer coverage remains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Materialization {
    Observed,
    Unconfirmed,
    Unknown,
}

/// One actual commit attempt against a backing extent. Premark precedes
/// the OS call; only the exact successful return may finish positively.
/// Dropping a receipt or finishing with failure never clears premarks.
#[must_use = "hold across the actual backing commit and report its result"]
pub struct CommitAttempt<'a> {
    section: &'a PoolCommit,
    revoked: &'a AtomicBool,
    offset: usize,
    len: usize,
}

impl CommitAttempt<'_> {
    pub fn finish(self, success: bool) {
        if success && !self.revoked.load(Ordering::SeqCst) {
            self.section.materialized_with(self.revoked, self.offset, self.len);
        }
    }
}

/// Called BEFORE an unclassified writer can attempt an OS mutation of
/// backing. No allocation, logging, locks, or other handler dependencies.
pub fn revoke_unknown_writer() {
    revoke(&REVOKED);
}

/// Once revoked, no new or existing section can report a usable observation.
pub fn audit_revoked() -> bool {
    REVOKED.load(Ordering::SeqCst)
}

fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire) && !audit_revoked()
}

/// Symmetric admission: if either side begins while the other is active,
/// observation is revoked before the caller may enter the OS. Sequentially
/// consistent operations prevent both sides from missing each other.
fn begin_overlap(own: &AtomicU64, other: &AtomicU64, revoked: &AtomicBool) -> bool {
    if own.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_add(1)).is_err() {
        revoke(revoked);
        return false;
    }
    if other.load(Ordering::SeqCst) != 0 {
        revoke(revoked);
    }
    true
}

/// Hold from before a real OS mapping mutation through its publication or
/// retirement. Not a runtime exclusion lock: conflicting external calls
/// invalidate the audit and both may retain their legacy behavior.
#[must_use = "hold across the actual mapping mutation"]
pub struct MappingMutation(bool);

impl Drop for MappingMutation {
    fn drop(&mut self) {
        if self.0 {
            MAPPING_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

pub fn begin_mapping_mutation() -> MappingMutation {
    MappingMutation(enabled() && begin_overlap(&MAPPING_IN_FLIGHT, &EXTERNAL_IN_FLIGHT, &REVOKED))
}

/// Hold across the external OS call, including its failure path.
#[must_use = "hold across the external OS mutation"]
pub struct ExternalMutation(bool);

impl Drop for ExternalMutation {
    fn drop(&mut self) {
        if self.0 {
            EXTERNAL_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Start admission before discovering an unknown whole-allocation extent.
/// The subsequent range check must still be held through the OS operation.
pub fn begin_external_mutation() -> ExternalMutation {
    ExternalMutation(enabled() && begin_overlap(&EXTERNAL_IN_FLIGHT, &MAPPING_IN_FLIGHT, &REVOKED))
}

/// Conservatively invalidate on an external native mutation overlapping a
/// known current or former pool block. Null means a fresh allocation at an
/// OS-chosen address; an unknown non-null extent must revoke. No registry
/// lock, allocation or virtual memory query is taken here.
pub fn invalidate_external_range(at: usize, len: usize) -> ExternalMutation {
    if !enabled() || at == 0 {
        return ExternalMutation(false);
    }
    let active = begin_external_mutation();
    published::invalidate_external_range(at, len);
    active
}

fn revoke(revoked: &AtomicBool) {
    revoked.store(true, Ordering::SeqCst);
}

/// Per-section audit state. The identity is independent of the OS handle.
/// The caller owns the Arc for the lifetime of its actual backing section
/// and pins a matching view/offset when observing; this module does not own
/// any OS mapping or guarantee the lifetime of a raw virtual address.
#[derive(Debug)]
pub struct PoolCommit {
    id: u64,
    bytes: usize,
    bits: Box<[AtomicU64]>,
    materialized: Box<[AtomicU64]>,
    commit_gate: RwLock<()>,
}

impl PoolCommit {
    /// Create only for a successfully created, fresh, entirely reserved
    /// Windows pool section, before any writer can access it. A refusal
    /// yields no observation for this section; the adapter must not infer
    /// clear bits from an absent Arc.
    pub fn new(bytes: usize) -> Option<Arc<Self>> {
        if bytes == 0 || !bytes.is_multiple_of(PAGE) || bytes / PAGE > MAX_PAGES {
            return None;
        }
        let words = (bytes / PAGE).div_ceil(WORD_PAGES);
        let mut bits = Vec::new();
        bits.try_reserve_exact(words).ok()?;
        bits.resize_with(words, || AtomicU64::new(0));
        let mut materialized = Vec::new();
        materialized.try_reserve_exact(words).ok()?;
        materialized.resize_with(words, || AtomicU64::new(0));
        let id = NEXT_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()?;
        Some(Arc::new(Self { id, bytes, bits: bits.into_boxed_slice(), materialized: materialized.into_boxed_slice(), commit_gate: RwLock::new(()) }))
    }

    /// Called around the actual explicit HLE commit, including unknown
    /// backing. Independent of audit revocation; disabled in normal runs.
    pub fn begin_commit_writer(section: Option<&Self>) -> CommitWriter<'_> {
        CommitWriter::new(section)
    }

    /// Enable only in a fresh, isolated handler fixture before any writers
    /// start. No production call site or environment switch admits leases.
    /// # Safety
    /// No concurrent or already in-flight commit calls may exist at enable.
    #[doc(hidden)]
    pub unsafe fn enable_commit_gate_fixture() {
        COMMIT_GATE_FIXTURE.store(true, Ordering::Release);
    }

    /// # Safety
    /// Only the isolated fixture may call this, after enabling the gate.
    /// The caller must hold actual section/view lifetime separately, must
    /// not access guest memory or call a writer while holding the lease,
    /// and must exclude unenrolled native writers by fixture construction.
    #[doc(hidden)]
    pub unsafe fn exclusive_commit_gate_fixture(&self) -> CommitGateFixture<'_> {
        assert!(COMMIT_GATE_FIXTURE.load(Ordering::Acquire));
        let global = COMMIT_GATE_GLOBAL.read().unwrap_or_else(|e| e.into_inner());
        let section = self.commit_gate.write().unwrap_or_else(|e| e.into_inner());
        CommitGateFixture { _section: section, _global: global }
    }

    #[doc(hidden)]
    pub fn commit_gate_fixture_waiting() -> usize {
        COMMIT_GATE_WAITING.load(Ordering::Acquire)
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// Mark every intersected physical page BEFORE the actual OS call,
    /// including the page-rounded head and tail. No rollback on failure.
    /// An invalid extent revokes the audit; false never authorizes treating
    /// the range as uncommitted. This is not an OS commit authorization.
    pub fn mark(&self, offset: usize, len: usize) -> bool {
        self.mark_with(&REVOKED, offset, len)
    }

    /// Explicit writer receipt for an exact physical backing extent. Caller
    /// must hold the actual mapping and section lifetime across the OS call.
    pub fn prepare_commit(&self, offset: usize, len: usize) -> Option<CommitAttempt<'_>> {
        self.prepare_with(&REVOKED, offset, len)
    }

    /// A positive observation requires every intersecting page to have a
    /// successful recorded commit. No false result is absence authority.
    pub fn observe_materialization(&self, offset: usize, len: usize) -> Materialization {
        self.observe_materialized_with(&REVOKED, offset, len)
    }

    fn prepare_with<'a>(&'a self, revoked: &'a AtomicBool, offset: usize, len: usize) -> Option<CommitAttempt<'a>> {
        if !offset.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
            revoke(revoked);
            return None;
        }
        if !self.mark_with(revoked, offset, len) || revoked.load(Ordering::SeqCst) {
            return None;
        }
        Some(CommitAttempt { section: self, revoked, offset, len })
    }

    fn materialized_with(&self, revoked: &AtomicBool, offset: usize, len: usize) {
        let Some(words) = self.words(offset, len) else {
            revoke(revoked);
            return;
        };
        for (word, mask) in words {
            self.materialized[word].fetch_or(mask, Ordering::AcqRel);
        }
    }

    fn observe_materialized_with(&self, revoked: &AtomicBool, offset: usize, len: usize) -> Materialization {
        if revoked.load(Ordering::SeqCst) {
            return Materialization::Unknown;
        }
        let Some(mut words) = self.words(offset, len) else {
            return Materialization::Unknown;
        };
        let all = words.all(|(word, mask)| self.materialized[word].load(Ordering::Acquire) & mask == mask);
        if revoked.load(Ordering::SeqCst) {
            Materialization::Unknown
        } else if all {
            Materialization::Observed
        } else {
            Materialization::Unconfirmed
        }
    }

    /// Observe an already resolved physical offset within this exact section.
    /// Mixed ranges report Marked. A globally revoked audit reports Unknown
    /// even for marked pages. Concurrent marks or revocation after this
    /// call can change the answer: no lease or synchronization is implied.
    pub fn observe(&self, offset: usize, len: usize) -> Observation {
        self.observe_with(&REVOKED, offset, len)
    }

    fn words(&self, offset: usize, len: usize) -> Option<impl Iterator<Item = (usize, u64)>> {
        let end = offset.checked_add(len)?;
        if len == 0 || end > self.bytes {
            return None;
        }
        let first = offset / PAGE;
        let last = end.div_ceil(PAGE);
        Some((first / WORD_PAGES..=(last - 1) / WORD_PAGES).map(move |word| {
            let base = word * WORD_PAGES;
            let lo = first.saturating_sub(base);
            let hi = (last - base).min(WORD_PAGES);
            let mask = (u64::MAX << lo) & (u64::MAX >> (WORD_PAGES - hi));
            (word, mask)
        }))
    }

    fn mark_with(&self, revoked: &AtomicBool, offset: usize, len: usize) -> bool {
        let Some(words) = self.words(offset, len) else {
            revoke(revoked);
            return false;
        };
        for (word, mask) in words {
            self.bits[word].fetch_or(mask, Ordering::AcqRel);
        }
        true
    }

    fn observe_with(&self, revoked: &AtomicBool, offset: usize, len: usize) -> Observation {
        if revoked.load(Ordering::SeqCst) {
            return Observation::Unknown;
        }
        let Some(mut words) = self.words(offset, len) else {
            return Observation::Unknown;
        };
        let marked = words.any(|(word, mask)| self.bits[word].load(Ordering::Acquire) & mask != 0);
        if revoked.load(Ordering::SeqCst) {
            Observation::Unknown
        } else if marked {
            Observation::Marked
        } else {
            Observation::Clear
        }
    }
}


/// The handler's publication is deliberately bounded and retains section
/// metadata for the process lifetime. A slot key is never reused for a
/// different virtual 64 KiB block; each publication of that block has a
/// fresh generation. No pointer dereference or reclamation is needed in VEH.
mod published {
    use super::*;
    use std::sync::{Mutex, OnceLock};
    use std::sync::atomic::AtomicUsize;

    const BLOCK: usize = 64 * 1024;
    const SLOTS: usize = 1 << 20;
    const PROBES: usize = 32;
    const SECTIONS: usize = 4096;
    const BITMAP_BUDGET: usize = 16 << 20;

    // [26-bit generation | 7-bit pin count | active | 12-bit section slot |
    // 18-bit physical block]. Section bounds are checked before publication.
    const OFFSET_BITS: u32 = 18;
    const SLOT_BITS: u32 = 12;
    const OFFSET_MASK: u64 = (1 << OFFSET_BITS) - 1;
    const SLOT_MASK: u64 = (1 << SLOT_BITS) - 1;
    const ACTIVE: u64 = 1 << 30;
    const PIN: u64 = 1 << 31;
    const PINS: u64 = 0x7f * PIN;
    const GENERATION: u64 = 1 << 38;
    const GEN_MASK: u64 = u64::MAX << 38;

    struct Slot {
        key: AtomicUsize,
        state: AtomicU64,
    }

    impl Slot {
        const fn new() -> Self {
            Self { key: AtomicUsize::new(0), state: AtomicU64::new(0) }
        }
    }

    pub(super) struct Registry<const N: usize> {
        slots: Box<[Slot]>,
        sections: Box<[OnceLock<Arc<PoolCommit>>]>,
        register: Mutex<usize>,
    }

    impl<const N: usize> Registry<N> {
        fn try_new() -> Option<Self> {
            // Allocate and initialize in place on the heap, without a
            // multi-megabyte array temporary on the startup thread's stack.
            let mut slots = Vec::new();
            slots.try_reserve_exact(N).ok()?;
            slots.resize_with(N, Slot::new);
            let mut sections = Vec::new();
            sections.try_reserve_exact(SECTIONS).ok()?;
            sections.resize_with(SECTIONS, OnceLock::new);
            Some(Self {
                slots: slots.into_boxed_slice(),
                sections: sections.into_boxed_slice(),
                register: Mutex::new(0),
            })
        }

        #[cfg(test)]
        fn new() -> Self {
            Self::try_new().expect("test registry allocation")
        }

        // Only publication (never VEH) registers an Arc. The lock is
        // independent of title memory and protects only this bounded table.
        fn section_slot(&self, section: &Arc<PoolCommit>) -> Option<usize> {
            let start = (section.id() as usize) % SECTIONS;
            if self.sections[start].get().is_some_and(|existing| Arc::ptr_eq(existing, section)) {
                return Some(start);
            }
            let mut retained = self.register.lock().ok()?;
            for index in (0..SECTIONS).map(|n| (start + n) % SECTIONS) {
                let slot = &self.sections[index];
                if let Some(existing) = slot.get() {
                    if Arc::ptr_eq(existing, section) {
                        return Some(index);
                    }
                } else {
                    let bytes = (section.bits.len() + section.materialized.len()) * size_of::<AtomicU64>();
                    let total = retained.checked_add(bytes)?;
                    if total > BITMAP_BUDGET {
                        return None;
                    }
                    slot.set(Arc::clone(section)).ok()?;
                    *retained = total;
                    return Some(index);
                }
            }
            None
        }

        fn find(&self, block: usize, insert: bool) -> Option<&Slot> {
            let key = block.checked_add(1)?;
            let start = block.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_right(19) % N;
            for probe in 0..PROBES.min(N) {
                let slot = &self.slots[(start + probe) % N];
                let found = slot.key.load(Ordering::Acquire);
                if found == key {
                    return Some(slot);
                }
                if found == 0 {
                    if !insert {
                        return None;
                    }
                    match slot.key.compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire) {
                        Ok(_) => return Some(slot),
                        Err(actual) if actual == key => return Some(slot),
                        Err(_) => {}
                    }
                }
            }
            None
        }

        fn publish(&self, revoked: &AtomicBool, at: usize, len: usize, section: &Arc<PoolCommit>, offset: usize) -> bool {
            if revoked.load(Ordering::SeqCst) {
                return false;
            }
            let valid = at != 0
                && len != 0
                && at.is_multiple_of(BLOCK)
                && len.is_multiple_of(BLOCK)
                && offset.is_multiple_of(BLOCK)
                && at.checked_add(len).is_some()
                && offset.checked_add(len).is_some_and(|end| end <= section.bytes);
            if !valid {
                revoke(revoked);
                return false;
            }
            let Some(index) = self.section_slot(section) else {
                revoke(revoked);
                return false;
            };
            for delta in (0..len).step_by(BLOCK) {
                let Some(slot) = self.find((at + delta) / BLOCK, true) else {
                    revoke(revoked);
                    return false;
                };
                let old = slot.state.load(Ordering::Acquire);
                if old & (ACTIVE | PINS) != 0 {
                    // Replacement without prior retirement is not covered.
                    revoke(revoked);
                    return false;
                }
                let Some(generation) = (old & GEN_MASK).checked_add(GENERATION) else {
                    revoke(revoked);
                    return false;
                };
                let physical = ((offset + delta) / BLOCK) as u64;
                if physical > OFFSET_MASK {
                    revoke(revoked);
                    return false;
                }
                let new = generation | ACTIVE | ((index as u64) << OFFSET_BITS) | physical;
                if slot.state.compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire).is_err() {
                    revoke(revoked);
                    return false;
                }
            }
            !revoked.load(Ordering::SeqCst)
        }

        // Called BEFORE the OS can change a real pool mapping. A live
        // handler pin prevents exact retirement; revoke rather than wait
        // under the mapper's locks. The existing OS operation may proceed
        // because this is an audit, never an absence fast path.
        fn unpublish(&self, revoked: &AtomicBool, at: usize, len: usize) {
            if revoked.load(Ordering::SeqCst) {
                return;
            }
            let Some(end) = at.checked_add(len) else {
                revoke(revoked);
                return;
            };
            if len == 0 || at == 0 || !at.is_multiple_of(BLOCK) || !len.is_multiple_of(BLOCK) || len / BLOCK > MAX_PAGES / (BLOCK / PAGE) {
                revoke(revoked);
                return;
            }
            for block in at / BLOCK..end / BLOCK {
                let Some(slot) = self.find(block, false) else {
                    // No published pool view to retire at this block.
                    continue;
                };
                let old = slot.state.load(Ordering::Acquire);
                if old & PINS != 0
                    || slot.state.compare_exchange(old, old & GEN_MASK, Ordering::AcqRel, Ordering::Acquire).is_err()
                {
                    revoke(revoked);
                    return;
                }
            }
        }

        fn pin<'a>(&'a self, revoked: &'a AtomicBool, at: usize) -> Option<Pin<'a>> {
            if revoked.load(Ordering::SeqCst) {
                return None;
            }
            let slot = self.find(at / BLOCK, false)?;
            // Bounded retries: contention is Unknown, not a blocking wait.
            for _ in 0..4 {
                let old = slot.state.load(Ordering::Acquire);
                if old & ACTIVE == 0 || old & PINS == PINS {
                    return None;
                }
                if slot.state.compare_exchange_weak(old, old + PIN, Ordering::AcqRel, Ordering::Acquire).is_err() {
                    continue;
                }
                let mut pin = Pin { slot, attempt: None };
                let index = ((old >> OFFSET_BITS) & SLOT_MASK) as usize;
                let physical = (old & OFFSET_MASK) as usize * BLOCK + at % BLOCK;
                let section = self.sections.get(index)?.get()?;
                pin.attempt = Some(section.prepare_with(revoked, physical & !(PAGE - 1), PAGE)?);
                return Some(pin);
            }
            None
        }

        fn premark<'a>(&'a self, revoked: &'a AtomicBool, at: usize) -> Option<Pin<'a>> {
            let pin = self.pin(revoked, at);
            if pin.is_none() {
                revoke(revoked);
            }
            pin
        }

        fn invalidate_external(&self, revoked: &AtomicBool, at: usize, len: usize) {
            let Some(end) = at.checked_add(len) else {
                revoke(revoked);
                return;
            };
            if len == 0 || len > MAX_PAGES * PAGE {
                revoke(revoked);
                return;
            }
            // Include retired keys: an OS unmap may be between retirement
            // and completion, or the address may have been reused externally.
            if (at / BLOCK..=(end - 1) / BLOCK).any(|block| self.find(block, false).is_some()) {
                revoke(revoked);
            }
        }
    }

    pub(super) struct Pin<'a> {
        slot: &'a Slot,
        attempt: Option<CommitAttempt<'a>>,
    }

    impl<'a> Pin<'a> {
        pub(super) fn section(&self) -> Option<&'a PoolCommit> {
            self.attempt.as_ref().map(|attempt| attempt.section)
        }

        pub(super) fn finish(mut self, success: bool) {
            if let Some(attempt) = self.attempt.take() {
                attempt.finish(success);
            }
        }
    }

    impl Drop for Pin<'_> {
        fn drop(&mut self) {
            // Retirement cannot overwrite a pinned state; it revokes instead.
            self.slot.state.fetch_sub(PIN, Ordering::Release);
        }
    }

    static REGISTRY: OnceLock<Registry<SLOTS>> = OnceLock::new();

    // Called exclusively by on() before ENABLED is published. The VEH
    // never initializes or waits on the OnceLock; it only uses get().
    pub(super) fn initialize() -> bool {
        let Some(registry) = Registry::try_new() else {
            return false;
        };
        REGISTRY.set(registry).is_ok()
    }

    pub(super) fn publish_view(at: usize, len: usize, section: &Arc<PoolCommit>, offset: usize) -> bool {
        let Some(registry) = REGISTRY.get() else {
            revoke(&REVOKED);
            return false;
        };
        registry.publish(&REVOKED, at, len, section, offset)
    }

    pub(super) fn unpublish_view(at: usize, len: usize) {
        if let Some(registry) = REGISTRY.get() {
            registry.unpublish(&REVOKED, at, len);
        } else {
            revoke(&REVOKED);
        }
    }

    pub(super) fn premark_fault(at: usize) -> Option<Pin<'static>> {
        let Some(registry) = REGISTRY.get() else {
            revoke(&REVOKED);
            return None;
        };
        registry.premark(&REVOKED, at)
    }

    pub(super) fn invalidate_external_range(at: usize, len: usize) {
        if let Some(registry) = REGISTRY.get() {
            registry.invalidate_external(&REVOKED, at, len);
        } else {
            revoke(&REVOKED);
        }
    }


    /// CPU-only Windows fixture of the production publication/premark core
    /// against actual anonymous SEC_RESERVE backing. No HLE globals, GPU,
    /// title image or global audit switch are needed.
    #[cfg(all(test, windows, target_arch = "x86_64"))]
    #[allow(clippy::undocumented_unsafe_blocks)]
    mod windows_tests {
        use super::*;
        use std::cell::Cell;
        use windows_sys::Win32::Foundation::{CloseHandle, EXCEPTION_ACCESS_VIOLATION, HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
            EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory as mem;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        struct Section(HANDLE);

        impl Section {
            fn new(bytes: usize) -> Self {
                // SAFETY: anonymous, unnamed section owned by this fixture.
                let handle = unsafe {
                    mem::CreateFileMappingW(
                        INVALID_HANDLE_VALUE, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_RESERVE,
                        0, bytes as u32, std::ptr::null(),
                    )
                };
                assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
                Self(handle)
            }
        }

        impl Drop for Section {
            fn drop(&mut self) {
                // SAFETY: the fixture owns this handle.
                unsafe { CloseHandle(self.0) };
            }
        }

        /// Retain an exact VA slot across view lifetimes. The placeholder
        /// is never freed while a view still occupies it.
        struct SlotView {
            at: usize,
            len: usize,
            mapped: bool,
        }

        impl SlotView {
            fn new(len: usize) -> Self {
                // SAFETY: reserve a new, independent placeholder.
                let at = unsafe {
                    mem::VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), len,
                        mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS,
                        std::ptr::null_mut(), 0)
                } as usize;
                assert_ne!(at, 0, "{}", std::io::Error::last_os_error());
                Self { at, len, mapped: false }
            }

            fn map(&mut self, section: &Section, offset: usize) {
                assert!(!self.mapped);
                // SAFETY: the owned placeholder exactly matches this view;
                // callers supply an aligned offset in the owned section.
                let view = unsafe {
                    mem::MapViewOfFile3(section.0, GetCurrentProcess(), self.at as _, offset as u64,
                        self.len, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE,
                        std::ptr::null_mut(), 0)
                };
                if view.Value as usize == self.at {
                    self.mapped = true;
                } else {
                    if !view.Value.is_null() {
                        // SAFETY: unexpectedly returned view belongs to us.
                        unsafe { mem::UnmapViewOfFile(view) };
                    }
                    panic!("map into owned placeholder failed: {}", std::io::Error::last_os_error());
                }
            }

            fn try_unmap(&mut self) -> bool {
                if !self.mapped {
                    return true;
                }
                // SAFETY: exactly our view, preserved as its own placeholder.
                let gone = unsafe {
                    mem::UnmapViewOfFile2(GetCurrentProcess(),
                        mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as _ },
                        mem::MEM_PRESERVE_PLACEHOLDER)
                } != 0;
                if gone {
                    self.mapped = false;
                }
                gone
            }

            fn unmap(&mut self) {
                assert!(self.try_unmap(), "{}", std::io::Error::last_os_error());
            }
        }

        impl Drop for SlotView {
            fn drop(&mut self) {
                if self.try_unmap() {
                    // SAFETY: our placeholder, not a live mapped view.
                    unsafe { mem::VirtualFree(self.at as _, 0, mem::MEM_RELEASE) };
                }
            }
        }

        fn query(at: usize) -> Option<mem::MEMORY_BASIC_INFORMATION> {
            // SAFETY: plain output structure and an address in this process.
            let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            (unsafe { mem::VirtualQuery(at as _, &mut info, size_of::<mem::MEMORY_BASIC_INFORMATION>()) } != 0)
                .then_some(info)
        }

        fn state(at: usize) -> u32 {
            let info = query(at).unwrap();
            assert_eq!(info.Type, mem::MEM_MAPPED);
            info.State
        }

        fn commit(at: usize) -> bool {
            // SAFETY: callers supply one exact page of the fixture's view.
            unsafe { mem::VirtualAlloc(at as _, PAGE, mem::MEM_COMMIT, mem::PAGE_READWRITE) as usize == at }
        }

        /// The test handler is scoped to a single TLS context and exact
        /// faulting page. It exercises the *same* Registry::premark as the
        /// production adapter, with the pin held over the real OS commit.
        /// It is intentionally not a claim about HLE's installed priority.
        struct FaultContext<'a> {
            registry: &'a Registry<32>,
            revoked: &'a AtomicBool,
            section: &'a PoolCommit,
            page: usize,
            physical: usize,
            hits: Cell<u32>,
            before_os: Cell<bool>,
        }

        thread_local! {
            static FAULT: Cell<*const ()> = const { Cell::new(std::ptr::null()) };
        }

        unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: Windows supplies the exception record for the callback.
            let r = unsafe { &*(*info).ExceptionRecord };
            if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || r.NumberParameters < 2 || r.ExceptionInformation[0] != 1 {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let at = r.ExceptionInformation[1] & !(PAGE - 1);
            let context = FAULT.try_with(Cell::get).unwrap_or(std::ptr::null());
            if context.is_null() {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            // SAFETY: TLS is set only for the scoped handler registration,
            // on the calling thread, while the context is still alive.
            let context = unsafe { &*context.cast::<FaultContext<'_>>() };
            if at != context.page || !query(at).is_some_and(|i| i.Type == mem::MEM_MAPPED && i.State == mem::MEM_RESERVE) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let Some(pin) = context.registry.premark(context.revoked, at) else {
                return EXCEPTION_CONTINUE_SEARCH;
            };
            context.hits.set(context.hits.get().saturating_add(1));
            context.before_os.set(
                context.section.observe_with(context.revoked, context.physical, PAGE) == Observation::Marked
                    && context.section.observe_materialized_with(context.revoked, context.physical, PAGE) == Materialization::Unconfirmed
            );
            let committed = commit(at);
            pin.finish(committed);
            if committed {
                EXCEPTION_CONTINUE_EXECUTION
            } else {
                EXCEPTION_CONTINUE_SEARCH
            }
        }

        struct Handler<'a> {
            handle: *mut std::ffi::c_void,
            _context: &'a FaultContext<'a>,
        }

        impl<'a> Handler<'a> {
            fn new(context: &'a FaultContext<'a>) -> Self {
                // Install the normal safe-copy fallback first. If our test
                // handler refuses the fault, the copy can return false
                // instead of crashing the whole test process.
                assert!(crate::safecopy::on());
                FAULT.with(|tls| assert!(tls.get().is_null()));
                // SAFETY: the function remains valid until removed in Drop.
                let handle = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
                assert!(!handle.is_null());
                FAULT.with(|tls| tls.set((context as *const FaultContext<'_>).cast()));
                Self { handle, _context: context }
            }
        }

        impl Drop for Handler<'_> {
            fn drop(&mut self) {
                FAULT.with(|tls| tls.set(std::ptr::null()));
                // SAFETY: registration owned by this scope.
                unsafe { RemoveVectoredExceptionHandler(self.handle) };
            }
        }

        #[test]
        fn windows_pool_premark_fault_matches_raw_commit_and_alias_bytes() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let section = Section::new(3 * BLOCK);
            let audit = PoolCommit::new(3 * BLOCK).unwrap();
            let baseline = Section::new(3 * BLOCK);
            let mut whole = SlotView::new(3 * BLOCK);
            let mut alias = SlotView::new(BLOCK);
            let mut reference = SlotView::new(BLOCK);
            whole.map(&section, 0);
            alias.map(&section, BLOCK);
            reference.map(&baseline, BLOCK);
            assert!(registry.publish(&revoked, whole.at, whole.len, &audit, 0));
            assert!(registry.publish(&revoked, alias.at, alias.len, &audit, BLOCK));
            let offset = 3 * PAGE;
            let physical = BLOCK + offset;
            let source = whole.at + physical;
            let mirror = alias.at + offset;
            let control = reference.at + offset;
            for at in [source, mirror, control] {
                assert_eq!(state(at), mem::MEM_RESERVE);
            }
            assert_eq!(audit.observe_with(&revoked, physical, PAGE), Observation::Clear);
            let payload: [u8; PAGE] = std::array::from_fn(|i| (i.wrapping_mul(17) ^ (i >> 3)) as u8);
            assert!(commit(control));
            // SAFETY: the whole control page is now committed and owned.
            unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), control as *mut u8, PAGE) };
            let context = FaultContext {
                registry: &registry, revoked: &revoked, section: &audit, page: mirror, physical,
                hits: Cell::new(0), before_os: Cell::new(false),
            };
            {
                let _handler = Handler::new(&context);
                // SAFETY: our source and exact fixture view. Safe-copy has
                // a recovery handler, and the scoped test handler commits
                // the page and retries the faulting instruction.
                assert!(unsafe { crate::safecopy::copy(mirror as *mut u8, payload.as_ptr(), PAGE) });
            }
            assert_eq!(context.hits.get(), 1);
            assert!(context.before_os.get(), "mark must precede OS commit");
            assert!(!revoked.load(Ordering::SeqCst));
            for page in 0..BLOCK / PAGE {
                let delta = page * PAGE;
                let expected = state(reference.at + delta);
                assert_eq!(state(alias.at + delta), expected);
                assert_eq!(state(whole.at + BLOCK + delta), expected);
                assert_eq!(audit.observe_with(&revoked, BLOCK + delta, PAGE),
                    if delta == offset { Observation::Marked } else { Observation::Clear });
                assert_eq!(audit.observe_materialized_with(&revoked, BLOCK + delta, PAGE),
                    if delta == offset { Materialization::Observed } else { Materialization::Unconfirmed });
            }
            for at in [source, mirror, control] {
                // SAFETY: these exact pages are committed; no concurrent writes.
                assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, PAGE) }, &payload);
            }
            // Retire/remap the same VA against the same physical offset.
            registry.unpublish(&revoked, alias.at, alias.len);
            alias.unmap();
            alias.map(&section, BLOCK);
            assert!(registry.publish(&revoked, alias.at, alias.len, &audit, BLOCK));
            assert_eq!(state(mirror), mem::MEM_COMMIT);
            // SAFETY: same backing, which remains committed after remap.
            assert_eq!(unsafe { std::slice::from_raw_parts(mirror as *const u8, PAGE) }, &payload);
            assert_eq!(audit.observe_with(&revoked, physical, PAGE), Observation::Marked);
            assert_eq!(audit.observe_materialized_with(&revoked, physical, PAGE), Materialization::Observed);
            // Reuse that exact VA for distinct fresh backing.
            let replacement = Section::new(BLOCK);
            let next = PoolCommit::new(BLOCK).unwrap();
            assert_ne!(next.id(), audit.id());
            registry.unpublish(&revoked, alias.at, alias.len);
            alias.unmap();
            alias.map(&replacement, 0);
            assert!(registry.publish(&revoked, alias.at, alias.len, &next, 0));
            assert_eq!(state(mirror), mem::MEM_RESERVE);
            let pin = registry.premark(&revoked, mirror + PAGE).unwrap();
            assert_eq!(next.observe_with(&revoked, offset + PAGE, PAGE), Observation::Marked);
            assert_eq!(audit.observe_with(&revoked, physical + PAGE, PAGE), Observation::Clear);
            assert_eq!(state(mirror + PAGE), mem::MEM_RESERVE);
            assert!(commit(mirror + PAGE));
            pin.finish(true);
            assert_eq!(state(mirror + PAGE), mem::MEM_COMMIT);
            assert_eq!(next.observe_materialized_with(&revoked, offset + PAGE, PAGE), Materialization::Observed);
            assert_eq!(audit.observe_materialized_with(&revoked, physical + PAGE, PAGE), Materialization::Unconfirmed);
            assert_eq!(state(source + PAGE), mem::MEM_RESERVE);
            registry.unpublish(&revoked, alias.at, alias.len);
            alias.unmap();
            registry.unpublish(&revoked, whole.at, whole.len);
        }

        #[test]
        fn windows_pool_pinned_retirement_revokes_before_real_unmap() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let section = Section::new(BLOCK);
            let audit = PoolCommit::new(BLOCK).unwrap();
            let mut whole = SlotView::new(BLOCK);
            let mut alias = SlotView::new(BLOCK);
            whole.map(&section, 0);
            alias.map(&section, 0);
            assert!(registry.publish(&revoked, whole.at, whole.len, &audit, 0));
            assert!(registry.publish(&revoked, alias.at, alias.len, &audit, 0));
            let pin = registry.premark(&revoked, alias.at + PAGE).unwrap();
            assert_eq!(state(alias.at + PAGE), mem::MEM_RESERVE);
            std::thread::scope(|scope| {
                // Join while holding the pin: retirement must finish, not
                // wait on the faulting thread. Real OS unmap follows revoke.
                scope.spawn(|| {
                    registry.unpublish(&revoked, alias.at, alias.len);
                    assert!(revoked.load(Ordering::SeqCst));
                    alias.unmap();
                }).join().unwrap();
            });
            assert_eq!(audit.observe_with(&revoked, PAGE, PAGE), Observation::Unknown);
            assert_eq!(audit.observe_materialized_with(&revoked, PAGE, PAGE), Materialization::Unknown);
            assert_eq!(state(whole.at + PAGE), mem::MEM_RESERVE);
            assert_eq!(query(alias.at).unwrap().State, mem::MEM_RESERVE);
            // Even a reported success after retirement must not create a
            // positive observation for the stale physical backing.
            pin.finish(true);
            assert_eq!(audit.materialized[0].load(Ordering::Acquire), 0);
            assert!(registry.premark(&revoked, alias.at + PAGE).is_none());
            // No stale commit is attempted on the now-retired VA. Legacy
            // accesses are not skipped and the audit cannot recover.
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn exact_alias_offsets_and_unknown_fault_revoke() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let section = PoolCommit::new(3 * BLOCK).unwrap();
            assert!(registry.publish(&revoked, BLOCK, BLOCK, &section, BLOCK));
            assert!(registry.publish(&revoked, 8 * BLOCK, BLOCK, &section, BLOCK));
            let pin = registry.premark(&revoked, 8 * BLOCK + PAGE + 17).unwrap();
            assert_eq!(section.observe_with(&revoked, BLOCK + PAGE, PAGE), Observation::Marked);
            assert_eq!(section.observe_with(&revoked, BLOCK, PAGE), Observation::Clear);
            drop(pin);
            assert!(registry.premark(&revoked, 16 * BLOCK).is_none());
            assert!(revoked.load(Ordering::SeqCst));
        }

        #[test]
        fn retirement_before_os_and_reuse_never_premark_old_backing() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let old = PoolCommit::new(BLOCK).unwrap();
            let new = PoolCommit::new(BLOCK).unwrap();
            assert!(registry.publish(&revoked, BLOCK, BLOCK, &old, 0));
            registry.unpublish(&revoked, BLOCK, BLOCK);
            assert!(registry.publish(&revoked, BLOCK, BLOCK, &new, 0));
            let pin = registry.premark(&revoked, BLOCK + PAGE).unwrap();
            assert_eq!(old.observe_with(&revoked, PAGE, PAGE), Observation::Clear);
            assert_eq!(new.observe_with(&revoked, PAGE, PAGE), Observation::Marked);
            drop(pin);
            registry.unpublish(&revoked, BLOCK, BLOCK);
            assert!(registry.premark(&revoked, BLOCK).is_none());
            assert!(revoked.load(Ordering::SeqCst));
        }

        #[test]
        fn concurrent_retirement_revokes_before_mutation_without_waiting() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let section = PoolCommit::new(BLOCK).unwrap();
            assert!(registry.publish(&revoked, BLOCK, BLOCK, &section, 0));
            let pin = registry.premark(&revoked, BLOCK).unwrap();
            std::thread::scope(|scope| {
                scope.spawn(|| registry.unpublish(&revoked, BLOCK, BLOCK)).join().unwrap();
            });
            assert!(revoked.load(Ordering::SeqCst));
            assert_eq!(section.observe_with(&revoked, 0, PAGE), Observation::Unknown);
            drop(pin);
            assert!(registry.premark(&revoked, BLOCK).is_none());
        }

        #[test]
        fn duplicate_overlap_and_saturation_revoke() {
            let registry = Registry::<2>::new();
            let revoked = AtomicBool::new(false);
            let section = PoolCommit::new(3 * BLOCK).unwrap();
            assert!(registry.publish(&revoked, BLOCK, 2 * BLOCK, &section, 0));
            assert!(!registry.publish(&revoked, 3 * BLOCK, BLOCK, &section, 2 * BLOCK));
            assert!(revoked.load(Ordering::SeqCst));

            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            assert!(registry.publish(&revoked, BLOCK, BLOCK, &section, 0));
            assert!(!registry.publish(&revoked, BLOCK, BLOCK, &section, BLOCK));
            assert!(revoked.load(Ordering::SeqCst));
        }

        #[test]
        fn pin_generation_overflow_fails_closed() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let section = PoolCommit::new(BLOCK).unwrap();
            let slot = registry.find(1, true).unwrap();
            slot.state.store(GEN_MASK, Ordering::Release);
            assert!(!registry.publish(&revoked, BLOCK, BLOCK, &section, 0));
            assert!(revoked.load(Ordering::SeqCst));
        }

        #[test]
        fn external_range_ignores_unrelated_but_rejects_active_or_retired_keys() {
            let registry = Registry::<32>::new();
            let revoked = AtomicBool::new(false);
            let section = PoolCommit::new(BLOCK).unwrap();
            assert!(registry.publish(&revoked, BLOCK, BLOCK, &section, 0));
            registry.invalidate_external(&revoked, 3 * BLOCK, PAGE);
            assert!(!revoked.load(Ordering::SeqCst));
            registry.unpublish(&revoked, BLOCK, BLOCK);
            registry.invalidate_external(&revoked, BLOCK - 1, 2);
            assert!(revoked.load(Ordering::SeqCst));
        }

        #[test]
        fn external_unknown_extent_revokes() {
            let registry = Registry::<32>::new();
            for (at, len) in [(BLOCK, 0), (usize::MAX, 2)] {
                let revoked = AtomicBool::new(false);
                registry.invalidate_external(&revoked, at, len);
                assert!(revoked.load(Ordering::SeqCst));
            }
        }
    }
}

/// Publish a successfully mapped real pool view before it may be used.
/// A soft/placeholder view is never eligible. Failure revokes the audit,
/// not the underlying map operation.
pub fn publish_view(at: usize, len: usize, section: &Arc<PoolCommit>, offset: usize) -> bool {
    let _mutation = begin_mapping_mutation();
    if !enabled() {
        return false;
    }
    published::publish_view(at, len, section, offset)
}

/// Retire the exact real view before the OS can unmap, release or replace it.
pub fn unpublish_view(at: usize, len: usize) {
    let _mutation = begin_mapping_mutation();
    if enabled() {
        published::unpublish_view(at, len);
    }
}

/// Keep this receipt alive through the existing OS commit attempt. It
/// prevents exact publication reuse; a racing mapper irrevocably revokes
/// observation rather than blocking. It is not an absence-reader lease.
#[must_use = "hold the premark receipt across the existing OS commit"]
pub struct FaultPremark {
    pin: Option<published::Pin<'static>>,
    _writer: CommitWriter<'static>,
}

impl FaultPremark {
    /// Report only the exact successful OS commit; the pin remains live
    /// through the update. A revoked or unknown mapping is not recorded.
    pub fn finish(mut self, success: bool) {
        if let Some(pin) = self.pin.take() {
            pin.finish(success);
        }
    }
}

/// Nonblocking and allocation-free. If the address is not an exact published
/// physical alias (or the registry is busy), revoke before the legacy OS
/// operation. This does not change the handler's fault behavior.
pub fn premark_fault(at: usize) -> FaultPremark {
    let pin = if enabled() { published::premark_fault(at) } else { None };
    let writer = CommitWriter::new(pin.as_ref().and_then(published::Pin::section));
    FaultPremark { pin, _writer: writer }
}

/// Reference of the future per-physical-page exclusion rule. Not wired to
/// the observational bitmap or any runtime writer. In particular, a busy
/// real fault must not wait for a reader owned by the faulting thread.
#[cfg(test)]
mod page_claim {
    use super::*;

    const MARKED: u64 = 1 << 63;
    const READERS: u64 = MARKED - 1;

    #[derive(Default)]
    struct Page(AtomicU64);

    struct Read<'a>(&'a Page);
    struct PendingCommit<'a>(&'a Page);

    impl Page {
        fn try_read(&self) -> Option<Read<'_>> {
            for _ in 0..4 {
                let old = self.0.load(Ordering::Acquire);
                if old & MARKED != 0 || old == READERS {
                    return None;
                }
                if self.0.compare_exchange_weak(old, old + 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    return Some(Read(self));
                }
            }
            None
        }

        fn prepare(&self) -> PendingCommit<'_> {
            // Permanently close reader admission before even testing for
            // existing readers. Failed commits cannot reopen admission.
            self.0.fetch_or(MARKED, Ordering::AcqRel);
            PendingCommit(self)
        }
    }

    impl Drop for Read<'_> {
        fn drop(&mut self) {
            self.0.0.fetch_sub(1, Ordering::Release);
        }
    }

    impl PendingCommit<'_> {
        // No OS mutation while false. A runtime handler would need an
        // independently proven progress contract; this model never waits.
        fn ready(&self) -> bool {
            self.0.0.load(Ordering::Acquire) & READERS == 0
        }
    }

    #[test]
    fn premark_blocks_new_claims_but_commit_waits_for_existing_claim() {
        let page = Page::default();
        let read = page.try_read().unwrap();
        let writer = page.prepare();
        assert!(!writer.ready());
        assert!(page.try_read().is_none());
        // Same-thread/reentrant case is Busy, not a wait.
        drop(read);
        assert!(writer.ready());
        // Even a failed OS commit cannot reopen admission.
        assert!(page.try_read().is_none());
    }

    #[test]
    fn racing_writer_closes_admission_before_reader_retires() {
        let page = Page::default();
        let read = page.try_read().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let writer = page.prepare();
                assert!(!writer.ready());
                assert!(page.try_read().is_none());
            }).join().unwrap();
        });
        drop(read);
        assert!(page.prepare().ready());
        assert!(page.try_read().is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Use a local revocation flag in tests to avoid invalidating the actual
    // process-wide audit for other concurrently executing tests.

    #[test]
    fn exact_materialization_receipt_distinguishes_pending_failure_success() {
        let section = PoolCommit::new(3 * PAGE).unwrap();
        let alias = Arc::clone(&section);
        let revoked = AtomicBool::new(false);
        let pending = section.prepare_with(&revoked, 0, 2 * PAGE).unwrap();
        assert_eq!(alias.observe_with(&revoked, 0, 2 * PAGE), Observation::Marked);
        assert_eq!(alias.observe_materialized_with(&revoked, 0, 2 * PAGE), Materialization::Unconfirmed);
        pending.finish(false);
        assert_eq!(alias.observe_materialized_with(&revoked, 0, PAGE), Materialization::Unconfirmed);
        assert_eq!(alias.observe_with(&revoked, 0, PAGE), Observation::Marked);
        section.prepare_with(&revoked, PAGE, PAGE).unwrap().finish(true);
        assert_eq!(alias.observe_materialized_with(&revoked, PAGE, PAGE), Materialization::Observed);
        assert_eq!(alias.observe_materialized_with(&revoked, 0, 2 * PAGE), Materialization::Unconfirmed);
        section.prepare_with(&revoked, PAGE, PAGE).unwrap().finish(false);
        assert_eq!(alias.observe_materialized_with(&revoked, PAGE, PAGE), Materialization::Observed);
        drop(section.prepare_with(&revoked, 2 * PAGE, PAGE).unwrap());
        assert_eq!(alias.observe_materialized_with(&revoked, 2 * PAGE, PAGE), Materialization::Unconfirmed);
        let pending = section.prepare_with(&revoked, 0, PAGE).unwrap();
        revoke(&revoked);
        pending.finish(true);
        assert_eq!(alias.observe_materialized_with(&revoked, PAGE, PAGE), Materialization::Unknown);
        assert_eq!(section.materialized[0].load(Ordering::Acquire), 2);
    }

    #[test]
    fn materialization_requires_exact_aligned_extent() {
        let section = PoolCommit::new(PAGE).unwrap();
        for (offset, len) in [(1, PAGE), (0, PAGE - 1), (PAGE, PAGE), (0, 0)] {
            let revoked = AtomicBool::new(false);
            assert!(section.prepare_with(&revoked, offset, len).is_none());
            assert!(revoked.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn external_and_mapping_in_flight_handshake_revokes_in_either_order() {
        for reverse in [false, true] {
            let mapping = AtomicU64::new(0);
            let external = AtomicU64::new(0);
            let revoked = AtomicBool::new(false);
            let (first, second) = if reverse { (&external, &mapping) } else { (&mapping, &external) };
            assert!(begin_overlap(first, second, &revoked));
            assert!(!revoked.load(Ordering::SeqCst));
            assert!(begin_overlap(second, first, &revoked));
            assert!(revoked.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn bounded_creation_and_exact_extent() {
        for bytes in [0, PAGE - 1, PAGE + 1, (MAX_PAGES + 1) * PAGE, usize::MAX] {
            assert!(PoolCommit::new(bytes).is_none());
        }
        let section = PoolCommit::new(MAX_PAGES * PAGE).unwrap();
        assert_eq!(section.bits.len(), MAX_PAGES / WORD_PAGES);
        let revoked = AtomicBool::new(false);
        assert_eq!(section.observe_with(&revoked, section.bytes - 1, 1), Observation::Clear);
        for (offset, len) in [(0, 0), (section.bytes, 1), (section.bytes - 1, 2), (usize::MAX, 2)] {
            assert_eq!(section.observe_with(&revoked, offset, len), Observation::Unknown);
        }
    }

    #[test]
    fn aliases_share_physical_marks_not_virtual_offsets() {
        let section = PoolCommit::new(8 * PAGE).unwrap();
        let alias_a = Arc::clone(&section);
        let alias_b = Arc::clone(&section);
        let revoked = AtomicBool::new(false);
        // Alias A starts at physical offset 0; B starts one page later.
        assert!(alias_b.mark_with(&revoked, PAGE, 1));
        assert_eq!(alias_a.id(), alias_b.id());
        assert_eq!(alias_a.observe_with(&revoked, PAGE, PAGE), Observation::Marked);
        assert_eq!(alias_a.observe_with(&revoked, 0, PAGE), Observation::Clear);
        assert_eq!(alias_b.observe_with(&revoked, 2 * PAGE, PAGE), Observation::Clear);
        drop(alias_a);
        assert_eq!(alias_b.observe_with(&revoked, PAGE, 1), Observation::Marked);
    }

    #[test]
    fn page_rounding_across_word_boundary_and_mixed_extent() {
        let section = PoolCommit::new(130 * PAGE).unwrap();
        let revoked = AtomicBool::new(false);
        assert!(section.mark_with(&revoked, 64 * PAGE - 1, 2));
        for page in [63, 64] {
            assert_eq!(section.observe_with(&revoked, page * PAGE, PAGE), Observation::Marked);
        }
        for page in [0, 62, 65, 129] {
            assert_eq!(section.observe_with(&revoked, page * PAGE, PAGE), Observation::Clear);
        }
        assert_eq!(section.observe_with(&revoked, 62 * PAGE, 4 * PAGE), Observation::Marked);
        assert!(section.mark_with(&revoked, 65 * PAGE, 65 * PAGE));
        assert_eq!(section.observe_with(&revoked, 129 * PAGE, PAGE), Observation::Marked);
    }

    #[test]
    fn failed_commit_cannot_clear_premark_and_reuse_gets_new_identity() {
        let old = PoolCommit::new(2 * PAGE).unwrap();
        let revoked = AtomicBool::new(false);
        assert!(old.mark_with(&revoked, 0, PAGE));
        // OS refusal is intentionally not passed back to the bitmap.
        assert_eq!(old.observe_with(&revoked, 0, PAGE), Observation::Marked);
        let new = PoolCommit::new(2 * PAGE).unwrap();
        assert_ne!(old.id(), new.id());
        assert_eq!(new.observe_with(&revoked, 0, PAGE), Observation::Clear);
        assert_eq!(old.observe_with(&revoked, 0, PAGE), Observation::Marked);
    }

    #[test]
    fn unknown_writer_revokes_every_existing_and_future_section() {
        let a = PoolCommit::new(PAGE).unwrap();
        let b = PoolCommit::new(PAGE).unwrap();
        let revoked = AtomicBool::new(false);
        assert!(a.mark_with(&revoked, 0, PAGE));
        assert_eq!(a.observe_with(&revoked, 0, PAGE), Observation::Marked);
        assert_eq!(b.observe_with(&revoked, 0, PAGE), Observation::Clear);
        revoke(&revoked);
        assert_eq!(a.observe_with(&revoked, 0, PAGE), Observation::Unknown);
        assert_eq!(b.observe_with(&revoked, 0, PAGE), Observation::Unknown);
        let c = PoolCommit::new(PAGE).unwrap();
        assert!(c.mark_with(&revoked, 0, PAGE));
        assert_eq!(c.observe_with(&revoked, 0, PAGE), Observation::Unknown);
    }

    #[test]
    fn invalid_premark_fails_closed_without_partial_mark() {
        let section = PoolCommit::new(2 * PAGE).unwrap();
        for (offset, len) in [(0, 0), (2 * PAGE - 1, 2), (usize::MAX, 2)] {
            let revoked = AtomicBool::new(false);
            assert!(!section.mark_with(&revoked, offset, len));
            assert!(revoked.load(Ordering::SeqCst));
            assert_eq!(section.observe_with(&revoked, 0, PAGE), Observation::Unknown);
            assert!(section.bits.iter().all(|word| word.load(Ordering::Acquire) == 0));
        }
    }

    #[test]
    fn concurrent_premarks_are_monotone_even_in_same_word() {
        let section = PoolCommit::new(64 * PAGE).unwrap();
        let revoked = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for i in 0..4 {
                let section = Arc::clone(&section);
                let revoked = &revoked;
                scope.spawn(move || {
                    for page in (i..64).step_by(4) {
                        assert!(section.mark_with(revoked, page * PAGE, 1));
                    }
                });
            }
        });
        assert_eq!(section.bits[0].load(Ordering::Acquire), u64::MAX);
        for page in 0..64 {
            assert_eq!(section.observe_with(&revoked, page * PAGE, PAGE), Observation::Marked);
        }
    }
}
