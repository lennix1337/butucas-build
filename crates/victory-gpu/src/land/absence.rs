//! Device-free reference for a reservation whose absence can be certified.
//!
//! A real adapter must acquire the writer before every operation that can
//! change the reservation, including external API calls and exception handlers,
//! and keep it until the exact outcome is known. The enrollment flags are
//! obligations on that adapter, not facts discoverable from a post-fault query.
//! An invisible writer violates the contract; this model cannot detect one.
//! There is no runtime admission or fault bypass here.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

const PAGE: usize = 4096;
const MAX_PAGES: usize = 1 << 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writer {
    Xmem,
    NativeApi,
    PhysicalMapping,
    Capacity,
    Fault,
    ReleaseReuse,
    Untracked,
}

impl Writer {
    const ALL: [Self; 6] = [
        Self::Xmem,
        Self::NativeApi,
        Self::PhysicalMapping,
        Self::Capacity,
        Self::Fault,
        Self::ReleaseReuse,
    ];

    fn bit(self) -> u8 {
        match self {
            Self::Xmem => 1,
            Self::NativeApi => 2,
            Self::PhysicalMapping => 4,
            Self::Capacity => 8,
            Self::Fault => 16,
            Self::ReleaseReuse => 32,
            Self::Untracked => 0,
        }
    }
}

/// Coverage includes writers that must refuse or revoke admission before
/// attempting an incompatible change, even if they never mutate this arena.
#[derive(Clone, Copy)]
struct Contract {
    writers: u8,
    private: bool,
    no_alias: bool,
    no_fault_materialization: bool,
    // No lazy GPU landing, read-ban publication or other required handler effect.
    no_fault_side_effects: bool,
}

impl Contract {
    fn complete(self) -> bool {
        Writer::ALL
            .iter()
            .all(|writer| self.writers & writer.bit() != 0)
            && self.private
            && self.no_alias
            && self.no_fault_materialization
            && self.no_fault_side_effects
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    domain: u64,
    generation: u64,
    revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Denial {
    Busy,
    Unknown,
    Invalid,
    Stale,
    Present,
}

struct Reservation {
    base: usize,
    end: usize,
    committed: Vec<bool>,
    stamp: Stamp,
    contract: Contract,
}

impl Reservation {
    fn pages(&self, at: usize, len: usize) -> Option<std::ops::Range<usize>> {
        let end = at.checked_add(len)?;
        if len == 0 || at < self.base || end > self.end {
            return None;
        }
        Some((at - self.base) / PAGE..(end - self.base).div_ceil(PAGE))
    }
}

struct State {
    domain: u64,
    generation: u64,
    reservation: Option<Reservation>,
}

struct Authority(RwLock<State>);

impl Default for Authority {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let domain = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .unwrap_or(0);
        Self(RwLock::new(State {
            domain,
            generation: 0,
            reservation: None,
        }))
    }
}

/// The writer's exclusion lasts across the external mutation and publication.
/// Dropping it without an exact outcome revokes the entire reservation.
struct Mutation<'a> {
    state: RwLockWriteGuard<'a, State>,
    source: Writer,
    finished: bool,
}

/// The read lease protects the exact absence proof until the caller finishes
/// its eligible merge. It is not a detachable address or generation token.
struct Lease<'a> {
    _state: RwLockReadGuard<'a, State>,
    at: usize,
    end: usize,
}

impl Lease<'_> {
    /// Only the certified byte interval may use this lease, not another
    /// interval that happens to share its reservation or pages.
    fn covers(&self, at: usize, len: usize) -> bool {
        len != 0 && at >= self.at && at.checked_add(len).is_some_and(|end| end <= self.end)
    }

    /// Reference implementation of the direct landing's complete absent-page
    /// outcome. Requires an immutable source snapshot, an exclusive held
    /// slice, and a lease for every byte. It deliberately does not stand in
    /// for guard publication, hot-page bookkeeping or runtime mapping checks.
    fn merge_absent(
        &self,
        at: usize,
        now: &[u8],
        held: &mut [u8],
        take: bool,
    ) -> Option<crate::safecopy::Merged> {
        let n = now.len();
        if n != held.len() || !self.covers(at, n) || n > PAGE - at % PAGE {
            return None;
        }
        if now == held {
            return Some(crate::safecopy::Merged {
                there: true,
                ..Default::default()
            });
        }
        // For an inaccessible page the existing assembly fails before it
        // counts a changed aligned 32-byte block. Only the byte-wise ends
        // contribute to the count. The direct caller clamps it to one.
        let head = ((4 - at % 4) % 4).min(n);
        let tail = head + (n - head) / 4 * 4;
        let new = (0..head)
            .chain(tail..n)
            .filter(|&i| now[i] != held[i])
            .count() as u64;
        if take {
            held.copy_from_slice(now);
        }
        Some(crate::safecopy::Merged {
            new: new.max(1),
            dwords: 0,
            there: false,
        })
    }
}

