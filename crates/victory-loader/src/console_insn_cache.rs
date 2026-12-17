//! Bounded cache of the decoder's exact input, not of memory permissions.
use super::decode::{self, ConsoleOnly};
use std::cell::RefCell;
use std::sync::OnceLock;

const SLOTS: usize = 16;
const WINDOW: usize = 16;
type Decoded = (ConsoleOnly, usize);

#[derive(Clone, Copy)]
struct Entry {
    rip: usize,
    bytes: [u8; WINDOW],
    n: usize,
    result: Decoded,
}

struct Cache([Option<Entry>; SLOTS]);

impl Cache {
    const EMPTY: Self = Self([None; SLOTS]);

    fn decode(&mut self, rip: usize, code: &[u8]) -> Option<Decoded> {
        if code.is_empty() || code.len() > WINDOW {
            return decode::decode(code);
        }
        // CLZERO can look ahead to recognize a loop, so instruction length
        // alone is not a valid key. The caller supplies a stable snapshot.
        let slot = &mut self.0[(rip ^ (rip >> 7)) % SLOTS];
        if let Some(entry) = slot
            && entry.rip == rip
            && entry.n == code.len()
            && &entry.bytes[..entry.n] == code
        {
            return Some(entry.result);
        }
        let result = decode::decode(code);
        let mut bytes = [0; WINDOW];
        bytes[..code.len()].copy_from_slice(code);
        *slot = result
            .filter(|(op, _)| *op != ConsoleOnly::Ud2)
            .map(|result| Entry {
                rip,
                bytes,
                n: code.len(),
                result,
            });
        result
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = const { RefCell::new(Cache::EMPTY) };
}

/// `VICTORY_CONSOLE_DECODE_CACHE=1` (off): reuse only byte-identical,
/// equally long readable windows. Never cache faults or change the existing
/// readability checks. Reentrant exception handling may bypass the cache.
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CONSOLE_DECODE_CACHE").is_some_and(|v| v == "1"))
}

pub(super) fn decode(rip: usize, code: &[u8]) -> Option<Decoded> {
    CACHE
        .try_with(|c| c.try_borrow_mut().ok().map(|mut c| c.decode(rip, code)))
        .ok()
        .flatten()
        .unwrap_or_else(|| decode::decode(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_rechecks_complete_window_and_never_reuses_patched_code() {
        let mut c = Cache::EMPTY;
        let mut bytes = [
            0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4,
        ];
        let at = 0x1000;
        assert_eq!(c.decode(at, &bytes[..3]), Some((ConsoleOnly::Clzero, 3)));
        assert_eq!(
            c.decode(at, &bytes),
            Some((ConsoleOnly::ClzeroLoop { end_reg: 2 }, 12))
        );
        assert_eq!(c.decode(at, &bytes), decode::decode(&bytes));
        bytes[9] = 0xc8;
        assert_eq!(
            c.decode(at, &bytes),
            Some((ConsoleOnly::ClzeroLoop { end_reg: 1 }, 12))
        );
        bytes[0] = 0xe9;
        assert_eq!(c.decode(at, &bytes), None);
        assert_eq!(c.decode(at, &[0x0f, 0x0b]), Some((ConsoleOnly::Ud2, 2)));
        assert!(c.0.iter().all(Option::is_none));
    }

    #[test]
    fn bounded_cache_collision_and_all_window_lengths_match_decoder() {
        let mut c = Cache::EMPTY;
        for rip in 0..256 {
            for op in [0xfa, 0xfb, 0xfc, 0xfd, 0x00] {
                let bytes = [0x0f, 0x01, op, 0x90];
                for n in 0..=bytes.len() {
                    assert_eq!(c.decode(rip, &bytes[..n]), decode::decode(&bytes[..n]));
                }
            }
        }
    }
}
