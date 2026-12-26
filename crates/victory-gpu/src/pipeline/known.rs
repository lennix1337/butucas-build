//! Every pipeline the title has ever created, kept on disk
//! (`VICTORY_PIPELINE_BOOK=1`), and their host pipelines made ahead of a run
//! (`victory warm`), so that the driver's own cache on disk has them before
//! a draw asks for one.
//!
//! The title creates 84,000 pipelines while it loads and draws with some
//! 2,000 of them; which ones is known from earlier runs (`library`), and
//! those are made during loading. One met for the first time (a place never
//! seen, or everything after a change of the translator or of the driver) is
//! compiled when a draw wants it. Making all of them in the running title
//! (`VICTORY_EARLY_ALL=1`) ended it inside the driver's compiler; made here,
//! a compiler that crashes or hangs ends a child process, costs that pipeline
//! alone and is named in `warm-bad.txt`.
//!
//! Two files beside the library, both only ever added to (a torn end is cut
//! off): `known-shaders.bin` (stage, hash, length, container) and
//! `known-pipelines.bin` (length, then the key, the shaders' stages and
//! hashes, and the graphics state). They hold the title's own code: they stay
//! in the cache folder.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

const SHADERS: &str = "known-shaders.bin";
const PIPELINES: &str = "known-pipelines.bin";
const IMMUTABLE_SHADERS: &str = "known-shaders-immutable.bin";

/// An immutable copy of the previous shader book. The appendable book must
/// never be the backing of a long-lived shader: it can be repaired/truncated.
/// Refresh the snapshot before the title starts, not in a shader lookup.
struct ContainerBacking {
    file: Arc<super::library::Mapped>,
    places: HashMap<[u8; 32], std::ops::Range<usize>>,
}

static CONTAINER_BACKING: OnceLock<Option<ContainerBacking>> = OnceLock::new();

impl ContainerBacking {
    fn open(dir: &Path) -> Option<Self> {
        const MAX: u64 = 512 << 20;
        let source = dir.join(SHADERS);
        let path = dir.join(IMMUTABLE_SHADERS);
        if let Ok(meta) = std::fs::metadata(&source)
            && meta.len() != 0 && meta.len() <= MAX
            && std::fs::metadata(&path).ok().map(|m| m.len()) != Some(meta.len())
            && let Some(source) = super::library::Mapped::open_immutable(&source)
            && source.bytes().len() as u64 <= MAX
        {
            // Do not modify the old snapshot in place, even if another
            // process has it mapped. On failure, use the old snapshot.
            if let Err(e) = super::library::write_atomically(&path, source.bytes(), false) {
                tracing::debug!(error = %e, "shader backing snapshot not refreshed");
            }
        }
        if std::fs::metadata(&path).ok()?.len() > MAX {
            return None;
        }
        let file = Arc::new(super::library::Mapped::open_immutable(&path)?);
        if file.bytes().len() as u64 > MAX {
            return None;
        }
        let mut places = HashMap::new();
        walk_shader_bytes(file.bytes(), |_, hash, at, len| {
            let at = at as usize;
            places.insert(hash, at..at + len as usize);
        });
        tracing::info!(containers = places.len(), file_bytes = file.bytes().len(), "immutable shader backing opened");
        Some(Self { file, places })
    }

    fn exact(&self, hash: &[u8; 32], bytes: &[u8]) -> Option<super::ContainerBytes> {
        let range = self.places.get(hash)?;
        // The index and file length alone are not proof: a stale, corrupt or
        // colliding entry must never substitute for the caller's bytes.
        (self.file.bytes().get(range.clone())? == bytes).then(|| super::ContainerBytes::Mapped {
            file: self.file.clone(), range: range.clone(),
        })
    }
}

pub(super) fn prime_container_backing() {
    if std::env::var_os("VICTORY_SHADER_FILE_BACKING").is_some_and(|v| v == "1") {
        CONTAINER_BACKING.get_or_init(|| ContainerBacking::open(&super::library::folder()?));
    }
}

pub(super) fn backed_container(hash: &[u8; 32], bytes: &[u8]) -> Option<super::ContainerBytes> {
    CONTAINER_BACKING.get()?.as_ref()?.exact(hash, bytes)
}

pub(super) fn container_backing_ready() -> bool {
    CONTAINER_BACKING.get().is_some_and(Option::is_some)
}
/// Stages by their number in the files.
const STAGES: [&str; 8] =
    ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// A complete single-compute record, without a graphics description. Do
/// not infer the kind from a key or from whether a shader once translated.
fn compute_entry(entry: &[u8]) -> bool {
    entry.len() == 51
        && entry[16] == 1
        && STAGES.get(usize::from(entry[17])) == Some(&"compute")
        && entry[50] == 0
}

/// `VICTORY_PIPELINE_BOOK=1`: the pipelines the title creates are kept.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_BOOK").is_some_and(|v| v == "1"))
}

struct Book {
    dir: PathBuf,
    keys: HashSet<[u8; 16]>,
    shaders: HashSet<[u8; 32]>,
    /// The shader table already owns immutable containers. Queue references,
    /// not another heap copy of every newly discovered container.
    new_shaders: Vec<([u8; 32], u8, Arc<Shader>)>,
    new_pipelines: Vec<u8>,
    added: usize,
}

static BOOK: OnceLock<Option<Mutex<Book>>> = OnceLock::new();

fn book() -> Option<&'static Mutex<Book>> {
    BOOK.get_or_init(|| {
        let dir = super::library::folder().filter(|_| on())?;
        // The same exclusive process lease covers book truncation/append
        // and library receipts. Readers may still use the existing book.
        if !super::library::writer_held() { return None; }
        std::fs::create_dir_all(&dir).ok()?;
        let mut keys = HashSet::new();
        let mut shaders = HashSet::new();
        let ends = [
            walk_shaders(&dir, |_, hash, _, _| {
                let _ = shaders.insert(hash);
            }),
            walk_pipelines(&dir, |_, bytes| {
                keys.extend(bytes.first_chunk::<16>().copied());
            }),
        ];
        for (file, end) in [SHADERS, PIPELINES].iter().zip(ends) {
            let path = dir.join(file);
            if std::fs::metadata(&path).is_ok_and(|m| m.len() > end)
                && let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path)
            {
                let _ = f.set_len(end);
            }
        }
        tracing::info!(pipelines = keys.len(), shaders = shaders.len(), "title pipelines known from earlier runs");
        let spawned = std::thread::Builder::new().name("victory-known".into()).spawn(|| {
            // A flush every two seconds: under the title's recorders with `VICTORY_HELPERS_LOW`.
            crate::cores::register_off_chain_thread();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                flush();
            }
        });
        spawned.ok()?;
        Some(Mutex::new(Book { dir, keys, shaders, new_shaders: Vec::new(), new_pipelines: Vec::new(), added: 0 }))
    })
    .as_ref()
}

/// The title created a pipeline.
pub(super) fn note(key: &str, shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) {
    let Some(book) = book() else { return };
    let mut id = [0u8; 16];
    for (at, b) in id.iter_mut().enumerate() {
        *b = key.get(2 * at..2 * at + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0);
    }
    let mut book = book.lock().unwrap_or_else(|e| e.into_inner());
    if shaders.is_empty() || !book.keys.insert(id) {
        return;
    }
    let mut entry = id.to_vec();
    entry.push(shaders.len() as u8);
    for s in shaders {
        let hash = *blake3::hash(&s.container).as_bytes();
        let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u8;
        entry.push(stage);
        entry.extend(hash);
        if book.shaders.insert(hash) {
            book.new_shaders.push((hash, stage, s.clone()));
        }
    }
    entry.push(u8::from(graphics.is_some()));
    if let Some(g) = graphics {
        g.put(&mut entry);
    }
    book.new_pipelines.extend((entry.len() as u32).to_le_bytes());
    book.new_pipelines.extend(entry);
    book.added += 1;
}

