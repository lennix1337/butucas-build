//! The graphics card's generation and what DLSS frame generation it can be
//! offered, in one place for the layer, `victory`, the native launcher and
//! the F1 menu. The PowerShell twin is `scripts/gpu-arch.ps1`; both read the
//! ranges of `scripts/gpu-arch.txt`.

const TABLE: &str = include_str!("../../../scripts/gpu-arch.txt");

/// NVIDIA's generation of a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    Turing,
    Ampere,
    Ada,
    /// Blackwell, and whatever is newer: nothing is changed for it.
    Blackwell,
    /// Not NVIDIA's, or older than Turing.
    Other,
}

impl Arch {
    pub const fn name(self) -> &'static str {
        match self {
            Arch::Turing => "turing",
            Arch::Ampere => "ampere",
            Arch::Ada => "ada",
            Arch::Blackwell => "blackwell",
            Arch::Other => "other",
        }
    }

    /// Whether DLSS frame generation there takes the external MFG Unlocker
    /// (NVIDIA has none for these cards).
    pub const fn needs_unlocker(self) -> bool {
        matches!(self, Arch::Turing | Arch::Ampere)
    }
}

/// The generation of the card with this PCI vendor and device id.
pub fn arch_of(vendor: u32, device: u32) -> Arch {
    if vendor != 0x10de {
        return Arch::Other;
    }
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    TABLE
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let arch = match f.next()? {
                "turing" => Arch::Turing,
                "ampere" => Arch::Ampere,
                "ada" => Arch::Ada,
                "blackwell" => Arch::Blackwell,
                _ => return None,
            };
            Some((arch, hex(f.next()?)?, hex(f.next()?)?))
        })
        .find(|&(_, first, last)| (first..=last).contains(&device))
        .map_or(Arch::Other, |r| r.0)
}

/// The PCI vendor and device ids of a PnP id (`PCI\VEN_10DE&DEV_2783&...`).
pub fn ids_of_pnp(pnp: &str) -> Option<(u32, u32)> {
    let after = |tag: &str| {
        let at = pnp.find(tag)? + tag.len();
        u32::from_str_radix(pnp.get(at..at + 4)?, 16).ok()
    };
    Some((after("VEN_")?, after("DEV_")?))
}

/// `VICTORY_MFG_UNLOCK`: `0` neither the built-in unlock nor the external
/// unlocker; `1` as `auto`, and the external unlocker is loaded even while
/// frame generation is off at the start; anything else is `auto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unlock {
    Auto,
    Off,
    On,
}

impl Unlock {
    pub fn parse(value: Option<&str>) -> Unlock {
        match value.map(str::trim) {
            Some("0") => Unlock::Off,
            Some("1") => Unlock::On,
            _ => Unlock::Auto,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Unlock::Auto => "auto",
            Unlock::Off => "0",
            Unlock::On => "1",
        }
    }
}

/// What the layer wrote after a run (`%LOCALAPPDATA%\victory\mfg.txt`): the
/// factor the card really reported, for this card and setting. 0: nothing
/// that applies.
pub fn reported_most(text: &str, device: u32, unlock: Unlock) -> u32 {
    let said = |key: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.trim())
    };
    let same = said("device").and_then(|d| u32::from_str_radix(d, 16).ok()) == Some(device)
        && said("mode") == Some(unlock.name());
    said("most").filter(|_| same).and_then(|m| m.parse().ok()).unwrap_or(0)
}

/// The highest DLSS frame generation factor to offer (0: none).
/// `unlocker`: the external unlocker is on this PC. `reported`:
/// [`reported_most`], which only ever lowers the offer.
pub fn most_offered(arch: Arch, unlock: Unlock, unlocker: bool, reported: u32) -> u32 {
    let off = unlock == Unlock::Off;
    let most = match arch {
        Arch::Blackwell => 6,
        Arch::Ada if off => 2,
        Arch::Ada => 6,
        Arch::Turing | Arch::Ampere if !off && unlocker => 6,
        _ => 0,
    };
    if most >= 2 && reported >= 2 { most.min(reported) } else { most }
}

/// The factor to use for a saved choice. One above 2x on a card NVIDIA does
/// not offer it on counts only if it was chosen since the unlock exists
/// (`chosen`: [`was_chosen`]); else 2x.
pub const fn kept_factor(arch: Arch, factor: u32, chosen: bool) -> u32 {
    if factor > 2 && unofficial(arch, factor) && !chosen { 2 } else { factor }
}

/// Whether `factor` is one the player chose since the unlock exists: `text` is
/// the file `mfg-chosen` of the data folder, one factor a line.
pub fn was_chosen(text: &str, factor: u32) -> bool {
    text.lines().any(|l| l.trim().parse() == Ok(factor))
}

/// The DLSS factor the F1 menu's file holds, if it holds one.
pub fn menu_factor(text: &str) -> Option<u32> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|l| l.split_once('='))
        .rfind(|(k, _)| k.trim() == "VICTORY_MENU_FRAMEGEN")
        .and_then(|(_, v)| v.trim().parse().ok())
}

/// The F1 menu's file with a factor above 2 brought to 2. Every other line, an
/// off (`0`) or an XeSS choice too, stays as it was.
pub fn lower_menu_factor(text: &str) -> String {
    text.lines()
        .map(|l| {
            let above = menu_factor(l).is_some_and(|f| f > 2);
            format!("{}\r\n", if above { "VICTORY_MENU_FRAMEGEN=2" } else { l })
        })
        .collect()
}

/// Why the card of the report is held at 2x (or, with the external unlocker
/// refused, at none): the report's `unlock` line. `None`: not held, or the
/// report is of another card or setting.
pub fn held_reason(text: &str, device: u32, unlock: Unlock) -> Option<&str> {
    let said = |key: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.trim())
    };
    let same = said("device").and_then(|d| u32::from_str_radix(d, 16).ok()) == Some(device)
        && said("mode") == Some(unlock.name());
    let why = said("unlock").filter(|_| same)?;
    match said("most")? {
        "2" => Some(why),
        "0" if why.starts_with("external MFG Unlocker not loaded") => Some(why),
        _ => None,
    }
}

/// Whether this factor on this card is one NVIDIA does not offer.
pub const fn unofficial(arch: Arch, factor: u32) -> bool {
    match arch {
        Arch::Ada => factor >= 3,
        Arch::Turing | Arch::Ampere => factor >= 2,
        Arch::Blackwell | Arch::Other => false,
    }
}
