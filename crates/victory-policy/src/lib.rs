//! Pure launch policy, environment resolution, and F1 menu projection shared
//! across `apps/victory`, `launcher-native`, and `victory-gpu::host::menu`.
//! Zero OS or third-party dependencies so both the workspace and the standalone
//! launcher lockfile stay small and deterministic.

use std::collections::BTreeMap;

pub mod gpu;

/// Placeholder value stored in `VICTORY_LEAVE_OUT` for the title-facts shader list.
pub const LEFT_OUT: &str = "@title";

/// Runtime environment facts used to project saved menu entries back into F1 menu values.
#[derive(Clone, Copy, Debug, Default)]
pub struct MenuEnvFlags<'a> {
    pub xess_fg: bool,
    pub xess_adaptive: bool,
    pub xess_sr: bool,
    pub dlss_active: bool,
    pub dlss_mode: Option<&'a str>,
    pub title_leave_out: Option<&'a str>,
}

/// Streamline is loaded exactly where the choices end with `VICTORY_DLSS=1`
/// (DLSS goes through it; `"ngx"` is the other route and `"0"` is off).
/// `scripts/panel.ps1` (`Streamline-Loaded`) states the same rule, and
/// `scripts/reflex-cases.json` checks it.
pub fn streamline_loaded(env: &[(String, String)]) -> bool {
    let mut dlss = "";
    for (k, v) in env {
        if k == "VICTORY_DLSS" {
            dlss = v.as_str();
        }
    }
    dlss == "1"
}

/// Resolves validated launcher selections and SDK facts into environment pairs.
/// Pure and independent of Win32 or process creation.
pub fn launcher_environment(s: &BTreeMap<String, String>, prebuilt: bool) -> Vec<(String, String)> {
    let val = |k: &str| s.get(k).map(String::as_str).unwrap_or("");
    let console = val("console");
    let fg = val("fg");
    let sr = val("sr");
    let dlss = val("dlss");
    let res = val("res");

    let x = console == "series-x" || console == "ps5-pro";
    let xe = fg == "xess" || fg == "xess-adaptive";
    let xs = sr == "xess" && dlss != "off";

    let mut e: Vec<(String, String)> = Vec::new();
    let mut push = |k: &str, v: &str| e.push((k.to_owned(), v.to_owned()));

    push("VICTORY_CONSOLE", console);
    push("VICTORY_FULLSCREEN", val("screen"));
    push("VICTORY_KEEP_ASPECT", val("aspect"));
    push("VICTORY_FRAME_INTERVAL_MS", val("cap"));
    push("VICTORY_AMBIENT", val("light"));
    push("VICTORY_LOD_SCALE", val("lod"));
    push("VICTORY_FPS_LINE", val("fps"));
    push("VICTORY_FRAMEGEN", "0");
    push("VICTORY_FRAME_GEN", "0");
    push("VICTORY_LOG", "warn");

    // Steady frame pacing, the player's choice (it adds delay): off unless asked for.
    if val("pacer") == "1" {
        push("VICTORY_FRAME_PACER", "1");
    }
    let card = val("card");
    if !card.is_empty() {
        push("VICTORY_ADAPTER", card);
    }
    let monitor = val("monitor");
    if !monitor.is_empty() {
        push("VICTORY_MONITOR", monitor);
    }
    if val("vsync") == "1" && fg == "0" {
        push("VICTORY_VSYNC", "1");
    }
    if !val("hdr").is_empty() {
        push("VICTORY_HDR", "1");
    }
    if val("water") == "1" {
        push("VICTORY_WATER_LIGHT", "1");
        push("VICTORY_SHADER_PATCH", "1");
    }
    let mip = val("mip");
    if !mip.is_empty() && !xs {
        push("VICTORY_UPSCALE_MIP_BIAS", mip);
    }
    let aniso = val("aniso");
    if !aniso.is_empty() {
        push("VICTORY_FORCE_ANISO", aniso);
    }
    if !val("stats").is_empty() {
        push("VICTORY_PANEL", "1");
    }
    if !val("tudo").is_empty() {
        push("VICTORY_TUDO", "1");
    }
    let rt = val("rt");
    if rt == "1" || rt == "native" {
        push("VICTORY_BVH_BUILDER", "1");
    }
    if rt == "native" {
        push("VICTORY_RT_NATIVE", "1");
    }
    let model = val("model");
    if !model.is_empty() && !xs {
        push("VICTORY_DLSS_PRESET", model);
    }
    if x {
        if res != "4k" {
            push("VICTORY_NATIVE_1440P", "1");
        }
        if res == "3440x1440" || res == "5120x1440" {
            push("VICTORY_DISPLAY_WIDE", res);
        }
        if res == "monitor-native" {
            push("VICTORY_DISPLAY_WIDE", "host");
        }
        if dlss != "off" && !xs {
            push("VICTORY_DLSS", if xe { "ngx" } else { "1" });
            push("VICTORY_DLSS_MODE", dlss);
            if !xe {
                if fg != "0" {
                    push("VICTORY_FRAMEGEN", "1");
                    push("VICTORY_FRAMEGEN_X", fg);
                } else {
                    push("VICTORY_STREAMLINE_PRESENT", "1");
                }
            }
        }
    } else if prebuilt && dlss != "off" && !xs {
        push("VICTORY_DLSS", "1");
        push("VICTORY_DLSS_MODE", dlss);
        push("VICTORY_STREAMLINE_PRESENT", "1");
    } else if dlss != "off" && !xs {
        push("VICTORY_DLSS", "ngx");
        push("VICTORY_DLSS_MODE", dlss);
        if !xe && fg != "0" {
            push("VICTORY_FRAME_GEN", "1");
            // Frames generated for each one rendered: one less than the factor.
            push("VICTORY_FRAME_GEN_FRAMES", &fg.parse::<u32>().map_or(1, |f| f.clamp(2, 6) - 1).to_string());
            push("VICTORY_FRAME_GEN_UI", val("fgui"));
        }
    }
    if dlss == "off" {
        push("VICTORY_DLSS", "0");
    }
    push("VICTORY_XESS_FG", if xe { "1" } else { "0" });
    push("VICTORY_XESS_SR", if xs { "1" } else { "0" });
    push(
        "VICTORY_XESS_ADAPTIVE",
        if fg == "xess-adaptive" { "1" } else { "0" },
    );
    push(
        "VICTORY_XESS_UI",
        if xe && val("xessui") == "interpolate" {
            "interpolate"
        } else {
            "auto"
        },
    );
    push(
        "VICTORY_XESS_DEFER_TAG",
        if xe && val("xessdefer") == "1" {
            "1"
        } else {
            "0"
        },
    );
    if xs {
        push("VICTORY_DLSS", "0");
        push("VICTORY_DLSS_MODE", dlss);
    }
    if xe || xs {
        push("VICTORY_FRAMEGEN", "0");
        push("VICTORY_FRAME_GEN", "0");
        push("VICTORY_REFLEX", "0");
        push("VICTORY_STREAMLINE_PRESENT", "0");
        push("VICTORY_DLSS_RR", "0");
        push(
            "VICTORY_LOG",
            "warn,victory_gpu::xess=info,victory_gpu::streamline::xess_inputs=info",
        );
    }
    // Reflex by itself runs through Streamline: keep after every VICTORY_DLSS decision above
    // (scripts/reflex-cases.json checks XeSS => "0" and DLSS off => unset).
    let reflex = val("reflex");
    if !reflex.is_empty() && streamline_loaded(&e) {
        e.push(("VICTORY_REFLEX".to_owned(), reflex.to_owned()));
    }
    e
}

