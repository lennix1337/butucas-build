//! Dwords a program answers differently from one run to the next over the same inputs: counts
//! and lists its lanes build by atomics or without order. They say nothing about a translation,
//! so they are left out of the comparison; which arm has them is kept, since a translation that
//! wavers where the replacement never does is a fault of its own.

use super::After;

/// Runs an arm is asked besides its first: 3, or `VICTORY_RT_PROOF_AGAIN` where a race shows rarely.
pub(super) fn again() -> usize {
    std::env::var("VICTORY_RT_PROOF_AGAIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(3)
}

/// The dwords (buffer, index) in which one of `others` differs from `first`.
pub(super) fn of(first: &After, others: &[After]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (buffer, words) in first.iter().enumerate() {
        let Some(words) = words else { continue };
        for (i, word) in words.iter().enumerate() {
            if others.iter().any(|o| o[buffer].as_ref().is_some_and(|o| o[i] != *word)) {
                out.push((buffer, i));
            }
        }
    }
    out
}

/// `run` with the dwords `shaky` taken for 0.
pub(super) fn without(run: &After, shaky: &[(usize, usize)]) -> After {
    let mut out = run.clone();
    for &(buffer, i) in shaky {
        if let Some(words) = &mut out[buffer] {
            words[i] = 0;
        }
    }
    out
}
