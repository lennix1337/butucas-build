//! The numbers of placed views' shapes, remembered by the thread that makes the view.
//!
//! Where the bytes are: the registry of shapes in PC memory ([`super::Views`], under a lock, found by
//! a hash of the whole shape); here a copy of a shape and its number in the thread's own memory. No
//! byte of the title moves. Who reads it: the thread that makes a placed view, once a view: the
//! title makes some 11,700 a frame (`docs/findings.md`, nc2), nearly all of a shape it made before.
//!
//! Exact: a shape keeps its number for the run (shapes are never changed or taken back once
//! numbered), so what is remembered is what the registry would answer. A shape that is not here, or
//! whose place another one took, is asked of the registry as before.

use std::cell::RefCell;

use super::Shape;

/// Places a thread keeps (a power of two), each 120 bytes: 240 KB of PC memory for each thread that
/// makes a placed view, all of it written empty at its first one.
const PLACES: usize = 2048;

/// A place: empty while `number` is [`EMPTY`].
#[derive(Clone, Copy)]
struct Place {
    shape: Shape,
    number: u32,
}

const EMPTY: u32 = u32::MAX;

thread_local! {
    static SEEN: RefCell<Vec<Place>> = const { RefCell::new(Vec::new()) };
}

/// Where `shape` belongs. Two sums at once, so that the processor does them side by side.
fn place(shape: &Shape) -> usize {
    let (unordered, is_handle, resource, rest) = shape;
    let mut a = u64::from(*unordered) | u64::from(*is_handle) << 1;
    let mut b = 0x9E37_79B9_7F4A_7C15u64;
    let (resource, rest) = (resource.as_chunks::<2>().0, rest.as_chunks::<2>().0);
    for words in resource.iter().chain(rest) {
        a = (a ^ u64::from(words[0])).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        b = (b ^ u64::from(words[1])).wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    ((a ^ b.rotate_left(32)) >> (u64::BITS - PLACES.trailing_zeros())) as usize
}

/// The number of `shape`: the one this thread remembers, else what `ask` says (kept here).
pub(super) fn number(shape: &Shape, ask: impl FnOnce() -> Option<u32>) -> Option<u32> {
    let at = place(shape);
    let known = SEEN
        .try_with(|seen| {
            seen.borrow().get(at).filter(|p| p.number != EMPTY && p.shape == *shape).map(|p| p.number)
        })
        .ok()
        .flatten();
    if known.is_some() {
        return known;
    }
    let number = ask()?;
    // (A thread that is ending keeps nothing.)
    let _ = SEEN.try_with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.is_empty() {
            seen.resize(PLACES, Place { shape: (false, false, [0; 14], [0; 14]), number: EMPTY });
        }
        seen[at] = Place { shape: *shape, number };
    });
    Some(number)
}
