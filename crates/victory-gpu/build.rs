//! Fingerprints the form cached translations are kept in (`src/shader_cache.rs`,
//! its tokens); the translator's own fingerprint is `victory-shader`'s
//! `build.rs`. Also finds NVIDIA's SDKs.

use std::path::{Path, PathBuf};

// (the tokens of a file, shared with the translator's fingerprint)
#[allow(dead_code)]
#[path = "../victory-shader/build_sources.rs"]
mod build_sources;
#[path = "src/pipeline/replace/pack.rs"]
mod pack;

fn main() {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.parent().expect("workspace crates directory");
    let root = crates.parent().expect("workspace root");
    for path in [here.join("src/shader_cache.rs"), crates.join("victory-shader/build_sources.rs")] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let source = std::fs::read_to_string(here.join("src/shader_cache.rs")).expect("the cache's source");
    let mut tokens = Vec::new();
    build_sources::feed(build_sources::tokens(&source), &mut tokens);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VICTORY_CACHE_FORMAT={}", blake3::hash(&tokens).to_hex());
    dlss(root);
    streamline(root);
    nvapi(root);
    replace_pack();
}

/// The replacement programs the executable holds (`src/pipeline/replace.rs`). `VICTORY_REPLACE_PACK_DIR` is the
/// absolute path of the folder of compiled replacements (`shaders-replace/out`: a folder per group). Its programs
/// are compressed into `OUT_DIR`, never into the tree: they are derived from the title's shaders, so a build with
/// them is for the builder's own machine and is not handed out. Without the variable the pack is empty and the build
/// warns; with it, a folder that holds no program fails the build.
///
/// Cargo sees a changed file by its modification time alone, and a set copied or moved back keeps its old ones.
/// `VICTORY_REPLACE_PACK_STAMP` (any text; `scripts/pgo.sh` and `scripts/replace-pack.ps1` make it from the folder's
/// content) has the pack made again when it changes. A plain `cargo build` after such a restore needs the files
/// touched, or `cargo clean -p victory-gpu`.
fn replace_pack() {
    println!("cargo:rerun-if-env-changed=VICTORY_REPLACE_PACK_DIR");
    println!("cargo:rerun-if-env-changed=VICTORY_REPLACE_PACK_STAMP");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("replace_pack.bin");
    // The pack and the name a run's log gives it, so that the run need not read the whole of it to say which it has
    // (`none` for no pack: the capture scripts refuse such an executable by that name, `replace.rs` `PACK_MARK`).
    let keep = |pack: &[u8]| {
        let digest = blake3::hash(pack).to_hex();
        println!("cargo:rustc-env=VICTORY_REPLACE_PACK={}", if pack.is_empty() { "none" } else { &digest[..16] });
        std::fs::write(&out, pack).expect("the replacement pack");
    };
    let Some(dir) = std::env::var_os("VICTORY_REPLACE_PACK_DIR").filter(|d| !d.is_empty()).map(PathBuf::from) else {
        println!(
            "cargo::warning=no replacement programs in this build (VICTORY_REPLACE_PACK_DIR is not set): host ray \
             tracing takes the walks the translator reads (VICTORY_RT_AUTO=1, a default, after a preload; off \
             without them); the water program is not replaced"
        );
        keep(&[]);
        return;
    };
    assert!(dir.is_absolute(), "VICTORY_REPLACE_PACK_DIR must be an absolute path");
    // (a folder is scanned whole, so a program added later is seen too)
    println!("cargo:rerun-if-changed={}", dir.display());
    let programs = pack::read_folder(&dir).expect("VICTORY_REPLACE_PACK_DIR cannot be read");
    assert!(!programs.is_empty(), "VICTORY_REPLACE_PACK_DIR holds no program (<group>/<hash>.<stage>.dxil)");
    for p in &programs {
        for (extension, _) in &p.files.0 {
            println!("cargo:rerun-if-changed={}", dir.join(p.group).join(format!("{}.{extension}", p.name)).display());
        }
    }
    keep(&pack::write(&programs));
}

/// Optional, public NVIDIA NVAPI SDK (MIT). Keep the SDK external to the
/// repository; the SDK's original license must accompany any distributed build.
fn nvapi(root: &Path) {
    println!("cargo::rustc-check-cfg=cfg(nvapi)");
    println!("cargo:rerun-if-env-changed=VICTORY_NVAPI_SDK");
    let sdk = std::env::var_os("VICTORY_NVAPI_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("third_party/nvapi"));
    let lib = sdk.join("amd64/nvapi64.lib");
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rerun-if-changed={}", sdk.join("nvapi.h").display());
    println!("cargo:rerun-if-changed={}", sdk.join("nvapi_lite_common.h").display());
    let windows_x64 = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|v| v == "windows")
        && std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|v| v == "x86_64")
        && std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|v| v == "msvc");
    let ngx = std::env::var_os("VICTORY_DLSS_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("third_party/dlss"));
    if !windows_x64 || !ngx.join("lib/Windows_x86_64/x64/nvsdk_ngx_d.lib").is_file()
        || !lib.is_file() || !sdk.join("nvapi.h").is_file() || !sdk.join("License.txt").is_file() {
        return;
    }
    println!("cargo:rustc-link-search=native={}", sdk.join("amd64").display());
    println!("cargo:rustc-link-lib=static=nvapi64");
    println!("cargo:rustc-cfg=nvapi");
}

/// NVIDIA's Streamline SDK (DLSS Frame Generation, `src/fg.rs`): nothing is linked, its DLLs are loaded at
/// run time and only with `VICTORY_FRAME_GEN=1`. Where they are looked for by default: `third_party/streamline`
/// (`scripts/streamline/fetch.sh` puts them there), or the folder `VICTORY_STREAMLINE_SDK` names.
fn streamline(root: &Path) {
    println!("cargo:rerun-if-env-changed=VICTORY_STREAMLINE_SDK");
    let sdk = std::env::var_os("VICTORY_STREAMLINE_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("third_party/streamline"));
    println!("cargo:rustc-env=VICTORY_STREAMLINE_SDK={}", sdk.display());
}

/// NVIDIA's DLSS SDK, if the user fetched it (`scripts/dlss/fetch.sh` puts it
/// in `third_party/dlss`, or `VICTORY_DLSS_SDK` names another folder): its
/// static library is linked and `cfg(dlss)` turns `src/dlss.rs` on. Without
/// it the build is as before and `VICTORY_DLSS=1` says DLSS is not built in.
/// The SDK's license forbids putting it under an open-source license, and
/// this program is GPL: a build with it is for the user's own machine only.
fn dlss(root: &Path) {
    println!("cargo::rustc-check-cfg=cfg(dlss)");
    println!("cargo:rerun-if-env-changed=VICTORY_DLSS_SDK");
    let sdk = std::env::var_os("VICTORY_DLSS_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("third_party/dlss"));
    let lib = sdk.join("lib/Windows_x86_64/x64");
    println!("cargo:rerun-if-changed={}", lib.display());
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    if !windows || !lib.join("nvsdk_ngx_d.lib").is_file() {
        return;
    }
    println!("cargo:rustc-link-search=native={}", lib.display());
    // The variant for the dynamic C runtime, as Rust links it.
    println!("cargo:rustc-link-lib=static=nvsdk_ngx_d");
    println!("cargo:rustc-cfg=dlss");
    // Where the feature's DLL (`nvngx_dlss.dll`) is looked for by default.
    let dll = sdk.join("lib/Windows_x86_64/rel");
    println!("cargo:rustc-env=VICTORY_DLSS_DLL_DIR={}", dll.display());
}
