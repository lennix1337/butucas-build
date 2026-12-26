//! What a set of shaders says about itself beside its code. A set is a folder
//! `victory replay --retranslate` writes: `<hash>.dxil` a program, and for the
//! running game (`VICTORY_AB_SHADERS`, `pipeline/ab_shaders.rs`) `<hash>.iface`,
//! what the host has to bind for that code, and [`SETTINGS_FILE`], the host and
//! the switches it was translated with and the programs that translation wrote.
//!
//! Text, so that a refusal can name the line that differs. Nothing of the title's
//! bytes goes into either file but a digest of the translated code.

use std::collections::BTreeMap;

use victory_shader::emit::HostShader;

/// The set's translation settings and programs ([`manifest`]). Removed before a set is translated
/// into and written after it, so that a set being written is not taken for a whole one.
pub const SETTINGS_FILE: &str = "translation.txt";
/// What the running game writes into the folder of the comparison. Removed with [`SETTINGS_FILE`].
pub const RESULT_FILE: &str = "ab-result.txt";
/// A program's line of [`SETTINGS_FILE`]: `program.<hash>=<digest of its code>`.
const PROGRAM: &str = "program.";

/// The digest of a program's code, as [`SETTINGS_FILE`] and `.iface` hold it.
pub fn digest(code: &[u8]) -> String {
    blake3::hash(code).to_hex().to_string()
}

/// The text of [`SETTINGS_FILE`]: `settings` ([`settings`]), then each program this translation
/// wrote, by hash, with the [`digest`] of its code. Other files of the folder are not of the set.
pub fn manifest(settings: &str, programs: &[(String, String)]) -> String {
    let mut programs: Vec<_> = programs.iter().collect();
    programs.sort();
    programs.iter().fold(settings.to_owned(), |text, (hash, digest)| format!("{text}{PROGRAM}{hash}={digest}\n"))
}

/// The programs a [`manifest`] lists: hash and digest.
pub fn listed(manifest: &str) -> Vec<(String, String)> {
    manifest
        .lines()
        .filter_map(|l| l.strip_prefix(PROGRAM)?.split_once('='))
        .filter(|(hash, _)| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|(hash, digest)| (hash.to_owned(), digest.to_owned()))
        .collect()
}

/// The text of `<hash>.iface`: the digest of the code it was written with, then
/// every field of the translation that the host binds by ([`HostShader`] without
/// its code). Two programs with the same text past the first line take the same
/// root signature, user data, tables and samplers.
pub fn interface(host: &HostShader) -> String {
    let mut bound = host.clone();
    let code = std::mem::take(&mut bound.dxil);
    // (code, not interface; a set's code is used without the compute side, `Shader::mesh_forms`)
    bound.mesh_compute = None;
    format!("code={}\n{bound:#?}\n", digest(&code))
}

/// Why `set` (an `.iface` of the set) cannot stand for the code `code` in a game
/// whose translation of the program is `game`; `None` if it can.
pub fn unfit(game: &HostShader, code: &[u8], set: &str) -> Option<String> {
    let digest = digest(code);
    let Some((first, rest)) = set.split_once('\n') else { return Some("its .iface is empty".into()) };
    if first.strip_prefix("code=") != Some(digest.as_str()) {
        return Some("its .iface is of another translation than its .dxil".into());
    }
    let ours = interface(game);
    let ours = ours.split_once('\n').map_or("", |(_, rest)| rest);
    if ours == rest {
        return None;
    }
    // (the field the first differing line lies in: the pretty form indents a field by four)
    let mut field = "";
    for (a, b) in ours.lines().zip(rest.lines()) {
        if let Some(name) = a.strip_prefix("    ").filter(|l| !l.starts_with([' ', ']', '}'])) {
            field = name.split(':').next().unwrap_or_default();
        }
        if a != b {
            return Some(format!(
                "its interface differs from the game's in {field}: the game {}, the set {}",
                a.trim().trim_end_matches(','),
                b.trim().trim_end_matches(',')
            ));
        }
    }
    Some("its interface differs from the game's in length".into())
}

/// The head of [`SETTINGS_FILE`] as this process translates now: the host facts
/// the translator was told, then every `VICTORY_*` switch of its that is set.
/// After the host facts are set (a device, or `--retranslate`'s own).
pub fn settings() -> String {
    let [wave, views, raw, rdna, index] = victory_shader::emit::host_settings();
    let nvidia = u8::from(victory_shader::emit::host_nvidia());
    let constants = u8::from(victory_shader::emit::constants_raw());
    let mut text = format!(
        "host.max_wave={wave}\nhost.view_heap_limit={views}\nhost.raw_views={raw}\nhost.rdna={rdna}\n\
         host.index_tables={index}\nhost.nvidia={nvidia}\nhost.constants_raw={constants}\n"
    );
    let identity = [victory_shader::emit::build_identity(), victory_shader::emit::switch_values()].concat();
    text.push_str(&switches(&identity));
    text
}

