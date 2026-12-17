//! Shared by both translator fingerprint build scripts. A file is not
//! test-only because its name says so: prove the module edge and exclude
//! only audited files. Ambiguous source-loading syntax keeps every file.

use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}};

pub fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("translator source directory") {
        let entry = entry.expect("translator source entry");
        let path = entry.path();
        let ty = entry.file_type().expect("translator source file type");
        assert!(!ty.is_symlink(), "ambiguous translator source: {}", path.display());
        if ty.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

pub fn name(src: &Path, path: &Path) -> String {
    path.strip_prefix(src).expect("source under its root")
        .to_str().expect("UTF-8 source name").replace('\\', "/")
}

/// This is intentionally a narrow certificate, not a Rust parser. The
/// directly gated module must be declared once, with its exact cfg on the
/// preceding line. An explicitly pathed child is excluded only through an
/// already excluded parent. Check all external mod declarations and path
/// attributes, including non-test modules, for alternate loading edges.
pub fn test_only(src: &Path, paths: &[PathBuf]) -> BTreeSet<String> {
    let mut sources = BTreeMap::new();
    for p in paths.iter().filter(|p| p.extension().is_some_and(|e| e == "rs")) {
        let s = std::fs::read_to_string(p).expect("UTF-8 translator source");
        sources.insert(name(src, p), s);
    }
    excluded(&sources)
}

// An audited edge: (parent, module name, child file, immediately
// preceding attribute). All other files remain in the fingerprint.
const ROOTS: &[(&str, &str, &str, &str)] = &[
    ("emit/mod.rs", "compute_lod_tests", "emit/compute_lod_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "cube_lod_tests", "emit/cube_lod_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "diff_tests", "emit/diff_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "helper_lane_tests", "emit/helper_lane_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "filter3d_tests", "emit/filter3d_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "intersect_tests", "emit/intersect_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "permlane_tests", "emit/permlane_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "page_boundary_tests", "emit/page_boundary_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "probe_tests", "emit/probe_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "size_tests", "emit/size_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "valu_tests", "emit/valu_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "waterfall_tests", "emit/waterfall_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/mod.rs", "wave64_tests", "emit/wave64_tests.rs", "#[cfg(all(test, windows))]"),
    ("emit/bitcode/opt.rs", "vote_tests", "emit/bitcode/opt/vote_tests.rs", "#[cfg(test)]"),
    ("emit/lower.rs", "tests", "emit/lower/tests.rs", "#[cfg(test)]"),
    ("patch.rs", "decal_gpu_tests", "patch/decal_gpu_tests.rs", "#[cfg(all(test, windows))]"),
];

// Explicit paths in a test-only parent, relative to its containing directory.
const CHILDREN: &[(&str, &str, &str)] = &[
    ("emit/valu_tests.rs", "lds_sub_tests", "lds_sub_tests.rs"),
    ("emit/valu_tests.rs", "wave_local_tests", "wave_local_tests.rs"),
    ("emit/valu_tests.rs", "mesh_firstlane_tests", "mesh_firstlane_tests.rs"),
    ("emit/valu_tests.rs", "float_rewrite_tests", "float_rewrite_tests.rs"),
    ("emit/wave64_tests.rs", "paired_tests", "paired_tests.rs"),
    ("emit/bitcode/opt/vote_tests.rs", "gpu", "vote_gpu_tests.rs"),
    ("emit/bitcode/opt/vote_tests.rs", "undef", "vote_undef_tests.rs"),
    ("emit/bitcode/opt/vote_undef_tests.rs", "selects", "vote_undef_selects_tests.rs"),
];

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn has_word(s: &str, name: &str) -> bool {
    s.split(|c: char| !word(c)).any(|w| w == name)
}

// Scan attributes even if split over lines. We accept only simple literal
// #[path = "..."] at a known edge; cfg_attr(path=...), escaped paths and
// other attribute spelling are ambiguous. False positives only keep files.
fn attributes_ok(s: &str, path: &str) -> bool {
    for (at, _) in s.match_indices('#') {
        let tail = s[at + 1..].trim_start();
        // Comments between # and the attribute opener are unfamiliar.
        if tail.starts_with("/*") || tail.starts_with("//") { return false; }
        let tail = tail.strip_prefix('!').unwrap_or(tail).trim_start();
        if tail.starts_with("/*") || tail.starts_with("//") { return false; }
        let Some(body) = tail.strip_prefix('[') else { continue };
        // Inspect through the closing bracket; nested brackets can only
        // cause a conservative fallback. A path attribute itself has none.
        let Some(end) = body.find(']') else { return false };
        let attr = &body[..end];
        // cfg_attr can synthesize a path attribute. Only the crate's
        // known, path-free form is certified, including multiline variants.
        if has_word(attr, "cfg_attr") && attr != "cfg_attr(not(test), allow(dead_code))" {
            return false;
        }
        if !has_word(attr, "path") { continue; }
        let rest = &body[end + 1..];
        let next = rest.lines().nth(1).map(str::trim);
        let known = (path == "emit/lower.rs" &&
            ((attr == "path = \"intersect.rs\"" && next == Some("pub(super) mod intersect;"))
            || (attr == "path = \"rayquery.rs\"" && next == Some("mod rayquery;"))))
            || CHILDREN.iter().any(|&(parent, module, file)| {
                path == parent && attr == format!("path = \"{file}\"")
                    && next == Some(format!("mod {module};").as_str())
            });
        if !known { return false; }
    }
    true
}

fn excluded(sources: &BTreeMap<String, String>) -> BTreeSet<String> {
    // Map external module names to all their (parent, preceding attribute)
    // declarations. Unknown grammar, including multi-line declarations,
    // fails closed. Inline modules remain hashed as part of their file.
    let mut edges: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (path, text) in sources {
        if !attributes_ok(text, path) { return BTreeSet::new(); }
        let mut previous = "";
        for line in text.lines().map(str::trim) {
            // A line beginning with // could be the end of a multiline
            // string or block comment, with real code following it. Do
            // not treat such a line as proof that a loading token is inert.
            if line.starts_with("//") && (line.contains('"') || line.contains("*/"))
                && ["mod", "include", "include_bytes", "include_str", "concat_idents", "paste"]
                    .iter().any(|w| has_word(line, w))
            {
                return BTreeSet::new();
            }
            if !line.starts_with("//") {
                // Built-in file loading or identifier generation is outside
                // this certificate. Reject even an apparent non-code use.
                if ["include_bytes", "include_str", "concat_idents", "paste"]
                    .iter().any(|w| has_word(line, w))
                    || has_word(line, "include")
                        && line != "\"PSV0 must include exactly the reserved exchange scratch\");"
                {
                    return BTreeSet::new();
                }
                if has_word(line, "mod") {
                    let declaration = ["mod ", "pub mod ", "pub(crate) mod ", "pub(super) mod "]
                        .iter().find_map(|p| line.strip_prefix(*p));
                    let Some(declaration) = declaration else { return BTreeSet::new() };
                    let Some(module) = declaration.strip_suffix(';')
                        .or_else(|| declaration.strip_suffix('{').map(str::trim)) else {
                            return BTreeSet::new();
                        };
                    if module.is_empty() || !module.chars().all(word) {
                        return BTreeSet::new();
                    }
                    if declaration.ends_with(';') {
                        edges.entry(module).or_default().push((path, previous));
                    }
                }
            }
            previous = line;
        }
    }
    let unique = |module: &str, parent: &str, attr: &str| {
        let mut found = edges.iter().filter(|(m, _)| m.eq_ignore_ascii_case(module))
            .flat_map(|(_, e)| e.iter());
        found.next() == Some(&(parent, attr)) && found.next().is_none()
    };
    let mut out = BTreeSet::new();
    for &(parent, module, child, gate) in ROOTS {
        if unique(module, parent, gate) && sources.contains_key(child) {
            out.insert(child.to_owned());
        }
    }
    for &(parent, module, file) in CHILDREN {
        let child = format!("{}/{file}", parent.rsplit_once('/').unwrap().0);
        let stem = file.strip_suffix(".rs").unwrap();
        // A pathed child must not also be reachable via its default name.
        let alternate = stem != module && edges.keys().any(|m| m.eq_ignore_ascii_case(stem));
        if out.contains(parent) && unique(module, parent, &format!("#[path = \"{file}\"]"))
            && !alternate && sources.contains_key(&child)
        {
            out.insert(child);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> BTreeMap<String, String> {
        [
            ("emit/mod.rs", "#[cfg(all(test, windows))]\nmod valu_tests;\n#[cfg(all(windows, any(test, feature = \"host\")))]\npub mod host;"),
            ("emit/valu_tests.rs", "#[path = \"lds_sub_tests.rs\"]\nmod lds_sub_tests;"),
            ("emit/lds_sub_tests.rs", "fn test_body() {}"),
            ("emit/host.rs", "fn host_body() {}"),
        ].into_iter().map(|(p, s)| (p.to_owned(), s.to_owned())).collect()
    }

    #[test]
    fn gated_modules_and_children_only() {
        let mut sources = fixture();
        let expected = BTreeSet::from([
            "emit/valu_tests.rs".to_owned(), "emit/lds_sub_tests.rs".to_owned(),
        ]);
        assert_eq!(excluded(&sources), expected);
        sources.insert("emit/lds_sub_tests.rs".into(), "fn changed_test() {}".into());
        assert_eq!(excluded(&sources), expected);
        sources.insert("emit/mod.rs".into(), "#[cfg(any(test, feature = \"host\"))]\nmod valu_tests;".into());
        assert!(excluded(&sources).is_empty());
    }

    #[test]
    fn alternate_loaders_fail_closed() {
        for extra in [
            "mod valu_tests;",
            "mod VALU_TESTS;",
            "#[path = \"valu_tests.rs\"]\nmod different;",
            "#[cfg_attr(feature = \"host\", path = \"valu_tests.rs\")]\nmod different;",
            "mod\nvalu_tests;",
            "include!(\"valu_tests.rs\");",
            "mod /* ambiguous */ valu_tests;",
            "//\"#; mod valu_tests;",
            "// */ mod valu_tests;",
        ] {
            let mut sources = fixture();
            sources.insert("other.rs".into(), extra.into());
            assert!(excluded(&sources).is_empty(), "{extra}");
        }
        let mut sources = fixture();
        sources.insert("other.rs".into(), "mod lds_sub_tests;".into());
        assert_eq!(excluded(&sources), BTreeSet::from(["emit/valu_tests.rs".to_owned()]));
    }

    #[test]
    fn checkout_certificate_covers_only_audited_modules() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut paths = Vec::new();
        files(&src, &mut paths);
        let expected: BTreeSet<_> = ROOTS.iter().map(|&(_, _, p, _)| p.to_owned())
            .chain(CHILDREN.iter().map(|&(parent, _, file)| {
                format!("{}/{file}", parent.rsplit_once('/').unwrap().0)
            })).collect();
        assert_eq!(test_only(&src, &paths), expected);
    }
}