fn write_shader_record(mut out: impl Write, hash: &[u8; 32], stage: u8, container: &[u8]) -> std::io::Result<()> {
    let mut header = [0u8; 37];
    header[0] = stage;
    header[1..33].copy_from_slice(hash);
    header[33..].copy_from_slice(&(container.len() as u32).to_le_bytes());
    out.write_all(&header)?;
    out.write_all(container)
}

/// Writes what was noted.
fn flush() {
    let Some(Some(book)) = BOOK.get() else { return };
    let (dir, shaders, pipelines, added) = {
        let mut book = book.lock().unwrap_or_else(|e| e.into_inner());
        if book.added == 0 {
            return;
        }
        (book.dir.clone(), std::mem::take(&mut book.new_shaders), std::mem::take(&mut book.new_pipelines), std::mem::take(&mut book.added))
    };
    // Preserve the on-disk order: shader records before pipeline records.
    // Bounded buffering amortizes small writes; large containers are written
    // directly from their immutable backing, outside the book lock.
    for file in [SHADERS, PIPELINES] {
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(file))
            .and_then(|mut f| {
                if file == SHADERS {
                    let mut out = std::io::BufWriter::with_capacity(64 << 10, f);
                    for (hash, stage, shader) in &shaders {
                        write_shader_record(&mut out, hash, *stage, &shader.container)?;
                    }
                    out.flush()
                } else {
                    f.write_all(&pipelines)
                }
            });
        if let Err(e) = written {
            tracing::warn!(error = %e, file, id = "E-GPU-PIPELINE-KNOWN-TITLE-PIPELINES-WRITTEN-DOWN", "title pipelines not written down");
            return;
        }
    }
    tracing::info!(pipelines = added, "title pipelines written down");
}

/// Calls `f` with each container's stage, hash, place and length; where the
/// last whole one ends.
fn walk_shaders(dir: &Path, f: impl FnMut(u8, [u8; 32], u64, u32)) -> u64 {
    super::library::Mapped::open(&dir.join(SHADERS)).map_or(0, |file| walk_shader_bytes(file.bytes(), f))
}

fn walk_shader_bytes(bytes: &[u8], mut f: impl FnMut(u8, [u8; 32], u64, u32)) -> u64 {
    let mut at = 0;
    while let Some(head) = bytes.get(at..at + 37) {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]);
        if at + 37 + size as usize > bytes.len() {
            break;
        }
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..33]);
        f(head[0], hash, (at + 37) as u64, size);
        at += 37 + size as usize;
    }
    at as u64
}

/// How much of each kept container is read to find its HASH part, which lies
/// after the small parts that precede it (a few KiB at most). A container
/// whose HASH part lies beyond it simply has no entry.
const PREFIX: usize = 8192;

/// The program names the layer leaves out by name (`make::left_out`), which a
/// container made from pieces does not carry as text. The index notes which
/// programs hold one, so such a pipeline is still named. In every container
/// of the book that has one, the name lies well inside `PREFIX`.
/// They are `pipeline.ray_resolve` and `pipeline.ray_activate` of the title's facts
/// ([`victory_core::title`]); without them the list is empty and nothing is named.
/// Made once: asked for every pipeline.
pub(super) fn names() -> &'static [Vec<u8>] {
    static LIST: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    LIST.get_or_init(|| {
        let both: Vec<Vec<u8>> = ["pipeline.ray_resolve", "pipeline.ray_activate"]
            .iter()
            .filter_map(|key| victory_core::title::text(key).filter(|t| !t.is_empty()))
            .map(|t| t.as_bytes().to_vec())
            .collect();
        if both.len() == 2 { both } else { Vec::new() }
    })
}

/// What the index knows of one program of the title's own containers.
#[derive(Default)]
struct Known {
    /// The logged hashes (first 16 hex digits of the blake3) of the containers that hold it.
    /// Several containers can hold one program (variants of it share the hash), hence the list.
    stock: Vec<String>,
    /// Bit n is set when a container of it carries `names()[n]`.
    named: u8,
    /// The part the indirect light's stand-in gives the program, from the name
    /// its stock containers carry (`ambient::role`), which a program made from
    /// pieces cannot show. Only compute containers are asked.
    role: Option<crate::ambient::Role>,
    /// Where each kept container of it lies in the book file: stage number,
    /// the container's digest, place and length.
    places: Vec<(u8, [u8; 32], u64, u32)>,
}

/// The stage number of a compute program in the files.
const COMPUTE_STAGE: u8 = 5;

/// The title's own program hash of each kept container, with what is known
/// of it. The book is on disk and only a prefix of each kept container is
/// read, once; nothing is kept but the 16-byte keys, the logged hashes and the
/// name bits. The second number is how many containers gave no program (no
/// HASH part inside the prefix), which would otherwise be a silent hole.
fn index(dir: &Path) -> (HashMap<victory_shader::pieces::ProgramHash, Known>, usize) {
    index_with(dir, names())
}

/// [`index`] for the program names given.
fn index_with(dir: &Path, names: &[Vec<u8>]) -> (HashMap<victory_shader::pieces::ProgramHash, Known>, usize) {
    // This is the same append-only book view already used by walk_shaders.
    // Its complete records' prefixes can be borrowed directly while the
    // view lives. Do not keep a view in PROGRAMS or open the file again.
    let Some(file) = super::library::Mapped::open(&dir.join(SHADERS)) else {
        return (HashMap::new(), 0);
    };
    index_bytes(file.bytes(), names)
}

fn index_bytes(bytes: &[u8], names: &[Vec<u8>]) -> (HashMap<victory_shader::pieces::ProgramHash, Known>, usize) {
    let mut map: HashMap<victory_shader::pieces::ProgramHash, Known> = HashMap::new();
    let mut skipped = 0;
    let (mut prefixes, mut prefix_bytes) = (0usize, 0usize);
    walk_shader_bytes(bytes, |stage, hash, at, len| {
        let start = at as usize;
        // walk_shader_bytes checks the whole record before invoking us.
        let Some(buf) = bytes.get(start..start + (len as usize).min(PREFIX)) else { return };
        prefixes += 1;
        prefix_bytes += buf.len();
        // containers made from pieces and anything without a HASH part have
        // no program to give and are left out
        let Some(program) = victory_shader::pieces::program_of_stock(buf) else {
            skipped += 1;
            return;
        };
        let known = map.entry(program).or_default();
        known.stock.push(blake3::Hash::from_bytes(hash).to_hex()[..16].to_owned());
        known.places.push((stage, hash, at, len));
        for (bit, name) in names.iter().enumerate() {
            if buf.windows(name.len()).any(|w| w == name.as_slice()) {
                known.named |= 1 << bit;
            }
        }
        // (the names of the stand-in's programs lie inside the prefix too, in
        // every container of them in the stock shader folder; the first
        // container of a program that names a part gives it)
        if stage == COMPUTE_STAGE && known.role.is_none() {
            known.role = crate::ambient::role(buf);
        }
    });
    tracing::info!(prefixes, prefix_bytes, "book program index: borrowed prefixes, no per-record seek_read");
    (map, skipped)
}

