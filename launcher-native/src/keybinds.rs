//! Pure-Rust keyboard binding model, validation, conflict detection, and
//! `controls.txt` persistence for the native launcher.
//!
//! Kept independent from `crates/victory-gpu` so launcher builds never
//! invalidate the engine's Cargo workspace or shader cache.

use crate::config;
use std::{fs, io, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const COUNT: usize = 24;

pub const GROUPS: [&str; 5] = [
    "Andar (analógico esquerdo)",
    "Câmera (analógico direito)",
    "Botões",
    "Direcional (setas)",
    "Menus",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyBind {
    pub var: &'static str,
    pub default: u8,
    pub group: usize,
    pub label: &'static str,
}

/// All 24 `VICTORY_KEY_*` bindings from `crates/victory-gpu/src/keybinds.rs`,
/// organized into the five groups from `scripts/panel.ps1`.
pub const BINDS: [KeyBind; COUNT] = [
    // Group 0: Andar (analógico esquerdo)
    KeyBind { var: "VICTORY_KEY_LS_UP", default: 0x57, group: 0, label: "Cima" },
    KeyBind { var: "VICTORY_KEY_LS_DOWN", default: 0x53, group: 0, label: "Baixo" },
    KeyBind { var: "VICTORY_KEY_LS_LEFT", default: 0x41, group: 0, label: "Esquerda" },
    KeyBind { var: "VICTORY_KEY_LS_RIGHT", default: 0x44, group: 0, label: "Direita" },
    // Group 1: Câmera (analógico direito)
    KeyBind { var: "VICTORY_KEY_RS_UP", default: 0x49, group: 1, label: "Cima" },
    KeyBind { var: "VICTORY_KEY_RS_DOWN", default: 0x4B, group: 1, label: "Baixo" },
    KeyBind { var: "VICTORY_KEY_RS_LEFT", default: 0x4A, group: 1, label: "Esquerda" },
    KeyBind { var: "VICTORY_KEY_RS_RIGHT", default: 0x4C, group: 1, label: "Direita" },
    // Group 2: Botões
    KeyBind { var: "VICTORY_KEY_A", default: 0x0D, group: 2, label: "A (confirmar)" },
    KeyBind { var: "VICTORY_KEY_B", default: 0x08, group: 2, label: "B (voltar)" },
    KeyBind { var: "VICTORY_KEY_X", default: 0x20, group: 2, label: "X" },
    KeyBind { var: "VICTORY_KEY_Y", default: 0x46, group: 2, label: "Y" },
    KeyBind { var: "VICTORY_KEY_LB", default: 0x51, group: 2, label: "LB (ombro esq.)" },
    KeyBind { var: "VICTORY_KEY_RB", default: 0x45, group: 2, label: "RB (ombro dir.)" },
    KeyBind { var: "VICTORY_KEY_LT", default: 0x5A, group: 2, label: "LT (gatilho esq.)" },
    KeyBind { var: "VICTORY_KEY_RT", default: 0x43, group: 2, label: "RT (gatilho dir.)" },
    KeyBind { var: "VICTORY_KEY_LS", default: 0xA2, group: 2, label: "L3 (clique esq.)" },
    KeyBind { var: "VICTORY_KEY_RS", default: 0x56, group: 2, label: "R3 (clique dir.)" },
    // Group 3: Direcional (setas)
    KeyBind { var: "VICTORY_KEY_DPAD_UP", default: 0x26, group: 3, label: "Cima" },
    KeyBind { var: "VICTORY_KEY_DPAD_DOWN", default: 0x28, group: 3, label: "Baixo" },
    KeyBind { var: "VICTORY_KEY_DPAD_LEFT", default: 0x25, group: 3, label: "Esquerda" },
    KeyBind { var: "VICTORY_KEY_DPAD_RIGHT", default: 0x27, group: 3, label: "Direita" },
    // Group 4: Menus
    KeyBind { var: "VICTORY_KEY_MENU", default: 0x1B, group: 4, label: "Menu / pausa (Start)" },
    KeyBind { var: "VICTORY_KEY_VIEW", default: 0x09, group: 4, label: "Ver / mapa (Back)" },
];

pub fn defaults() -> [u8; COUNT] {
    std::array::from_fn(|i| BINDS[i].default)
}

/// Exact key usability rules from `crates/victory-gpu/src/keybinds.rs:L349-L351`:
/// reject mouse buttons (`< 0x08`), side-less modifiers (`0x10..=0x12`),
/// `F1` (`0x70`), `F3` (`0x72`), `F12` (`0x7B`), and `0xFF`.
pub fn usable(vk: u8) -> bool {
    vk >= 0x08
        && !(0x10..=0x12).contains(&vk)
        && vk != 0x70
        && vk != 0x72
        && vk != 0x7B
        && vk != 0xFF
}

/// Human-readable inline explanation when a pressed key cannot be bound.
pub fn rejection_reason(vk: u8) -> Option<&'static str> {
    if vk < 0x08 {
        Some("Botões do mouse não podem ser vinculados como tecla.")
    } else if (0x10..=0x12).contains(&vk) {
        Some("Modificador sem lado (Shift/Ctrl/Alt) não é suportado.")
    } else if vk == 0x70 {
        Some("F1 é reservado para o menu de configurações do jogo.")
    } else if vk == 0x72 {
        Some("F3 é reservado para o painel de estatísticas do jogo.")
    } else if vk == 0x7B {
        Some("F12 é reservado para captura de tela.")
    } else if vk == 0xFF {
        Some("Esta tecla não é suportada pelo jogo.")
    } else {
        None
    }
}

/// Resolves Win32 `WM_KEYDOWN`/`WM_SYSKEYDOWN` virtual-key codes into
/// side-specific Shift (`0xA0`/`0xA1`), Ctrl (`0xA2`/`0xA3`), and Alt (`0xA4`/`0xA5`).
pub fn resolve_modifier_vk(vk: u32, scancode: u32, extended: bool, mapped_shift: u32) -> u8 {
    match vk {
        0x10 => {
            if mapped_shift == 0xA0 || mapped_shift == 0xA1 {
                mapped_shift as u8
            } else if scancode == 0x36 {
                0xA1
            } else {
                0xA0
            }
        }
        0x11 => {
            if extended {
                0xA3
            } else {
                0xA2
            }
        }
        0x12 => {
            if extended {
                0xA5
            } else {
                0xA4
            }
        }
        v if v <= 0xFF => v as u8,
        _ => 0xFF,
    }
}

/// Parses a `controls.txt` value (`0x57` hex or single ASCII letter/digit).
pub fn parse_vk(value: &str) -> Option<u8> {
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

/// Formats a virtual-key code as uppercase `0xXX` for `controls.txt`.
pub fn format_vk(vk: u8) -> String {
    format!("0x{vk:02X}")
}

/// Human-readable key name for binding buttons (matches `scripts/panel.ps1:L340-L351`).
pub fn key_name(vk: u8) -> String {
    let named = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x1B => "Esc",
        0x20 => "Espaço",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "← Esquerda",
        0x26 => "↑ Cima",
        0x27 => "→ Direita",
        0x28 => "↓ Baixo",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x5B => "Windows esq.",
        0x5C => "Windows dir.",
        0x5D => "Menu de contexto",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xA0 => "Shift esq.",
        0xA1 => "Shift dir.",
        0xA2 => "Ctrl esq.",
        0xA3 => "Ctrl dir.",
        0xA4 => "Alt esq.",
        0xA5 => "Alt dir.",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_owned();
    }
    match vk {
        b'0'..=b'9' | b'A'..=b'Z' => (vk as char).to_string(),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => format_vk(vk),
    }
}

/// Short display name for a control when referenced in a conflict warning.
pub fn action_name(index: usize) -> String {
    let b = &BINDS[index];
    match b.group {
        0 => format!("Andar: {}", b.label),
        1 => format!("Câmera: {}", b.label),
        3 => format!("Setas: {}", b.label),
        _ => b.label.to_owned(),
    }
}

/// Indices of all other controls currently sharing the same virtual-key code.
pub fn conflicts(keys: &[u8; COUNT], index: usize) -> Vec<usize> {
    let vk = keys[index];
    (0..COUNT)
        .filter(|&other| other != index && keys[other] == vk)
        .collect()
}

/// Returns `(note_text, is_conflict)` for a control row.
pub fn row_note(keys: &[u8; COUNT], index: usize) -> (String, bool) {
    let same = conflicts(keys, index);
    if !same.is_empty() {
        let mut msg = format!("Conflito: {}", action_name(same[0]));
        if same.len() > 1 {
            msg.push_str(&format!(" (+{})", same.len() - 1));
        }
        (msg, true)
    } else if keys[index] != BINDS[index].default {
        (format!("padrão: {}", key_name(BINDS[index].default)), false)
    } else {
        (String::new(), false)
    }
}

pub fn any_non_default(keys: &[u8; COUNT]) -> bool {
    keys.iter()
        .enumerate()
        .any(|(i, &vk)| vk != BINDS[i].default)
}

/// Decodes `controls.txt` bytes, supporting UTF-8, UTF-8 BOM, UTF-16 LE/BE,
/// and non-UTF-8 codepage comments (matching `crates/victory-gpu/src/keybinds.rs`).
pub fn decode_controls_bytes(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], order: fn([u8; 2]) -> u16| {
        char::decode_utf16(rest.as_chunks::<2>().0.iter().copied().map(order))
            .map(|ch| ch.unwrap_or('\u{fffd}'))
            .collect()
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Loads all 24 keybindings from `controls.txt` text, falling back to defaults.
pub fn load_from_text(text: &str) -> [u8; COUNT] {
    let mut keys = defaults();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let Some((var, value)) = line.split_once('=') else {
            continue;
        };
        let (var, value) = (var.trim(), value.trim());
        if let Some(i) = BINDS.iter().position(|b| b.var == var)
            && let Some(vk) = parse_vk(value)
        {
            keys[i] = vk;
        }
    }
    keys
}

/// Loads all 24 keybindings from `controls.txt` (or defaults if the file is absent).
pub fn load_from_file(path: &Path) -> Result<[u8; COUNT]> {
    match fs::read(path) {
        Ok(bytes) => Ok(load_from_text(&decode_controls_bytes(&bytes))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(defaults()),
        Err(e) => Err(e.into()),
    }
}

/// Merges updated keybindings into existing `controls.txt` text, preserving
/// comments, unknown lines, and non-key `CONTROL_VARS` settings.
/// Returns `None` if the file did not previously exist and all keys are defaults.
pub fn merge_controls_text(existing: Option<&str>, keys: &[u8; COUNT]) -> Option<String> {
    let existed = existing.is_some();
    let base = existing
        .unwrap_or("# Controls: VIctory launcher and F1 menu.\n")
        .trim_start_matches('\u{feff}');
    let mut lines: Vec<String> = base
        .lines()
        .filter(|l| {
            !l.split_once('=')
                .is_some_and(|(k, _)| BINDS.iter().any(|b| b.var == k.trim()))
        })
        .map(str::to_owned)
        .collect();
    let mut wrote_any = false;
    for (i, bind) in BINDS.iter().enumerate() {
        let vk = keys[i];
        if vk != bind.default && usable(vk) {
            lines.push(format!("{}={}", bind.var, format_vk(vk)));
            wrote_any = true;
        }
    }
    if !existed && !wrote_any {
        return None;
    }
    Some(format!("{}\r\n", lines.join("\r\n")))
}

/// Atomically saves updated keybindings to `controls.txt`, preserving comments,
/// unknown lines, and non-key `CONTROL_VARS` settings.
pub fn save_to_file(path: &Path, keys: &[u8; COUNT]) -> Result<()> {
    let existing = match fs::read(path) {
        Ok(bytes) => Some(decode_controls_bytes(&bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let Some(content) = merge_controls_text(existing.as_deref(), keys) else {
        return Ok(());
    };
    config::atomic(path, content.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_24_defaults_are_usable_unique_and_in_valid_groups() {
        assert_eq!(BINDS.len(), 24);
        for (i, a) in BINDS.iter().enumerate() {
            assert!(a.group < GROUPS.len(), "{} has invalid group", a.var);
            assert!(usable(a.default), "{} default {:#x} not usable", a.var, a.default);
            assert!(rejection_reason(a.default).is_none());
            for b in &BINDS[i + 1..] {
                assert_ne!(a.var, b.var, "duplicate var {}", a.var);
                assert_ne!(a.default, b.default, "duplicate default {} / {}", a.var, b.var);
            }
        }
    }

    #[test]
    fn usable_and_rejection_rules_match_engine() {
        // Mouse buttons < 0x08
        for vk in 0x00..0x08 {
            assert!(!usable(vk), "{vk:#x} must be rejected");
            assert!(rejection_reason(vk).is_some());
        }
        // Side-less modifiers 0x10..=0x12
        for vk in 0x10..=0x12 {
            assert!(!usable(vk), "{vk:#x} must be rejected");
            assert!(rejection_reason(vk).is_some());
        }
        // Reserved F1, F3, F12, and 0xFF
        for vk in [0x70, 0x72, 0x7B, 0xFF] {
            assert!(!usable(vk), "{vk:#x} must be rejected");
            assert!(rejection_reason(vk).is_some());
        }
        // Side-specific modifiers 0xA0..=0xA5 and normal keys are usable
        for vk in [0x08, 0x09, 0x0D, 0x1B, 0x20, b'W', 0x71, 0x73, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5] {
            assert!(usable(vk), "{vk:#x} must be usable");
            assert!(rejection_reason(vk).is_none());
        }
    }

    #[test]
    fn resolve_modifier_distinguishes_left_and_right() {
        assert_eq!(resolve_modifier_vk(0x10, 0x2A, false, 0xA0), 0xA0); // Left Shift
        assert_eq!(resolve_modifier_vk(0x10, 0x36, false, 0xA1), 0xA1); // Right Shift
        assert_eq!(resolve_modifier_vk(0x10, 0x36, false, 0), 0xA1); // Fallback Right Shift
        assert_eq!(resolve_modifier_vk(0x11, 0x1D, false, 0), 0xA2); // Left Ctrl
        assert_eq!(resolve_modifier_vk(0x11, 0x1D, true, 0), 0xA3); // Right Ctrl
        assert_eq!(resolve_modifier_vk(0x12, 0x38, false, 0), 0xA4); // Left Alt
        assert_eq!(resolve_modifier_vk(0x12, 0x38, true, 0), 0xA5); // Right Alt
        assert_eq!(resolve_modifier_vk(b'W' as u32, 0x11, false, 0), b'W');
    }

    #[test]
    fn key_names_are_human_readable() {
        assert_eq!(key_name(b'W'), "W");
        assert_eq!(key_name(0x20), "Espaço");
        assert_eq!(key_name(0x0D), "Enter");
        assert_eq!(key_name(0xA0), "Shift esq.");
        assert_eq!(key_name(0xA3), "Ctrl dir.");
        assert_eq!(key_name(0xA5), "Alt dir.");
        assert_eq!(key_name(0x71), "F2");
        assert_eq!(key_name(0x65), "Num 5");
    }

    #[test]
    fn conflict_detection_highlights_both_rows_and_names_other_action() {
        let mut keys = defaults();
        assert!(conflicts(&keys, 0).is_empty());
        // Assign VICTORY_KEY_A (index 8) to 'W' (same as VICTORY_KEY_LS_UP, index 0)
        keys[8] = b'W';
        assert_eq!(conflicts(&keys, 0), vec![8]);
        assert_eq!(conflicts(&keys, 8), vec![0]);
        let (note0, is_conflict0) = row_note(&keys, 0);
        let (note8, is_conflict8) = row_note(&keys, 8);
        assert!(is_conflict0);
        assert!(note0.contains("A (confirmar)"));
        assert!(is_conflict8);
        assert!(note8.contains("Andar: Cima"));
    }

    #[test]
    fn save_preserves_comments_unknown_lines_and_control_vars() {
        let dir = std::env::temp_dir().join(format!("victory-keybinds-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controls.txt");

        let initial = "# Player custom header\r\n\
            VICTORY_PROMPTS=xbox\r\n\
            VICTORY_MOUSE=0\r\n\
            VICTORY_MOUSE_SENS=4\r\n\
            VICTORY_MOUSE_INVERT_Y=1\r\n\
            VICTORY_UNKNOWN_SETTING=keep_me\r\n\
            VICTORY_KEY_A=0x50\r\n\
            VICTORY_KEY_LS_UP=0x26\r\n";
        fs::write(&path, initial).unwrap();

        let loaded = load_from_file(&path).unwrap();
        assert_eq!(loaded[8], 0x50); // VICTORY_KEY_A
        assert_eq!(loaded[0], 0x26); // VICTORY_KEY_LS_UP
        assert_eq!(loaded[1], 0x53); // VICTORY_KEY_LS_DOWN still default

        // Reset VICTORY_KEY_LS_UP back to default, change VICTORY_KEY_B to Right Shift (0xA1)
        let mut updated = loaded;
        assert!(any_non_default(&updated));
        assert!(!any_non_default(&defaults()));
        updated[0] = BINDS[0].default;
        updated[9] = 0xA1;
        save_to_file(&path, &updated).unwrap();

        let saved_text = fs::read_to_string(&path).unwrap();
        assert!(saved_text.contains("# Player custom header"));
        assert!(saved_text.contains("VICTORY_PROMPTS=xbox"));
        assert!(saved_text.contains("VICTORY_MOUSE=0"));
        assert!(saved_text.contains("VICTORY_MOUSE_SENS=4"));
        assert!(saved_text.contains("VICTORY_MOUSE_INVERT_Y=1"));
        assert!(saved_text.contains("VICTORY_UNKNOWN_SETTING=keep_me"));
        assert!(saved_text.contains("VICTORY_KEY_A=0x50"));
        assert!(saved_text.contains("VICTORY_KEY_B=0xA1"));
        assert!(!saved_text.contains("VICTORY_KEY_LS_UP="), "default key must be omitted");

        let reloaded = load_from_file(&path).unwrap();
        assert_eq!(reloaded, updated);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_does_not_create_file_when_all_defaults() {
        let dir = std::env::temp_dir().join(format!("victory-keybinds-nodef-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controls.txt");

        save_to_file(&path, &defaults()).unwrap();
        assert!(!path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_decodes_utf16_and_ignores_reserved_keys() {
        let content = "VICTORY_KEY_A=P\nVICTORY_KEY_B=0x70\nVICTORY_KEY_X=0x01\n";
        let mut utf16le = vec![0xFF, 0xFE];
        for w in content.encode_utf16() {
            utf16le.extend_from_slice(&w.to_le_bytes());
        }
        let keys = load_from_text(&decode_controls_bytes(&utf16le));
        assert_eq!(keys[8], b'P'); // VICTORY_KEY_A
        assert_eq!(keys[9], BINDS[9].default); // F1 ignored
        assert_eq!(keys[10], BINDS[10].default); // mouse button ignored
    }
}
