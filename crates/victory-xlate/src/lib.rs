//! The translator's side of `victory replay --retranslate`, with nothing of the D3D12 layer: a capture's
//! title shaders translated again into a folder `--shaders` takes. `xlate` (this crate's executable) is
//! it alone, so that an idea in `victory-shader` needs no new `victory.exe`; `victory` calls the same
//! code, so both write the same bytes (when both have the `diagnostics` feature, as a replay needs).

use std::borrow::Cow;
use std::path::PathBuf;

use anyhow::{Context, Result};
use victory_game::sgd5;
use victory_shader::Container;

/// What a capture holds: the recorder's own file, read where it is defined. Included, not depended on:
/// the recorder's crate is the whole D3D12 layer.
#[allow(dead_code)]
#[path = "../../victory-gpu/src/replay/wire.rs"]
mod capture;
// What stands beside a set's programs (interfaces, settings, digests), for a game that watches the folder: the layer's
// own file too, which needs the translator alone.
#[path = "../../victory-gpu/src/shader_set.rs"]
#[allow(dead_code)]
mod shader_set;

/// Paths given on the command line, or the configured game + test titles.
pub fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let cfg = victory_core::Config::load()?;
    let all: Vec<PathBuf> = cfg.game_dir.into_iter().chain(cfg.test_titles).collect();
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see victory.example.toml)"
    );
    Ok(all)
}

/// Files above this size are skipped (read whole into memory for now).
pub const MAX_FILE: u64 = 2 << 30;