type Index = HashMap<victory_shader::pieces::ProgramHash, Known>;

static PROGRAMS: OnceLock<Index> = OnceLock::new();

/// The index of the book in the cache folder, built once. It does not depend
/// on `VICTORY_PIPELINE_BOOK`, which only controls writing.
fn programs() -> &'static HashMap<victory_shader::pieces::ProgramHash, Known> {
    PROGRAMS.get_or_init(|| {
        // no cache folder configured gives an empty map
        let began = std::time::Instant::now();
        let (map, skipped) = super::library::folder().map(|dir| index(&dir)).unwrap_or_default();
        // a digest held by several containers matches every list that names one of them, so the
        // count shows how far a match by program reaches past a match by hash
        let shared = map.values().filter(|k| k.stock.len() > 1).count();
        tracing::info!(
            programs = map.len(),
            shared,
            skipped,
            ms = began.elapsed().as_secs_f64() * 1e3,
            "programs of the title's containers known from earlier runs, which the stock hash lists match pipelines from pieces by (VICTORY_PIPELINE_PIECES=1); shared: digests of several containers; skipped: containers with no HASH part inside the prefix"
        );
        map
    })
}

/// Builds the index on a worker from startup so the title's threads do not
/// wait for it; a caller that asks before it is done waits on the `OnceLock`
/// inside `programs`, which is correct and rare (the wait is logged).
pub(super) fn prime() {
    let _ = std::thread::Builder::new().name("victory-programs".into()).spawn(|| {
        programs();
    });
}

/// `programs()`, logging how long the caller waited when the worker was not
/// done yet, since the title's thread may be the one asking.
fn programs_waited() -> &'static HashMap<victory_shader::pieces::ProgramHash, Known> {
    let began = std::time::Instant::now();
    let map = programs();
    let waited = began.elapsed();
    if waited.as_millis() >= 5 {
        tracing::info!(ms = waited.as_secs_f64() * 1e3, "a pipeline from pieces waited for the index of the book");
    }
    map
}

/// The logged hashes of the title's containers kept by earlier runs that hold
/// `program`. Empty when the book has none, in which case a pipeline from
/// pieces is matched by nothing and behaves as it did before.
pub(super) fn stock_hashes(program: &victory_shader::pieces::ProgramHash) -> Vec<String> {
    programs_waited().get(program).map(|k| k.stock.clone()).unwrap_or_default()
}

/// Verified live book bytes, either owned or borrowed from a pinned mapping.
pub(super) enum StockRead {
    Heap(Vec<u8>),
    Backed(super::ContainerBytes),
}

const STOCK_SCRATCH_CAP: usize = 32 << 10;
static STOCK_SCRATCH_SAVED: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// VICTORY_MESH_STOCK_SCRATCH=1 (off): reuse initialized read scratch only
/// when the immutable stock-container backing is also enabled.
fn stock_scratch_on() -> bool {
    crate::asked_for!("VICTORY_MESH_STOCK_BACKED")
        && crate::asked_for!("VICTORY_MESH_STOCK_SCRATCH")
}

pub(super) fn stock_scratch_line() {
    if stock_scratch_on() {
        use std::sync::atomic::Ordering::Relaxed;
        let [reads, bytes] = STOCK_SCRATCH_SAVED.each_ref().map(|n| n.load(Relaxed));
        tracing::info!(reads, temporary_bytes_avoided = bytes, scratch_per_thread = STOCK_SCRATCH_CAP,
            "stock shader scratch (cumulative omitted per-read heap allocations, not OS reclaim)");
    }
}

/// The same one-shot live file read and digest check as the old path.
fn read_stock_verified(
    dst: &mut [u8], digest: &[u8; 32],
    read: impl FnOnce(&mut [u8]) -> std::io::Result<usize>,
) -> Result<(), &'static str> {
    let n = read(dst).map_err(|_| "stock book read failed")?;
    if n != dst.len() { return Err("stock book short read"); }
    if blake3::hash(dst).as_bytes() != digest { return Err("stock book digest mismatch"); }
    Ok(())
}

/// If an exact-size mapped candidate exists, use one bounded initialized
/// scratch per participating thread instead of a fresh container Vec. Read
/// the *live* record even on a mapped hit, verify its full digest and compare
/// all bytes. Scratch never escapes; only the pinned immutable mapping or
/// a new owned copy of the actual successful read is returned.
fn read_stock(
    len: usize, digest: &[u8; 32], backing: Option<&ContainerBacking>,
    read: impl FnOnce(&mut [u8]) -> std::io::Result<usize>,
) -> Result<StockRead, &'static str> {
    if len != 0 && len <= STOCK_SCRATCH_CAP
        && let Some(backing) = backing
        && backing.places.get(digest).is_some_and(|range| range.len() == len)
    {
        thread_local! {
            // Allocate the payload lazily only on a participating thread;
            // do not embed 32 KiB in the module's native TLS template.
            static SCRATCH: std::cell::RefCell<Option<Box<[u8]>>> =
                const { std::cell::RefCell::new(None) };
        }
        return SCRATCH.with_borrow_mut(|scratch| {
            let scratch = scratch.get_or_insert_with(|| vec![0; STOCK_SCRATCH_CAP].into_boxed_slice());
            let bytes = &mut scratch[..len];
            read_stock_verified(bytes, digest, read)?;
            if let Some(mapped) = backing.exact(digest, bytes) {
                use std::sync::atomic::Ordering::Relaxed;
                STOCK_SCRATCH_SAVED[0].fetch_add(1, Relaxed);
                STOCK_SCRATCH_SAVED[1].fetch_add(len as u64, Relaxed);
                return Ok(StockRead::Backed(mapped));
            }
            // An equal-length stale/colliding/corrupt snapshot cannot
            // substitute for these bytes. Do not reread the live file.
            Ok(StockRead::Heap(bytes.to_vec()))
        });
    }
    let mut bytes = vec![0; len];
    read_stock_verified(&mut bytes, digest, read)?;
    Ok(StockRead::Heap(bytes))
}

static SHADERS_FILE: std::sync::Mutex<Option<(std::path::PathBuf, std::sync::Arc<std::fs::File>)>> =
    std::sync::Mutex::new(None);

fn open_shaders_cached(path: &Path) -> Result<std::sync::Arc<std::fs::File>, &'static str> {
    if let Some((cached_path, file)) = SHADERS_FILE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && cached_path == path
    {
        return Ok(std::sync::Arc::clone(file));
    }
    let file = std::sync::Arc::new(std::fs::File::open(path).map_err(|_| "stock book open failed")?);
    *SHADERS_FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_path_buf(), std::sync::Arc::clone(&file)));
    Ok(file)
}

fn invalidate_shaders_cached(file: &std::sync::Arc<std::fs::File>) {
    let mut slot = SHADERS_FILE.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|(_, cached)| std::sync::Arc::ptr_eq(cached, file)) {
        *slot = None;
    }
}

