//! Fingerprints the shader translator, so that cached translations
//! (`src/shader_cache.rs`) last until the translator itself changes and not
//! only until the next build of anything.

use std::path::{Path, PathBuf};

#[path = "../victory-shader/build_sources.rs"]
mod build_sources;

fn main() {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let crates = here.parent().expect("workspace crates directory");
    let root = crates.parent().expect("workspace root");
    // The translator, what it is built from, and the form entries are kept in.
    let mut all = vec![
        crates.join("victory-shader/Cargo.toml"),
        crates.join("victory-shader/build.rs"),
        crates.join("victory-shader/build_sources.rs"),
        here.join("build.rs"),
        here.join("src/shader_cache.rs"),
        root.join("Cargo.toml"),
        root.join("Cargo.lock"),
        root.join("rust-toolchain.toml"),
    ];
    let source = crates.join("victory-shader/src");
    println!("cargo:rerun-if-changed={}", source.display());
    let mut sources = Vec::new();
    build_sources::files(&source, &mut sources);
    let test_only = build_sources::test_only(&source, &sources);
    all.extend(sources);
    all.sort();
    let mut hash = blake3::Hasher::new();
    for path in &all {
        println!("cargo:rerun-if-changed={}", path.display());
        if path.starts_with(&source) && test_only.contains(&build_sources::name(&source, path)) {
            continue;
        }
        // Names and line endings as they are in every checkout.
        let name = build_sources::name(root, path);
        let raw = std::fs::read(path).expect("translator identity input");
        let bytes: Vec<u8> = raw.iter().enumerate().filter_map(|(i, &b)| {
            (b != b'\r' || raw.get(i + 1) != Some(&b'\n')).then_some(b)
        }).collect();
        hash.update(name.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=VICTORY_TRANSLATOR={}", hash.finalize().to_hex());
    dlss(root);
    streamline(root);
    nvapi(root);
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
