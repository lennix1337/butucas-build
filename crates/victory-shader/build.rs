//! Fingerprint of the translator's own source, for the shader cache key
//! (`victory-gpu`'s `shader_cache`): a rebuilt executable whose translator did
//! not change keeps its cached translations. Also lists every `VICTORY_*`
//! switch the translator reads, whose values join the key at run time.
//! Reads this crate's sources and build identity; writes only cargo directives.

use std::path::{Path, PathBuf};

mod build_sources;

/// FNV-1a, 64 bits, two lanes with different offsets: a mismatch only costs
/// a cache miss, so this need not be cryptographic.
fn fnv(state: &mut [u64; 2], bytes: &[u8]) {
    for &b in bytes {
        for (i, s) in state.iter_mut().enumerate() {
            *s ^= u64::from(b) ^ (i as u64 * 0x9e);
            *s = s.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn main() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = here.join("src");
    println!("cargo:rerun-if-changed=src");
    let mut list: Vec<PathBuf> = Vec::new();
    build_sources::files(&src, &mut list);
    list.sort();
    let test_only = build_sources::test_only(&src, &list);
    let mut state = [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64];
    for rel in ["build.rs", "build_sources.rs", "Cargo.toml", "../../Cargo.toml",
        "../../Cargo.lock", "../../rust-toolchain.toml"]
    {
        let path = here.join(rel);
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = std::fs::read(path).expect("translator identity input");
        fnv(&mut state, rel.as_bytes());
        fnv(&mut state, &(bytes.len() as u64).to_le_bytes());
        fnv(&mut state, &bytes);
    }
    let mut switches = std::collections::BTreeSet::new();
    for p in &list {
        // Watch excluded files too: a later source-loading change must
        // re-evaluate the certificate before producing another fingerprint.
        println!("cargo:rerun-if-changed={}", p.display());
        let rel = build_sources::name(&src, p);
        if test_only.contains(&rel) { continue; }
        let text = std::fs::read(p).expect("translator source");
        fnv(&mut state, rel.as_bytes());
        fnv(&mut state, &(text.len() as u64).to_le_bytes());
        fnv(&mut state, &text);
        if p.extension().is_none_or(|x| x != "rs") { continue; }
        let s = String::from_utf8_lossy(&text);
        let mut rest = &s[..];
        while let Some(at) = rest.find("\"VICTORY_") {
            let tail = &rest[at + 1..];
            let end = tail
                .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .unwrap_or(tail.len());
            if tail[end..].starts_with('"') {
                switches.insert(tail[..end].to_string());
            }
            rest = &tail[end..];
        }
    }
    println!("cargo:rustc-env=VICTORY_SHADER_SOURCE_HASH={:016x}{:016x}", state[0], state[1]);
    let joined: Vec<_> = switches.into_iter().collect();
    println!("cargo:rustc-env=VICTORY_SHADER_SWITCHES={}", joined.join(","));
}