/// The title's own first container of `program` for `stage` (a number of
/// `STAGES`), verified against the live book. Used by mesh descriptions
/// from pieces whose own pieces lack the mesh stage's limits.
/// May wait for the index like [`stock_hashes`].
///
/// A missing entry in PROGRAMS, which is immutable after startup, can be
/// cached. Failure to read/verify an indexed entry is not a negative lookup:
/// the book file can be temporarily unavailable or replaced during a read.
/// Keep the original first-stage choice, exact offset/length and digest check.
pub(super) fn stock_container_result(
    program: &victory_shader::pieces::ProgramHash, stage: u8,
) -> Result<Option<StockRead>, &'static str> {
    use std::os::windows::fs::FileExt;
    let map = programs_waited();
    let Some(known) = map.get(program) else { return Ok(None) };
    let Some(&(_, digest, at, len)) = known.places.iter().find(|p| p.0 == stage) else { return Ok(None) };
    let dir = super::library::folder().ok_or("stock book folder unavailable")?;
    let path = dir.join(SHADERS);
    let backing = if stock_scratch_on() { CONTAINER_BACKING.get().and_then(Option::as_ref) } else { None };
    let file = open_shaders_cached(&path)?;
    match read_stock(len as usize, &digest, backing, |bytes| file.seek_read(bytes, at)) {
        Ok(read) => Ok(Some(read)),
        Err(_) => {
            invalidate_shaders_cached(&file);
            let file = open_shaders_cached(&path)?;
            read_stock(len as usize, &digest, backing, |bytes| file.seek_read(bytes, at)).map(Some)
        }
    }
}

/// Whether a title container of `program` carries the name `name` (one of
/// `names()`).
pub(super) fn program_named(program: &victory_shader::pieces::ProgramHash, name: &[u8]) -> bool {
    let Some(bit) = names().iter().position(|n| n == name) else { return false };
    programs_waited().get(program).is_some_and(|k| k.named >> bit & 1 != 0)
}

/// The part the stand-in for the indirect light gives `program`, from a
/// container of the title's own that names it (see `Known::role`). May wait
/// for the index like [`stock_hashes`].
pub(super) fn role_of(program: &victory_shader::pieces::ProgramHash) -> Option<crate::ambient::Role> {
    programs_waited().get(program).and_then(|k| k.role)
}

/// What the index holds of `program` if it is built already, without waiting
/// for it (for a log line on a title thread): the logged hashes of its stock
/// containers and its part in the stand-in. `None` while the index is not
/// built; `Some` with an empty list for a program the book has not seen.
#[cfg(feature = "diagnostics")]
pub(super) fn peek(program: &victory_shader::pieces::ProgramHash) -> Option<(Vec<String>, Option<crate::ambient::Role>)> {
    let map = PROGRAMS.get()?;
    Some(map.get(program).map_or((Vec::new(), None), |k| (k.stock.clone(), k.role)))
}

/// Calls `f` with each pipeline's number and entry; where the last whole one
/// ends.
fn walk_pipelines(dir: &Path, f: impl FnMut(usize, &[u8])) -> u64 {
    super::library::Mapped::open(&dir.join(PIPELINES)).map_or(0, |file| walk_pipeline_bytes(file.bytes(), f))
}

fn walk_pipeline_bytes(bytes: &[u8], mut f: impl FnMut(usize, &[u8])) -> u64 {
    let (mut at, mut n) = (0, 0);
    while let Some(head) = bytes.get(at..at + 4) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(entry) = bytes.get(at + 4..at + 4 + size) else { break };
        f(n, entry);
        (at, n) = (at + 4 + size, n + 1);
    }
    at as u64
}

/// How many pipelines are known in `dir`.
#[cfg(test)]
fn count(dir: &Path) -> usize {
    let mut n = 0;
    walk_pipelines(dir, |_, _| n += 1);
    n
}

/// What a driver's cached pipelines depend on besides the title's: the
/// translator with its settings, the replacement programs inside this
/// executable (their pipelines are made with their code, not the translator's)
/// and the driver.
pub fn fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    h.update(&crate::shader_cache::translation());
    h.update(super::replace::pack_identity().unwrap_or_default().as_bytes());
    h.update(&driver().to_le_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// The host driver's version (0: no host).
pub fn driver() -> i64 {
    crate::host::host().map_or(0, |host| host.driver())
}

/// The actual device instance for a persisted-library readiness receipt.
/// A changed LUID requires revalidation, not recompilation of matching PSOs.
///
/// By its make (vendor, device, board, revision), not its LUID: Windows gives a new LUID at every start of the PC, and
/// each one had all 11,800 stored pipelines loaded again to be certified (85 to 240 s). The driver itself refuses a
/// library file of another adapter or driver when it is opened.
pub fn adapter_make() -> Option<String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
    let host = crate::host::host()?;
    // SAFETY: plain queries on the live device and a factory of our own.
    let d = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()).ok()?.GetDesc1().ok()?
    };
    Some(format!("{:04x}-{:04x}-{:08x}-{:02x}", d.VendorId, d.DeviceId, d.SubSysId, d.Revision))
}

/// The translations of earlier runs are in `dir` (the pipeline library is
/// not used: what is made here is the driver's to keep).
pub fn use_translations(dir: PathBuf) {
    super::host::sampler_tail_unbounded();
    super::library::unkept(true);
    crate::shader_cache::use_shader_cache(dir);
}

/// The translations and the host pipeline library of a run are in the cache
/// folder `shaders`'s neighbours: what [`make`] makes from now on is stored in
/// that library (`victory preload`), which the runs load at their start.
pub fn use_library(shaders: PathBuf) {
    super::library::unkept(false);
    super::library::verify_offline();
    super::host::sampler_tail_unbounded();
    super::library::use_pipeline_cache(shaders.with_file_name("pipelines"));
    crate::shader_cache::use_shader_cache(shaders);
}

/// Standalone driver verification of persisted PSOs. No PSO creation or
/// library writes are allowed; the shader descriptions use the normal path.
pub fn use_library_read_only(shaders: PathBuf) {
    super::library::verify_read_only();
    use_library(shaders);
}

/// Hold the pipeline writer lease throughout the parent preload transaction.
pub fn reserve_library(pipelines: PathBuf) -> bool {
    super::library::reserve_writer(pipelines)
}

/// Writes the library [`use_library`] filled.
pub fn keep_library() -> bool {
    super::library::save_verified()
}

/// The book on disk, mapped: where each pipeline's entry and each container
/// lies. (With every page in the system's cache, opening it costs a worker
/// process a few ten milliseconds.)
pub struct Kept {
    pipelines: super::library::Mapped,
    shaders: super::library::Mapped,
    /// Each pipeline's entry.
    entries: Vec<std::ops::Range<usize>>,
    /// Each container's stage and bytes, by its hash.
    places: HashMap<[u8; 32], (u8, std::ops::Range<usize>)>,
}

/// Match explicit title keys once across the book, refusing duplicate records.
fn unique_title_indices(
    entries: impl Iterator<Item = (usize, [u8; 16])>,
    wanted: &[[u8; 16]],
) -> Vec<Option<usize>> {
    let slots: HashMap<_, _> = wanted.iter().enumerate().map(|(i, key)| (*key, i)).collect();
    let mut matches = vec![None; wanted.len()];
    let mut duplicate = vec![false; wanted.len()];
    for (n, key) in entries {
        if let Some(&i) = slots.get(&key) {
            if matches[i].is_some() {
                duplicate[i] = true;
            }
            matches[i] = Some(n);
        }
    }
    for (n, duplicate) in matches.iter_mut().zip(duplicate) {
        if duplicate { *n = None; }
    }
    matches
}

