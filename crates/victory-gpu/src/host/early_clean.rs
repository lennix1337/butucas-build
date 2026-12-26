//! The title is told early (`VICTORY_EARLY_CLEAN_SIGNAL`, on): the
//! signals and bottom-of-pipe writes in front of the first flight that
//! is owed something. Why the title may know before the merges below:
//! - the card has run every flight in `items` (`landable`), and every
//!   earlier landing is whole, so what stands in front of such a
//!   signal is flights that put nothing into title memory
//!   (`Flight::owes_nothing`); nothing this landing does later is
//!   something the title could read or be handed stale;
//! - rule 2: the title may write memory again once told, and what we
//!   still owe that memory is nothing, because the only owing flights
//!   stand behind the stop and their signals and writes stay behind it;
//! - `Line::written` and `in_hand` still hold the later flights'
//!   ranges and writes until the end of the landing, so a submission
//!   that reads them waits as before; the writes leave `in_hand` in
//!   line order (the told ones are the first of it);
//! - the earlier EARLY_SIGNAL fault was a landing of an owing flight
//!   over memory the title had been told it could reuse; that flight's
//!   signal is never told early here.
//! Arithmetic: a batch is told as late as its merges end (the
//! landing line's "merging" and "read-backs" stages, 4 to 13 ms a
//! frame, but only for the signals ahead of the first owing flight).

use super::*;

impl Flight {
    /// Whether landing this flight puts nothing into title memory and notes
    /// no range as done: it declared no shader writes (to copies in the PC's
    /// or the card's memory), no texture or buffer read-back, no ray-tracing
    /// post step and no copy of ours into a title buffer, and its card plan
    /// holds nothing but ranges `crate::picked` only looks at (a change found
    /// there is noted and never landed). Everything the landing still does
    /// for it (`card_done`, `own.landed`, `release_tables`, giving its lists
    /// back, `FINISHED`) concerns our own objects, which the title cannot see.
    /// Conservative: anything not understood here counts as owed.
    pub(super) fn owes_nothing(&self) -> bool {
        if !self.readback_ranges.is_empty()
            || self.card_late.is_some()
            || self.back.iter().any(|(_, ranges)| !ranges.is_empty())
            || self.card.as_ref().is_some_and(|card| !card.unread.is_empty() || card.ranges.iter().any(|r| !r.picked))
            || self.own.iter().any(card_steps::Taken::writes_copies)
        {
            return false;
        }
        self.order.iter().all(|&i| {
            let deferred = self.lists[i].host().deferred();
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() || crate::draw::decal_capture::enabled() {
                return false;
            }
            deferred.backs.is_empty() && deferred.texture_backs.is_empty() && deferred.rt_posts.is_empty() && deferred.photo.is_none()
        })
    }
}

/// `VICTORY_EARLY_CLEAN_SIGNAL=0` turns off telling the title early in a
/// landing ([`Host::relay_land`]); on by default, flips live under
/// `VICTORY_AB`. The title's fence signals and bottom-of-pipe writes that
/// stand behind nothing but flights that [`Flight::owes_nothing`] are set
/// before the landing's merges, not after them.
fn early_clean() -> bool {
    crate::toggled!("VICTORY_EARLY_CLEAN_SIGNAL")
}

/// Tells the title what stands in front of the first flight of `items` that is owed
/// something, and gives that flight's place (0 with the switch off: nothing told).
/// On the relay, at the start of a landing; `next` names the landing's stage.
pub(super) fn tell(items: &[Late], landing: std::time::Instant, mut next: impl FnMut(&'static str)) -> usize {
    if !early_clean() {
        return 0;
    }
    let telling = std::time::Instant::now();
    let mut stop = items.len();
    for (k, item) in items.iter().enumerate() {
        match item {
            Late::Run(flight) if !flight.owes_nothing() => {
                stop = k;
                break;
            }
            Late::Run(_) => {}
            Late::Write(at, what, bytes) => {
                next("landing: telling the title early, a bottom-of-pipe write");
                let (at, what, bytes) = (*at, *what, *bytes);
                publish_relay_write(&LINE, || {
                    what.write(at as *mut u8, bytes);
                    crate::fresh::own(&[(at, at + bytes)], 0);
                });
            }
            Late::Signal(fence, value) => {
                next("landing: telling the title early, a fence signal");
                crate::fence::set(fence.as_this(), *value);
                #[cfg(feature = "diagnostics")]
                signal_age::set(fence.addr(), *value, landing);
            }
        }
    }
    crate::land::spent(crate::land::stat::TOLD, telling);
    next("landing: what is to be looked through");
    #[cfg(not(feature = "diagnostics"))]
    let _ = landing;
    stop
}
