//! Host GPU identification and tier-based defaults.
//!
//! Analogous to [`crate::cpus`] for low-core CPUs, this module classifies the
//! host graphics adapter once from its DXGI description (`Description` and
//! `DedicatedVideoMemory`) into three tiers:
//!
//! - [`Tier::High`]: flagship / upper-tier cards (RTX 4070 / 4070 SUPER / 4080 /
//!   4090 / 5070+ / 3080+ / RX 7800+ / 7900+). Every default stays identical to
//!   the project's measured baseline on the RTX 4070 SUPER.
//! - [`Tier::Mid`]: mid-range cards (RTX 3060 / 3060 Ti / 3070 / 4060 / 5060 /
//!   2070–2080 / RX 6700 / 7700). Applies stability and pacing defaults tuned
//!   for narrower bandwidth and longer GPU frames without degrading visuals.
//! - [`Tier::Entry`]: entry-level or <= 8 GiB cards (RTX 2060 / 3050 / RX 6600 /
//!   7600). Adds conservative VRAM room margins on top of [`Tier::Mid`].
//!
//! `VICTORY_GPU_TIER=auto|high|mid|entry|off` overrides detection (`off` and
//! `high` both force [`Tier::High`], leaving every default unchanged). Explicit
//! per-switch environment variables (`VICTORY_NATIVE_R2_GAP_MB`,
//! `VICTORY_FIRST_SEND_LEAN`, etc.) always win over tier defaults.

use std::sync::OnceLock;

/// Performance/headroom tier of the host graphics adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    High,
    Mid,
    Entry,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::High => "high",
            Tier::Mid => "mid",
            Tier::Entry => "entry",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Detected {
    pub name: String,
    pub vram_bytes: u64,
    pub vendor_id: u32,
    pub device_id: u32,
    pub tier: Tier,
}

static DETECTED: OnceLock<Detected> = OnceLock::new();

const GIB: u64 = 1024 * 1024 * 1024;

/// Classifies a graphics adapter from its DXGI name and dedicated VRAM size.
pub fn classify(name: &str, vram_bytes: u64) -> Tier {
    let lower = name.to_ascii_lowercase();

    // High-tier NVIDIA (including the project's RTX 4070 SUPER reference card) and AMD.
    const HIGH_PATTERNS: &[&str] = &[
        "rtx 4070",
        "rtx 4080",
        "rtx 4090",
        "rtx 5070",
        "rtx 5080",
        "rtx 5090",
        "rtx 3080",
        "rtx 3090",
        "rtx 3070 ti",
        "rtx 2080 ti",
        "rtx titan",
        "titan rtx",
        "rtx a5000",
        "rtx a6000",
        "rtx 5000",
        "rtx 6000",
        "rx 7800",
        "rx 7900",
        "rx 9070",
        "rx 6800",
        "rx 6900",
        "rx 6950",
    ];
    if HIGH_PATTERNS.iter().any(|p| lower.contains(p)) {
        return Tier::High;
    }

    // Mid-range NVIDIA and AMD cards (e.g. RTX 3060 12 GB, RTX 4060, RTX 3070).
    const MID_PATTERNS: &[&str] = &[
        "rtx 3060",
        "rtx 3070",
        "rtx 4060",
        "rtx 5060",
        "rtx 2070",
        "rtx 2080",
        "rtx a4000",
        "rtx 4000",
        "rx 6700",
        "rx 6750",
        "rx 7700",
        "rx 9060",
    ];
    if MID_PATTERNS.iter().any(|p| lower.contains(p)) {
        return Tier::Mid;
    }

    // Entry-level cards.
    const ENTRY_PATTERNS: &[&str] = &[
        "rtx 2060",
        "rtx 3050",
        "rtx a2000",
        "gtx 16",
        "gtx 10",
        "rx 6600",
        "rx 6650",
        "rx 7600",
        "rx 6500",
        "rx 6400",
    ];
    if ENTRY_PATTERNS.iter().any(|p| lower.contains(p)) {
        return Tier::Entry;
    }

    // Unknown adapter: fall back conservatively by dedicated VRAM.
    if vram_bytes >= 15 * GIB {
        Tier::High
    } else if vram_bytes >= 10 * GIB {
        Tier::Mid
    } else {
        Tier::Entry
    }
}

/// Parses `VICTORY_GPU_TIER`. `None` means automatic detection.
pub fn parse_override(raw: &str) -> Option<Tier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "high" => Some(Tier::High),
        "mid" | "medium" => Some(Tier::Mid),
        "entry" | "low" => Some(Tier::Entry),
        _ => None,
    }
}

fn env_override() -> Option<Tier> {
    static OVERRIDE: OnceLock<Option<Tier>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let raw = std::env::var("VICTORY_GPU_TIER").ok()?;
        parse_override(&raw)
    })
}

