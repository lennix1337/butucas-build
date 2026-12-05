//! `VICTORY_SHADER_PATCH=1` (off by default, read once): stretches of a title program's GFX10 code replaced
//! before anything reads it, by rules of the title's facts (`shader.patch` of [`victory_core::title`]; none
//! without them). For a program whose code has no good form on a host of 32-lane waves (a serial walk spread
//! over a wave of 64, which then translates a lane at a time), or that reads memory no lane has written (a
//! group's shared words that only thread 0 stores, in groups where thread 0 is not running), and only on such
//! a host. A rule is valid console code with the console's results; its words are the title's, so they stay in
//! the title folder.
//!
//! One rule a string: `<code bytes> <FNV-1a 64 of the code as stored> <from> <to> <word> ...`, all but the
//! first in hex. The words replace `from..to`; what they do not fill is `s_nop`. The key is the code, so
//! containers that differ only around it share a rule, and a program of another build is not touched.
//! Part of the translation: the shader cache keys on the switch and on [`key`].

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const S_NOP: u32 = 0xBF80_0000;

struct Rule {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: Vec<u32>,
}

/// Programs patched since the start (a translation served from the shader cache is not parsed for it).
static APPLIED: AtomicU64 = AtomicU64::new(0);

/// See [`APPLIED`].
pub fn applied() -> u64 {
    APPLIED.load(Ordering::Relaxed)
}

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_PATCH").is_some_and(|v| v == "1"))
}

/// The rules as written, for the key of cached translations; empty with the switch off.
pub(crate) fn key() -> String {
    if on() { victory_core::title::list("shader.patch").join(";") } else { String::new() }
}

fn parse(text: &str) -> Option<Rule> {
    let mut f = text.split_whitespace();
    let len = f.next()?.parse().ok()?;
    let fnv = u64::from_str_radix(f.next()?, 16).ok()?;
    let from = usize::from_str_radix(f.next()?, 16).ok()?;
    let to = usize::from_str_radix(f.next()?, 16).ok()?;
    let words: Vec<u32> = f.map(|w| u32::from_str_radix(w, 16)).collect::<Result<_, _>>().ok()?;
    let fits = from < to && to <= len && from % 4 == 0 && to % 4 == 0 && words.len() <= (to - from) / 4;
    fits.then_some(Rule { len, fnv, from, to, words })
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        if !on() {
            return Vec::new();
        }
        victory_core::title::list("shader.patch").into_iter().filter_map(parse).collect()
    })
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// `code` (a program's GFX10 code as stored) with what the rules replace in it. Any thread that translates.
pub(crate) fn apply(code: &mut [u8]) {
    let rules = rules();
    // (only for a host of 32-lane waves: with the console's waves the title's code has its form; asked
    // each time, as the host is known only once its device is made)
    if crate::emit::host_settings()[0] != 32 || !rules.iter().any(|r| r.len == code.len()) {
        return;
    }
    let (len, fnv) = (code.len(), fnv1a(code));
    let mut any = false;
    for rule in rules.iter().filter(|r| r.len == len && r.fnv == fnv) {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (word, at) in words.zip(code[rule.from..rule.to].chunks_exact_mut(4)) {
            at.copy_from_slice(&word.to_le_bytes());
        }
        any = true;
    }
    if any {
        APPLIED.fetch_add(1, Ordering::Relaxed);
    }
}
