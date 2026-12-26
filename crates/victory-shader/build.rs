//! Fingerprint of the translator, for the shader cache key (`victory-gpu`'s
//! `shader_cache`): a rebuilt executable whose translator did not change keeps
//! its translations. It takes the tokens of this crate's sources (a comment,
//! white space, documentation or a test changes nothing), the packages the
//! crate links, its manifest and the toolchain. Switches and title facts are
//! not in it: each translation records what it asked (`src/asked.rs`), and
//! this script refuses a build in which something is read past that door or
//! kept in a static of its own.
//! Reads this crate's sources and build identity; writes only cargo directives.

use std::path::{Path, PathBuf};

mod build_sources;

/// FNV-1a, 64 bits, two lanes with different offsets: a mismatch only costs
/// a cache miss, so this need not be cryptographic.
fn fnv(state: &mut [u64; 2], name: &str, bytes: &[u8]) {
    let len = (bytes.len() as u64).to_le_bytes();
    for &b in name.as_bytes().iter().chain(&[0]).chain(&len).chain(bytes) {
        for (i, s) in state.iter_mut().enumerate() {
            *s ^= u64::from(b) ^ (i as u64 * 0x9e);
            *s = s.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// Files that read the environment or files and are no part of a translation:
/// the door itself, the check of translations on a host's device and the DXIL
/// validator.
const PAST_THE_DOOR: [&str; 3] = ["asked.rs", "emit/host.rs", "emit/validator.rs"];

fn read(path: &Path) -> String {
    println!("cargo:rerun-if-changed={}", path.display());
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("translator identity input {}: {e}", path.display()))
}

/// The values of a manifest or lock, without its comments and layout.
fn table(text: &str) -> toml::Table {
    text.parse().expect("translator manifest parses")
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
    for name in ["build.rs", "build_sources.rs"] {
        let mut bytes = Vec::new();
        build_sources::feed(build_sources::tokens(&read(&here.join(name))), &mut bytes);
        fnv(&mut state, name, &bytes);
    }
    fnv(&mut state, "Cargo.toml", table(&read(&here.join("Cargo.toml"))).to_string().as_bytes());
    let linked = build_sources::linked(&read(&here.join("../../Cargo.lock")), "victory-shader");
    for package in &linked {
        fnv(&mut state, "lock", package.as_bytes());
    }
    // Of the workspace's manifest: how the linked packages are asked for, the
    // profiles and the patches.
    let workspace = table(&read(&here.join("../../Cargo.toml")));
    let names: Vec<&str> = linked.iter().filter_map(|p| p.split(' ').next()).collect();
    if let Some(all) = workspace.get("workspace").and_then(|w| w.get("dependencies")).and_then(toml::Value::as_table) {
        for (name, how) in all {
            let package = how.get("package").and_then(toml::Value::as_str).unwrap_or(name);
            if names.contains(&package) {
                fnv(&mut state, name, how.to_string().as_bytes());
            }
        }
    }
    for part in ["profile", "patch"] {
        fnv(&mut state, part, workspace.get(part).map(ToString::to_string).unwrap_or_default().as_bytes());
    }
    fnv(&mut state, "rust-toolchain.toml", table(&read(&here.join("../../rust-toolchain.toml"))).to_string().as_bytes());
    println!("cargo:rerun-if-env-changed=RUSTC");
    let rustc = std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .arg("-vV")
        .output()
        .expect("rustc says its version");
    fnv(&mut state, "rustc", &rustc.stdout);
    let mut switches = std::collections::BTreeSet::new();
    for p in &list {
        // Watch excluded files too: a later source-loading change must
        // re-evaluate the certificate before producing another fingerprint.
        println!("cargo:rerun-if-changed={}", p.display());
        let rel = build_sources::name(&src, p);
        if test_only.contains(&rel) { continue; }
        if p.extension().is_none_or(|x| x != "rs") {
            fnv(&mut state, &rel, &std::fs::read(p).expect("translator source"));
            continue;
        }
        let stream = build_sources::tokens(&std::fs::read_to_string(p).expect("translator source"));
        if !PAST_THE_DOOR.contains(&rel.as_str())
            && let Some(what) = build_sources::outside_the_door(stream.clone())
        {
            panic!("src/{rel}: `{what}` reads past src/asked.rs: the shader cache could serve a stale translation");
        }
        if !PAST_THE_DOOR.contains(&rel.as_str())
            && let Some(what) = build_sources::keeps_state(&rel, stream.clone())
        {
            panic!(
                "src/{rel}: `{what}` could keep an answer of src/asked.rs from the next program: \
                 make it a crate::asked::Memo or, if no translation is made from it, name it in KEPT (build_sources.rs)"
            );
        }
        if !PAST_THE_DOOR[1..].contains(&rel.as_str()) {
            build_sources::switches(stream.clone(), &mut switches);
        }
        let mut bytes = Vec::new();
        build_sources::feed(stream, &mut bytes);
        fnv(&mut state, &rel, &bytes);
    }
    println!("cargo:rustc-env=VICTORY_SHADER_SOURCE_HASH={:016x}{:016x}", state[0], state[1]);
    let joined: Vec<_> = switches.into_iter().collect();
    println!("cargo:rustc-env=VICTORY_SHADER_SWITCHES={}", joined.join(","));
}
