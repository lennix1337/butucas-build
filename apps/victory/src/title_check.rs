//! Offline setup check. No title bytes or build identifiers are printed or stored.

use anyhow::{Context, Result, ensure};
use std::path::Path;
use victory_formats::bcpack::Tables;

fn check_facts(text: &[u8], hash: blake3::Hash) -> Result<bool> {
    let text = std::str::from_utf8(text).context("title.toml is not UTF-8")?;
    let facts = text.parse::<toml::Table>().map_err(|_| anyhow::anyhow!("title.toml is not valid TOML"))?;
    ensure!(!facts.is_empty(), "title.toml is empty");
    let Some(build) = facts.get("image.build") else { return Ok(false) };
    ensure!(build.as_str().is_some_and(|s| s == hash.to_hex().as_str()), "title.toml describes a different executable build");
    Ok(true)
}

/// Checks the facts and tables in use (the executable's own, or a developer's override) against `exe`.
pub fn run(exe: &Path) -> Result<()> {
    let inputs = victory_core::title::inputs();
    Tables::parse(&inputs.tables).context("invalid BCPack table structure")?;
    ensure!(inputs.facts.len() <= 1024 * 1024, "title.toml is too large");
    let mut file = std::fs::File::open(exe).context("opening the selected executable")?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher)?;
    if check_facts(&inputs.facts, hasher.finalize())? {
        println!("Title facts: TOML and BCPack structure valid; executable build matches.");
    } else {
        println!("Title facts: TOML and BCPack structure valid; no executable build identifier supplied.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_reject_empty_malformed_and_wrong_build() {
        let hash = blake3::hash(b"synthetic image");
        assert!(check_facts(b"", hash).is_err());
        assert!(check_facts(b"x = [", hash).is_err());
        assert!(check_facts(b"\"image.build\" = 7", hash).is_err());
        let text = format!("\"image.build\" = \"{}\"", hash.to_hex());
        assert!(check_facts(text.as_bytes(), hash).unwrap());
        assert!(check_facts(text.as_bytes(), blake3::hash(b"different image")).is_err());
        assert!(!check_facts(b"feature = true", hash).unwrap());
    }
}
