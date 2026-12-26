//! What a list's own commands write on the card, for the constants read after that. A card fill
//! ([`HostList::card_fill`]) is a copy in front of the list, so it reads its source as it stood before the list: right
//! for what the title's CPU wrote, wrong for what a copy or a shader of the same list writes before the draw that
//! reads it. The title's light probe passes have their constants copied by the list and read them next: the first list
//! of a frame got the frame before's, so its grid had moved without it (docs/findings-probe-life-2026-12-24.md). Such a
//! range is copied at the place of the read ([`HostList::fill_at_place`]).

use super::HostList;
use std::collections::BTreeMap;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

/// What a list's commands wrote on the card so far.
#[derive(Default)]
pub(super) struct CardWrites {
    ranges: CardRanges,
    /// The host copies (their buffers) a shader of the list wrote and no copy of the list's has written since: they
    /// stand in unordered access; a copy leaves its destination common.
    unordered: Vec<usize>,
}

/// Ranges of title memory (start, end), joined where they touch.
#[derive(Default)]
struct CardRanges(BTreeMap<usize, usize>);

impl CardRanges {
    fn add(&mut self, mut from: usize, mut to: usize) {
        if to <= from {
            return;
        }
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            // (A list's dispatches declare the same ranges over and over.)
            if b >= to {
                return;
            }
            from = a;
        }
        while let Some((&a, &b)) = self.0.range(from..=to).next() {
            to = to.max(b);
            self.0.remove(&a);
        }
        self.0.insert(from, to);
    }

    fn touches(&self, from: usize, to: usize) -> bool {
        self.0.range(..to).next_back().is_some_and(|(_, &b)| b > from)
    }
}

/// `VICTORY_CARD_FILL_ORDER=0` turns it off: on, constants that the list itself wrote on the card are copied where they
/// are read, not in front of the list. Read once.
fn on() -> bool {
    crate::toggled!("VICTORY_CARD_FILL_ORDER")
}

impl HostList {
    /// A copy or a shader of this list writes `[address, address + len)` of `buffer`, a copy of title memory on the
    /// card, at this place of the list. Taken as a shader's: a copy says so after ([`HostList::note_card_copy`]).
    /// Called on the thread that records the list.
    pub(crate) fn note_card_write(&self, buffer: &ID3D12Resource, address: u64, len: u64) {
        if on() {
            let writes = &mut self.deferred().card_writes;
            writes.ranges.add(address as usize, (address as usize).saturating_add(len as usize));
            if !writes.unordered.contains(&(buffer.as_raw() as usize)) {
                writes.unordered.push(buffer.as_raw() as usize);
            }
        }
    }

    /// The write of `buffer` just noted was a copy's, which left it common.
    pub(crate) fn note_card_copy(&self, buffer: &ID3D12Resource) {
        if on() {
            self.deferred().card_writes.unordered.retain(|&b| b != buffer.as_raw() as usize);
        }
    }

    /// Whether a command of the list recorded so far writes any of the range on the card.
    pub(super) fn card_wrote(&self, address: u64, len: u64) -> bool {
        on() && self.deferred().card_writes.ranges.touches(address as usize, (address as usize).saturating_add(len as usize))
    }

    /// Whether `buffer` stands in unordered access here, by the list's writes.
    pub(super) fn card_unordered(&self, buffer: &ID3D12Resource) -> bool {
        self.deferred().card_writes.unordered.contains(&(buffer.as_raw() as usize))
    }
}
