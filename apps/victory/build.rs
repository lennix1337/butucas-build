//! The `agility` feature: the exe exports `D3D12SDKVersion` and
//! `D3D12SDKPath` (see `src/agility.rs`), so the D3D12 runtime loads
//! Microsoft's Agility SDK from a `D3D12` folder next to the exe. Only the
//! Windows 10 build is made with it: a Windows 11 run of an exe with these
//! exports and no such folder fails to make a device (0x887E0003, measured
//! here), so the plain build must stay without them.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    replay_identity();
    let agility = std::env::var_os("CARGO_FEATURE_AGILITY").is_some();
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if agility && msvc {
        // DATA: they are variables the runtime reads, not functions.
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
    }
}

/// `VICTORY_REPLAY_IDENTITY`: a hash of the sources that run a recorded frame and time it, so that times measured by
/// two builds that differ elsewhere (the translator above all) can be compared and are not measured again
/// (`scripts/lab/resident.py`, the ledger).
fn replay_identity() {
    fn sources(folder: &Path, into: &mut Vec<PathBuf>) {
        println!("cargo:rerun-if-changed={}", folder.display());
        let mut all: Vec<PathBuf> = std::fs::read_dir(folder).expect("replay sources").flatten().map(|e| e.path()).collect();
        all.sort();
        for path in all {
            if path.is_dir() {
                sources(&path, into);
            } else {
                into.push(path);
            }
        }
    }
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let root = here.join("../..");
    let mut all = Vec::new();
    sources(&root.join("crates/victory-gpu/src/replay"), &mut all);
    for also in ["crates/victory-gpu/src/sampler.rs", "crates/victory-gpu/src/host/awake.rs", "apps/victory/src/replay.rs"] {
        all.push(root.join(also));
    }
    let mut hash = blake3::Hasher::new();
    for path in all {
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(&path).expect("replay source").replace("\r\n", "\n");
        hash.update(path.file_name().unwrap_or_default().as_encoded_bytes());
        hash.update(&(text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
    }
    println!("cargo:rustc-env=VICTORY_REPLAY_IDENTITY={}", &hash.finalize().to_hex()[..16]);
}
