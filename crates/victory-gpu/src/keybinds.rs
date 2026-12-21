//! The keys of the keyboard's stand-in gamepad (`victory_hle`'s gameinput
//! module), one per pad control. The F1 menu and the launcher's Controles tab
//! show and change the same list.
//!
//! Where a control's key comes from, first match: `VICTORY_KEY_<CONTROL>` in the
//! environment (a developer's override), the controls file, the default below.
//! The controls file is `VICTORY_CONTROLS_FILE`, else `controls.txt` in
//! `%LOCALAPPDATA%\victory`: one `VICTORY_KEY_<CONTROL>=0x57` line for each key
//! that is not its default (a virtual key as `0x57`, or a single letter or
//! digit). The launcher writes it before a start; the F1 menu writes it at every
//! change, so a change there shows at the next poll and stays for the next start.
//! The values are read once, at the first use, into atomics. The input thread
//! reads the atomics at every poll (24 loads every 8 ms), and so do the prompts'
//! key caps.
//!
//! Only keys the input module reports can be used: 0x08 to 0xFE, no mouse
//! buttons (below 0x08) and no shift, ctrl or alt without a side (0x10 to
//! 0x12; the left and right ones, 0xA0 to 0xA5, are reported). F1, F3 and F12
//! open the settings menu, the stats panel and take a photo, so they are kept for those.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// A control of the stand-in pad: its variable, its name in the menu and
/// its key when the variable is not set.
pub struct Bind {
    pub var: &'static str,
    pub label: &'static str,
    pub default: u8,
}

/// The controls' places in [`BINDS`], for the input module's tables.
pub mod control {
    pub const MENU: usize = 0;
    pub const VIEW: usize = 1;
    pub const A: usize = 2;
    pub const B: usize = 3;
    pub const X: usize = 4;
    pub const Y: usize = 5;
    pub const UP: usize = 6;
    pub const DOWN: usize = 7;
    pub const LEFT: usize = 8;
    pub const RIGHT: usize = 9;
    pub const LEFT_SHOULDER: usize = 10;
    pub const RIGHT_SHOULDER: usize = 11;
    pub const LEFT_STICK: usize = 12;
    pub const RIGHT_STICK: usize = 13;
    pub const LEFT_TRIGGER: usize = 14;
    pub const RIGHT_TRIGGER: usize = 15;
    pub const LEFT_STICK_UP: usize = 16;
    pub const LEFT_STICK_DOWN: usize = 17;
    pub const LEFT_STICK_LEFT: usize = 18;
    pub const LEFT_STICK_RIGHT: usize = 19;
    pub const RIGHT_STICK_UP: usize = 20;
    pub const RIGHT_STICK_DOWN: usize = 21;
    pub const RIGHT_STICK_LEFT: usize = 22;
    pub const RIGHT_STICK_RIGHT: usize = 23;
}

/// How many controls there are.
pub const COUNT: usize = 24;

