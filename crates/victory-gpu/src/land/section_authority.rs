//! Test-only reference for SEC_RESERVE physical backing authority.
//!
//! The Windows fixture established that commit is shared across aliases at
//! 4 KiB granularity and survives remapping. Neither a 64 KiB positive cache
//! nor a query of one virtual address certifies absence. This model tracks
//! physical backing, not residency or protection.
//!
//! Every external mutation must enter this domain before its OS operation.
//! Enrollment is a promise of complete interception, not evidence that the
//! present runtime implements it. Busy means no mutation: a reentrant fault
//! must not wait, commit, or use an older certificate. An invisible writer
//! cannot be detected by this reference. The global try-lock is a deliberately
//! simple specification of exclusion, not a production VEH locking design.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

const PAGE: usize = 4096;
const MAX_SECTIONS: usize = 8;
const MAX_VIEWS: usize = 128;
const MAX_PAGES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Writer {
    Lifecycle,
    Mapping,
    Window,
    TemporaryView,
    CommitShown,
    Fault,
    External,
    Unknown,
}

impl Writer {
    const ALL: [Self; 7] = [
        Self::Lifecycle,
        Self::Mapping,
        Self::Window,
        Self::TemporaryView,
        Self::CommitShown,
        Self::Fault,
        Self::External,
    ];

    fn bit(self) -> u8 {
        match self {
            Self::Lifecycle => 1,
            Self::Mapping => 2,
            Self::Window => 4,
            Self::TemporaryView => 8,
            Self::CommitShown => 16,
            Self::Fault => 32,
            Self::External => 64,
            Self::Unknown => 0,
        }
    }
}

/// A fresh Windows reserved section, with only real pool views admitted.
/// Every writer, including external native APIs, must participate. The
/// adapter must prove that bypassing a safe-copy fault on such a view would
/// not suppress lazy landing, soft materialization, or alias fault commit.
#[derive(Clone, Copy)]
struct Contract {
    writers: u8,
    fresh_reserved_pool: bool,
    real_views_only: bool,
    no_required_fault_effects: bool,
}

impl Contract {
    fn complete(self) -> bool {
        self.fresh_reserved_pool
            && self.real_views_only
            && self.no_required_fault_effects
            && Writer::ALL.iter().all(|writer| self.writers & writer.bit() != 0)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct SectionId {
    domain: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ViewId {
    section: SectionId,
    generation: u64,
    base: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Denial {
    Busy,
    Unknown,
    Stale,
    Invalid,
    Present,
    Capacity,
}

struct Section {
    /// Monotonic conservative marks. Set before attempting a commit, never
    /// cleared by failure, decommit, unmap, or remapping.
    maybe: Vec<bool>,
}

#[derive(Clone, Copy)]
struct View {
    id: ViewId,
    end: usize,
    offset: usize,
}

struct State {
    domain: u64,
    next_generation: u64,
    contract: Contract,
    sections: BTreeMap<SectionId, Section>,
    views: BTreeMap<usize, View>,
    pages: usize,
}

impl State {
    fn generation(&mut self) -> Result<u64, Denial> {
        self.next_generation = self.next_generation.checked_add(1).ok_or(Denial::Capacity)?;
        Ok(self.next_generation)
    }

    fn revoke(&mut self) {
        self.views.clear();
        self.sections.clear();
        self.pages = 0;
    }

    fn resolve(&self, id: ViewId, at: usize, len: usize) -> Result<(SectionId, usize), Denial> {
        let v = self.views.get(&id.base).ok_or(Denial::Unknown)?;
        if v.id != id {
            return Err(Denial::Stale);
        }
        let end = at.checked_add(len).ok_or(Denial::Invalid)?;
        if len == 0 || at < id.base || end > v.end {
            return Err(Denial::Invalid);
        }
        let offset = v.offset.checked_add(at - id.base).ok_or(Denial::Invalid)?;
        Ok((id.section, offset))
    }

    fn pages(&self, id: SectionId, offset: usize, len: usize) -> Result<std::ops::Range<usize>, Denial> {
        if id.domain != self.domain {
            return Err(Denial::Stale);
        }
        let section = self.sections.get(&id).ok_or(Denial::Unknown)?;
        let end = offset.checked_add(len).ok_or(Denial::Invalid)?;
        if len == 0 || end > section.maybe.len() * PAGE {
            return Err(Denial::Invalid);
        }
        Ok(offset / PAGE..end.div_ceil(PAGE))
    }
}

struct Authority(RwLock<State>);

/// A lease retains the actual view and section, not merely a detached ID.
/// Only this byte interval is certified; adjacent pages are not implied.
struct Lease<'a> {
    _state: RwLockReadGuard<'a, State>,
    view: ViewId,
    at: usize,
    end: usize,
}

impl Lease<'_> {
    fn covers(&self, view: ViewId, at: usize, len: usize) -> bool {
        self.view == view
            && len != 0
            && at >= self.at
            && at.checked_add(len).is_some_and(|end| end <= self.end)
    }
}

struct Mutation<'a> {
    state: RwLockWriteGuard<'a, State>,
    source: Writer,
    finished: bool,
}

/// The only receipt permitting an exact backing commit. All affected
/// physical pages have already been marked; the exclusive guard survives
/// until the operation finishes. No OS call is made in this reference.
struct PreparedCommit<'a> {
    mutation: Mutation<'a>,
}

