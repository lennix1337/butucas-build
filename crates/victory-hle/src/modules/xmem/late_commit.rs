//! Late commits of memory the title reserved as 64 KiB-page placeholders.
//!
//! A reservation of 64 KiB pages stays a placeholder on the host, for physical pages to be
//! mapped over it later (`XMemMapPhysicalPages`). The host cannot commit part of a placeholder:
//! `XMemVirtualAlloc` with `MEM_COMMIT` on addresses inside one would fail. The title is known
//! not to do it (its 23 calls never do), and nothing here handles it. This book only counts
//! such a request (asked, whether or not it then succeeds) and says so, so that a full run
//! shows whether a replacement is ever needed.
//! A reservation leaves the book when its release succeeds, so an address given back and
//! reserved again for something else does not count. Past [`Book::MOST`] reservations at once
//! the rest are not kept, and that is said once: a count of zero then proves nothing about them.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// The placeholders the title reserved and the commits that fell inside one.
#[derive(Default)]
pub(super) struct Book {
    /// Start of each reservation and its length. Reservations of the host never overlap, so the
    /// only one a range can touch from below is the last that starts before the range ends.
    placeholders: BTreeMap<usize, usize>,
    late: u64,
    /// The book was full once and a reservation was left out.
    overflowed: bool,
}

/// What a reservation did to the book.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kept {
    Yes,
    /// Not kept, and the first one: to be said.
    FirstOverflow,
    /// Not kept (empty, or the book was full before).
    No,
}

impl Book {
    /// The reservations kept at once; the title makes a few dozen.
    const MOST: usize = 4096;

    /// A placeholder `[at, at + size)` was reserved.
    pub(super) fn reserved(&mut self, at: usize, size: usize) -> Kept {
        if size == 0 {
            return Kept::No;
        }
        if self.placeholders.len() >= Self::MOST {
            return if std::mem::replace(&mut self.overflowed, true) { Kept::No } else { Kept::FirstOverflow };
        }
        self.placeholders.insert(at, size);
        Kept::Yes
    }

    /// A release of the whole reservation that starts at `at` succeeded. (`VirtualFree` with
    /// `MEM_RELEASE` and a size fails, and with one address inside a reservation too: only the
    /// start with size 0 releases, so that is all the book answers.)
    pub(super) fn released(&mut self, at: usize) {
        self.placeholders.remove(&at);
    }

    /// A commit of `[base, base + size)` was asked: the number of late commits so far, this one
    /// included, when the range touches a placeholder.
    pub(super) fn committing(&mut self, base: usize, size: usize) -> Option<u64> {
        let end = base.saturating_add(size);
        let inside = self
            .placeholders
            .range(..end)
            .next_back()
            .is_some_and(|(&at, &len)| base < at.saturating_add(len));
        if !inside {
            return None;
        }
        self.late += 1;
        Some(self.late)
    }
}

static BOOK: Mutex<Book> = Mutex::new(Book { placeholders: BTreeMap::new(), late: 0, overflowed: false });

/// A placeholder reservation was made at `at`.
pub(super) fn reserved(at: usize, size: usize) {
    let kept = BOOK.lock().unwrap_or_else(|e| e.into_inner()).reserved(at, size);
    if kept == Kept::FirstOverflow {
        tracing::warn!(
            "XMemVirtualAlloc: more than {} placeholder reservations at once; the rest are not watched for late commits",
            Book::MOST
        );
    }
}

/// A release of the reservation that starts at `at` succeeded.
pub(super) fn released(at: usize) {
    BOOK.lock().unwrap_or_else(|e| e.into_inner()).released(at);
}

/// Whether an `XMemVirtualAlloc` of `kind` at `base` is a commit of memory the title names
/// (a null base is a fresh allocation, not a commit inside a reservation).
pub(super) fn is_commit_of(base: usize, kind: u32) -> bool {
    base != 0 && kind & windows_sys::Win32::System::Memory::MEM_COMMIT != 0
}