/// Every control, in the order of [`control`]. The labels fit the menu's
/// name column (27 characters).
#[rustfmt::skip]
pub const BINDS: [Bind; COUNT] = [
    Bind { var: "VICTORY_KEY_MENU", label: "KEY: MENU (START)", default: 0x1B },          // Esc
    Bind { var: "VICTORY_KEY_VIEW", label: "KEY: VIEW (BACK)", default: 0x09 },           // Tab
    Bind { var: "VICTORY_KEY_A", label: "KEY: A", default: 0x0D },                        // Enter
    Bind { var: "VICTORY_KEY_B", label: "KEY: B", default: 0x08 },                        // Backspace
    Bind { var: "VICTORY_KEY_X", label: "KEY: X", default: 0x20 },          // Space
    Bind { var: "VICTORY_KEY_Y", label: "KEY: Y", default: b'F' },
    Bind { var: "VICTORY_KEY_DPAD_UP", label: "KEY: D-PAD UP", default: 0x26 },           // arrows
    Bind { var: "VICTORY_KEY_DPAD_DOWN", label: "KEY: D-PAD DOWN", default: 0x28 },
    Bind { var: "VICTORY_KEY_DPAD_LEFT", label: "KEY: D-PAD LEFT", default: 0x25 },
    Bind { var: "VICTORY_KEY_DPAD_RIGHT", label: "KEY: D-PAD RIGHT", default: 0x27 },
    Bind { var: "VICTORY_KEY_LB", label: "KEY: LEFT BUMPER", default: b'Q' },
    Bind { var: "VICTORY_KEY_RB", label: "KEY: RIGHT BUMPER", default: b'E' },
    Bind { var: "VICTORY_KEY_LS", label: "KEY: LEFT STICK PRESS", default: 0xA2 },                  // left Ctrl
    Bind { var: "VICTORY_KEY_RS", label: "KEY: RIGHT STICK PRESS", default: b'V' },
    Bind { var: "VICTORY_KEY_LT", label: "KEY: LEFT TRIGGER", default: b'Z' },
    Bind { var: "VICTORY_KEY_RT", label: "KEY: RIGHT TRIGGER", default: b'C' },
    Bind { var: "VICTORY_KEY_LS_UP", label: "KEY: LEFT STICK UP", default: b'W' },
    Bind { var: "VICTORY_KEY_LS_DOWN", label: "KEY: LEFT STICK DOWN", default: b'S' },
    Bind { var: "VICTORY_KEY_LS_LEFT", label: "KEY: LEFT STICK LEFT", default: b'A' },
    Bind { var: "VICTORY_KEY_LS_RIGHT", label: "KEY: LEFT STICK RIGHT", default: b'D' },
    Bind { var: "VICTORY_KEY_RS_UP", label: "KEY: RIGHT STICK UP", default: b'I' },
    Bind { var: "VICTORY_KEY_RS_DOWN", label: "KEY: RIGHT STICK DOWN", default: b'K' },
    Bind { var: "VICTORY_KEY_RS_LEFT", label: "KEY: RIGHT STICK LEFT", default: b'J' },
    Bind { var: "VICTORY_KEY_RS_RIGHT", label: "KEY: RIGHT STICK RIGHT", default: b'L' },
];

/// The controls file (see the module's text): `VICTORY_CONTROLS_FILE`, else
/// `controls.txt` in `%LOCALAPPDATA%\victory`, where the launcher keeps its own files.
pub fn file_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("VICTORY_CONTROLS_FILE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("victory").join("controls.txt"))
}

/// The player's other controls choices the controls file keeps beside the keys, and the
/// values each takes (the first is what the launcher starts with). The input module and
/// the prompts read them through [`setting`]; the F1 menu and the launcher write them.
pub const SETTINGS: [(&str, &[&str]); 4] = [
    ("VICTORY_PROMPTS", &["auto", "xbox", "ps", "keys"]),
    ("VICTORY_MOUSE", &["1", "0"]),
    ("VICTORY_MOUSE_SENS", &["3", "1", "2", "4", "5"]),
    ("VICTORY_MOUSE_INVERT_Y", &["", "1"]),
];

/// What a controls file's text holds: the keys by place in [`BINDS`] (a key that cannot be
/// used is left out) and the values of [`SETTINGS`] (a value that is not one of theirs, or a
/// number above 0 for the sensitivity, is left out). A line that is none of these is skipped.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Saved {
    pub keys: [Option<u8>; COUNT],
    pub settings: [Option<String>; SETTINGS.len()],
}

/// Reads a controls file's text.
pub fn read_file_text(text: &str) -> Saved {
    let mut out = Saved::default();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let Some((var, value)) = line.split_once('=') else { continue };
        let (var, value) = (var.trim(), value.trim());
        if let Some(i) = BINDS.iter().position(|b| b.var == var) {
            out.keys[i] = parse(value);
        } else if let Some(i) = SETTINGS.iter().position(|s| s.0 == var) {
            let fine = if var == "VICTORY_MOUSE_SENS" { value.parse::<f32>().is_ok_and(|s| s.is_finite() && s > 0.0) } else { SETTINGS[i].1.contains(&value) };
            out.settings[i] = fine.then(|| value.to_owned());
        }
    }
    out
}