/// A shader container in a file: as is, or packed in an SGD5 record.
pub enum Source<'a> {
    Raw { offset: usize, data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    pub fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data, .. } => Some(Cow::Borrowed(data)),
            Source::Packed(r) => r.unpack().map(Cow::Owned),
        }
    }

    /// The container's size.
    pub fn size(&self) -> usize {
        match self {
            Source::Raw { data, .. } => data.len(),
            Source::Packed(r) => r.unpacked_size,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Source::Raw { offset, .. } => format!("@{offset:#x}"),
            Source::Packed(r) => format!("@{:#x} {}", r.offset, r.name.unwrap_or("?")),
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is (the
/// executable keeps some records uncompressed), found by its magic.
pub fn sources(data: &[u8]) -> Vec<Source<'_>> {
    let mut out: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(data) {
        out.extend(sgd5::records(data).map(Source::Packed));
    }
    let raw = memchr::memmem::find_iter(data, b"DXBC")
        .filter_map(|offset| {
            let tail = &data[offset..];
            // DXBC total size, validated below. Hash the container, not the
            // rest of its carrier, so offline warming uses the runtime key.
            let size = u32::from_le_bytes(tail.get(0x18..0x1c)?.try_into().ok()?) as usize;
            let data = tail.get(..size)?;
            Container::parse(data).ok()?;
            Some(Source::Raw { offset, data })
        });
    out.extend(raw);
    out
}

/// Use the requested offline translation target or the caller's defaults.
pub fn configure_host(default_wave: u32, default_rdna: bool) {
    // An explicitly requested NVIDIA target has its own defaults. Never
    // infer the vendor from wave size (other GPUs can also have wave32).
    let nvidia = std::env::var_os("VICTORY_HOST_NVIDIA").is_some_and(|v| v == "1");
    let wave = ["VICTORY_HOST_MAX_WAVE", "VICTORY_HOST_WAVE"].into_iter()
        .find_map(|name| std::env::var(name).ok().and_then(|v| v.trim().parse().ok()))
        .unwrap_or(if nvidia { 32 } else { default_wave });
    let rdna = std::env::var_os("VICTORY_HOST_RDNA").map_or(default_rdna && !nvidia, |v| v == "1");
    victory_shader::emit::set_host_max_wave(wave);
    victory_shader::emit::set_host_rdna(rdna);
    victory_shader::emit::set_host_nvidia(nvidia);
}

/// The stage and hash by which the runtime names each of the title's shaders
/// in a capture.
fn title_shaders(folder: &std::path::Path) -> Result<std::collections::BTreeSet<(String, String)>> {
    let frame = capture::Frame::read(&capture::find(folder)?.join("frame.bin"))?;
    let mut all = std::collections::BTreeSet::new();
    for p in &frame.pipelines {
        for part in &p.parts {
            if let capture::Part::Code { blob, .. } = part
                && let Some(hash) = p.title_hash(*blob)
            {
                let at = p.name.find(hash).unwrap_or(0);
                let stage = p.name[..at].trim_end().rsplit(['[', ' ']).next().unwrap_or("");
                all.insert((stage.to_owned(), hash.to_owned()));
            }
        }
    }
    Ok(all)
}

/// Translates the capture's shaders into `into`: `victory replay --retranslate` and `xlate` are both this.
/// The translator's switches are read from the environment, as ever. `targets` empty: every program.
pub fn retranslate(folder: &std::path::Path, into: &std::path::Path, view_limit: u32, raw_views: u32, index_tables: u32, targets: &[String]) -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // First, before anything here can fail: a game watching the folder (`VICTORY_AB_SHADERS`) stops
    // comparing what was there, and no result of it stays to be read as this translation's.
    let settings = into.join(shader_set::SETTINGS_FILE);
    for old in [&settings, &into.join(shader_set::RESULT_FILE)] {
        match std::fs::remove_file(old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).with_context(|| format!("removing {}", old.display())),
            _ => {}
        }
    }
    // --shaders replaces DXIL alone; the recorded signatures and root
    // constants are not translated anew. A new host word can move the
    // other host words even when it fits in the original rounded size.
    anyhow::ensure!(
        !std::env::var_os("VICTORY_USER_ZERO").is_some_and(|v| v == "1"),
        "VICTORY_USER_ZERO changes user-data bindings; use a fresh runtime capture with the workaround enabled, not --retranslate"
    );
    let mut wanted = title_shaders(folder)?;
    if !targets.is_empty() {
        let targets = capture::exact_shader_hashes(targets)?;
        for hash in &targets {
            anyhow::ensure!(wanted.iter().any(|(_, h)| h == hash), "requested title shader {hash} is not in the capture");
        }
        wanted.retain(|(_, hash)| targets.contains(hash));
    }
    let kept = capture::find(folder)?.with_file_name("containers");
    std::fs::create_dir_all(&kept)?;
    std::fs::create_dir_all(into)?;
    let mut missing: std::collections::HashSet<&str> = wanted
        .iter()
        .map(|w| w.1.as_str())
        .filter(|h| !kept.join(format!("{h}.cdxil")).exists())
        .collect();
    // What an earlier search did not find is not searched for again while the title's files are the same: a
    // search reads them all, most of a minute, and some of a frame's programs are in none of them. Asked
    // for by name, a program is searched for.
    let unfound = kept.join("not-found.txt");
    let mut files = if missing.is_empty() { Walk::default() } else { walk(&default_paths(Vec::new())?) };
    let known = read_unfound(&unfound, &files.print);
    let skipped = if targets.is_empty() {
        let before = missing.len();
        missing.retain(|h| !known.contains(*h));
        before - missing.len()
    } else {
        0
    };
    if skipped != 0 {
        println!("{skipped} containers an earlier search did not find are not searched for ({})", unfound.display());
    }
    let mut read = 0;
    if !missing.is_empty() {
        println!("{} of {} containers are looked for in the title's files", missing.len(), wanted.len());
        for (path, size) in &files.files {
            if missing.is_empty() || *size > MAX_FILE {
                continue;
            }
            let data = match std::fs::read(path) {
                Ok(data) => data,
                Err(e) => {
                    println!("not searched: {}: {e}", path.display());
                    files.whole = false;
                    continue;
                }
            };
            read += 1;
            for source in sources(&data) {
                let Some(bytes) = source.bytes() else { continue };
                let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
                if missing.remove(hash.as_str()) {
                    std::fs::write(kept.join(format!("{hash}.cdxil")), &bytes[..])?;
                }
            }
        }
    }
    println!("{} containers not found", missing.len() + skipped);
    anyhow::ensure!(targets.is_empty() || missing.is_empty(), "requested shader containers not found: {missing:?}");
    // Only a search that saw every file says a program is in none: one that could not read a file, or read
    // none at all, would have it left out until the files change.
    if targets.is_empty() && !missing.is_empty() && files.whole && read != 0 {
        let mut all = known;
        all.extend(missing.iter().map(|h| (*h).to_owned()));
        write_unfound(&unfound, &files.print, &all)?;
    }
    configure_host(64, true);
    victory_shader::emit::set_view_heap_limit(view_limit);
    victory_shader::emit::set_raw_views(raw_views);
    victory_shader::emit::set_index_tables(index_tables);
    // The longest first, by what each took before: one program can take as long as all the others together
    // on their processors, and one begun late is waited for alone. (The order changes nothing of what is written.)
    let costs_file = kept.join("costs.txt");
    let mut costs = read_costs(&costs_file);
    let mut all: Vec<_> = wanted.iter().collect();
    all.sort_by_key(|(_, hash)| std::cmp::Reverse(costs.get(hash).copied().unwrap_or(u32::MAX)));
    let took = std::sync::Mutex::new(Vec::<(String, u32)>::new());
    // `VICTORY_SHADER_CENSUS=<file>`: one line per translated program, its hash and its
    // instructions by kind (`emit::census::KINDS`), written after the run.
    let census = std::sync::Mutex::new(Vec::<String>::new());
    let origins = std::sync::Mutex::new(Vec::<String>::new());
    let next = AtomicUsize::new(0);
    // Beside each program its interface, and last of all the settings with the programs written:
    // what a game watching the folder takes it in by. Without the file the set is not a whole one,
    // and a `.dxil` it does not list (an earlier translation's) is not of the set.
    let written = std::sync::Mutex::new(Vec::<(String, String)>::new());
    let started = std::time::Instant::now();
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            s.spawn(|| {
                while let Some((stage, hash)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let Ok(bytes) = std::fs::read(kept.join(format!("{hash}.cdxil"))) else { continue };
                    let began = std::time::Instant::now();
                    // (named, as the game translates it: the switches that pick programs by hash ask who this is)
                    let translated = victory_shader::emit::with_shader(hash, || victory_shader::emit::translate(&bytes));
                    let millis = u32::try_from(began.elapsed().as_millis()).unwrap_or(u32::MAX);
                    took.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((hash.clone(), millis));
                    match translated {
                        Ok(t) => {
                            if let Some(c) = victory_shader::emit::census::take(&t.dxil) {
                                let mut line = format!("{hash}\t{stage}");
                                for (name, n) in victory_shader::emit::census::KINDS.iter().zip(c.counts) {
                                    line.push_str(&format!("\t{name}={n}"));
                                }
                                for (name, o) in &c.origins {
                                    origins.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("{hash}\t{name}\t{}\t{}\t{}\t{}\t{}", o[0], o[1], o[2], o[3], o[4]));
                                }
                                census.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line);
                            }
                            let iface = std::fs::write(into.join(format!("{hash}.iface")), shader_set::interface(&t));
                            // (`VICTORY_MESH_COMPUTE`: the compute form beside it, else none of an earlier run stays)
                            let compute = into.join(format!("{hash}.cs.dxil"));
                            let both = match &t.mesh_compute {
                                Some(forms) => std::fs::write(compute, &forms.code),
                                None => std::fs::remove_file(compute).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
                            };
                            if iface.is_ok() && both.is_ok() && std::fs::write(into.join(format!("{hash}.dxil")), &t.dxil).is_ok() {
                                let line = (hash.clone(), shader_set::digest(&t.dxil));
                                written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line);
                            }
                        }
                        Err(e) => println!("{stage} {hash}: {e}"),
                    }
                }
            });
        }
    });
    if let Some(path) = std::env::var_os("VICTORY_SHADER_CENSUS") {
        let mut lines = census.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        lines.sort();
        let mut o = origins.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.sort();
        let mut by = std::path::PathBuf::from(&path).into_os_string();
        by.push(".origins");
        std::fs::write(by, o.join("\n") + "\n")?;
        std::fs::write(path, lines.join("\n") + "\n")?;
    }
    costs.extend(took.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner));
    let text: String = costs.iter().map(|(hash, millis)| format!("{hash} {millis}\n")).collect();
    // (A hint and no more: a run that cannot write it is as good a run.)
    let _ = std::fs::write(&costs_file, text);
    // (`VICTORY_LEGACY_MUL_COUNT`: where each counter is, and the programs, beside the set they belong to)
    #[cfg(feature = "diagnostics")]
    {
        let (sites, programs) = victory_shader::emit::mul_count::take();
        if !sites.is_empty() {
            std::fs::write(into.join("mul-sites.tsv"), sites.join("\n") + "\n")?;
            let listings = into.join("mul-ir");
            std::fs::create_dir_all(&listings)?;
            for (hash, listing) in programs {
                std::fs::write(listings.join(format!("{hash}.tsv")), listing)?;
            }
            println!("{} sites of the legacy multiply counted", sites.len());
        }
    }
    let written = written.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    let done = written.len();
    println!("{} of {} shaders translated, {:.1} s", done, all.len(), started.elapsed().as_secs_f64());
    anyhow::ensure!(targets.is_empty() || done == all.len(), "not every requested shader was translated and written");
    // (not after a failure above: a program asked for would still be the one of an earlier attempt)
    // (by rename, so that no look at the folder finds half a list)
    let part = settings.with_extension("tmp");
    std::fs::write(&part, shader_set::manifest(&shader_set::settings(), &written))?;
    std::fs::rename(&part, &settings)?;
    Ok(())
}

