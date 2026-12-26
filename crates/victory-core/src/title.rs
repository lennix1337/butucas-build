//! Compatibility facts, compression tables and the title files beside them, embedded in the executable.
//!
//! Places in an image, the bytes expected there, the names of programs that need care and the tables of a compression
//! format are kept together: `title.toml` and `bcpack-tables.bin` of the root and the text files of `compat/`
//! (`rt_sites.toml`, `rt_walkers.txt`, `subrender.toml`, the two XeSS traces), all embedded at compile time. That is
//! the one source at run time: no folder is picked up for them.
//!
//! `VICTORY_TITLE_DIR` is a developer's override. A folder holding both `title.toml` and `bcpack-tables.bin` is used in
//! place of the embedded pair, and the log says once which embedded keys it lacks. Each text file the folder holds is
//! used in place of the embedded one, said once. The launchers do not pass the variable on.
//!
//! `title.toml` is one flat table of quoted keys (`"draw.bake_pixel" = [".."]`): strings, lists of strings, whole
//! numbers, and bytes as hex in a string. It is read once.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const BUNDLED_FACTS: &[u8] = include_bytes!("../../../title.toml");
const BUNDLED_TABLES: &[u8] = include_bytes!("../../../bcpack-tables.bin");

/// The text files of `compat/`, approved by the owner on 22/12/2026 and held to exact digests by `cargo xtask policy`.
const BUNDLED_FILES: [(&str, &[u8]); 5] = [
    ("rt_sites.toml", include_bytes!("../../../compat/rt_sites.toml")),
    ("rt_walkers.txt", include_bytes!("../../../compat/rt_walkers.txt")),
    ("subrender.toml", include_bytes!("../../../compat/subrender.toml")),
    ("xess-camera-trace.txt", include_bytes!("../../../compat/xess-camera-trace.txt")),
    ("xess-serial-trace.txt", include_bytes!("../../../compat/xess-serial-trace.txt")),
];

/// The facts and tables are selected together, never mixed across sources.
pub struct Inputs {
    pub facts: Vec<u8>,
    pub tables: Vec<u8>,
}

/// The override folder's pair if it holds both files, else the embedded pair.
pub fn inputs_from(folder: Option<&Path>) -> Inputs {
    if let Some(folder) = folder
        && let (Ok(facts), Ok(tables)) = (std::fs::read(folder.join("title.toml")), std::fs::read(folder.join("bcpack-tables.bin")))
    {
        return Inputs { facts, tables };
    }
    Inputs { facts: BUNDLED_FACTS.to_vec(), tables: BUNDLED_TABLES.to_vec() }
}

fn env_folder(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The developer's override folder, when it holds the pair that replaces the embedded one.
pub fn override_folder() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| env_folder("VICTORY_TITLE_DIR").filter(|d| d.join("title.toml").is_file() && d.join("bcpack-tables.bin").is_file()))
        .as_ref()
}

fn keys(facts: &[u8]) -> toml::Table {
    std::str::from_utf8(facts).ok().and_then(|t| t.parse().ok()).unwrap_or_default()
}

/// The embedded facts' keys that `facts` does not have.
fn lacking(facts: &[u8]) -> Vec<String> {
    let theirs = keys(facts);
    keys(BUNDLED_FACTS).into_iter().map(|(k, _)| k).filter(|k| !theirs.contains_key(k)).collect()
}

/// The facts and tables in use, chosen once; what was chosen over the embedded pair is said here, once.
pub fn inputs() -> &'static Inputs {
    static INPUTS: OnceLock<Inputs> = OnceLock::new();
    INPUTS.get_or_init(|| {
        let inputs = inputs_from(override_folder().map(PathBuf::as_path));
        if override_folder().is_some() {
            let lacks = lacking(&inputs.facts);
            let lacks = if lacks.is_empty() { "none".to_owned() } else { format!("{}: {}", lacks.len(), lacks.join(" ")) };
            eprintln!("title facts: VICTORY_TITLE_DIR is in use in place of the executable's own; embedded keys it lacks: {lacks}");
        } else if env_folder("VICTORY_TITLE_DIR").is_some() {
            eprintln!("title facts: VICTORY_TITLE_DIR does not hold both title.toml and bcpack-tables.bin; the executable's own pair is used");
        }
        inputs
    })
}

fn table() -> &'static toml::Table {
    static TABLE: OnceLock<toml::Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let Ok(text) = std::str::from_utf8(&inputs().facts) else { return toml::Table::new() };
        text.parse().unwrap_or_else(|e| {
            eprintln!("Title facts could not be parsed ({e}); nothing is known of the title");
            toml::Table::new()
        })
    })
}

/// Whether the embedded facts, whatever is in use, have this key.
#[cfg(test)]
pub(crate) fn embedded_has(key: &str) -> bool {
    keys(BUNDLED_FACTS).contains_key(key)
}

/// The override folder's file if it holds it, else the embedded one; whether it came from the folder.
fn file_from(folder: Option<&Path>, name: &str) -> Option<(Vec<u8>, bool)> {
    if let Some(bytes) = folder.and_then(|d| std::fs::read(d.join(name)).ok()) {
        return Some((bytes, true));
    }
    BUNDLED_FILES.iter().find(|(n, _)| *n == name).map(|(_, bytes)| (bytes.to_vec(), false))
}