impl PreparedCommit<'_> {
    /// Success, refusal, or a partial commit within the premarked extent
    /// all leave the marks intact. If the actual operation could affect
    /// anything outside that extent, drop the receipt instead to revoke.
    fn finished(mut self) {
        self.mutation.finished = true;
    }
}

#[derive(Clone, Copy)]
enum Target {
    /// For a section-owned whole or temporary host view with independently
    /// certified exact backing identity and offset.
    Backing(SectionId, usize),
    /// For a real mapped title alias, including the fault writer.
    View(ViewId, usize),
}

impl Authority {
    fn new(contract: Contract) -> Result<Self, Denial> {
        if !contract.complete() {
            return Err(Denial::Invalid);
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let domain = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Denial::Capacity)?;
        Ok(Self(RwLock::new(State {
            domain,
            next_generation: 0,
            contract,
            sections: BTreeMap::new(),
            views: BTreeMap::new(),
            pages: 0,
        })))
    }

    /// Enter before any external operation, including one that might revoke
    /// admission. A caller denied Busy may not perform the OS mutation.
    fn try_writer(&self, source: Writer) -> Result<Mutation<'_>, Denial> {
        let mut state = match self.0.try_write() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Err(Denial::Busy),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(Denial::Unknown),
        };
        if source == Writer::Unknown || state.contract.writers & source.bit() == 0 {
            state.revoke();
            return Err(Denial::Unknown);
        }
        Ok(Mutation { state, source, finished: false })
    }

    fn try_absent(&self, view: ViewId, at: usize, len: usize) -> Result<Lease<'_>, Denial> {
        let state = match self.0.try_read() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Err(Denial::Busy),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(Denial::Unknown),
        };
        let (id, offset) = state.resolve(view, at, len)?;
        let pages = state.pages(id, offset, len)?;
        let section = state.sections.get(&id).ok_or(Denial::Unknown)?;
        if section.maybe[pages].iter().any(|marked| *marked) {
            return Err(Denial::Present);
        }
        Ok(Lease { _state: state, view, at, end: at + len })
    }
}

