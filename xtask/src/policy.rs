//! Rule #1, statically: the repository only ever contains small text files
//! that we wrote. See docs/asset-policy.md.
//!
//! This is an allowlist, not a blocklist: a file passes only if its name is
//! on the list, it is not too big, it is text, and it does not smuggle data
//! inside text (long hex/base64 runs).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

// Upper bound for tracked text source files.
const MAX_FILE_SIZE: usize = 640 * 1024;
const MAX_ENCODED_RUN: usize = 512;

const ALLOWED_EXTENSIONS: &[&str] = &[
    "rs", "toml", "md", "txt", "lock", "yml", "yaml", "json", "hlsl", "hlsli", "ps1", "cmd", "sh",
    // (wprp: the Windows Performance Recorder profiles the capture scripts record with, XML of ours.)
    "py", "wprp", "js",
];
const ALLOWED_NAMES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    ".victory-root",
    "pre-commit",
    "pre-push",
    "LICENSE",
    "LICENSE-MIT",
    "LICENSE-APACHE",
];

/// Source kinds where a quoted hex string of 16, 32 or 64 digits is taken for a hash of the title's.
const HEX_CHECKED: &[&str] = &["rs", "ps1", "cmd", "toml"];
/// Quoted hex strings that are fine: placeholders and public test vectors, by exact value.
const HEX_ALLOWED: &[&str] = &["0123456789abcdef", "fedcba9876543210", "0011223344556677",
    // rpcrt4.rs: a made-up GUID of a test; PLAY.cmd: the checksum of Microsoft's Agility SDK package
    "1234abcd00ef4a5b80123456789abcde",
    "70a6d47d335b4a15180544c01a35b84474522a369dc582d85fe057313a3aeaa0", "900150983cd24fb0d6963f7d28e17f72"];

/// The compatibility inputs the owner approved, each by its exact path and the BLAKE3 digest of its exact content:
/// nothing else in the tree is exempt from the checks below. `title.toml` was extended and the files of `compat/` were
/// approved on 22/12/2026; the facts of the job pool and the node lock were added to it on 24/12/2026. (The digests are of files, not identities of the title's executable.)
const APPROVED: &[(&str, &str)] = &[
    ("title.toml", "d178b2ab373934f90e6e3cf4822a9eff1a96f9637efb8ebdf2393ad01faeba7b"),
    ("bcpack-tables.bin", "4945f5c501dd4b9524f980a1568c2bfce26ebd30748dc0225160f68ec346ae05"),
    ("compat/rt_sites.toml", "5e8f7e8a483bcbf07279b309cd8df6bf8e45e9fdcc9a5cb096139ecab149bb13"),
    ("compat/rt_walkers.txt", "a84ef04cc925c68f8ee3f0b939a73e0ac31ffb3a8bd4d9d155d5de99e9cb8bdf"),
    ("compat/subrender.toml", "f87b6f0d7343e636edb952aead2f59bb83bbd3c79703c507113b7ce100500af9"),
    ("compat/xess-camera-trace.txt", "c7d2e3c3c101ff2f8e18ba70c6caec4b096777ef155cd1577a8391e1ba03261a"),
    ("compat/xess-serial-trace.txt", "bb8c37f7b767ea39f78d45c53dde73ba34a808fb1fde4ff8616b9ef3693edabc"),
];

/// Signatures of formats that must never be committed.
const FORBIDDEN_MAGIC: &[(&[u8], &str)] = &[
    (b"MZ", "PE executable"),
    (b"DXBC", "shader container"),
    (b"DDS ", "DDS texture"),
    (b"RIFF", "RIFF (audio/video)"),
    (b"BC\xC0\xDE", "LLVM bitcode"),
    (b"Microsoft C/C++ MSF", "PDB"),
    (b"!<arch>", "library archive"),
    (b"PK\x03\x04", "zip"),
    (b"7z\xBC\xAF", "7-zip"),
    (b"MSCF", "cabinet"),
    (b"\xD0\xCF\x11\xE0", "MSI/OLE"),
];

pub fn run(root: &Path, staged: bool) -> Result<()> {
    let files = list_files(root, staged)?;
    let mut violations = Vec::new();
    for path in &files {
        let content = if staged {
            let out = Command::new("git")
                .args(["show", &format!(":{path}")])
                .current_dir(root)
                .output()?;
            if !out.status.success() {
                continue; // deleted in the index
            }
            out.stdout
        } else {
            match std::fs::read(root.join(path)) {
                Ok(c) => c,
                Err(_) => continue,
            }
        };
        for problem in check(path, &content) {
            violations.push(format!("{path}: {problem}"));
        }
    }
    if !staged {
        let pages: String = INDEX_PAGES.iter().filter_map(|p| std::fs::read_to_string(root.join(p)).ok()).collect();
        for path in unlinked_findings(&files, &pages) {
            violations.push(format!("{path}: linked from none of {INDEX_PAGES:?}: nobody will find it, and it will be done again"));
        }
    }
    if violations.is_empty() {
        println!("asset policy: {} files ok", files.len());
        return Ok(());
    }
    for v in &violations {
        eprintln!("POLICY: {v}");
    }
    bail!(
        "{} asset-policy violation(s). Nothing from the game may be committed; \
         see docs/asset-policy.md",
        violations.len()
    )
}

