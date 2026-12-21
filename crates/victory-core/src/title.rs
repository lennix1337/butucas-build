//! Compatibility facts and compression tables: a bundled default pair, with an optional complete local override.
//!
//! Places in an image, the bytes expected there, the names of programs that need care and the tables of a compression
//! format are kept together. The approved default pair is embedded at compile time. A complete pair in
//! `VICTORY_TITLE_DIR`, or `title` in the data folder ([`crate::Config`]), overrides both together.
//!
//! `title.toml` there is one flat table of quoted keys (`"draw.bake_pixel" = [".."]`): strings, lists of strings, whole
//! numbers, and bytes as hex in a string. It is read once.
//!
//! `more.toml` in the folder, of the same form, adds keys the facts do not have (a feature whose places are not among
//! the approved ones); a key they have keeps their value. It needs no complete pair beside it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const BUNDLED_FACTS: &[u8] = include_bytes!("../../../title.toml");
const BUNDLED_TABLES: &[u8] = include_bytes!("../../../bcpack-tables.bin");

/// The facts and tables are selected together, never mixed across sources.
pub struct Inputs {
    pub facts: Vec<u8>,
    pub tables: Vec<u8>,
}

pub fn inputs_from(folder: Option<&Path>) -> Inputs {
    if let Some(folder) = folder
        && let (Ok(facts), Ok(tables)) = (std::fs::read(folder.join("title.toml")), std::fs::read(folder.join("bcpack-tables.bin")))
    {
        return Inputs { facts, tables };
    }
    Inputs { facts: BUNDLED_FACTS.to_vec(), tables: BUNDLED_TABLES.to_vec() }
}

fn inputs() -> &'static Inputs {
    static INPUTS: OnceLock<Inputs> = OnceLock::new();
    INPUTS.get_or_init(|| inputs_from(folder().map(PathBuf::as_path)))
}

/// The folder the title's facts lie in, if there is one.
pub fn folder() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let named = std::env::var_os("VICTORY_TITLE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
        named.or_else(|| crate::Config::load().ok().map(|c| c.data_dir.join("title"))).filter(|d| d.is_dir())
    })
    .as_ref()
}

fn table() -> &'static toml::Table {
    static TABLE: OnceLock<toml::Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let Ok(text) = std::str::from_utf8(&inputs().facts) else { return toml::Table::new() };
        let mut table: toml::Table = text.parse().unwrap_or_else(|e| {
            eprintln!("Title facts could not be parsed ({e}); nothing is known of the title");
            toml::Table::new()
        });
        if let Some(more) = folder().and_then(|f| std::fs::read_to_string(f.join("more.toml")).ok()) {
            match more.parse::<toml::Table>() {
                Ok(more) => more.into_iter().for_each(|(key, value)| {
                    table.entry(key).or_insert(value);
                }),
                Err(e) => eprintln!("more.toml of the title folder could not be parsed ({e}); left out"),
            }
        }
        table
    })
}

/// The contents of a file beside `title.toml`.
pub fn file(name: &str) -> Option<Vec<u8>> {
    match name {
        "title.toml" => return Some(inputs().facts.clone()),
        "bcpack-tables.bin" => return Some(inputs().tables.clone()),
        _ => {}
    }
    std::fs::read(folder()?.join(name)).ok()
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
    fn bundled_pair_survives_missing_and_partial_local_input() {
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
}