/// Records the chosen host DXGI adapter once when `Host` initializes.
#[cfg(windows)]
pub(crate) fn note_adapter(adapter: Option<&windows::Win32::Graphics::Dxgi::IDXGIAdapter3>) {
    let Some(adapter) = adapter else {
        return;
    };
    let _ = DETECTED.get_or_init(|| {
        // SAFETY: plain DXGI descriptor query on a live adapter.
        let desc = unsafe { adapter.GetDesc1() }.ok();
        let (name, vram_bytes, vendor_id, device_id) = match desc {
            Some(d) => {
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                let name = String::from_utf16_lossy(&d.Description[..end]);
                (name, d.DedicatedVideoMemory as u64, d.VendorId, d.DeviceId)
            }
            None => (String::from("unknown"), 0, 0, 0),
        };
        let detected_tier = classify(&name, vram_bytes);
        let active_tier = env_override().unwrap_or(detected_tier);
        tracing::info!(
            adapter = %name,
            vram_mb = vram_bytes / (1024 * 1024),
            vendor = format_args!("{vendor_id:#06x}"),
            device = format_args!("{device_id:#06x}"),
            detected = detected_tier.name(),
            tier = active_tier.name(),
            "host GPU profile selected (VICTORY_GPU_TIER)"
        );
        Detected {
            name,
            vram_bytes,
            vendor_id,
            device_id,
            tier: active_tier,
        }
    });
}

/// Early DXGI lookup when a subsystem asks for the GPU tier before `Host` is created.
#[cfg(windows)]
fn detect_early() -> &'static Detected {
    DETECTED.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            IDXGIAdapter1, IDXGIFactory6,
        };
        let adapter: Option<IDXGIAdapter1> = crate::host::chosen_adapter().or_else(|| {
            // SAFETY: plain DXGI adapter enumeration.
            unsafe {
                let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
                factory
                    .EnumAdapterByGpuPreference::<IDXGIAdapter1>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                    .ok()
            }
        });
        let (name, vram_bytes, vendor_id, device_id) = adapter
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .map_or_else(
                || (String::from("unknown"), 0, 0, 0),
                |d| {
                    let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                    (
                        String::from_utf16_lossy(&d.Description[..end]),
                        d.DedicatedVideoMemory as u64,
                        d.VendorId,
                        d.DeviceId,
                    )
                },
            );
        let detected_tier = classify(&name, vram_bytes);
        let active_tier = env_override().unwrap_or(detected_tier);
        tracing::info!(
            adapter = %name,
            vram_mb = vram_bytes / (1024 * 1024),
            vendor = format_args!("{vendor_id:#06x}"),
            device = format_args!("{device_id:#06x}"),
            detected = detected_tier.name(),
            tier = active_tier.name(),
            "host GPU profile selected early (VICTORY_GPU_TIER)"
        );
        Detected {
            name,
            vram_bytes,
            vendor_id,
            device_id,
            tier: active_tier,
        }
    })
}

#[cfg(not(windows))]
fn detect_early() -> &'static Detected {
    DETECTED.get_or_init(|| Detected {
        name: String::from("non-windows"),
        vram_bytes: 0,
        vendor_id: 0,
        device_id: 0,
        tier: env_override().unwrap_or(Tier::High),
    })
}

/// Active GPU tier (override if set, otherwise detected host GPU).
pub fn tier() -> Tier {
    if let Some(forced) = env_override() {
        return forced;
    }
    detect_early().tier
}

/// Live A/B gate (`VICTORY_GPU_ADAPT`, on by default) for tier-adaptive
/// runtime switches in `--features ab` builds.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn adapt_live() -> bool {
    crate::toggled!("VICTORY_GPU_ADAPT")
}

/// Default `VICTORY_NATIVE_R2_GAP_MB` for `tier` and console profile.
///
/// - [`Tier::High`]: keeps the exact baseline (`8 MiB` Series S, `16 MiB` Series X).
/// - [`Tier::Mid`] / [`Tier::Entry`]: uses `12 MiB` on Series S so dense scenes
///   (~4 MiB/frame with 3 frames in flight on slower GPUs) do not exhaust the
///   ring into 16 ms slab timeouts, while keeping 15 MiB free for constants.
pub(crate) fn r2_gap_default_mb(tier: Tier, series_x: bool) -> usize {
    if series_x {
        return 16;
    }
    match tier {
        Tier::High => 8,
        Tier::Mid | Tier::Entry => 12,
    }
}

/// Effective default for `VICTORY_NATIVE_R2_GAP_MB` on the current GPU.
pub(crate) fn r2_gap_mb(series_x: bool) -> usize {
    r2_gap_default_mb(tier(), series_x)
}