/// `source=` and the `NAME=value` lines of the set switches out of
/// `victory_shader::emit::build_identity` and `switch_values` one after the other:
/// 32 digits of the translator's sources, two flags, then `NAME=value\0` for each
/// switch it reads.
fn switches(fingerprint: &[u8]) -> String {
    let source = fingerprint.get(..32).map(String::from_utf8_lossy).unwrap_or_default();
    let mut text = format!("source={source}\n");
    for part in fingerprint.split(|&b| b == 0) {
        let Some(at) = part.windows(8).position(|w| w == b"VICTORY_") else { continue };
        let Ok(line) = std::str::from_utf8(&part[at..]) else { continue };
        if line.split_once('=').is_some_and(|(_, value)| !value.is_empty()) && !line.contains('\n') {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// What differs between the settings of the game and of a set.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Differences {
    /// Host facts: the set's code is not for this host, and is refused.
    pub host: Vec<String>,
    /// Switches: what the comparison also measures. Said, not refused: the
    /// change to compare may be a switch.
    pub switches: Vec<String>,
    /// The translator's sources.
    pub source: bool,
}

pub fn differences(game: &str, set: &str) -> Differences {
    let lines = |text: &str| -> BTreeMap<String, String> {
        text.lines()
            .filter(|l| !l.starts_with(PROGRAM))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    };
    let (game, set) = (lines(game), lines(set));
    let mut found = Differences::default();
    for key in game.keys().chain(set.keys().filter(|k| !game.contains_key(*k))) {
        let (a, b) = (game.get(key), set.get(key));
        if a == b {
            continue;
        }
        let said = |v: Option<&String>| v.map_or("unset", String::as_str).to_owned();
        let line = format!("{key}: the game {}, the set {}", said(a), said(b));
        if key == "source" {
            found.source = true;
        } else if key.starts_with("host.") {
            found.host.push(line);
        } else {
            found.switches.push(line);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_shader::HwStage;
    use victory_shader::emit::UserData;
    use victory_shader::native::RootType;

    fn made_up(code: &[u8]) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: code.to_vec(),
            user_data: vec![UserData { index: 0, slot: 1, root: RootType::Constants, dword: 0 }],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![3],
            root_uavs: Vec::new(),
            heap_structures: false,
            table_cbvs: Vec::new(),
            root_indexed_views: Vec::new(),
            table_reads: Vec::new(),
            writes_buffers: false,
            stores_textures: false,
            mesh_compute: None,
        }
    }

    #[test]
    fn other_code_of_the_same_interface_stands() {
        let (game, other) = (made_up(b"one"), made_up(b"two"));
        assert_eq!(unfit(&game, b"two", &interface(&other)), None);
    }

    #[test]
    fn another_interface_is_refused_by_field() {
        let game = made_up(b"one");
        let mut marked = made_up(b"two");
        marked.root_uavs.push(9);
        let why = unfit(&game, b"two", &interface(&marked)).unwrap();
        assert!(why.contains("root_uavs"), "{why}");
        let mut moved = made_up(b"two");
        moved.user_data[0].slot = 2;
        let why = unfit(&game, b"two", &interface(&moved)).unwrap();
        assert!(why.contains("user_data") && why.contains("slot: 1") && why.contains("slot: 2"), "{why}");
    }

    #[test]
    fn an_interface_of_other_code_is_refused() {
        let (game, other) = (made_up(b"one"), made_up(b"two"));
        let why = unfit(&game, b"three", &interface(&other)).unwrap();
        assert!(why.contains("another translation"), "{why}");
        assert!(unfit(&game, b"two", "").is_some());
    }

    #[test]
    fn switches_are_read_out_of_the_fingerprint() {
        let mut print = b"0123456789abcdef0123456789abcdef\x01\x00".to_vec();
        print.extend_from_slice(b"VICTORY_A=1\0VICTORY_B=\0VICTORY_C=x\0\x20\0\0\0");
        assert_eq!(switches(&print), "source=0123456789abcdef0123456789abcdef\nVICTORY_A=1\nVICTORY_C=x\n");
        // (the flags' own zero byte must not eat the first switch)
        let mut print = b"0123456789abcdef0123456789abcdef\x00\x00".to_vec();
        print.extend_from_slice(b"VICTORY_A=1\0");
        assert!(switches(&print).ends_with("\nVICTORY_A=1\n"));
    }

    #[test]
    fn a_manifest_lists_its_programs_and_they_are_no_switches() {
        let programs = [("fedcba9876543210".to_string(), digest(b"two")), ("0123456789abcdef".to_string(), digest(b"one"))];
        let text = manifest("host.max_wave=32\n", &programs);
        assert_eq!(listed(&text), [programs[1].clone(), programs[0].clone()]);
        assert_eq!(differences("host.max_wave=32\n", &text), Differences::default());
        assert!(listed("program.../x=1\nhost.max_wave=32\n").is_empty());
    }

    #[test]
    fn host_facts_refuse_and_switches_are_said() {
        let game = "host.max_wave=32\nsource=a\nVICTORY_A=1\nVICTORY_B=1\n";
        let set = "host.max_wave=64\nsource=b\nVICTORY_A=1\nVICTORY_C=2\n";
        let d = differences(game, set);
        assert_eq!(d.host, ["host.max_wave: the game 32, the set 64"]);
        assert_eq!(d.switches, ["VICTORY_B: the game 1, the set unset", "VICTORY_C: the game unset, the set 2"]);
        assert!(d.source);
        assert_eq!(differences(game, game), Differences::default());
    }
}