impl Authority {
    /// The external writer must not mutate on Busy or without this guard.
    /// An untracked writer invalidates the certificate before its operation.
    fn try_mutation(&self, source: Writer) -> Result<Mutation<'_>, Denial> {
        let mut state = match self.0.try_write() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Err(Denial::Busy),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(Denial::Unknown),
        };
        if source == Writer::Untracked
            || state
                .reservation
                .as_ref()
                .is_some_and(|r| r.contract.writers & source.bit() == 0)
        {
            state.reservation = None;
            return Err(Denial::Unknown);
        }
        Ok(Mutation {
            state,
            source,
            finished: false,
        })
    }

    fn try_absent(&self, stamp: Stamp, at: usize, len: usize) -> Result<Lease<'_>, Denial> {
        let state = match self.0.try_read() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Err(Denial::Busy),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(Denial::Unknown),
        };
        let r = state.reservation.as_ref().ok_or(Denial::Unknown)?;
        if r.stamp != stamp {
            return Err(Denial::Stale);
        }
        let pages = r.pages(at, len).ok_or(Denial::Invalid)?;
        if pages.into_iter().any(|page| r.committed[page]) {
            return Err(Denial::Present);
        }
        Ok(Lease {
            _state: state,
            at,
            end: at + len,
        })
    }
}

impl Mutation<'_> {
    /// Only after a successful fresh, wholly uncommitted private reservation
    /// made under this guard. An existing allocation or partial observation
    /// cannot be enrolled. Bound storage before admitting anything.
    fn enroll_reserved(
        mut self,
        base: usize,
        len: usize,
        contract: Contract,
    ) -> Result<Stamp, Denial> {
        if !matches!(
            self.source,
            Writer::Xmem | Writer::NativeApi | Writer::ReleaseReuse
        ) || self.state.reservation.is_some()
            || self.state.domain == 0
            || !contract.complete()
            || base == 0
            || len == 0
            || !base.is_multiple_of(PAGE)
            || !len.is_multiple_of(PAGE)
            || len / PAGE > MAX_PAGES
        {
            return Err(Denial::Invalid);
        }
        let end = base.checked_add(len).ok_or(Denial::Invalid)?;
        let generation = self
            .state
            .generation
            .checked_add(1)
            .ok_or(Denial::Invalid)?;
        let stamp = Stamp {
            domain: self.state.domain,
            generation,
            revision: 0,
        };
        self.state.generation = generation;
        self.state.reservation = Some(Reservation {
            base,
            end,
            committed: vec![false; len / PAGE],
            stamp,
            contract,
        });
        self.finished = true;
        Ok(stamp)
    }

    /// A successful exact private commit or decommit, not an attempted
    /// syscall. The caller supplies the actual page-aligned affected range.
    /// Physical mappings and fault materialization cannot retain admission.
    fn changed(
        mut self,
        expected: Stamp,
        at: usize,
        len: usize,
        committed: bool,
    ) -> Result<Stamp, Denial> {
        if matches!(self.source, Writer::PhysicalMapping | Writer::Fault)
            || !at.is_multiple_of(PAGE)
            || !len.is_multiple_of(PAGE)
        {
            return Err(Denial::Invalid);
        }
        let r = self.state.reservation.as_mut().ok_or(Denial::Unknown)?;
        if r.stamp != expected {
            return Err(Denial::Stale);
        }
        let pages = r.pages(at, len).ok_or(Denial::Invalid)?;
        let revision = r.stamp.revision.checked_add(1).ok_or(Denial::Invalid)?;
        r.committed[pages].fill(committed);
        r.stamp.revision = revision;
        let stamp = r.stamp;
        self.finished = true;
        Ok(stamp)
    }

    /// Successful release of the entire enrolled reservation. Partial or
    /// uncertain release is handled by dropping the writer (revocation).
    fn released(mut self, expected: Stamp, base: usize) -> Result<(), Denial> {
        if !matches!(
            self.source,
            Writer::Xmem | Writer::NativeApi | Writer::ReleaseReuse
        ) {
            return Err(Denial::Invalid);
        }
        let r = self.state.reservation.as_ref().ok_or(Denial::Unknown)?;
        if r.stamp != expected {
            return Err(Denial::Stale);
        }
        if r.base != base {
            return Err(Denial::Invalid);
        }
        self.state.reservation = None;
        self.finished = true;
        Ok(())
    }

    /// Only a proven no-change outcome retains the previous certificate.
    /// An ambiguous or partially successful external operation must revoke.
    fn unchanged(mut self) {
        self.finished = true;
    }
}