/// Default RAM threshold (in GiB) when `VICTORY_FIRST_SEND_LEAN=1`.
///
/// - [`Tier::High`]: keeps the exact baseline (`24 GiB`).
/// - [`Tier::Mid`] / [`Tier::Entry`]: lowers the threshold to `12 GiB` so 32 GB
///   machines with Windows resident keep the 1024 MiB background pre-allocation
///   instead of falling back to 256 MiB and stalling 1.5 s on world entry.
pub(crate) fn first_send_lean_default_gb(tier: Tier) -> u64 {
    match tier {
        Tier::High => 24,
        Tier::Mid | Tier::Entry => 12,
    }
}

/// Effective default RAM threshold (in GiB) for `VICTORY_FIRST_SEND_LEAN=1`.
#[cfg(windows)]
pub(crate) fn first_send_lean_gb() -> u64 {
    first_send_lean_default_gb(tier())
}

/// Recommended texture budget percentage by tier (for diagnostics/future callers).
#[allow(dead_code)]
pub(crate) fn texture_room_default_percent(tier: Tier) -> u32 {
    match tier {
        Tier::High | Tier::Mid => 80,
        Tier::Entry => 75,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_and_high_end_cards_stay_high_tier() {
        for (name, gib) in [
            ("NVIDIA GeForce RTX 4070 SUPER", 12),
            ("NVIDIA GeForce RTX 4070", 12),
            ("NVIDIA GeForce RTX 4070 Ti SUPER", 16),
            ("NVIDIA GeForce RTX 4080", 16),
            ("NVIDIA GeForce RTX 4090", 24),
            ("NVIDIA GeForce RTX 5070", 12),
            ("NVIDIA GeForce RTX 5090", 32),
            ("NVIDIA GeForce RTX 3080", 10),
            ("NVIDIA GeForce RTX 3090", 24),
            ("AMD Radeon RX 7900 XTX", 24),
        ] {
            let t = classify(name, gib * GIB);
            assert_eq!(t, Tier::High, "{name}");
            assert_eq!(r2_gap_default_mb(t, false), 8, "High Series S keeps 8 MiB");
            assert_eq!(r2_gap_default_mb(t, true), 16, "High Series X keeps 16 MiB");
            assert_eq!(first_send_lean_default_gb(t), 24, "High keeps 24 GiB");
            assert_eq!(texture_room_default_percent(t), 80);
        }
    }

    #[test]
    fn rtx_3060_and_mid_range_cards_select_mid_tier() {
        for (name, gib) in [
            ("NVIDIA GeForce RTX 3060", 12),
            ("NVIDIA GeForce RTX 3060 Ti", 8),
            ("NVIDIA GeForce RTX 3070", 8),
            ("NVIDIA GeForce RTX 4060", 8),
            ("NVIDIA GeForce RTX 4060 Ti", 16),
            ("NVIDIA GeForce RTX 2070 SUPER", 8),
            ("AMD Radeon RX 6700 XT", 12),
        ] {
            let t = classify(name, gib * GIB);
            assert_eq!(t, Tier::Mid, "{name}");
            assert_eq!(r2_gap_default_mb(t, false), 12);
            assert_eq!(r2_gap_default_mb(t, true), 16);
            assert_eq!(first_send_lean_default_gb(t), 12);
            assert_eq!(texture_room_default_percent(t), 80);
        }
    }

    #[test]
    fn entry_cards_and_unknown_vram_fallbacks() {
        assert_eq!(classify("NVIDIA GeForce RTX 2060", 6 * GIB), Tier::Entry);
        assert_eq!(classify("NVIDIA GeForce RTX 3050", 8 * GIB), Tier::Entry);
        assert_eq!(classify("AMD Radeon RX 7600", 8 * GIB), Tier::Entry);
        assert_eq!(texture_room_default_percent(Tier::Entry), 75);

        assert_eq!(classify("Unknown Discrete GPU", 16 * GIB), Tier::High);
        assert_eq!(classify("Unknown Discrete GPU", 12 * GIB), Tier::Mid);
        assert_eq!(classify("Unknown Discrete GPU", 8 * GIB), Tier::Entry);
    }

    #[test]
    fn override_parsing_handles_all_modes() {
        assert_eq!(parse_override("auto"), None);
        assert_eq!(parse_override(""), None);
        assert_eq!(parse_override("off"), Some(Tier::High));
        assert_eq!(parse_override("high"), Some(Tier::High));
        assert_eq!(parse_override("mid"), Some(Tier::Mid));
        assert_eq!(parse_override("MEDIUM"), Some(Tier::Mid));
        assert_eq!(parse_override("entry"), Some(Tier::Entry));
        assert_eq!(parse_override("low"), Some(Tier::Entry));
        assert_eq!(parse_override("garbage"), None);
    }
}