/// A commit at `base` was asked. Said for the 1st, 2nd, 4th... late one, with the address: the
/// shortcut above (a part of a placeholder cannot be committed) is then what the title ran into.
pub(super) fn committing(base: usize, size: usize, kind: u32) {
    let late = BOOK.lock().unwrap_or_else(|e| e.into_inner()).committing(base, size);
    if let Some(n) = late.filter(|n| n.is_power_of_two()) {
        tracing::warn!(
            "XMemVirtualAlloc: a commit asked inside a placeholder reservation ({n} so far): {base:#x}+{size:#x}, kind {kind:#x}; \
             the host cannot commit part of a placeholder"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_outside_every_placeholder_is_not_counted() {
        let mut book = Book::default();
        book.reserved(0x10_0000, 0x10_0000);
        assert_eq!(book.committing(0x20_0000, 0x1000), None, "right after the end");
        assert_eq!(book.committing(0x0f_f000, 0x1000), None, "right before the start");
        assert_eq!(book.committing(0x40_0000, 0x1000), None);
        assert_eq!(book.late, 0);
    }

    #[test]
    fn a_commit_that_touches_a_placeholder_is_counted_each_time() {
        let mut book = Book::default();
        book.reserved(0x10_0000, 0x10_0000);
        assert_eq!(book.committing(0x18_0000, 0x1000), Some(1), "inside");
        assert_eq!(book.committing(0x0f_f000, 0x2000), Some(2), "across the start");
        assert_eq!(book.committing(0x1f_f000, 0x2000), Some(3), "across the end");
        assert_eq!(book.committing(0x0, usize::MAX), Some(4), "the whole address space");
    }

    #[test]
    fn a_released_and_reserved_again_address_is_not_counted() {
        let mut book = Book::default();
        assert_eq!(book.reserved(0x10_0000, 0x10_0000), Kept::Yes);
        assert_eq!(book.committing(0x18_0000, 0x1000), Some(1));
        book.released(0x10_0000);
        assert_eq!(book.committing(0x18_0000, 0x1000), None, "the reservation is gone");
        assert_eq!(book.reserved(0x10_0000, 0x1000), Kept::Yes, "the same address, a smaller reservation");
        assert_eq!(book.committing(0x18_0000, 0x1000), None, "outside the new one");
    }

    #[test]
    fn a_release_keeps_the_reservations_it_does_not_name() {
        let mut book = Book::default();
        book.reserved(0x10_0000, 0x1000);
        book.reserved(0x20_0000, 0x1000);
        book.released(0x10_0000);
        assert_eq!(book.committing(0x20_0000, 0x10), Some(1));
        book.released(0x20_0800);
        assert_eq!(book.committing(0x20_0000, 0x10), Some(2), "only a start address names a whole reservation");
    }

    #[test]
    fn a_full_book_says_so_once_and_room_comes_back_with_a_release() {
        let mut book = Book::default();
        for i in 0..Book::MOST {
            assert_eq!(book.reserved(0x1000 * (i + 1), 0x1000), Kept::Yes);
        }
        assert_eq!(book.reserved(0x4000_0000, 0x1000), Kept::FirstOverflow);
        assert_eq!(book.reserved(0x4001_0000, 0x1000), Kept::No);
        book.released(0x1000);
        assert_eq!(book.reserved(0x4002_0000, 0x1000), Kept::Yes);
    }

    #[test]
    fn only_a_commit_at_a_known_base_is_looked_at() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE};
        assert!(is_commit_of(0x10_0000, MEM_COMMIT));
        assert!(is_commit_of(0x10_0000, MEM_COMMIT | MEM_RESERVE));
        assert!(!is_commit_of(0, MEM_COMMIT), "a fresh allocation");
        assert!(!is_commit_of(0x10_0000, MEM_RESERVE), "a reservation");
    }

    #[test]
    fn an_empty_reservation_holds_nothing() {
        let mut book = Book::default();
        book.reserved(0x10_0000, 0);
        assert_eq!(book.committing(0x10_0000, 0x1000), None);
    }
}