impl Kept {
    /// The book in `dir`; `None` for none yet.
    pub fn open(dir: &Path) -> Option<Kept> {
        let pipelines = super::library::Mapped::open(&dir.join(PIPELINES))?;
        let shaders = super::library::Mapped::open(&dir.join(SHADERS))?;
        let mut entries = Vec::new();
        let base = pipelines.bytes().as_ptr() as usize;
        walk_pipeline_bytes(pipelines.bytes(), |_, e| {
            let at = e.as_ptr() as usize - base;
            entries.push(at..at + e.len());
        });
        let mut places = HashMap::new();
        walk_shader_bytes(shaders.bytes(), |stage, hash, at, len| {
            let _ = places.insert(hash, (stage, at as usize..at as usize + len as usize));
        });
        Some(Kept { pipelines, shaders, entries, places })
    }

    /// How many pipelines are known.
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, n: usize) -> &[u8] {
        self.entries.get(n).map_or(&[], |at| &self.pipelines.bytes()[at.clone()])
    }

    /// The key of pipeline `n`, as the early list has it.
    pub fn key(&self, n: usize) -> String {
        self.entry(n).get(..16).unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The book holds a single compute stage with no graphics state.
    /// Naming/making it still goes through the normal exact host path.
    pub fn is_compute(&self, n: usize) -> bool {
        compute_entry(self.entry(n))
    }

    /// Admit only an unambiguous, exact compute record. The book is a hint;
    /// verify the full container digest and the actual interned bytes.
    pub(super) fn critical_shader(&self, n: usize) -> Option<Arc<Shader>> {
        if !self.is_compute(n) { return None; }
        let hash: [u8; 32] = self.entry(n).get(18..50)?.try_into().ok()?;
        let (stage, range) = self.places.get(&hash)?;
        if STAGES.get(usize::from(*stage)) != Some(&"compute") { return None; }
        let bytes = self.shaders.bytes().get(range.clone())?;
        if blake3::hash(bytes).as_bytes() != &hash { return None; }
        let shader = super::shader_known("compute", hash, bytes);
        (shader.stage == "compute" && shader.container.as_ref() == bytes).then_some(shader)
    }

    /// One bounded scan for all exact compute seeds; compare the binary
    /// title key, not a formatted string allocated for every book entry.
    /// As before, a duplicate compute record makes that seed ambiguous.
    pub(super) fn exact_compute_indices(&self, wanted: &[[u8; 16]]) -> Vec<Option<usize>> {
        unique_title_indices((0..self.count()).filter_map(|n| {
            let entry = self.entry(n);
            if !compute_entry(entry) { return None; }
            Some((n, entry.get(..16)?.try_into().ok()?))
        }), wanted)
    }

    pub(super) fn exact_title_indices(&self, wanted: &[[u8; 16]]) -> Vec<Option<usize>> {
        unique_title_indices((0..self.count()).filter_map(|n| {
            Some((n, self.entry(n).get(..16)?.try_into().ok()?))
        }), wanted)
    }

    /// A complete ordinary VS/PS, MS/PS or depth-only MS request, whose serialized state and
    /// full container digests agree with the mapped book. Reuse only these
    /// interned shaders; a short title key alone never admits a live object.
    pub(super) fn critical_graphics(&self, n: usize) -> Option<(Vec<Arc<Shader>>, Box<GraphicsState>)> {
        let entry = self.entry(n);
        let (heads, g) = critical_graphics_state(entry)?;
        let mut shaders = Vec::with_capacity(heads.len() / 33);
        for head in heads.as_chunks::<33>().0 {
            let stage = *STAGES.get(usize::from(head[0]))?;
            let hash: [u8; 32] = head[1..].try_into().ok()?;
            let (stored_stage, range) = self.places.get(&hash)?;
            if *stored_stage != head[0] { return None; }
            let bytes = self.shaders.bytes().get(range.clone())?;
            if blake3::hash(bytes).as_bytes() != &hash { return None; }
            let shader = super::shader_known(stage, hash, bytes);
            if shader.stage != stage || shader.container.as_ref() != bytes { return None; }
            shaders.push(shader);
        }
        Some((shaders, Box::new(g)))
    }

    /// The containers pipeline `n` has, those that take the compiler longest
    /// first: pixel and compute programs, then the others.
    pub fn parts(&self, n: usize) -> Vec<[u8; 32]> {
        let entry = self.entry(n);
        let count = entry.get(16).copied().unwrap_or(0);
        let mut parts: Vec<(bool, [u8; 32])> = (0..usize::from(count))
            .filter_map(|i| {
                let head = entry.get(17 + 33 * i..50 + 33 * i)?;
                let stage = STAGES.get(usize::from(head[0]))?;
                Some((!matches!(*stage, "pixel" | "compute"), head[1..].try_into().ok()?))
            })
            .collect();
        parts.sort();
        parts.into_iter().map(|p| p.1).collect()
    }

    pub(super) fn parse(&self, n: usize) -> Option<(Vec<Arc<Shader>>, Option<Box<GraphicsState>>)> {
        parse(self.entry(n), &mut |hash| Some(&self.shaders.bytes()[self.places.get(hash)?.1.clone()]))
    }

    /// The name of pipeline `n`'s host pipeline (`library::name`, the hash of
    /// all its description holds), without making it: the same for title
    /// pipelines that are one on the host, and unchanged by a change of the
    /// translator that left the pipeline's shaders as they were. `None`: it
    /// has no host pipeline.
    pub fn name(&self, n: usize) -> Option<String> {
        let (shaders, g) = self.parse(n)?;
        let request = super::packed_provenance::from_shaders(&shaders, g.as_deref(), "book-name-only");
        let name = super::library::name_only(|| {
            HostPipeline::new(&shaders, g.as_deref());
        });
        if super::packed_provenance::sampled(request) {
            tracing::info!(target: super::packed_provenance::LOG, request, book_key = %self.key(n), ?name,
                "packed book name result (no host creation claimed)");
        }
        name
    }

    /// Makes the host pipeline of pipeline `n` and lets it go again (the
    /// driver's cache on disk, and the library with [`use_library`], keep it):
    /// milliseconds, and whether there is one.
    pub fn make(&self, n: usize) -> (f64, bool) {
        let began = std::time::Instant::now();
        let made = self.parse(n).and_then(|(shaders, g)| {
            let request = super::packed_provenance::from_shaders(&shaders, g.as_deref(), "book-make");
            let made = HostPipeline::new(&shaders, g.as_deref());
            if super::packed_provenance::sampled(request) {
                tracing::info!(target: super::packed_provenance::LOG, request, book_key = %self.key(n),
                    made = made.is_some(), packed = made.as_ref().is_some_and(|p| p.packed_vertex),
                    proof = ?made.as_ref().and_then(|p| p.packed_proof),
                    "packed book make result (not title draw demand)");
            }
            made
        }).is_some();
        (began.elapsed().as_secs_f64() * 1e3, made)
    }

    /// Offline preload: certify the requested exact name only after a
    /// successful library load or store. The caller must also keep_library.
    pub fn make_cached(&self, n: usize, name: &str) -> Option<CachedOutcome> {
        super::library::verify_cached(name, || self.make(n).1)
    }
}

/// An exact library operation, rather than a successful fallback compilation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CachedOutcome {
    Loaded,
    Stored,
}

/// The process's private bytes (a worker's memory, the compiler's with it).
pub fn held() -> u64 {
    crate::host::private_bytes()
}

/// Waits until the driver has compiled again, better, what this process made or loaded: `crate::host::wait_driver_quiet`.
#[cfg(windows)]
pub fn wait_driver_quiet(limit: std::time::Duration, tell: impl FnMut(f64)) -> bool {
    crate::host::wait_driver_quiet(limit, tell)
}