/// The pages a session reads to learn what was already tried.
const INDEX_PAGES: [&str; 2] = ["docs/start-here.md", "docs/tried.md"];

/// The findings pages that no index page (`pages`, their text) links.
fn unlinked_findings<'a>(files: &'a [String], pages: &str) -> Vec<&'a str> {
    files
        .iter()
        .filter(|path| {
            path.strip_prefix("docs/").is_some_and(|name| {
                name.starts_with("findings-") && name.ends_with(".md") && !pages.contains(&format!("({name})"))
            })
        })
        .map(String::as_str)
        .collect()
}

fn list_files(root: &Path, staged: bool) -> Result<Vec<String>> {
    let git = |args: &[&str]| -> Result<Option<Vec<String>>> {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .context("running git")?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(
            out.stdout
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
                .collect(),
        ))
    };
    if staged {
        return git(&[
            "diff",
            "--cached",
            "--name-only",
            "--diff-filter=ACMR",
            "-z",
        ])?
        .context("--staged needs a git repository");
    }
    if let Some(mut tracked) = git(&[
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ])? {
        tracked.sort();
        tracked.dedup();
        return Ok(tracked);
    }
    // Not a git repository: walk everything except build output.
    Ok(walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some("target" | ".git")))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            e.path()
                .strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .collect())
}

/// All problems with one file. Pure, for testing.
pub fn check(path: &str, content: &[u8]) -> Vec<String> {
    // Exact paths and exact content: no exemption for arbitrary files, names or updated blobs.
    if let Some((_, digest)) = APPROVED.iter().find(|(approved, _)| *approved == path) {
        return if blake3::hash(content).to_hex().as_str() == *digest {
            Vec::new()
        } else {
            vec!["compatibility input differs from the approved digest".to_owned()]
        };
    }
    let mut problems = Vec::new();
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    let allowed = ALLOWED_NAMES.contains(&name)
        || ext
            .as_deref()
            .is_some_and(|e| ALLOWED_EXTENSIONS.contains(&e));
    if !allowed {
        problems.push("file type not on the allowlist".to_owned());
    }
    if content.len() > MAX_FILE_SIZE {
        problems.push(format!(
            "{} bytes exceeds the {MAX_FILE_SIZE}-byte limit",
            content.len()
        ));
    }
    for (magic, what) in FORBIDDEN_MAGIC {
        if content.starts_with(magic) {
            problems.push(format!("looks like a {what}"));
        }
    }
    if content.contains(&0) {
        problems.push("binary content (NUL bytes)".to_owned());
    } else if let Some(run) = longest_encoded_run(content)
        && run > MAX_ENCODED_RUN
    {
        problems.push(format!("{run}-character hex/base64 run (embedded data?)"));
    } else if let Some(hit) = ext.as_deref().filter(|e| HEX_CHECKED.contains(e)).and_then(|_| quoted_hash(content)) {
        problems.push(format!("quoted {}-digit hex string (a hash of the title's?): {hit}", hit.len()));
    } else {
        let digits = longest_hex_literal_run(content);
        if digits > MAX_ENCODED_RUN {
            problems.push(format!(
                "{digits} hex digits in one run of \\x/0x literals (embedded data?)"
            ));
        }
    }
    problems
}

/// The first quoted string of exactly 16, 32 or 64 hex digits that is not an allowed placeholder: the shape of a
/// program hash or build identity, which belongs in the title folder.
fn quoted_hash(content: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?;
    for line in text.lines() {
        for quoted in line.split(['"', '\'']).skip(1).step_by(2) {
            let same = quoted.bytes().all(|b| Some(b) == quoted.bytes().next());
            if matches!(quoted.len(), 16 | 32 | 64)
                && quoted.bytes().all(|b| b.is_ascii_hexdigit())
                && !same
                && !HEX_ALLOWED.contains(&quoted)
                && !APPROVED.iter().any(|(_, digest)| *digest == quoted)
            {
                return Some(quoted.to_owned());
            }
        }
    }
    None
}

/// Longest run of characters that could be hex or base64 payload.
fn longest_encoded_run(content: &[u8]) -> Option<usize> {
    let is_payload = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
    content.split(|b| !is_payload(b)).map(<[u8]>::len).max()
}

