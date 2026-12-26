//! What the title's own files say of its structure walks: which programs hold one, and which of
//! those this build gives host ray queries. A preload reads every file of the title, so it is the
//! one to say it ([`Found`]); [`super::cover`] takes the last record of the same translator,
//! switches and files. So a program a new version of the title brings is seen: nothing covers it,
//! and host ray tracing stays off.
//!
//! The record is `rt/walks.txt` of the cache folder: `key <translator and switches>`, a line
//! `file <bytes> <modified, ns> <path>` for each file a walking program was in and for the
//! executables beside them, and a line `walk <hash> queries|walks` a program.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use victory_shader::emit::{self, HostShader, sites};

/// Whether a translation traces the host's structures.
pub(crate) fn traced(shader: &HostShader) -> bool {
    shader.heap_structures || shader.root_srvs.iter().any(|&s| sites::is_rtas_slot(s))
}

/// The walking programs a preload has met so far, by hash, each with whether its translation
/// queries the host's structures, and the files they were in.
#[derive(Default)]
pub struct Found {
    programs: BTreeMap<u64, bool>,
    files: BTreeSet<PathBuf>,
}

/// Whether `container` holds a walking program, and with it its translation (made or read from
/// the cache as a run does): for [`Found::add`]. `None` for any other container. Any thread.
pub fn walking(container: &[u8]) -> Option<(u64, bool)> {
    if !sites::walks_structures(container) {
        return None;
    }
    let queries = crate::shader_cache::host_shader(container).is_ok_and(|s| traced(&s));
    Some((sites::hash(container), queries))
}

/// [`walking`] for a container whose translation panicked: it is not made again, and nothing
/// covers its walks.
pub fn walking_untranslated(container: &[u8]) -> Option<(u64, bool)> {
    sites::walks_structures(container).then(|| (sites::hash(container), false))
}

impl Found {
    /// A program [`walking`] found, in the file at `path`.
    pub fn add(&mut self, (hash, queries): (u64, bool), path: &Path) {
        *self.programs.entry(hash).or_insert(queries) &= queries;
        self.files.insert(path.to_path_buf());
    }

    /// Records what was found in the title's folders `roots`. Returns one line for the log.
    pub fn record(mut self, roots: &[PathBuf]) -> std::io::Result<String> {
        // (the executables too: a new version of the title brings a new one, whichever archive
        // its new programs are in)
        for root in roots {
            for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
                if entry
                    .path()
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                {
                    self.files.insert(entry.path());
                }
            }
        }
        let mut text = format!("key {}\n", key());
        for path in &self.files {
            if let Some((len, modified)) = stamp(path) {
                let _ = writeln!(text, "file {len} {modified} {}", path.display());
            }
        }
        for (hash, queries) in &self.programs {
            let _ = writeln!(
                text,
                "walk {hash:016x} {}",
                if *queries { "queries" } else { "walks" }
            );
        }
        let file = record_file().ok_or_else(|| std::io::Error::other("no cache folder"))?;
        let part = file.with_extension("part");
        std::fs::write(&part, text)?;
        std::fs::rename(&part, &file)?;
        let queries = self.programs.values().filter(|&&q| q).count();
        // (a program the replacements take is translated only for its interface)
        let (replaced, walks): (Vec<String>, Vec<String>) = self
            .programs
            .iter()
            .filter(|(_, q)| !**q)
            .map(|(h, _)| format!("{h:016x}"))
            .partition(|h| crate::pipeline::replace_covers(h));
        Ok(format!(
            "host ray tracing: {} programs of the title's files walk structures: {queries} translated with host \
             queries, {} taken by the replacement programs, {} left with their walks{}{}",
            self.programs.len(),
            replaced.len(),
            walks.len(),
            if walks.is_empty() { "" } else { ": " },
            walks.join(" ")
        ))
    }
}

/// A record made by this translator with these switches over files that are still the same.
pub(crate) struct Record {
    /// Each walking program's hash, and whether its translation queries the host's structures.
    pub(crate) programs: Vec<(u64, bool)>,
}

/// The last record, where it still holds.
pub(crate) fn current() -> Option<Record> {
    parse(
        &std::fs::read_to_string(record_file()?).ok()?,
        &key(),
        stamp,
    )
}

/// Whether there is such a record: a preload that skips the translation of the title's shaders
/// asks first.
pub fn recorded() -> bool {
    current().is_some()
}

fn parse(text: &str, key: &str, stamp: impl Fn(&Path) -> Option<(u64, u128)>) -> Option<Record> {
    let mut lines = text.lines();
    if lines.next()?.strip_prefix("key ")? != key {
        return None;
    }
    let mut programs = Vec::new();
    for line in lines {
        let (what, rest) = line.split_once(' ')?;
        match what {
            "file" => {
                let mut words = rest.splitn(3, ' ');
                let kept = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
                if stamp(Path::new(words.next()?))? != kept {
                    return None;
                }
            }
            "walk" => {
                let (hash, how) = rest.split_once(' ')?;
                programs.push((u64::from_str_radix(hash, 16).ok()?, how == "queries"));
            }
            _ => return None,
        }
    }
    Some(Record { programs })
}

fn stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), modified))
}

/// The translator's build, its switches and the title's facts it takes: what decides which walks
/// it reads.
fn key() -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(&emit::build_identity());
    hash.update(&emit::switch_values());
    hash.update(emit::title_key().as_bytes());
    hash.finalize().to_hex()[..16].to_owned()
}

fn record_file() -> Option<PathBuf> {
    Some(
        victory_core::Config::load()
            .ok()?
            .cache_subdir("rt")
            .ok()?
            .join("walks.txt"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // What guards against host ray tracing on over a walk nothing covers: a record of other
    // files, or of another translator, is not taken.
    #[test]
    fn a_record_holds_only_for_its_translator_and_files() {
        let text =
            "key k\nfile 5 7 a b\nwalk 000000000000000a queries\nwalk 000000000000000b walks\n";
        let same = |p: &Path| (p == Path::new("a b")).then_some((5, 7));
        assert_eq!(
            parse(text, "k", same).expect("current").programs,
            [(10, true), (11, false)]
        );
        assert!(parse(text, "other", same).is_none());
        assert!(parse(text, "k", |_| Some((6, 7))).is_none());
        assert!(parse(text, "k", |_| None).is_none());
    }
}