/// Milliseconds each program of a capture took to translate, as [`retranslate`] last saw it.
fn read_costs(file: &std::path::Path) -> std::collections::BTreeMap<String, u32> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ')).filter_map(|(h, ms)| Some((h.to_owned(), ms.parse().ok()?))).collect()
}

/// The files of the folders [`retranslate`] searches, seen from their metadata alone (milliseconds).
#[derive(Default)]
struct Walk {
    /// Each file and its size, in the order searched.
    files: Vec<(PathBuf, u64)>,
    /// A digest of the folders and of each file's path, size and time of change.
    print: String,
    /// No folder or file was passed over for an error.
    whole: bool,
}

fn walk(roots: &[PathBuf]) -> Walk {
    let mut seen = blake3::Hasher::new();
    let (mut files, mut whole) = (Vec::new(), true);
    for root in roots {
        seen.update(root.as_os_str().as_encoded_bytes()).update(&[0]);
        for entry in walkdir::WalkDir::new(root).sort_by_file_name() {
            let entry = entry.and_then(|e| e.metadata().map(|m| (e, m)));
            let (entry, meta) = match entry {
                Ok(found) => found,
                Err(e) => {
                    println!("not searched: {e}");
                    whole = false;
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let changed = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
            seen.update(entry.path().as_os_str().as_encoded_bytes()).update(&[0]);
            seen.update(&meta.len().to_le_bytes()).update(&changed.as_nanos().to_le_bytes());
            files.push((entry.into_path(), meta.len()));
        }
    }
    Walk { files, print: seen.finalize().to_hex().to_string(), whole }
}

/// The list of [`retranslate`]'s searches: the print of the files searched on its first line, then a hash a
/// line. A list of other files, or of the same ones since changed, says nothing.
fn read_unfound(file: &std::path::Path, print: &str) -> std::collections::BTreeSet<String> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut lines = text.lines();
    if lines.next() != Some(print) {
        return Default::default();
    }
    lines.map(str::to_owned).collect()
}

fn write_unfound(file: &std::path::Path, print: &str, hashes: &std::collections::BTreeSet<String>) -> Result<()> {
    let mut text = format!("{print}\n");
    for h in hashes {
        text.push_str(h);
        text.push('\n');
    }
    std::fs::write(file, text)?;
    Ok(())
}

#[cfg(test)]
mod unfound_tests {
    #[test]
    fn a_list_says_nothing_once_the_files_change() {
        let dir = tempfile::tempdir().unwrap();
        let (file, title) = (dir.path().join("not-found.txt"), dir.path().join("title"));
        std::fs::create_dir(&title).unwrap();
        std::fs::write(title.join("a"), b"1").unwrap();
        let before = super::walk(std::slice::from_ref(&title));
        assert!(before.whole && before.files.len() == 1);
        let hashes = ["0123456789abcdef".to_owned()].into_iter().collect();
        super::write_unfound(&file, &before.print, &hashes).unwrap();
        assert_eq!(super::read_unfound(&file, &super::walk(std::slice::from_ref(&title)).print), hashes);
        std::fs::write(title.join("a"), b"12").unwrap();
        assert!(super::read_unfound(&file, &super::walk(std::slice::from_ref(&title)).print).is_empty());
        assert!(super::read_unfound(&file, "").is_empty());
        assert!(!super::walk(&[dir.path().join("absent")]).whole);
    }
}

#[cfg(test)]
mod tests {
    use super::sources;

    #[test]
    fn embedded_containers_keep_runtime_hashes() {
        // A 32-byte DXBC with no parts; the scan should not add carrier bytes.
        let shader = b"DXBC\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\0\0\0\x20\0\0\0\0\0\0\0";
        let first = [b"MZ".as_slice(), shader, b"first suffix"].concat();
        let second = [b"PE header".as_slice(), shader, b"other suffix", b"DXBC"].concat();
        let runtime_hash = blake3::hash(shader);
        for (carrier, label) in [(&first, "@0x2"), (&second, "@0x9")] {
            let entries = sources(carrier);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].label(), label);
            assert_eq!(blake3::hash(&entries[0].bytes().unwrap()), runtime_hash);
        }
    }
}