/// The player's controls file may have been saved by a Unicode Windows text
/// editor as UTF-16. Recover ASCII variable/value pairs without discarding
/// every binding when an unrelated comment contains non-UTF-8 codepage bytes.
fn decode_file(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], order: fn([u8; 2]) -> u16| {
        char::decode_utf16(rest.as_chunks::<2>().0.iter().map(|pair| order(*pair)))
            .map(|ch| ch.unwrap_or('\u{fffd}'))
            .collect()
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The text of a controls file: a line for each key that is not its default and for each
/// setting that is set.
pub fn file_text(keys: impl Fn(usize) -> u8, settings: impl Fn(usize) -> Option<String>) -> String {
    let mut text = String::from("# Controls: written by the launcher's Controles tab and the F1 menu. A control not listed has its default.\r\n");
    for (i, bind) in BINDS.iter().enumerate() {
        if keys(i) != bind.default {
            text.push_str(&format!("{}={}\r\n", bind.var, value(keys(i))));
        }
    }
    for (i, (var, _)) in SETTINGS.iter().enumerate() {
        if let Some(v) = settings(i) {
            text.push_str(&format!("{var}={v}\r\n"));
        }
    }
    text
}

/// The file's content as read at the first use.
fn saved() -> &'static Saved {
    static SAVED: OnceLock<Saved> = OnceLock::new();
    SAVED.get_or_init(|| file_path().and_then(|p| std::fs::read(p).ok()).map(|bytes| read_file_text(&decode_file(&bytes))).unwrap_or_default())
}

/// The values of [`SETTINGS`] the player chose (file, then the F1 menu); `None`: not chosen.
fn chosen() -> &'static Mutex<[Option<String>; SETTINGS.len()]> {
    static CHOSEN: OnceLock<Mutex<[Option<String>; SETTINGS.len()]>> = OnceLock::new();
    CHOSEN.get_or_init(|| Mutex::new(saved().settings.clone()))
}

/// Bumped at every [`set_setting`], so a reader that caches a setting knows to look again.
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// See [`GENERATION`].
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// The value of `var` (one of [`SETTINGS`]): the player's choice if there is one, else the
/// environment's (the launcher's own default, or a developer's override). The player's choice
/// wins because the launcher defines these variables at every start.
pub fn setting(var: &str) -> Option<String> {
    if let Some(i) = SETTINGS.iter().position(|s| s.0 == var)
        && let Some(v) = chosen().lock().unwrap_or_else(|e| e.into_inner())[i].clone()
    {
        return Some(v);
    }
    std::env::var(var).ok()
}

