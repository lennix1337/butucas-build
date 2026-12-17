//! Opt-in qualification of selected external, real graphics containers.
//! Never store title bytes or hashes in the repository.
#![cfg(windows)]

use victory_shader::emit::{self, validator::Validator};

#[test]
#[ignore = "requires a bounded external graphics corpus and Windows DXIL validator"]
fn selected_graphics_translate_in_exact_mode() {
    let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_EXACT_GRAPHICS_CORPUS").expect("external corpus"));
    victory_core::ensure_outside_repo(&dir).unwrap();
    assert_eq!(std::env::var("VICTORY_LANE_SPLIT").as_deref(), Ok("exact"));
    emit::set_host_max_wave(32);
    emit::set_host_nvidia(true);
    emit::set_host_rdna(false);
    let mut validator = Validator::load(Validator::default_path().as_deref()).unwrap();
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "cdxil")).collect();
    files.sort();
    assert!(!files.is_empty() && files.len() <= 32, "bounded selected corpus required");
    let mut failures = Vec::new();
    for path in files {
        let source = std::fs::read(&path).unwrap();
        match emit::translate(&source) {
            Ok(mut shader) => match validator.validate(&mut shader.dxil) {
                Ok(()) => println!("{}: exact translation + DXIL validation passed", path.display()),
                Err(e) => failures.push(format!("{}: {e}", path.display())),
            },
            Err(e) => failures.push(format!("{}: {e}", path.display())),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
