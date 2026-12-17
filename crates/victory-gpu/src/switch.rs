//! The `VICTORY_*` on/off switches (`VICTORY_D3D12_DEBUG=1` and its siblings).

use std::ffi::OsStr;

/// Whether a switch's value turns it on: it is set, and is not `0`.
///
/// A switch used to be on whenever its variable existed, so `VICTORY_D3D12_WARP=0` (typed to switch it off, or left
/// over from comparing two runs) still selected the software adapter. Any other value keeps the old meaning.
fn value_is_on(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| v != "0")
}

/// Whether the environment variable `name` switches something on.
pub(crate) fn on(name: &str) -> bool {
    value_is_on(std::env::var_os(name).as_deref())
}

/// Parses a trimmed environment variable value, if set and valid.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parsed<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// A switch that is on unless its variable is `0`, read once; with
/// `VICTORY_AB` naming it (`ab` and diagnostics builds, `crate::ab`), on and off while
/// the title runs.
#[cfg(windows)]
#[macro_export]
#[doc(hidden)]
macro_rules! toggled {
    ($name:literal) => {{
        #[cfg(feature = "ab")]
        {
            static BIT: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
            match BIT.get_or_init(|| match $crate::ab::bit($name) {
                Some(bit) => {
                    $crate::flight::read($name, "ab");
                    Err(bit)
                }
                None => {
                    let on = std::env::var_os($name).is_none_or(|v| v != "0");
                    $crate::flight::read($name, if on { "on" } else { "off" });
                    Ok(on)
                }
            }) {
                Ok(on) => *on,
                Err(bit) => $crate::ab::on(*bit),
            }
        }
        #[cfg(not(feature = "ab"))]
        {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| {
                let on = std::env::var_os($name).is_none_or(|v| v != "0");
                $crate::flight::read($name, if on { "on" } else { "off" });
                on
            })
        }
    }};
}

/// A switch that is off unless its variable is set and not `0`, read once;
/// with `VICTORY_AB` naming it (`ab` and diagnostics builds, `crate::ab`), on and off
/// while the title runs without rescanning `VICTORY_AB` on every call.
#[cfg(windows)]
#[macro_export]
#[doc(hidden)]
macro_rules! toggled_off {
    ($name:literal) => {{
        #[cfg(feature = "ab")]
        {
            static BIT: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
            match BIT.get_or_init(|| match $crate::ab::bit($name) {
                Some(bit) => {
                    $crate::flight::read($name, "ab");
                    Err(bit)
                }
                None => {
                    let on = $crate::switch::on($name);
                    $crate::flight::read($name, if on { "on" } else { "off" });
                    Ok(on)
                }
            }) {
                Ok(on) => *on,
                Err(bit) => $crate::ab::on(*bit),
            }
        }
        #[cfg(not(feature = "ab"))]
        {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| {
                let on = $crate::switch::on($name);
                $crate::flight::read($name, if on { "on" } else { "off" });
                on
            })
        }
    }};
}

/// A switch that is off unless its variable is `1`, read once; with
/// `VICTORY_AB` naming it (`ab` and diagnostics builds), on and off while the title
/// runs.
#[cfg(windows)]
#[macro_export]
#[doc(hidden)]
macro_rules! asked_for {
    ($name:literal) => {{
        static ASKED: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
        let asked = ASKED.get_or_init(|| {
            #[cfg(feature = "ab")]
            if let Some(bit) = $crate::ab::bit($name) {
                $crate::flight::read($name, "ab");
                return Err(bit);
            }
            let on = std::env::var_os($name).is_some_and(|v| v == "1");
            $crate::flight::read($name, if on { "on" } else { "off" });
            Ok(on)
        });
        match *asked {
            Ok(on) => on,
            #[cfg(feature = "ab")]
            Err(bit) => $crate::ab::on(bit),
            #[cfg(not(feature = "ab"))]
            Err(_) => false,
        }
    }};
}

/// Read once; this candidate omits only materialization of pure root words.
#[cfg(windows)]
pub(crate) fn root_word_payloads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = on("VICTORY_ROOT_WORD_PAYLOADS");
        crate::flight::read("VICTORY_ROOT_WORD_PAYLOADS", if on { "on" } else { "off" });
        on
    })
}

// Single read sites for the round-4 switches. Keep their existing value
// semantics (including live AB where it was already supported).
#[cfg(windows)]
pub(crate) fn fresh_ring_keys() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = on("VICTORY_FRESH_RING_KEYS");
        crate::flight::read("VICTORY_FRESH_RING_KEYS", if on { "on" } else { "off" });
        on
    })
}

#[cfg(windows)]
pub(crate) fn mip0_single_detile() -> bool {
    crate::toggled_off!("VICTORY_MIPS_SINGLE_DETILE")
}

#[cfg(windows)]
pub(crate) fn rt_compact_payload() -> bool {
    crate::asked_for!("VICTORY_RT_COMPACT_PAYLOAD")
}

#[cfg(windows)]
pub(crate) fn card_compare_share() -> bool {
    crate::asked_for!("VICTORY_CARD_COMPARE_SHARE")
}

#[cfg(windows)]
pub(crate) fn card_compare_share_census() -> bool {
    crate::asked_for!("VICTORY_CARD_COMPARE_SHARE_CENSUS")
}

/// Report actual configured switches, including paths that have not yet
/// been visited. AB-capable switches report their sampled value here;
/// the flight's read registry still distinguishes "ab" from fixed values.
/// Only log the first sample or a change (never per draw).
#[cfg(windows)]
pub(crate) fn round4_line() {
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    static LAST: AtomicU8 = AtomicU8::new(u8::MAX);
    let values = [
        mip0_single_detile(), fresh_ring_keys(), rt_compact_payload(),
        card_compare_share(), card_compare_share_census(),
    ];
    let bits = values.iter().enumerate().fold(0u8, |bits, (i, &on)| bits | (u8::from(on) << i));
    if LAST.swap(bits, Relaxed) != bits {
        let [mip, fresh, rt, compare, census] = values.map(|on| if on { "on" } else { "off" });
        tracing::info!(target: "victory_gpu::flight",
            "round4 effective switches: VICTORY_MIPS_SINGLE_DETILE={mip} VICTORY_FRESH_RING_KEYS={fresh} VICTORY_RT_COMPACT_PAYLOAD={rt} VICTORY_CARD_COMPARE_SHARE={compare} VICTORY_CARD_COMPARE_SHARE_CENSUS={census}; admission is measured separately");
    }
}

#[cfg(test)]
mod tests {
    use super::value_is_on;
    use std::ffi::OsStr;

    #[test]
    fn unset_is_off() {
        assert!(!value_is_on(None));
    }

    #[test]
    fn zero_is_off() {
        assert!(!value_is_on(Some(OsStr::new("0"))));
    }

    #[test]
    fn one_is_on() {
        assert!(value_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn other_values_keep_their_old_meaning() {
        // Documented as `=1`; anything else that was on before stays on: only `0` is new.
        for value in ["", "true", "yes", "2", "00", " 0", "0 "] {
            assert!(value_is_on(Some(OsStr::new(value))), "{value:?}");
        }
    }
}