/// Makes `value` the player's choice for `var` from now on (`None`: no choice, the
/// environment's value stands again). [`save`] keeps it for the next start.
pub fn set_setting(var: &str, value: Option<&str>) {
    if let Some(i) = SETTINGS.iter().position(|s| s.0 == var) {
        chosen().lock().unwrap_or_else(|e| e.into_inner())[i] = value.map(str::to_owned);
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// The keys in use, by control; filled at the first use (environment, then file, then default).
fn keys() -> &'static [AtomicU8; COUNT] {
    static KEYS: OnceLock<[AtomicU8; COUNT]> = OnceLock::new();
    KEYS.get_or_init(|| {
        std::array::from_fn(|i| {
            let bind = &BINDS[i];
            // a value that is not a usable key is said once and the default kept
            let key = match std::env::var(bind.var) {
                Ok(v) if !v.trim().is_empty() => match parse(&v) {
                    Some(vk) => vk,
                    None => {
                        tracing::warn!(var = bind.var, value = %v, id = "E-GPU-KEYBINDS-KEY-CAN-DRIVE-STAND", "not a key that can drive the stand-in pad; the default is kept");
                        bind.default
                    }
                },
                _ => saved().keys[i].unwrap_or(bind.default),
            };
            AtomicU8::new(key)
        })
    })
}

/// The key of `control` (a place in [`BINDS`]); 0, which no key reports,
/// for a place out of range.
pub fn key(control: usize) -> u8 {
    keys().get(control).map_or(0, |k| k.load(Ordering::Relaxed))
}

/// Makes `vk` the key of `control` from now on. Nothing happens for a place out
/// of range or a key that cannot be used. [`save`] keeps it for the next start.
pub fn set(control: usize, vk: u8) {
    if !usable(vk) {
        return;
    }
    if let Some(k) = keys().get(control) {
        k.store(vk, Ordering::Relaxed);
    }
}

/// Puts every control's default key back ([`save`] keeps that).
pub fn reset_all() {
    for (i, bind) in BINDS.iter().enumerate() {
        set(i, bind.default);
    }
}

/// Writes the controls file for the keys and choices in use now. False when it cannot be written.
pub fn save() -> bool {
    let Some(path) = file_path() else { return false };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match std::fs::write(&path, file_text(key, |i| chosen().lock().unwrap_or_else(|e| e.into_inner())[i].clone())) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), id = "E-GPU-KEYBINDS-CONTROLS-FILE-NOT-SAVED", "controls file not saved");
            false
        }
    }
}

/// The other control that has `vk` as its key, if any: two controls on one key press both.
pub fn conflict(control: usize, vk: u8) -> Option<usize> {
    (0..COUNT).find(|&k| k != control && key(k) == vk)
}

/// A key's label on a prompt's key cap: short, and in the letters the cap's font has.
pub fn cap(vk: u8) -> String {
    let short = match vk {
        0x08 => "BKSP",
        0x14 => "CAPS",
        0x21 => "PGUP",
        0x22 => "PGDN",
        0x2C => "PRTSC",
        0x13 => "PAUSE",
        0x90 => "NUMLOCK",
        0x91 => "SCROLL",
        0x2D => "INS",
        0x2E => "DEL",
        0x5B | 0x5C => "WIN",
        0xA0 => "L SHIFT",
        0xA1 => "R SHIFT",
        0xA2 => "L CTRL",
        0xA3 => "R CTRL",
        0xA4 => "L ALT",
        0xA5 => "R ALT",
        0xBA => "SEMI",
        0xBB => "EQUALS",
        0xBC => "COMMA",
        0xBD => "MINUS",
        0xBE => "DOT",
        0xBF => "SLASH",
        0xC0 => "TILDE",
        0xDB => "L BRACKET",
        0xDC => "BACKSLASH",
        0xDD => "R BRACKET",
        0xDE => "QUOTE",
        0x6A => "NUM MUL",
        0x6B => "NUM PLUS",
        0x6D => "NUM MINUS",
        0x6E => "NUM DOT",
        0x6F => "NUM DIV",
        _ => "",
    };
    if short.is_empty() { name(vk) } else { short.to_owned() }
}

/// What the title's prompt for the pad control `name` (`A`, `LB`, `LS`, ...) shows
/// on the keyboard: its key, a stick's four keys (`WASD`) when each is one letter,
/// and with the mouse looking (`mouse`) the mouse for what it works. `None` for a
/// name that is no control.
pub fn prompt_cap(name: &str, mouse: bool) -> Option<String> {
    use control as c;
    let one = |i: usize| Some(cap(key(i)));
    let stick = |four: [usize; 4]| {
        let caps: Vec<String> = four.iter().map(|&i| cap(key(i))).collect();
        Some(if caps.iter().all(|s| s.chars().count() == 1) { caps.concat() } else { "STICK".to_owned() })
    };
    match name {
        "A" => one(c::A),
        "B" => one(c::B),
        "X" => one(c::X),
        "Y" => one(c::Y),
        "LB" => one(c::LEFT_SHOULDER),
        "RB" => one(c::RIGHT_SHOULDER),
        "LT" if mouse => Some("RMB".to_owned()),
        "RT" if mouse => Some("LMB".to_owned()),
        "LT" => one(c::LEFT_TRIGGER),
        "RT" => one(c::RIGHT_TRIGGER),
        "RS" if mouse => Some("MOUSE".to_owned()),
        "LS" => stick([c::LEFT_STICK_UP, c::LEFT_STICK_LEFT, c::LEFT_STICK_DOWN, c::LEFT_STICK_RIGHT]),
        "RS" => stick([c::RIGHT_STICK_UP, c::RIGHT_STICK_LEFT, c::RIGHT_STICK_DOWN, c::RIGHT_STICK_RIGHT]),
        _ => None,
    }
}