impl Drop for Mutation<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.state.reservation = None;
        }
    }
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;

    const BASE: usize = 16 * PAGE;

    #[test]
    fn certified_merge_matches_actual_reserved_page() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };
        assert!(crate::safecopy::on());
        // SAFETY: a fresh private reservation, never committed or shared.
        let at =
            unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(at, 0);
        struct ReservationGuard(usize);
        impl Drop for ReservationGuard {
            fn drop(&mut self) {
                // SAFETY: the reservation is ours and remains uncommitted.
                unsafe { VirtualFree(self.0 as _, 0, MEM_RELEASE) };
            }
        }
        let _reservation = ReservationGuard(at);
        let authority = Authority::default();
        let stamp = authority
            .try_mutation(Writer::NativeApi)
            .unwrap()
            .enroll_reserved(at, PAGE, contract())
            .unwrap();
        let lease = authority.try_absent(stamp, at, PAGE).unwrap();
        let mut rng = 0x9876543210abcdefu64;
        for round in 0..512 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let offset = if round % 8 == 0 {
                0
            } else {
                rng as usize % PAGE
            };
            let len = if round % 8 == 0 {
                PAGE
            } else {
                1 + (rng >> 32) as usize % (PAGE - offset)
            };
            let mut initial = vec![0u8; len];
            for (i, byte) in initial.iter_mut().enumerate() {
                *byte = (i as u8).wrapping_mul(17);
            }
            let mut now = initial.clone();
            for (i, byte) in now.iter_mut().enumerate() {
                if round % 7 != 0 && (i + round) % (1 + round % 31) == 0 {
                    *byte ^= 0x53;
                }
            }
            for take in [false, true] {
                let mut old = initial.clone();
                // SAFETY: both buffers are stable and exclusive; address is
                // one reserved page, handled by the installed safe-copy VEH.
                let mut expected = unsafe {
                    crate::safecopy::merge(
                        (at + offset) as _,
                        now.as_ptr(),
                        old.as_mut_ptr(),
                        len,
                        false,
                    )
                };
                if !expected.there {
                    if take {
                        // SAFETY: same stable buffers and reserved page.
                        expected = unsafe {
                            crate::safecopy::merge(
                                (at + offset) as _,
                                now.as_ptr(),
                                old.as_mut_ptr(),
                                len,
                                true,
                            )
                        };
                    }
                    expected.new = expected.new.max(1);
                }
                let mut actual = initial.clone();
                assert_eq!(
                    lease.merge_absent(at + offset, &now, &mut actual, take),
                    Some(expected),
                    "round {round}, offset {offset}, len {len}, take {take}"
                );
                assert_eq!(actual, old);
            }
        }
        assert!(
            lease
                .merge_absent(at + PAGE - 1, &[1, 2], &mut [0, 0], true)
                .is_none()
        );
        assert!(lease.merge_absent(at, &[1], &mut [], true).is_none());
    }

    // Establish the OS contract separately from the private reservation
    // model. This fixture owns every view and writer; it does not certify
    // title mappings or the HLE exception handler.
    #[test]
    fn reserved_section_commit_is_visible_through_overlapping_aliases() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE,
            MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
            SEC_RESERVE, UnmapViewOfFile, VirtualAlloc, VirtualFree, VirtualQuery,
        };
        const GRANULE: usize = 64 * 1024;
        assert!(crate::safecopy::on());
        struct Section(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for Section {
            fn drop(&mut self) {
                // SAFETY: the fixture owns this handle.
                unsafe { CloseHandle(self.0) };
            }
        }
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                // SAFETY: the fixture owns this view.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: create an anonymous pagefile section, with no external owners.
        let section = Section(unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                (3 * GRANULE) as u32,
                std::ptr::null(),
            )
        });
        assert!(!section.0.is_null());
        let map = |offset: usize, len: usize| {
            // SAFETY: aligned offset and length within the owned section.
            let view = unsafe { MapViewOfFile(section.0, FILE_MAP_WRITE, 0, offset as u32, len) };
            assert!(!view.Value.is_null());
            View(view)
        };
        let whole = map(0, 3 * GRANULE);
        let alias = map(GRANULE, GRANULE);
        let state = |at: usize| {
            // SAFETY: plain data, query of our process.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            assert_ne!(
                unsafe { VirtualQuery(at as _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) },
                0
            );
            info.State
        };
        let source = whole.0.Value as usize + GRANULE + 3 * PAGE;
        let mirror = alias.0.Value as usize + 3 * PAGE;
        assert_eq!(state(source), MEM_RESERVE);
        assert_eq!(state(mirror), MEM_RESERVE);
        let mut scratch = [0u8; 32];
        // SAFETY: the source is in our reserved view and the copy has a VEH.
        assert!(!unsafe {
            crate::safecopy::copy(scratch.as_mut_ptr(), mirror as _, scratch.len())
        });
        assert_eq!(state(source), MEM_RESERVE);
        assert_eq!(state(mirror), MEM_RESERVE);
        // SAFETY: commit exactly one host page in the first view.
        assert_eq!(
            unsafe { VirtualAlloc(source as _, PAGE, MEM_COMMIT, PAGE_READWRITE) } as usize,
            source
        );
        assert_eq!(state(source), MEM_COMMIT);
        // The second view must see the same backing commit, not a second
        // independent 64KiB allocation. Verify both query and actual bytes.
        assert_eq!(state(mirror), MEM_COMMIT);
        assert_eq!(state(mirror + PAGE), MEM_RESERVE);
        // SAFETY: both addresses now name the same committed page.
        unsafe { (source as *mut u8).write_volatile(0x57) };
        assert!(unsafe { crate::safecopy::copy(scratch.as_mut_ptr(), mirror as _, scratch.len()) });
        assert_eq!(scratch[0], 0x57);
        // Mapped SEC_RESERVE pages cannot be decommitted by VirtualFree.
        // SAFETY: our own page, with no concurrent readers.
        assert_eq!(unsafe { VirtualFree(source as _, PAGE, MEM_DECOMMIT) }, 0);
        assert_eq!(state(mirror), MEM_COMMIT);
        drop(alias);
        let alias = map(GRANULE, GRANULE);
        let mirror = alias.0.Value as usize + 3 * PAGE;
        assert_eq!(state(mirror), MEM_COMMIT);
        assert_eq!(state(mirror + PAGE), MEM_RESERVE);
        // SAFETY: still the same section/offset after a view lifetime change.
        assert_eq!(unsafe { (mirror as *const u8).read_volatile() }, 0x57);
    }

    fn contract() -> Contract {
        Contract {
            writers: Writer::ALL
                .iter()
                .fold(0, |bits, writer| bits | writer.bit()),
            private: true,
            no_alias: true,
            no_fault_materialization: true,
            no_fault_side_effects: true,
        }
    }

    fn enrolled() -> (Authority, Stamp) {
        let authority = Authority::default();
        let stamp = authority
            .try_mutation(Writer::Xmem)
            .unwrap()
            .enroll_reserved(BASE, 4 * PAGE, contract())
            .unwrap();
        (authority, stamp)
    }

    #[test]
    fn lease_covers_every_page_of_exact_slice() {
        let (authority, stamp) = enrolled();
        let lease = authority.try_absent(stamp, BASE + 1, PAGE + 1).unwrap();
        assert!(lease.covers(BASE + 1, PAGE + 1));
        assert!(lease.covers(BASE + PAGE, 1));
        assert!(!lease.covers(BASE, 1));
        assert!(!lease.covers(BASE + PAGE + 1, 2));
        assert!(!lease.covers(BASE + 1, 0));
        assert!(!lease.covers(usize::MAX, 2));
        drop(lease);
        for (at, len) in [
            (BASE - 1, 1),
            (BASE, 0),
            (BASE + 4 * PAGE - 1, 2),
            (usize::MAX, 2),
        ] {
            assert!(matches!(
                authority.try_absent(stamp, at, len),
                Err(Denial::Invalid)
            ));
        }
        let next = authority
            .try_mutation(Writer::NativeApi)
            .unwrap()
            .changed(stamp, BASE + PAGE, PAGE, true)
            .unwrap();
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Stale)
        ));
        assert!(authority.try_absent(next, BASE, PAGE).is_ok());
        assert!(matches!(
            authority.try_absent(next, BASE + PAGE - 1, 2),
            Err(Denial::Present)
        ));
        let again = authority
            .try_mutation(Writer::Xmem)
            .unwrap()
            .changed(next, BASE + PAGE, PAGE, false)
            .unwrap();
        assert!(authority.try_absent(again, BASE, 4 * PAGE).is_ok());
    }

    #[test]
    fn writer_and_reader_exclude_each_other() {
        let (authority, stamp) = enrolled();
        let lease = authority.try_absent(stamp, BASE, 1).unwrap();
        assert!(matches!(
            authority.try_mutation(Writer::Capacity),
            Err(Denial::Busy)
        ));
        assert!(matches!(
            authority.try_mutation(Writer::Untracked),
            Err(Denial::Busy)
        ));
        drop(lease);
        let writer = authority.try_mutation(Writer::Capacity).unwrap();
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Busy)
        ));
        writer.unchanged();
        assert!(authority.try_absent(stamp, BASE, 1).is_ok());
    }

    #[test]
    fn enrollment_requires_every_writer_and_nonmaterializing_private_memory() {
        for writer in Writer::ALL {
            let authority = Authority::default();
            let mut incomplete = contract();
            incomplete.writers &= !writer.bit();
            assert_eq!(
                authority
                    .try_mutation(Writer::Xmem)
                    .unwrap()
                    .enroll_reserved(BASE, PAGE, incomplete),
                Err(Denial::Invalid)
            );
        }
        for invalid in [
            Contract {
                private: false,
                ..contract()
            },
            Contract {
                no_alias: false,
                ..contract()
            },
            Contract {
                no_fault_materialization: false,
                ..contract()
            },
            Contract {
                no_fault_side_effects: false,
                ..contract()
            },
        ] {
            let authority = Authority::default();
            assert_eq!(
                authority
                    .try_mutation(Writer::Xmem)
                    .unwrap()
                    .enroll_reserved(BASE, PAGE, invalid),
                Err(Denial::Invalid)
            );
        }
    }

    #[test]
    fn invalid_enrollment_is_bounded_and_overflow_safe() {
        for (base, len) in [
            (0, PAGE),
            (BASE + 1, PAGE),
            (BASE, 0),
            (BASE, PAGE - 1),
            (BASE, (MAX_PAGES + 1) * PAGE),
            (usize::MAX & !(PAGE - 1), PAGE),
        ] {
            let authority = Authority::default();
            assert_eq!(
                authority
                    .try_mutation(Writer::NativeApi)
                    .unwrap()
                    .enroll_reserved(base, len, contract()),
                Err(Denial::Invalid)
            );
        }
    }

    #[test]
    fn untracked_or_abandoned_writer_revokes_admission() {
        let (authority, stamp) = enrolled();
        assert!(matches!(
            authority.try_mutation(Writer::Untracked),
            Err(Denial::Unknown)
        ));
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Unknown)
        ));

        let (authority, stamp) = enrolled();
        drop(authority.try_mutation(Writer::Xmem).unwrap());
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Unknown)
        ));
    }

    #[test]
    fn materialization_and_invalid_mutation_fail_closed() {
        for (writer, at, len) in [
            (Writer::Fault, BASE, PAGE),
            (Writer::PhysicalMapping, BASE, PAGE),
            (Writer::Xmem, BASE + 1, PAGE),
            (Writer::NativeApi, BASE, PAGE - 1),
            (Writer::Capacity, BASE + 4 * PAGE, PAGE),
        ] {
            let (authority, stamp) = enrolled();
            assert_eq!(
                authority
                    .try_mutation(writer)
                    .unwrap()
                    .changed(stamp, at, len, true),
                Err(Denial::Invalid)
            );
            assert!(matches!(
                authority.try_absent(stamp, BASE, 1),
                Err(Denial::Unknown)
            ));
        }
    }

    #[test]
    fn release_reuse_and_revocation_never_revalidate_an_old_generation() {
        let (authority, stamp) = enrolled();
        authority
            .try_mutation(Writer::ReleaseReuse)
            .unwrap()
            .released(stamp, BASE)
            .unwrap();
        let new = authority
            .try_mutation(Writer::Xmem)
            .unwrap()
            .enroll_reserved(BASE, PAGE, contract())
            .unwrap();
        assert_ne!(new.generation, stamp.generation);
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Stale)
        ));
        assert!(authority.try_absent(new, BASE, 1).is_ok());
        assert_eq!(
            authority
                .try_mutation(Writer::Xmem)
                .unwrap()
                .changed(stamp, BASE, PAGE, true),
            Err(Denial::Stale)
        );
        assert!(matches!(
            authority.try_absent(new, BASE, 1),
            Err(Denial::Unknown)
        ));
        let third = authority
            .try_mutation(Writer::Xmem)
            .unwrap()
            .enroll_reserved(BASE, PAGE, contract())
            .unwrap();
        assert_ne!(new.generation, third.generation);
    }

    #[test]
    fn partial_release_or_reenrollment_invalidates_current_certificate() {
        let (authority, stamp) = enrolled();
        assert_eq!(
            authority
                .try_mutation(Writer::ReleaseReuse)
                .unwrap()
                .released(stamp, BASE + PAGE),
            Err(Denial::Invalid)
        );
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Unknown)
        ));
        let (authority, stamp) = enrolled();
        assert_eq!(
            authority
                .try_mutation(Writer::Xmem)
                .unwrap()
                .enroll_reserved(BASE, PAGE, contract()),
            Err(Denial::Invalid)
        );
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Unknown)
        ));
    }

    #[test]
    fn generations_and_revisions_never_wrap() {
        let authority = Authority::default();
        authority.0.write().unwrap().generation = u64::MAX;
        assert_eq!(
            authority
                .try_mutation(Writer::Xmem)
                .unwrap()
                .enroll_reserved(BASE, PAGE, contract()),
            Err(Denial::Invalid)
        );

        let (authority, mut stamp) = enrolled();
        stamp.revision = u64::MAX;
        authority
            .0
            .write()
            .unwrap()
            .reservation
            .as_mut()
            .unwrap()
            .stamp = stamp;
        assert_eq!(
            authority
                .try_mutation(Writer::Xmem)
                .unwrap()
                .changed(stamp, BASE, PAGE, true),
            Err(Denial::Invalid)
        );
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Unknown)
        ));
    }

    #[test]
    fn another_authority_cannot_supply_a_stamp() {
        let (first, stamp) = enrolled();
        let (second, other) = enrolled();
        assert_ne!(stamp.domain, other.domain);
        assert!(matches!(
            second.try_absent(stamp, BASE, 1),
            Err(Denial::Stale)
        ));
        assert!(first.try_absent(stamp, BASE, 1).is_ok());
    }

    #[test]
    fn panicked_writer_never_recovers_as_a_certificate() {
        let (authority, stamp) = enrolled();
        let result = std::panic::catch_unwind(|| {
            let _writer = authority.try_mutation(Writer::Xmem).unwrap();
            panic!("unknown outcome");
        });
        assert!(result.is_err());
        assert!(matches!(
            authority.try_absent(stamp, BASE, 1),
            Err(Denial::Unknown)
        ));
        assert!(matches!(
            authority.try_mutation(Writer::Xmem),
            Err(Denial::Unknown)
        ));
    }
}