/// Parses `NAME=value` lines from the F1 menu settings file.
pub fn parse_menu_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| {
            k.starts_with("VICTORY_")
                && k.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .collect()
}

/// Projects a raw environment/file value to the value shown in the F1 menu.
pub fn project_menu_value(var: &str, value: String, flags: MenuEnvFlags<'_>) -> String {
    if var == "VICTORY_MENU_FRAMEGEN" && flags.xess_fg {
        return if flags.xess_adaptive {
            "xess-adaptive"
        } else {
            "xess"
        }
        .to_owned();
    }
    if var == "VICTORY_MENU_SR" && value.is_empty() {
        return if flags.xess_sr { "xess" } else { "dlss" }.to_owned();
    }
    // The launcher starts `run` directly, without the `play` menu variables.
    if var == "VICTORY_MENU_DLSS" && value.is_empty() {
        if flags.dlss_active {
            return flags.dlss_mode.unwrap_or("quality").to_owned();
        }
        return "off".to_owned();
    }
    if var == "VICTORY_XESS_UI" && value.is_empty() {
        return "auto".to_owned();
    }
    if var == "VICTORY_XESS_DEFER_TAG" && value.is_empty() {
        return "0".to_owned();
    }
    if var == "VICTORY_REFLEX" && value == "0" {
        return String::new();
    }
    if var == "VICTORY_LEAVE_OUT"
        && !value.is_empty()
        && flags.title_leave_out == Some(value.as_str())
    {
        return LEFT_OUT.to_owned();
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn env_map(pairs: Vec<(String, String)>) -> BTreeMap<String, String> {
        pairs.into_iter().collect()
    }

    struct ReflexCase {
        name: String,
        console: String,
        sr: String,
        fg: String,
        dlss: String,
        prebuilt: bool,
        reflex: String,
        expect: Option<String>,
    }

    fn skip_ws(s: &str, i: &mut usize) {
        let bytes = s.as_bytes();
        while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    }

    fn parse_json_string(s: &str, i: &mut usize) -> String {
        let bytes = s.as_bytes();
        assert_eq!(bytes[*i], b'"', "expected '\"' at byte {i}");
        *i += 1;
        let mut out = String::new();
        while *i < bytes.len() {
            let ch = s[*i..].chars().next().unwrap();
            *i += ch.len_utf8();
            match ch {
                '"' => return out,
                '\\' => {
                    let esc = s[*i..].chars().next().unwrap();
                    *i += esc.len_utf8();
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        other => panic!("unsupported JSON escape \\{other}"),
                    }
                }
                other => out.push(other),
            }
        }
        panic!("unterminated JSON string");
    }

    fn parse_json_bool(s: &str, i: &mut usize) -> bool {
        if s[*i..].starts_with("true") {
            *i += 4;
            true
        } else if s[*i..].starts_with("false") {
            *i += 5;
            false
        } else {
            panic!("expected bool at byte {i}");
        }
    }

    fn parse_json_nullable_string(s: &str, i: &mut usize) -> Option<String> {
        if s[*i..].starts_with("null") {
            *i += 4;
            None
        } else {
            Some(parse_json_string(s, i))
        }
    }

    fn parse_reflex_cases(json: &str) -> Vec<ReflexCase> {
        let mut cases = Vec::new();
        let mut i = 0;
        skip_ws(json, &mut i);
        assert_eq!(json.as_bytes()[i], b'[', "expected '['");
        i += 1;
        loop {
            skip_ws(json, &mut i);
            if json.as_bytes()[i] == b']' {
                i += 1;
                break;
            }
            assert_eq!(json.as_bytes()[i], b'{', "expected '{{'");
            i += 1;
            let mut name = None;
            let mut console = None;
            let mut sr = None;
            let mut fg = None;
            let mut dlss = None;
            let mut prebuilt = None;
            let mut reflex = None;
            let mut expect = None;
            let mut has_expect = false;
            loop {
                skip_ws(json, &mut i);
                if json.as_bytes()[i] == b'}' {
                    i += 1;
                    break;
                }
                let key = parse_json_string(json, &mut i);
                skip_ws(json, &mut i);
                assert_eq!(json.as_bytes()[i], b':', "expected ':'");
                i += 1;
                skip_ws(json, &mut i);
                match key.as_str() {
                    "name" => name = Some(parse_json_string(json, &mut i)),
                    "console" => console = Some(parse_json_string(json, &mut i)),
                    "sr" => sr = Some(parse_json_string(json, &mut i)),
                    "fg" => fg = Some(parse_json_string(json, &mut i)),
                    "dlss" => dlss = Some(parse_json_string(json, &mut i)),
                    "prebuilt" => prebuilt = Some(parse_json_bool(json, &mut i)),
                    "reflex" => reflex = Some(parse_json_string(json, &mut i)),
                    "expect" => {
                        has_expect = true;
                        expect = parse_json_nullable_string(json, &mut i);
                    }
                    "panelChoice" => {
                        let _ = parse_json_bool(json, &mut i);
                    }
                    other => panic!("unexpected field {other} in reflex-cases.json"),
                }
                skip_ws(json, &mut i);
                match json.as_bytes()[i] {
                    b',' => i += 1,
                    b'}' => {}
                    other => panic!("expected ',' or '}}', got {}", other as char),
                }
            }
            assert!(has_expect, "missing expect field in reflex-cases.json");
            cases.push(ReflexCase {
                name: name.expect("missing name"),
                console: console.expect("missing console"),
                sr: sr.expect("missing sr"),
                fg: fg.expect("missing fg"),
                dlss: dlss.expect("missing dlss"),
                prebuilt: prebuilt.expect("missing prebuilt"),
                reflex: reflex.expect("missing reflex"),
                expect,
            });
            skip_ws(json, &mut i);
            match json.as_bytes()[i] {
                b',' => i += 1,
                b']' => {}
                other => panic!("expected ',' or ']', got {}", other as char),
            }
        }
        skip_ws(json, &mut i);
        assert_eq!(i, json.len(), "trailing bytes in reflex-cases.json");
        cases
    }

    #[test]
    fn reflex_cases_match_policy_table() {
        let cases = parse_reflex_cases(include_str!("../../../scripts/reflex-cases.json"));
        assert!(!cases.is_empty(), "reflex-cases.json must not be empty");
        for case in cases {
            let s = settings(&[
                ("console", &case.console),
                ("sr", &case.sr),
                ("fg", &case.fg),
                ("dlss", &case.dlss),
                ("reflex", &case.reflex),
            ]);
            let env = env_map(launcher_environment(&s, case.prebuilt));
            assert_eq!(
                env.get("VICTORY_REFLEX").map(String::as_str),
                case.expect.as_deref(),
                "case '{}' (console={} sr={} fg={} dlss={} prebuilt={})",
                case.name,
                case.console,
                case.sr,
                case.fg,
                case.dlss,
                case.prebuilt
            );
        }
    }

    #[test]
    fn profile_and_upscaler_mutual_exclusion() {
        // PS5 Pro ultrawide with XeSS SR suppresses DLSS preset and Streamline present.
        let s = settings(&[
            ("console", "ps5-pro"),
            ("res", "3440x1440"),
            ("sr", "xess"),
            ("dlss", "quality"),
            ("fg", "0"),
            ("model", "K"),
            ("mip", "-1"),
            ("rt", "native"),
            ("vsync", "1"),
        ]);
        let env = env_map(launcher_environment(&s, false));
        assert_eq!(env.get("VICTORY_NATIVE_1440P").map(String::as_str), Some("1"));
        assert_eq!(env.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("3440x1440"));
        assert_eq!(env.get("VICTORY_XESS_SR").map(String::as_str), Some("1"));
        assert_eq!(env.get("VICTORY_DLSS").map(String::as_str), Some("0"));
        assert_eq!(env.get("VICTORY_STREAMLINE_PRESENT").map(String::as_str), Some("0"));
        assert!(!env.contains_key("VICTORY_DLSS_PRESET"));
        assert!(!env.contains_key("VICTORY_UPSCALE_MIP_BIAS"));
        assert_eq!(env.get("VICTORY_BVH_BUILDER").map(String::as_str), Some("1"));
        assert_eq!(env.get("VICTORY_RT_NATIVE").map(String::as_str), Some("1"));
        assert_eq!(env.get("VICTORY_VSYNC").map(String::as_str), Some("1"));

        // Series S (source) with FG=3 maps to 2 generated frames via NGX.
        let ss = settings(&[
            ("console", "series-s"),
            ("sr", "dlss"),
            ("dlss", "balanced"),
            ("fg", "3"),
            ("fgui", "hudless"),
            ("vsync", "1"),
        ]);
        let env = env_map(launcher_environment(&ss, false));
        assert_eq!(env.get("VICTORY_DLSS").map(String::as_str), Some("ngx"));
        assert_eq!(env.get("VICTORY_FRAME_GEN").map(String::as_str), Some("1"));
        assert_eq!(env.get("VICTORY_FRAME_GEN_FRAMES").map(String::as_str), Some("2"));
        assert_eq!(env.get("VICTORY_FRAME_GEN_UI").map(String::as_str), Some("hudless"));
        assert!(!env.contains_key("VICTORY_VSYNC"));
    }

    #[test]
    fn parse_and_project_menu_values() {
        let parsed = parse_menu_lines(
            "# comment\r\nVICTORY_MENU_RES=wide\r\nVICTORY_A=1\nbad_key=2\nVICTORY_BAD-KEY=3\n",
        );
        assert_eq!(
            parsed,
            vec![
                ("VICTORY_MENU_RES".to_owned(), "wide".to_owned()),
                ("VICTORY_A".to_owned(), "1".to_owned()),
            ]
        );
        let flags = MenuEnvFlags {
            xess_fg: true,
            xess_adaptive: true,
            xess_sr: true,
            dlss_active: true,
            dlss_mode: Some("balanced"),
            title_leave_out: Some("abc"),
        };
        assert_eq!(project_menu_value("VICTORY_MENU_FRAMEGEN", "0".into(), flags), "xess-adaptive");
        assert_eq!(project_menu_value("VICTORY_MENU_SR", String::new(), flags), "xess");
        assert_eq!(project_menu_value("VICTORY_MENU_DLSS", String::new(), flags), "balanced");
        assert_eq!(project_menu_value("VICTORY_XESS_UI", String::new(), flags), "auto");
        assert_eq!(project_menu_value("VICTORY_XESS_DEFER_TAG", String::new(), flags), "0");
        assert_eq!(project_menu_value("VICTORY_REFLEX", "0".into(), flags), "");
        assert_eq!(project_menu_value("VICTORY_LEAVE_OUT", "abc".into(), flags), LEFT_OUT);
    }
}