/// Lets go of the containers and translations kept since the start.
pub fn forget() {
    *super::SHADERS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The seed reader intentionally admits a smaller set than the general book
/// reader. A mesh-only request is valid only as a complete depth/stencil
/// caster: no colour targets or input-assembler elements. Never interpret a
/// one-stage graphics record as compute or invent a missing pixel shader.
fn critical_graphics_state(entry: &[u8]) -> Option<(&[u8], GraphicsState)> {
    let count = usize::from(*entry.get(16)?);
    if !matches!(count, 1 | 2) { return None; }
    let marker = 17 + 33 * count;
    if entry.get(marker) != Some(&1) { return None; }
    let heads = entry.get(17..marker)?;
    let first = *STAGES.get(usize::from(heads[0]))?;
    if (count == 1 && first != "mesh")
        || (count == 2 && (!matches!(first, "vertex" | "mesh")
            || STAGES.get(usize::from(heads[33])) != Some(&"pixel")))
    { return None; }
    let raw = entry.get(marker + 1..)?;
    let g = GraphicsState::get(raw)?;
    if g.exact_seed_bytes()?.as_slice() != raw
        || (count == 1 && (!g.depth_only() || !g.inputs.is_empty()))
    { return None; }
    Some((heads, g))
}

#[allow(clippy::type_complexity)]
fn parse<'a>(
    entry: &[u8],
    read: &mut impl FnMut(&[u8; 32]) -> Option<&'a [u8]>,
) -> Option<(Vec<Arc<Shader>>, Option<Box<GraphicsState>>)> {
    let mut rest = entry.get(16..)?;
    let (&count, after) = rest.split_first()?;
    rest = after;
    let mut shaders = Vec::new();
    for _ in 0..count {
        let (head, after) = rest.split_first_chunk::<33>()?;
        rest = after;
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..]);
        shaders.push(super::shader_known(STAGES.get(usize::from(head[0]))?, hash, read(&hash)?));
    }
    let (&graphics, rest) = rest.split_first()?;
    let g = match graphics {
        0 => None,
        _ => Some(Box::new(GraphicsState::get(rest)?)),
    };
    Some((shaders, g))
}

/// Calls `$f` with each number of a graphics state but its input elements',
/// as a place of 32 bits, in one order.
macro_rules! numbers {
    ($g:expr, $f:ident) => {{
        $f!($g.blend.AlphaToCoverageEnable.0);
        $f!($g.blend.IndependentBlendEnable.0);
        for t in &mut $g.blend.RenderTarget {
            $f!(t.BlendEnable.0);
            $f!(t.LogicOpEnable.0);
            $f!(t.SrcBlend.0);
            $f!(t.DestBlend.0);
            $f!(t.BlendOp.0);
            $f!(t.SrcBlendAlpha.0);
            $f!(t.DestBlendAlpha.0);
            $f!(t.BlendOpAlpha.0);
            $f!(t.LogicOp.0);
            $f!(t.RenderTargetWriteMask);
        }
        $f!($g.sample_mask);
        $f!($g.rasterizer.FillMode.0);
        $f!($g.rasterizer.CullMode.0);
        $f!($g.rasterizer.FrontCounterClockwise.0);
        $f!($g.rasterizer.DepthBias);
        $f!($g.rasterizer.DepthClipEnable.0);
        $f!($g.rasterizer.MultisampleEnable.0);
        $f!($g.rasterizer.AntialiasedLineEnable.0);
        $f!($g.rasterizer.ForcedSampleCount);
        $f!($g.rasterizer.ConservativeRaster.0);
        $f!($g.depth.DepthEnable.0);
        $f!($g.depth.DepthWriteMask.0);
        $f!($g.depth.DepthFunc.0);
        $f!($g.depth.StencilEnable.0);
        $f!($g.depth.StencilReadMask);
        $f!($g.depth.StencilWriteMask);
        for face in [&mut $g.depth.FrontFace, &mut $g.depth.BackFace] {
            $f!(face.StencilFailOp.0);
            $f!(face.StencilDepthFailOp.0);
            $f!(face.StencilPassOp.0);
            $f!(face.StencilFunc.0);
        }
        $f!($g.strip_cut.0);
        $f!($g.topology.0);
        $f!($g.targets.NumRenderTargets);
        for format in &mut $g.targets.RTFormats {
            $f!(format.0);
        }
        $f!($g.depth_format.0);
        $f!($g.samples.Count);
        $f!($g.samples.Quality);
    }};
}

impl GraphicsState {
    /// The complete state, with floating-point bit patterns, field values and
    /// input element names. Refuse lengths the book format cannot represent.
    pub(super) fn exact_seed_bytes(&self) -> Option<Vec<u8>> {
        if self.inputs.len() != self.names.len() || self.inputs.len() > u8::MAX as usize
            || self.names.iter().any(|name| name.as_bytes().len() > u8::MAX as usize)
            || self.inputs.iter().zip(&self.names).any(|(element, name)| {
                element.SemanticName.0 != name.as_ptr().cast::<u8>()
            })
        {
            return None;
        }
        let mut bytes = Vec::new();
        self.put(&mut bytes);
        Some(bytes)
    }