impl<'a> Mutation<'a> {
    /// After successful creation of a fresh, completely reserved section
    /// under this transaction. Never enroll an existing or reused handle.
    fn created(mut self, bytes: usize) -> Result<SectionId, Denial> {
        if self.source != Writer::Lifecycle || bytes == 0 || !bytes.is_multiple_of(PAGE) {
            return Err(Denial::Invalid);
        }
        let pages = bytes / PAGE;
        if self.state.sections.len() >= MAX_SECTIONS || pages > MAX_PAGES - self.state.pages {
            return Err(Denial::Capacity);
        }
        let id = SectionId { domain: self.state.domain, generation: self.state.generation()? };
        self.state.sections.insert(id, Section { maybe: vec![false; pages] });
        self.state.pages += pages;
        self.finished = true;
        Ok(id)
    }

    /// After an exact successful real mapping, held under this writer.
    /// Any operation replacing an existing view must first retire the old
    /// mapping under the same external exclusion or revoke the domain.
    fn mapped(mut self, id: SectionId, base: usize, offset: usize, len: usize) -> Result<ViewId, Denial> {
        if self.source != Writer::Mapping
            || base == 0
            || !base.is_multiple_of(PAGE)
            || !offset.is_multiple_of(PAGE)
            || !len.is_multiple_of(PAGE)
        {
            return Err(Denial::Invalid);
        }
        self.state.pages(id, offset, len)?;
        let end = base.checked_add(len).ok_or(Denial::Invalid)?;
        if self.state.views.len() >= MAX_VIEWS {
            return Err(Denial::Capacity);
        }
        if self.state.views.range(..end).next_back().is_some_and(|(_, v)| v.end > base) {
            return Err(Denial::Invalid);
        }
        let view = ViewId { section: id, generation: self.state.generation()?, base };
        self.state.views.insert(base, View { id: view, end, offset });
        self.finished = true;
        Ok(view)
    }

    /// Only exact whole-view retirement. A partial split or unknown result
    /// is not modeled and must revoke rather than silently retain a view.
    fn unmapped(mut self, view: ViewId) -> Result<(), Denial> {
        if self.source != Writer::Mapping {
            return Err(Denial::Invalid);
        }
        let current = self.state.views.get(&view.base).ok_or(Denial::Unknown)?;
        if current.id != view {
            return Err(Denial::Stale);
        }
        self.state.views.remove(&view.base);
        self.finished = true;
        Ok(())
    }

    /// The actual backing must be gone, not simply one page-table reference.
    fn destroyed(mut self, id: SectionId) -> Result<(), Denial> {
        if self.source != Writer::Lifecycle || self.state.views.values().any(|v| v.id.section == id) {
            return Err(Denial::Invalid);
        }
        let section = self.state.sections.remove(&id).ok_or(Denial::Unknown)?;
        self.state.pages -= section.maybe.len();
        self.finished = true;
        Ok(())
    }

    /// Before the OS commit. Mark even a later unsuccessful attempt; no
    /// rollback based on a failure or an observation of current state.
    fn prepare_commit(mut self, target: Target, len: usize) -> Result<PreparedCommit<'a>, Denial> {
        let (id, offset) = match (self.source, target) {
            (Writer::Window | Writer::TemporaryView | Writer::External, Target::Backing(id, offset)) => (id, offset),
            (Writer::CommitShown | Writer::Fault | Writer::External, Target::View(view, at)) => {
                if !at.is_multiple_of(PAGE) {
                    return Err(Denial::Invalid);
                }
                self.state.resolve(view, at, len)?
            }
            _ => return Err(Denial::Invalid),
        };
        if !offset.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
            return Err(Denial::Invalid);
        }
        let pages = self.state.pages(id, offset, len)?;
        self.state.sections.get_mut(&id).ok_or(Denial::Unknown)?.maybe[pages].fill(true);
        Ok(PreparedCommit { mutation: self })
    }

    /// Only a proven no-change operation (or an exact refused decommit
    /// which cannot affect any view). Never use for an unknown result.
    fn unchanged(mut self) {
        self.finished = true;
    }
}

