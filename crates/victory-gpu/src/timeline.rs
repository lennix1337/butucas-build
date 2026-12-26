//! Diagnostics: a timeline of a few frames. `VICTORY_TIMELINE=<file>` writes
//! one, from the first present after `VICTORY_TIMELINE_AT` seconds (60) on
//! and for `VICTORY_TIMELINE_FRAMES` frames (3);
//! `VICTORY_TIMELINE=<from s>[+<from s>..],<frames>,<file>` one for each of
//! the times (each in a file of its own, the second in its name): a Chrome trace (JSON, for
//! `chrome://tracing` or Perfetto) and beside it a text summary (`.txt`)
//! with the chain of work and waits each frame's present came out of.
//!
//! What is recorded while it runs, by every thread:
//! - spans of ours ([`span`]): the title's calls, the submitting thread's
//!   stages, the relay's, the pools' jobs, texture and streaming work;
//! - waits and the wake-ups that end them ([`hooks`]): the functions the
//!   title's threads wait with (its imports are bound to wrappers) and those
//!   our own code does (the entries of our own import table: every contended
//!   lock, condition and park of the standard library is a `WaitOnAddress`),
//!   each with the thread that woke it and where it waited;
//! - kernel calls on the address space that took long;
//! - the card: when each submission began and ended on it (timestamps).
//!
//! Without the variable nothing is wrapped and a span is one load of a
//! flag (and a phase for the freeze catcher, [`crate::freeze`]); a build
//! without `diagnostics` has nothing else of it but the same span sites
//! feeding the flight recorder ([`crate::flight`]), which is always on.

#[cfg(all(windows, feature = "diagnostics"))]
mod hooks;
#[cfg(all(windows, feature = "diagnostics"))]
mod record;
#[cfg(all(windows, feature = "diagnostics"))]
mod report;

#[cfg(all(windows, feature = "diagnostics"))]
pub use hooks::import;
#[cfg(all(windows, feature = "diagnostics"))]
pub use record::{Span, span};
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) use record::{called, card_wait, on, polled, presented, sent, ticks, title_thread, told};

/// A span of ours: from where it is made until it is dropped. Without the
/// timeline it is a phase of the thread for the freeze catcher
/// ([`crate::freeze`]) and, when it took 5 us or more, an event of the flight
/// recorder ([`crate::flight`]).
#[cfg(all(windows, not(feature = "diagnostics")))]
pub struct Span {
    name: &'static str,
    /// What the flight recorder holds of its beginning.
    began: crate::flight::Began,
    phase: crate::freeze::Held,
}

#[cfg(all(windows, not(feature = "diagnostics")))]
impl Span {
    /// The span ends here and another begins.
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        crate::flight::span_end(self.name, std::mem::take(&mut self.began));
        (self.name, self.began) = (name, crate::flight::span_begin());
        self.phase.next(name);
    }

    /// The span ends here.
    #[inline(always)]
    pub fn end(self) {}
}

#[cfg(all(windows, not(feature = "diagnostics")))]
impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        crate::flight::span_end(self.name, self.began);
    }
}

/// A span named `name`.
#[cfg(all(windows, not(feature = "diagnostics")))]
#[inline(always)]
pub fn span(name: &'static str) -> Span {
    // `VICTORY_SPAN_LIGHT` (off, live): the span names the phase and leaves
    // its start time to the span outside it, with no clock read: the
    // watchdog then times a stall from the outer phase (the name is still the
    // inner one). A span is opened for each slot the passes make.
    let phase = if crate::toggled_off!("VICTORY_SPAN_LIGHT") { crate::freeze::enter_light(name) } else { crate::freeze::enter(name) };
    Span { name, began: crate::flight::span_begin(), phase }
}

/// Lists went to the card (the flight recorder's mark of the sending).
#[cfg(all(windows, not(feature = "diagnostics")))]
pub(crate) use crate::flight::sent;

/// The timeline is a diagnostics build's: never recording here.
#[cfg(not(all(windows, feature = "diagnostics")))]
#[inline(always)]
pub(crate) fn on() -> bool {
    false
}

/// A span of ours (not on Windows: only the phase).
#[cfg(not(windows))]
pub struct Span(crate::freeze::Held);

#[cfg(not(windows))]
impl Span {
    /// The span ends here and another begins.
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        self.0.next(name);
    }

    /// The span ends here.
    #[inline(always)]
    pub fn end(self) {}
}

/// A span named `name`.
#[cfg(not(windows))]
#[inline(always)]
pub fn span(name: &'static str) -> Span {
    Span(crate::freeze::enter(name))
}