/// The contents of `title.toml`, of `bcpack-tables.bin` or of a file beside them.
pub fn file(name: &str) -> Option<Vec<u8>> {
    match name {
        "title.toml" => return Some(inputs().facts.clone()),
        "bcpack-tables.bin" => return Some(inputs().tables.clone()),
        _ => {}
    }
    let (bytes, theirs) = file_from(env_folder("VICTORY_TITLE_DIR").as_deref(), name)?;
    if theirs {
        static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.iter().any(|n| n == name) {
            said.push(name.to_owned());
            eprintln!("title facts: {name} of VICTORY_TITLE_DIR is in use in place of the executable's own");
        }
    }
    Some(bytes)
}

/// Whether the facts have this key, of any kind.
pub fn has(key: &str) -> bool {
    table().contains_key(key)
}

/// A list of strings; empty when it is not there.
pub fn list(key: &str) -> Vec<&'static str> {
    match table().get(key) {
        Some(toml::Value::Array(all)) => all.iter().filter_map(toml::Value::as_str).collect(),
        Some(toml::Value::String(one)) => vec![one],
        _ => Vec::new(),
    }
}

/// A list whose entries must all be strings. Admission of an otherwise
/// excluded program must not silently ignore a malformed fact.
pub fn strict_list(key: &str) -> Option<Vec<&'static str>> {
    match table().get(key)? {
        toml::Value::Array(all) => all.iter().map(toml::Value::as_str).collect(),
        toml::Value::String(one) => Some(vec![one]),
        _ => None,
    }
}

/// A string.
pub fn text(key: &str) -> Option<&'static str> {
    table().get(key)?.as_str()
}

/// A whole number (TOML takes `0x..` too).
pub fn number(key: &str) -> Option<u64> {
    table().get(key)?.as_integer().and_then(|n| u64::try_from(n).ok())
}

/// Bytes, written as hex (spaces between them are left out).
pub fn bytes(key: &str) -> Option<Vec<u8>> {
    hex(text(key)?)
}

/// [`bytes`] of exactly `N`.
pub fn array<const N: usize>(key: &str) -> Option<[u8; N]> {
    bytes(key)?.try_into().ok()
}

/// The bytes of a hex string.
pub fn hex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u32> = text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_digit(16)).collect::<Option<_>>()?;
    digits.len().is_multiple_of(2).then(|| digits.chunks(2).map(|p| (p[0] << 4 | p[1]) as u8).collect())
}

/// What tells one set of facts from another, for caches that depend on them.
pub fn identity() -> Vec<u8> {
    inputs().facts.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_pair_survives_missing_and_partial_override() {
        let dir = tempfile::tempdir().unwrap();
        let actual = inputs_from(Some(dir.path()));
        assert_eq!(actual.facts, BUNDLED_FACTS);
        assert_eq!(actual.tables, BUNDLED_TABLES);
        std::fs::write(dir.path().join("title.toml"), b"synthetic = true").unwrap();
        let partial = inputs_from(Some(dir.path()));
        assert_eq!(partial.facts, BUNDLED_FACTS);
        assert_eq!(partial.tables, BUNDLED_TABLES);
        std::fs::write(dir.path().join("bcpack-tables.bin"), b"synthetic").unwrap();
        let local = inputs_from(Some(dir.path()));
        assert_eq!(local.facts, b"synthetic = true");
        assert_eq!(local.tables, b"synthetic");
    }

    #[test]
    fn the_override_folder_wins_only_for_the_files_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in BUNDLED_FILES {
            assert_eq!(file_from(None, name), Some((bytes.to_vec(), false)));
            assert_eq!(file_from(Some(dir.path()), name), Some((bytes.to_vec(), false)));
        }
        std::fs::write(dir.path().join("rt_walkers.txt"), b"synthetic").unwrap();
        assert_eq!(file_from(Some(dir.path()), "rt_walkers.txt"), Some((b"synthetic".to_vec(), true)));
        assert!(!file_from(Some(dir.path()), "rt_sites.toml").unwrap().1);
        assert_eq!(file_from(None, "another.txt"), None);
    }

    /// The text of an embedded file, as its parser gets it.
    fn text_of(name: &str) -> &'static str {
        let (_, bytes) = BUNDLED_FILES.iter().find(|(n, _)| *n == name).unwrap();
        std::str::from_utf8(bytes).unwrap()
    }

    #[test]
    fn the_embedded_text_files_parse_whole() {
        // (rt_sites.toml through its real parser: `victory-shader/tests/embedded_rt_sites.rs`; subrender.toml
        // through its own: `apps/victory/src/subrender.rs`.)
        for name in ["rt_sites.toml", "subrender.toml"] {
            assert!(text_of(name).parse::<toml::Table>().is_ok(), "{name}");
        }
        // one `<hash> <name>` a line, as `victory_gpu::bvh` reads them
        let walkers: Vec<_> = text_of("rt_walkers.txt").lines().map(|l| l.split_once(' ').unwrap()).collect();
        assert_eq!(walkers.len(), 13);
        for (hash, name) in walkers {
            assert!(u64::from_str_radix(hash, 16).is_ok() && !name.trim().is_empty());
        }
        // the traces are hex words: the camera's 11 fields and 8 (place, bytes) pairs, the serial's 4 places,
        // a signature, and the reader's 3 places and signature
        for (name, words) in [("xess-camera-trace.txt", 27), ("xess-serial-trace.txt", 11)] {
            let all: Vec<_> = text_of(name).split_whitespace().collect();
            assert_eq!(all.len(), words, "{name}");
            assert!(all.iter().all(|w| w.bytes().all(|b| b.is_ascii_hexdigit())), "{name}");
        }
    }

    #[test]
    fn an_override_is_told_the_embedded_keys_it_lacks() {
        assert!(lacking(BUNDLED_FACTS).is_empty());
        assert!(lacking(b"").iter().any(|k| k == "image.build"));
    }
}