/// Whether the input module reports `vk` and nothing else of ours owns it.
pub fn usable(vk: u8) -> bool {
    vk >= 0x08 && !(0x10..=0x12).contains(&vk) && vk != 0x70 && vk != 0x72 && vk != 0x7B && vk != 0xFF
}

/// A variable's value as a key: `0x57` (hexadecimal), or one letter or digit.
pub fn parse(value: &str) -> Option<u8> {
    let v = value.trim();
    let vk = if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16).ok()?
    } else if let [c] = v.as_bytes()
        && c.is_ascii_alphanumeric()
    {
        c.to_ascii_uppercase()
    } else {
        return None;
    };
    usable(vk).then_some(vk)
}

/// The value the menu saves for `vk` (read back by [`parse`]).
pub fn value(vk: u8) -> String {
    format!("0x{vk:02X}")
}

/// A key's name as the menu shows it, in the characters its font has
/// (letters, digits and `. / - > < * : _ = ( ) +`).
pub fn name(vk: u8) -> String {
    let named = match vk {
        0x08 => "BACKSPACE",
        0x09 => "TAB",
        0x0C => "CLEAR",
        0x0D => "ENTER",
        0x13 => "PAUSE",
        0x14 => "CAPS LOCK",
        0x1B => "ESC",
        0x20 => "SPACE",
        0x21 => "PAGE UP",
        0x22 => "PAGE DOWN",
        0x23 => "END",
        0x24 => "HOME",
        0x25 => "LEFT",
        0x26 => "UP",
        0x27 => "RIGHT",
        0x28 => "DOWN",
        0x2C => "PRINT SCREEN",
        0x2D => "INSERT",
        0x2E => "DELETE",
        0x5B => "LEFT WINDOWS",
        0x5C => "RIGHT WINDOWS",
        0x5D => "APPS",
        0x6A => "NUM *",
        0x6B => "NUM +",
        0x6D => "NUM -",
        0x6E => "NUM .",
        0x6F => "NUM /",
        0x90 => "NUM LOCK",
        0x91 => "SCROLL LOCK",
        0xA0 => "LEFT SHIFT",
        0xA1 => "RIGHT SHIFT",
        0xA2 => "LEFT CTRL",
        0xA3 => "RIGHT CTRL",
        0xA4 => "LEFT ALT",
        0xA5 => "RIGHT ALT",
        0xBA => "SEMICOLON",
        0xBB => "=",
        0xBC => "COMMA",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "BACKQUOTE",
        0xDB => "LEFT BRACKET",
        0xDC => "BACKSLASH",
        0xDD => "RIGHT BRACKET",
        0xDE => "QUOTE",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_owned();
    }
    match vk {
        b'0'..=b'9' | b'A'..=b'Z' => (vk as char).to_string(),
        0x60..=0x69 => format!("NUM {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => format!("KEY {}", value(vk)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_file_encodings_keep_ascii_bindings() {
        let content = "VICTORY_KEY_A=P\nVICTORY_MOUSE=0\n";
        let expected = read_file_text(content);
        let utf16 = |little: bool| {
            let mut bytes = if little { vec![0xff, 0xfe] } else { vec![0xfe, 0xff] };
            for word in content.encode_utf16() {
                bytes.extend_from_slice(&if little { word.to_le_bytes() } else { word.to_be_bytes() });
            }
            bytes
        };
        for bytes in [utf16(true), utf16(false), [b"\xef\xbb\xbf".as_slice(), content.as_bytes()].concat()] {
            assert_eq!(read_file_text(&decode_file(&bytes)), expected);
        }
        let ansi_comment = b"# Coment\xe1rio\nVICTORY_KEY_A=P\nVICTORY_MOUSE=0\n";
        assert_eq!(read_file_text(&decode_file(ansi_comment)), expected);
        assert_eq!(read_file_text(&decode_file(content.as_bytes())), expected);
        assert_eq!(read_file_text(&decode_file(b"")), Saved::default());
    }

    #[test]
    fn values_read_back() {
        for vk in (0..=0xFF_u8).filter(|&vk| usable(vk)) {
            assert_eq!(parse(&value(vk)), Some(vk));
        }
        assert_eq!(parse("w"), Some(b'W'));
        assert_eq!(parse("7"), Some(b'7'));
        assert_eq!(parse(""), None);
        assert_eq!(parse("0x70"), None, "F1 is the menu's");
        assert_eq!(parse("0x01"), None, "mouse buttons are not reported");
        assert_eq!(parse("WW"), None);
    }

    #[test]
    fn defaults_are_usable_and_distinct() {
        for (i, a) in BINDS.iter().enumerate() {
            assert!(usable(a.default), "{}", a.var);
            for b in &BINDS[i + 1..] {
                assert_ne!(a.default, b.default, "{} and {}", a.var, b.var);
                assert_ne!(a.var, b.var);
            }
            assert!(a.label.len() <= 27, "{}", a.label);
        }
    }

    #[test]
    fn a_controls_file_reads_back_and_lists_only_what_changed() {
        let mut keys: Vec<u8> = BINDS.iter().map(|b| b.default).collect();
        assert_eq!(file_text(|i| keys[i], |_| None).lines().count(), 1, "defaults leave only the comment");
        keys[control::A] = b'P';
        keys[control::LEFT_STICK_UP] = 0x26;
        let text = file_text(|i| keys[i], |i| (i == 2).then(|| "4".to_owned()));
        let read = read_file_text(&text);
        assert_eq!(read.keys[control::A], Some(b'P'));
        assert_eq!(read.keys[control::LEFT_STICK_UP], Some(0x26));
        assert_eq!(read.keys.iter().flatten().count(), 2);
        assert_eq!(read.settings[2].as_deref(), Some("4"));
        assert_eq!(read.settings.iter().flatten().count(), 1);
        let bad = read_file_text("VICTORY_KEY_A=0x70\nVICTORY_KEY_B=nonsense\nVICTORY_PROMPTS=pink\nVICTORY_MOUSE_SENS=0\nnot a line");
        assert_eq!(bad, Saved::default());
    }

    #[test]
    fn caps_are_short_and_every_prompt_control_has_one() {
        for vk in (0..=0xFF_u8).filter(|&vk| usable(vk)) {
            assert!(cap(vk).len() <= 9, "{vk:#x}: {}", cap(vk));
        }
        for name in ["A", "B", "X", "Y", "LB", "RB", "LT", "RT", "LS", "RS"] {
            assert!(prompt_cap(name, false).is_some_and(|c| !c.is_empty()), "{name}");
        }
        assert_eq!(prompt_cap("LS", false).as_deref(), Some("WASD"));
        assert_eq!(prompt_cap("RS", true).as_deref(), Some("MOUSE"));
        assert_eq!(prompt_cap("DPAD", false), None);
    }

    #[test]
    fn names_are_short() {
        for vk in 0..=0xFF_u8 {
            assert!(!name(vk).is_empty() && name(vk).len() <= 14, "{vk:#x}: {}", name(vk));
        }
    }
}