    /// The state as bytes.
    pub(super) fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.depth_bounds));
        for f in [self.rasterizer.DepthBiasClamp, self.rasterizer.SlopeScaledDepthBias] {
            out.extend(f.to_le_bytes());
        }
        let mut plain = GraphicsState {
            blend: self.blend,
            sample_mask: self.sample_mask,
            rasterizer: self.rasterizer,
            depth: self.depth,
            strip_cut: self.strip_cut,
            topology: self.topology,
            targets: self.targets,
            depth_format: self.depth_format,
            samples: self.samples,
            ..Default::default()
        };
        macro_rules! write {
            ($x:expr) => {
                out.extend(($x as u32).to_le_bytes())
            };
        }
        numbers!(plain, write);
        out.push(self.inputs.len() as u8);
        for (e, name) in self.inputs.iter().zip(&self.names) {
            let name = name.as_bytes();
            out.push(name.len() as u8);
            out.extend(name);
            for v in [
                e.SemanticIndex,
                e.Format.0 as u32,
                e.InputSlot,
                e.AlignedByteOffset,
                e.InputSlotClass.0 as u32,
                e.InstanceDataStepRate,
            ] {
                out.extend(v.to_le_bytes());
            }
        }
    }

    fn get(bytes: &[u8]) -> Option<GraphicsState> {
        let mut g = GraphicsState::default();
        let (&bounds, mut rest) = bytes.split_first()?;
        g.depth_bounds = bounds != 0;
        let mut next = || {
            let (head, after) = rest.split_first_chunk::<4>()?;
            rest = after;
            Some(u32::from_le_bytes(*head))
        };
        g.rasterizer.DepthBiasClamp = f32::from_bits(next()?);
        g.rasterizer.SlopeScaledDepthBias = f32::from_bits(next()?);
        macro_rules! read {
            ($x:expr) => {
                $x = next()? as _
            };
        }
        numbers!(g, read);
        let (&count, mut rest) = rest.split_first()?;
        let mut elements = Vec::new();
        for _ in 0..count {
            let (&len, after) = rest.split_first()?;
            let (name, after) = after.split_at_checked(usize::from(len))?;
            let (numbers, after) = after.split_first_chunk::<24>()?;
            rest = after;
            let mut v = [0u32; 6];
            for (v, b) in v.iter_mut().zip(numbers.as_chunks::<4>().0) {
                *v = u32::from_le_bytes(*b);
            }
            elements.push((CString::new(name).ok()?, v));
        }
        g.names = elements.iter().map(|e| e.0.clone()).collect();
        g.inputs = g
            .names
            .iter()
            .zip(&elements)
            .map(|(name, (_, v))| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: v[0],
                Format: DXGI_FORMAT(v[1] as i32),
                InputSlot: v[2],
                AlignedByteOffset: v[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(v[4] as i32),
                InstanceDataStepRate: v[5],
            })
            .collect();
        Some(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_indices_preserve_order_and_refuse_ambiguous_or_missing_records() {
        let a = [1; 16];
        let b = [2; 16];
        let c = [3; 16];
        let d = [4; 16];
        assert_eq!(unique_title_indices([(4, a), (5, b), (6, a), (7, c)].into_iter(), &[c, a, d, b]),
            vec![Some(7), None, None, Some(5)]);
    }

    #[test]
    fn seed_graphics_identity_distinguishes_float_bits_and_state() {
        let mut a = GraphicsState::default();
        let mut b = GraphicsState::default();
        a.rasterizer.DepthBiasClamp = f32::from_bits(0x7fc00001);
        b.rasterizer.DepthBiasClamp = f32::from_bits(0x7fc00002);
        assert_ne!(a.exact_seed_bytes(), b.exact_seed_bytes());
        b.rasterizer.DepthBiasClamp = a.rasterizer.DepthBiasClamp;
        assert_eq!(a.exact_seed_bytes(), b.exact_seed_bytes());
        b.sample_mask ^= 1;
        assert_ne!(a.exact_seed_bytes(), b.exact_seed_bytes());
        b.names.push(CString::new("unpaired").unwrap());
        assert!(b.exact_seed_bytes().is_none());
        let bytes = a.exact_seed_bytes().unwrap();
        assert_eq!(GraphicsState::get(&bytes).unwrap().exact_seed_bytes(), Some(bytes));
    }

    #[test]
    fn seed_graphics_admits_complete_mesh_depth_only_without_pixel() {
        let mut g = GraphicsState::default();
        g.targets.NumRenderTargets = 0;
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        g.depth.DepthEnable = true.into();
        let record = |stages: &[u8], marker: u8, state: &GraphicsState| {
            let mut e = vec![0; 16];
            e.push(stages.len() as u8);
            for &stage in stages {
                e.push(stage);
                e.extend([stage; 32]);
            }
            e.push(marker);
            state.put(&mut e);
            e
        };
        let mesh = record(&[7], 1, &g);
        let (heads, parsed) = critical_graphics_state(&mesh).unwrap();
        assert_eq!(heads.len(), 33);
        assert_eq!(parsed.exact_seed_bytes(), g.exact_seed_bytes());
        assert!(critical_graphics_state(&record(&[7, 1], 1, &g)).is_some());
        assert!(critical_graphics_state(&record(&[0, 1], 1, &g)).is_some());
        for stages in [&[0][..], &[5], &[1], &[7, 5], &[1, 7]] {
            assert!(critical_graphics_state(&record(stages, 1, &g)).is_none());
        }
        assert!(critical_graphics_state(&record(&[7], 0, &g)).is_none());
        assert!(critical_graphics_state(&mesh[..mesh.len() - 1]).is_none());
        let mut trailing = mesh;
        trailing.push(0);
        assert!(critical_graphics_state(&trailing).is_none());
        g.targets.NumRenderTargets = 1;
        assert!(critical_graphics_state(&record(&[7], 1, &g)).is_none());
        g.targets.NumRenderTargets = 0;
        g.depth.DepthEnable = false.into();
        g.depth.StencilEnable = false.into();
        assert!(critical_graphics_state(&record(&[7], 1, &g)).is_none());
    }

    #[test]
    fn compute_cohort_requires_the_complete_single_stage_record() {
        let mut entry = [0u8; 51];
        entry[16] = 1;
        entry[17] = 5;
        assert!(compute_entry(&entry));
        assert!(!compute_entry(&entry[..50]));
        entry[50] = 1;
        assert!(!compute_entry(&entry));
        entry[50] = 0;
        entry[17] = 1;
        assert!(!compute_entry(&entry));
        entry[17] = 5;
        entry[16] = 2;
        assert!(!compute_entry(&entry));
    }

    #[test]
    fn a_state_comes_back_as_it_was() {
        let mut g = GraphicsState { sample_mask: 7, depth_bounds: true, ..Default::default() };
        g.rasterizer.DepthBias = -3;
        g.rasterizer.SlopeScaledDepthBias = 1.25;
        g.blend.RenderTarget[3].RenderTargetWriteMask = 5;
        g.depth.StencilReadMask = 9;
        g.targets.NumRenderTargets = 2;
        g.targets.RTFormats[1] = DXGI_FORMAT_R8_UNORM;
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        g.names = vec![CString::new("POSITION").unwrap(), CString::new("T").unwrap()];
        g.inputs = g
            .names
            .iter()
            .enumerate()
            .map(|(n, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: n as u32,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 2,
                AlignedByteOffset: D3D12_APPEND_ALIGNED_ELEMENT,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                InstanceDataStepRate: 4,
            })
            .collect();
        let mut bytes = Vec::new();
        g.put(&mut bytes);
        let back = GraphicsState::get(&bytes).expect("whole");
        assert_eq!(back.describe(), g.describe());
        assert!(GraphicsState::get(&bytes[..bytes.len() - 1]).is_none());
        assert!(GraphicsState::get(&bytes[..9]).is_none());
    }

    /// A container laid out like the title's own: header, one part (HASH: a
    /// dword of flags, then the digest), and `extra` bytes after the part that
    /// stand for a variant of the same program.
    const TEST_NAMES: [&[u8]; 2] = [b"First_Pass", b"Second_Pass"];

    fn stock_with(digest: [u8; 16], extra: &[u8]) -> Vec<u8> {
        let total = 0x24 + 8 + 20 + extra.len() as u32;
        let mut c = b"DXBC".to_vec();
        c.extend([0u8; 16]);
        c.extend(1u32.to_le_bytes());
        c.extend(total.to_le_bytes());
        c.extend(1u32.to_le_bytes());
        c.extend(0x24u32.to_le_bytes());
        c.extend(b"HASH");
        c.extend(20u32.to_le_bytes());
        c.extend(0u32.to_le_bytes());
        c.extend(digest);
        c.extend(extra);
        c
    }

    fn stock(digest: [u8; 16]) -> Vec<u8> {
        stock_with(digest, &[])
    }

    /// One record of the shader book: stage, blake3, length, container.
    fn record(stage: u8, container: &[u8]) -> Vec<u8> {
        let mut r = vec![stage];
        r.extend(blake3::hash(container).as_bytes());
        r.extend((container.len() as u32).to_le_bytes());
        r.extend(container);
        r
    }

    #[test]
    fn stock_scratch_keeps_exact_immutable_mapping_and_original_live_read_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot");
        let payload: Vec<u8> = (0..8193usize).map(|i| (i.wrapping_mul(23) >> 2) as u8).collect();
        let digest = *blake3::hash(&payload).as_bytes();
        let mut snapshot = vec![0x5a; 17];
        snapshot.extend_from_slice(&payload);
        std::fs::write(&path, &snapshot).unwrap();
        let mut backing = ContainerBacking {
            file: Arc::new(super::super::library::Mapped::open_immutable(&path).unwrap()),
            places: HashMap::from([(digest, 17..17+payload.len())]),
        };
        let read = |bytes: &mut [u8]| {
            assert_eq!(bytes.len(), payload.len());
            bytes.copy_from_slice(&payload);
            Ok(bytes.len())
        };
        let StockRead::Backed(first) = read_stock(payload.len(), &digest, Some(&backing), read).unwrap()
            else { panic!("expected mapped backing") };
        let StockRead::Backed(second) = read_stock(payload.len(), &digest, Some(&backing), read).unwrap()
            else { panic!("expected mapped backing") };
        assert_eq!(first.as_ref(), payload.as_slice());
        assert_eq!(first.as_ptr(), second.as_ptr());
        assert!(matches!(read_stock(payload.len(), &digest, Some(&backing), |_| Ok(1)),
            Err("stock book short read")));
        assert!(matches!(read_stock(payload.len(), &digest, Some(&backing), |_| Err(std::io::ErrorKind::Other.into())),
            Err("stock book read failed")));
        assert!(matches!(read_stock(payload.len(), &digest, Some(&backing), |bytes| {
            bytes.fill(0);
            Ok(bytes.len())
        }), Err("stock book digest mismatch")));
        // Equal-length wrong mapping even under the correct digest index:
        // keep the verified live bytes, never the wrong snapshot.
        backing.places.insert(digest, 0..payload.len());
        let StockRead::Heap(owned) = read_stock(payload.len(), &digest, Some(&backing), read).unwrap()
            else { panic!("stale mapping admitted") };
        assert_eq!(owned, payload);
        let StockRead::Heap(owned) = read_stock(payload.len(), &digest, None, read).unwrap()
            else { panic!("unbacked read changed") };
        assert_eq!(owned, payload);
        // Published mapping owns the original immutable file independently.
        drop(backing);
        assert_eq!(first.as_ref(), payload.as_slice());
    }

    #[test]
    fn streamed_shader_book_records_match_the_previous_format() {
        let a = vec![5u8; 19];
        let b = vec![9u8; 130_000];
        let mut out = std::io::BufWriter::with_capacity(64 << 10, Vec::new());
        for (stage, bytes) in [(0, &a), (5, &b)] {
            write_shader_record(&mut out, blake3::hash(bytes).as_bytes(), stage, bytes).unwrap();
        }
        let actual = out.into_inner().unwrap();
        let mut expected = record(0, &a);
        expected.extend(record(5, &b));
        assert_eq!(actual, expected);
        let mut seen = Vec::new();
        assert_eq!(walk_shader_bytes(&actual, |stage, _, _, len| seen.push((stage, len))), actual.len() as u64);
        assert_eq!(seen, [(0, 19), (5, 130_000)]);
    }

    fn logged(container: &[u8]) -> String {
        blake3::hash(container).to_hex()[..16].to_owned()
    }

    // programs() and stock_hashes() are not tested: they read the process-wide
    // cache folder, which a test must not touch.
    #[test]
    fn the_book_gives_the_stock_hashes_of_a_program() {
        let dir = std::env::temp_dir().join(format!("victory-programs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (d, e) = ([0x11u8; 16], [0x22u8; 16]);
        let (one, two) = (stock(d), stock(e));
        let made = b"VPCS filler".to_vec();
        let variant = stock_with(d, &[7, 7, 7, 7]);
        let mut book = Vec::new();
        for c in [&one, &two, &made, &variant] {
            book.extend(record(5, c));
        }
        // a torn tail
        book.extend_from_slice(&record(5, &one)[..20]);
        std::fs::write(dir.join(SHADERS), &book).unwrap();
        let names = TEST_NAMES.map(|n| n.to_vec());
        let (map, skipped) = index_with(&dir, &names);
        let (borrowed, borrowed_skipped) = index_bytes(&book, &names);
        assert_eq!(borrowed_skipped, skipped);
        assert_eq!(borrowed[&d].places, map[&d].places);
        assert_eq!(borrowed[&e].stock, map[&e].stock);
        assert_eq!(map.len(), 2);
        // the one container with no HASH part (the one made from pieces)
        assert_eq!(skipped, 1);
        assert_eq!(map[&d].stock, [logged(&one), logged(&variant)]);
        assert_eq!(map[&e].stock, [logged(&two)]);
        assert_eq!(map[&d].named, 0);
        assert!(index_with(&dir.join("missing"), &[]).0.is_empty());
        // a container that carries a name from `names()` marks its program with that name only
        let named = stock_with([0x33; 16], b"..Second_Pass\0");
        std::fs::write(dir.join(SHADERS), record(5, &named)).unwrap();
        let (map, _) = index_with(&dir, &TEST_NAMES.map(|n| n.to_vec()));
        assert_eq!(map[&[0x33; 16]].named, 0b10);
        // Names beyond the original PREFIX limit must stay invisible.
        let mut extra = vec![0u8; PREFIX];
        extra.extend_from_slice(b"Second_Pass");
        let long = stock_with([0x44; 16], &extra);
        let (map, skipped) = index_bytes(&record(5, &long), &names);
        assert_eq!(skipped, 0);
        assert_eq!(map[&[0x44; 16]].named, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn immutable_backing_requires_exact_bytes_and_survives_book_updates() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join(SHADERS);
        let snapshot = dir.path().join(IMMUTABLE_SHADERS);
        let a = b"shader A";
        let hash = *blake3::hash(a).as_bytes();
        std::fs::write(&source, record(5, a)).unwrap();
        let backing = ContainerBacking::open(dir.path()).unwrap();
        let held = backing.exact(&hash, a).unwrap();
        assert!(backing.exact(&hash, b"shader B").is_none());
        assert!(backing.exact(&[0; 32], a).is_none());
        assert!(std::fs::OpenOptions::new().write(true).open(&snapshot).is_err());
        std::fs::OpenOptions::new().append(true).open(&source).unwrap().write_all(&record(5, b"shader B")).unwrap();
        let next = ContainerBacking::open(dir.path()).unwrap();
        // Replacement is permitted by Windows when possible; the old view
        // remains valid even if the refresh was unable to replace it.
        assert!(next.exact(&hash, a).is_some());
        drop(backing);
        assert_eq!(&*held, a);
        drop(held);
        drop(next);
        let refreshed = ContainerBacking::open(dir.path()).unwrap();
        assert!(refreshed.exact(blake3::hash(b"shader B").as_bytes(), b"shader B").is_some());
    }

    #[test]
    fn a_torn_end_is_not_read() {
        let dir = std::env::temp_dir().join(format!("victory-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = Vec::new();
        for n in 0..3u8 {
            bytes.extend(20u32.to_le_bytes());
            bytes.extend([n; 20]);
        }
        std::fs::write(dir.join(PIPELINES), &bytes[..bytes.len() - 5]).unwrap();
        assert_eq!(count(&dir), 2);
        assert_eq!(walk_pipelines(&dir, |_, _| ()), 48);
        let mut shader = vec![5u8];
        shader.extend([9; 32]);
        shader.extend(4u32.to_le_bytes());
        shader.extend([1, 2, 3, 4]);
        let one = shader.len() as u64;
        shader.extend_from_slice(&shader.clone()[..20]);
        std::fs::write(dir.join(SHADERS), &shader).unwrap();
        let mut seen = Vec::new();
        assert_eq!(walk_shaders(&dir, |stage, hash, at, len| seen.push((stage, hash[0], at, len))), one);
        assert_eq!(seen, [(5, 9, 37, 4)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