impl Drop for Mutation<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.state.revoke();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: usize = 16 * PAGE;
    const B: usize = 32 * PAGE;

    fn contract() -> Contract {
        Contract {
            writers: Writer::ALL.iter().fold(0, |bits, writer| bits | writer.bit()),
            fresh_reserved_pool: true,
            real_views_only: true,
            no_required_fault_effects: true,
        }
    }

    fn setup() -> (Authority, SectionId, ViewId, ViewId) {
        let auth = Authority::new(contract()).unwrap();
        let id = auth.try_writer(Writer::Lifecycle).unwrap().created(8 * PAGE).unwrap();
        let a = auth.try_writer(Writer::Mapping).unwrap().mapped(id, A, 0, 4 * PAGE).unwrap();
        let b = auth.try_writer(Writer::Mapping).unwrap().mapped(id, B, PAGE, 4 * PAGE).unwrap();
        (auth, id, a, b)
    }

    #[test]
    fn commit_is_premarked_and_visible_at_the_same_physical_offset_in_every_alias() {
        let (auth, id, a, b) = setup();
        let prepared = auth.try_writer(Writer::Fault).unwrap().prepare_commit(Target::View(b, B), PAGE).unwrap();
        assert!(prepared.mutation.state.sections[&id].maybe[1]);
        assert!(!prepared.mutation.state.sections[&id].maybe[0]);
        assert!(!prepared.mutation.state.sections[&id].maybe[2]);
        assert!(matches!(auth.try_absent(a, A + PAGE, 1), Err(Denial::Busy)));
        // Even if the actual commit failed, the mark stays.
        prepared.finished();
        assert!(matches!(auth.try_absent(a, A + PAGE, 1), Err(Denial::Present)));
        assert!(matches!(auth.try_absent(b, B + PAGE - 1, 2), Err(Denial::Present)));
        assert!(auth.try_absent(a, A, PAGE).is_ok());
        assert!(auth.try_absent(b, B + PAGE, PAGE).is_ok());
    }

    #[test]
    fn all_commit_writers_share_the_same_backing_marks() {
        for source in [Writer::Window, Writer::TemporaryView, Writer::External, Writer::CommitShown, Writer::Fault] {
            let (auth, id, a, b) = setup();
            let target = match source {
                Writer::CommitShown | Writer::Fault => Target::View(a, A + PAGE),
                _ => Target::Backing(id, PAGE),
            };
            auth.try_writer(source).unwrap().prepare_commit(target, PAGE).unwrap().finished();
            assert!(matches!(auth.try_absent(a, A + PAGE, 1), Err(Denial::Present)));
            assert!(matches!(auth.try_absent(b, B, 1), Err(Denial::Present)));
            assert!(auth.try_absent(a, A + 2 * PAGE, 1).is_ok());
        }
    }

    #[test]
    fn leases_are_exact_and_reentrant_mutation_is_nonblocking() {
        let (auth, id, a, b) = setup();
        let lease = auth.try_absent(a, A + 1, PAGE).unwrap();
        assert!(lease.covers(a, A + 1, PAGE));
        assert!(!lease.covers(a, A, 1));
        assert!(!lease.covers(b, B, 1));
        assert!(!lease.covers(a, A + 1, 0));
        assert!(!lease.covers(a, usize::MAX, 2));
        for source in Writer::ALL.into_iter().chain([Writer::Unknown]) {
            assert!(matches!(auth.try_writer(source), Err(Denial::Busy)));
        }
        drop(lease);
        let writer = auth.try_writer(Writer::Window).unwrap();
        assert!(matches!(auth.try_writer(Writer::Fault), Err(Denial::Busy)));
        assert!(matches!(auth.try_absent(b, B, 1), Err(Denial::Busy)));
        writer.prepare_commit(Target::Backing(id, PAGE), PAGE).unwrap().finished();
        assert!(matches!(auth.try_absent(b, B, 1), Err(Denial::Present)));
    }

    #[test]
    fn racing_alias_commit_must_not_start_until_lease_ends() {
        let (auth, _, a, b) = setup();
        let lease = auth.try_absent(a, A + PAGE, PAGE).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(matches!(auth.try_writer(Writer::Fault), Err(Denial::Busy)));
            }).join().unwrap();
        });
        assert!(lease.covers(a, A + PAGE, PAGE));
        drop(lease);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                auth.try_writer(Writer::Fault).unwrap().prepare_commit(Target::View(b, B), PAGE).unwrap().finished();
            }).join().unwrap();
        });
        assert!(matches!(auth.try_absent(a, A + PAGE, 1), Err(Denial::Present)));
    }

    #[test]
    fn equal_offsets_in_distinct_sections_do_not_alias() {
        let (auth, id, a, _) = setup();
        let other = auth.try_writer(Writer::Lifecycle).unwrap().created(8 * PAGE).unwrap();
        let view = auth.try_writer(Writer::Mapping).unwrap().mapped(other, 64 * PAGE, PAGE, PAGE).unwrap();
        auth.try_writer(Writer::Window).unwrap().prepare_commit(Target::Backing(id, PAGE), PAGE).unwrap().finished();
        assert!(matches!(auth.try_absent(a, A + PAGE, 1), Err(Denial::Present)));
        assert!(auth.try_absent(view, view.base, PAGE).is_ok());
    }

    #[test]
    fn remap_persists_commit_and_rejects_old_view_generation() {
        let (auth, id, a, b) = setup();
        auth.try_writer(Writer::Window).unwrap().prepare_commit(Target::Backing(id, 2 * PAGE), PAGE).unwrap().finished();
        auth.try_writer(Writer::Mapping).unwrap().unmapped(a).unwrap();
        let new = auth.try_writer(Writer::Mapping).unwrap().mapped(id, A, PAGE, 4 * PAGE).unwrap();
        assert_ne!(new, a);
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Stale)));
        assert!(matches!(auth.try_absent(new, A + PAGE, 1), Err(Denial::Present)));
        assert!(matches!(auth.try_absent(b, B + PAGE, 1), Err(Denial::Present)));
        assert!(auth.try_absent(new, A, PAGE).is_ok());
        auth.try_writer(Writer::External).unwrap().unchanged(); // refused decommit
        assert!(matches!(auth.try_absent(new, A + PAGE, 1), Err(Denial::Present)));
    }

    #[test]
    fn fresh_section_generation_and_domain_do_not_reuse_a_certificate() {
        let (auth, id, a, b) = setup();
        auth.try_writer(Writer::Mapping).unwrap().unmapped(a).unwrap();
        auth.try_writer(Writer::Mapping).unwrap().unmapped(b).unwrap();
        auth.try_writer(Writer::Lifecycle).unwrap().destroyed(id).unwrap();
        let next = auth.try_writer(Writer::Lifecycle).unwrap().created(8 * PAGE).unwrap();
        let new = auth.try_writer(Writer::Mapping).unwrap().mapped(next, A, 0, 4 * PAGE).unwrap();
        assert_ne!(next, id);
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Stale)));
        assert!(auth.try_absent(new, A, 1).is_ok());
        let (foreign, _, _, _) = setup();
        assert!(matches!(foreign.try_absent(new, A, 1), Err(Denial::Stale)));
    }

    #[test]
    fn unknown_and_abandoned_mutation_fail_closed() {
        let (auth, _, a, _) = setup();
        assert!(matches!(auth.try_writer(Writer::Unknown), Err(Denial::Unknown)));
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));

        let (auth, id, a, _) = setup();
        let prepared = auth.try_writer(Writer::Window).unwrap().prepare_commit(Target::Backing(id, PAGE), PAGE).unwrap();
        drop(prepared);
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));
        assert!(matches!(auth.try_writer(Writer::Mapping).unwrap().mapped(id, A, 0, PAGE), Err(Denial::Unknown)));
    }

    #[test]
    fn rejects_incompatible_target_and_out_of_range_commit() {
        for (source, offset, len) in [(Writer::Fault, 0, PAGE), (Writer::Window, 1, PAGE), (Writer::Window, 8 * PAGE, PAGE), (Writer::Window, 0, 0)] {
            let (auth, id, a, _) = setup();
            assert!(matches!(auth.try_writer(source).unwrap().prepare_commit(Target::Backing(id, offset), len), Err(Denial::Invalid)));
            assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));
        }
    }

    #[test]
    fn rejects_unknown_stale_and_overlapping_mappings() {
        let (auth, id, a, _) = setup();
        for (at, len) in [(A - 1, 1), (A, 0), (A + 4 * PAGE - 1, 2), (usize::MAX, 2)] {
            assert!(matches!(auth.try_absent(a, at, len), Err(Denial::Invalid)));
        }
        assert_eq!(auth.try_writer(Writer::Mapping).unwrap().mapped(id, A + PAGE, 0, PAGE), Err(Denial::Invalid));
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));

        let (auth, id, a, _) = setup();
        assert_eq!(auth.try_writer(Writer::Lifecycle).unwrap().destroyed(id), Err(Denial::Invalid));
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));
    }

    #[test]
    fn enrollment_needs_every_writer_and_every_contract_fact() {
        for writer in Writer::ALL {
            let mut incomplete = contract();
            incomplete.writers &= !writer.bit();
            assert!(matches!(Authority::new(incomplete), Err(Denial::Invalid)));
        }
        for incomplete in [
            Contract { fresh_reserved_pool: false, ..contract() },
            Contract { real_views_only: false, ..contract() },
            Contract { no_required_fault_effects: false, ..contract() },
        ] {
            assert!(matches!(Authority::new(incomplete), Err(Denial::Invalid)));
        }
    }

    #[test]
    fn allocation_and_mapping_bounds_are_fail_closed() {
        let auth = Authority::new(contract()).unwrap();
        assert_eq!(auth.try_writer(Writer::Lifecycle).unwrap().created((MAX_PAGES + 1) * PAGE), Err(Denial::Capacity));
        let auth = Authority::new(contract()).unwrap();
        for _ in 0..MAX_SECTIONS {
            auth.try_writer(Writer::Lifecycle).unwrap().created(PAGE).unwrap();
        }
        assert_eq!(auth.try_writer(Writer::Lifecycle).unwrap().created(PAGE), Err(Denial::Capacity));
        let auth = Authority::new(contract()).unwrap();
        let id = auth.try_writer(Writer::Lifecycle).unwrap().created(PAGE).unwrap();
        for i in 1..=MAX_VIEWS {
            auth.try_writer(Writer::Mapping).unwrap().mapped(id, i * PAGE, 0, PAGE).unwrap();
        }
        assert_eq!(auth.try_writer(Writer::Mapping).unwrap().mapped(id, (MAX_VIEWS + 1) * PAGE, 0, PAGE), Err(Denial::Capacity));
    }

    #[test]
    fn generation_overflow_and_poison_never_recover_old_authority() {
        let (auth, id, a, _) = setup();
        auth.0.write().unwrap().next_generation = u64::MAX;
        assert_eq!(auth.try_writer(Writer::Mapping).unwrap().mapped(id, 64 * PAGE, 0, PAGE), Err(Denial::Capacity));
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));

        let (auth, _, a, _) = setup();
        let result = std::panic::catch_unwind(|| {
            let _writer = auth.try_writer(Writer::Window).unwrap();
            panic!("ambiguous external operation");
        });
        assert!(result.is_err());
        assert!(matches!(auth.try_absent(a, A, 1), Err(Denial::Unknown)));
        assert!(matches!(auth.try_writer(Writer::Fault), Err(Denial::Unknown)));
    }
}