/// Most hex digits in `\xNN` escapes or `0x` literals with only commas,
/// whitespace or backslashes between them: a byte string or `xxd -i` array,
/// which `longest_encoded_run` sees as many 3- or 4-character runs.
/// shortcut: decimal arrays (`[77, 90, ...]`) still pass, add a literal count if one shows up.
fn longest_hex_literal_run(content: &[u8]) -> usize {
    let (mut i, mut run, mut longest) = (0, 0, 0);
    while i < content.len() {
        match &content[i..] {
            [b'\\' | b'0', b'x' | b'X', rest @ ..] => {
                let len = rest
                    .iter()
                    .take_while(|b| b.is_ascii_hexdigit() || **b == b'_')
                    .count();
                run += rest[..len].iter().filter(|b| b.is_ascii_hexdigit()).count();
                longest = longest.max(run);
                // Skip a type suffix such as `u8` or `u32`.
                let suffix = rest[len..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                i += 2 + len + suffix;
            }
            [b, ..] if matches!(b, b',' | b'\\') || b.is_ascii_whitespace() => i += 1,
            _ => {
                run = 0;
                i += 1;
            }
        }
    }
    longest
}

#[cfg(test)]
mod tests {
    use super::{APPROVED, check};

    /// Enforces the policy wherever tests run, even in clones without the hook.
    #[test]
    fn repository_passes_policy() {
        super::run(&crate::workspace_root(), false).unwrap();
    }

    #[test]
    fn accepts_source() {
        assert!(check("crates/x/src/lib.rs", b"fn main() {}\n").is_empty());
        assert!(check("scripts/capture/report.py", b"print('ok')\n").is_empty());
        assert!(check(".gitignore", b"/target/\n").is_empty());
        assert!(check(".githooks/pre-commit", b"#!/bin/sh\n").is_empty());
    }

    #[test]
    fn rejects_game_like_files() {
        assert!(!check("assets/tex.dds", b"DDS \x7c\0\0\0").is_empty());
        assert!(
            !check("notes.txt", b"MZ\x90\0").is_empty(),
            "magic wins over extension"
        );
        assert!(
            !check("data.bin", b"hello").is_empty(),
            "extension not allowed"
        );
        assert!(
            !check("a.rs", &vec![b'a'; 600 * 1024]).is_empty(),
            "too big"
        );
    }

    #[test]
    fn only_exact_approved_inputs_are_exempt() {
        let facts = include_bytes!("../../title.toml");
        let tables = include_bytes!("../../bcpack-tables.bin");
        assert!(check("title.toml", facts).is_empty());
        assert!(check("bcpack-tables.bin", tables).is_empty());
        assert!(!check("title.toml", b"other").is_empty());
        assert!(!check("bcpack-tables.bin", b"other").is_empty());
        assert!(!check("other/bcpack-tables.bin", tables).is_empty());
        assert!(!check("other/title.toml", facts).is_empty());
    }

    #[test]
    fn every_approved_input_is_held_to_its_path_and_content() {
        for (path, _) in APPROVED {
            let content = std::fs::read(crate::workspace_root().join(path)).unwrap();
            assert!(check(path, &content).is_empty(), "{path}");
            let mut changed = content.clone();
            changed.push(b'\n');
            assert!(!check(path, &changed).is_empty(), "a changed {path} passed");
            assert!(!check(&format!("other/{path}"), b"other").iter().any(|p| p.contains("approved digest")), "{path}");
        }
        // Nothing else in the folder of the inputs is exempt.
        assert!(!check("compat/more.bin", b"other").is_empty());
    }

    #[test]
    fn rejects_a_quoted_hash_but_not_placeholders() {
        let hash = "ab12".repeat(8);
        assert!(!check("src/a.rs", format!("let h = \"{hash}\";").as_bytes()).is_empty());
        assert!(check("src/a.rs", b"let h = \"0123456789abcdef\";").is_empty());
        assert!(check("src/a.rs", format!("let h = \"{}\";", "0".repeat(32)).as_bytes()).is_empty());
    }

    #[test]
    fn rejects_data_smuggled_into_text() {
        let blob = format!("const DATA: &str = \"{}\";", "A1".repeat(400));
        assert!(!check("src/blob.rs", blob.as_bytes()).is_empty());
    }

    /// Synthetic bytes, never game data.
    fn synthetic(n: u32) -> impl Iterator<Item = u32> {
        (0..n).map(|i| (i * 37 + 11) % 256)
    }

    #[test]
    fn rejects_data_smuggled_as_an_escaped_byte_string() {
        // 4096 bytes as one unbroken `\xNN` hex run, the shape a byte-string
        // literal of copied data takes.
        let esc: String = synthetic(4096).map(|b| format!("\\x{b:02x}")).collect();
        let src = format!("pub const DATA: &[u8] = b\"{esc}\";\n");
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of \\x-escaped hex passed",
            src.len()
        );
    }

    #[test]
    fn rejects_data_smuggled_as_a_hex_byte_array() {
        // `xxd -i` style: 4096 bytes as hex literals.
        let lits: Vec<String> = synthetic(4096).map(|b| format!("0x{b:02x}")).collect();
        let src = format!("pub const DATA: [u8; 4096] = [{}];\n", lits.join(", "));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of hex array passed",
            src.len()
        );
        // A short constant table, like the 16-entry ones in the tree, stays legal.
        let table: Vec<String> = synthetic(16).map(|w| format!("0x{w:08x}_u32")).collect();
        let src = format!(
            "const T: [u32; 16] = [\n    {},\n];\n",
            table.join(",\n    ")
        );
        assert!(check("src/table.rs", src.as_bytes()).is_empty());
    }
}
