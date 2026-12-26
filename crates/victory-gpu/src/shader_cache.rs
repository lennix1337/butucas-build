//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator (the
//! tokens of its sources and the packages it links), by what it was told of
//! the host, and by the switches and title facts that this program's
//! translation asked for, with the answers it got (`victory_shader::asked`).
//! So a changed translator never serves an old translation, and a switch
//! retranslates only the programs that asked for it. Which questions each
//! program asked is kept beside the entries ([`index`]); a lookup asks them
//! again. Entries go through `victory-pipeline`'s content-addressed cache,
//! which writes them atomically; an entry that does not read back is
//! translated again.
//!
//! The entry is our own encoding of [`HostShader`], optionally with native
//! metadata: new fields must be added to the corresponding codecs too.

mod index;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use victory_pipeline::{Cache, CacheKey};
use victory_shader::asked::{self, Questions};
use victory_shader::emit::{HostShader, StaticSampler, UserData};
use victory_shader::resource::{RootIndexedView, TableRead};
use victory_shader::{Container, HwStage, NativeProgram, ResourceType, RootType, UsedResource};

/// The entries and, for each translator and host ([`base`]), the index of what was asked.
struct Store {
    cache: Cache,
    dir: PathBuf,
    indexes: Mutex<HashMap<[u8; 32], Arc<index::Index>>>,
}

impl Store {
    fn open(dir: PathBuf) -> Result<Store, String> {
        let cache = Cache::open(dir.clone()).map_err(|e| format!("{e:#}"))?;
        Ok(Store { cache, dir, indexes: Mutex::default() })
    }

    /// The index of `base`, read from its file the first time.
    fn index(&self, base: &[u8; 32]) -> Arc<index::Index> {
        self.indexes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(*base)
            .or_insert_with(|| {
                let hex: String = base[..8].iter().map(|b| format!("{b:02x}")).collect();
                Arc::new(index::Index::load(self.dir.join(format!("asked-{hex}.idx"))))
            })
            .clone()
    }
}

static STORE: OnceLock<Store> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// Under `VICTORY_SHADER_CACHE_CHECK`: translations served and made anew, and those that differed.
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERED: AtomicU64 = AtomicU64::new(0);
// Successful direct disk reads, encoded temporary allocation extents omitted,
// and bytes no longer copied from that allocation into the final DXIL Vec.
static DIRECT_CACHE_READS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn direct_cache_read() -> bool {
    crate::toggled_off!("VICTORY_SHADER_CACHE_DIRECT_READ")
}

pub(crate) fn direct_cache_read_line() {
    if direct_cache_read() {
        let [hits, encoded_temp_bytes, dxil_copy_bytes] =
            DIRECT_CACHE_READS.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(hits, encoded_temp_bytes, dxil_copy_bytes,
            "shader cache direct read (cumulative omitted full encoded allocations and DXIL copies; not resident bytes)");
    }
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Store::open(dir) {
        Ok(store) => {
            let _ = STORE.set(store);
        }
        Err(e) => tracing::warn!(error = %e, id = "E-GPU-SHADER-CACHE-SHADER-CACHE", "no shader cache"),
    }
}

/// Whether there is a cache: a translation comes back from it.
pub(crate) fn there() -> bool {
    STORE.get().is_some()
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// [`counts`] in words, for `victory shaders`.
pub fn counts_line() -> String {
    let (hits, misses) = counts();
    let mut line = format!("{misses} translated now, {hits} taken from the cache");
    if check() {
        let (checked, differed) = (CHECKED.load(Ordering::Relaxed), DIFFERED.load(Ordering::Relaxed));
        line.push_str(&format!("; {checked} of those translated again and compared, {differed} differ"));
    }
    line
}

/// `VICTORY_SHADER_CACHE_CHECK=1` (off), read once: every translation served from the cache is
/// also made anew and compared with what was served; a difference is an error in the log and in
/// [`counts_line`]. A difference means the cache served a stale translation (or the translator
/// is not deterministic). As slow as having no cache.
fn check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_CACHE_CHECK").is_some_and(|v| v == "1"))
}

/// `VICTORY_SHADER_CACHE_META=1` (off): cache the native metadata with the host
/// code, so warm translation does not inflate or decode the console programs.
pub(crate) fn meta_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_CACHE_META").is_some_and(|v| v == "1"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeMeta {
    pub(crate) used: Vec<UsedResource>,
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) threads: Option<[u32; 3]>,
}

/// Preserve the local classifications: raw-address writes are Flat/Global
/// only, while unknown instructions and indirect jumps are buffer writers.
pub(crate) fn native_meta(programs: Vec<NativeProgram>) -> NativeMeta {
    use victory_shader::{gfx10::{Encoding, decode}, native::StageIo};
    let (mut stores, mut stores_by_address) = (programs.is_empty(), programs.is_empty());
    for program in &programs {
        let Ok(code) = decode(&program.code) else {
            stores = true;
            stores_by_address = true;
            break;
        };
        for i in &code {
            let writes = || i.name().is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"));
            match i.encoding {
                Encoding::Flat | Encoding::Global if writes() => {
                    stores = true;
                    stores_by_address = true;
                    break;
                }
                Encoding::Mubuf | Encoding::Mtbuf | Encoding::Smem if !stores => stores = writes(),
                Encoding::Sop1 if !stores => stores = i.name().is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
                _ => {}
            }
        }
        if stores && stores_by_address {
            break;
        }
    }
    let threads = programs.iter().find_map(|p| match &p.io {
        StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let used = programs.into_iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Gs | HwStage::Ps | HwStage::Ms | HwStage::Cs))
        .map(|p| p.used).unwrap_or_default();
    NativeMeta { used, stores, stores_by_address, threads }
}

fn read_native_meta(container: &[u8]) -> Result<NativeMeta, String> {
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = victory_shader::native::container_programs(container, &c).map_err(|e| e.to_string())?;
    Ok(native_meta(programs))
}

/// What identifies a translation beside its container and what it asked: the translator's code
/// and build (`victory_shader::emit::build_identity`, `build.rs`), the form entries are kept in
/// (the tokens of this file), and what the translator was told of the host. Not our executable:
/// a rebuild of anything else used to translate every shader again.
fn base() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        // (said once a run, whether or not anything is translated)
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                id = "E-GPU-SHADER-CACHE-VICTORY-SHADER-LOOP-LIMIT",
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        match victory_shader::emit::legacy_mul_trust() {
            Some((_, Some(fault))) => tracing::warn!(
                fault,
                id = "E-GPU-SHADER-CACHE-LEGACY-MUL-TRUST",
                "VICTORY_LEGACY_MUL_TRUST: no program is trusted"
            ),
            Some((programs, None)) => tracing::info!(programs, "VICTORY_LEGACY_MUL_TRUST: their loads are taken as finite"),
            None => {}
        }
        if victory_shader::emit::early_depth() {
            tracing::info!(
                "VICTORY_EARLY_DEPTH=1: pixel programs whose console code tests depth before them get the host's early depth-stencil test"
            );
        }
        [env!("VICTORY_CACHE_FORMAT").as_bytes(), &victory_shader::emit::build_identity()].concat()
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    hash.update(&[u8::from(victory_shader::emit::host_nvidia())]);
    *hash.finalize().as_bytes()
}

/// What tells one set of translations from another for what is not kept program by program (the
/// preload's marker, the list of failures): [`base`] with every switch the translator knows and
/// the title facts it takes. Coarser than the cache's own keys: after a switch these start over,
/// and the cache then gives back every program that did not ask for it.
pub(crate) fn translation() -> [u8; 32] {
    static SWITCHES: OnceLock<Vec<u8>> = OnceLock::new();
    let base = base();
    let switches = SWITCHES.get_or_init(|| {
        [victory_shader::emit::switch_values(), victory_shader::emit::title_key().into_bytes()].concat()
    });
    let mut hash = blake3::Hasher::new();
    hash.update(&base);
    hash.update(switches);
    *hash.finalize().as_bytes()
}

/// A program a replacement will be taken for is translated, and keyed, without the
/// recogniser of walks (`VICTORY_RT_AUTO`; the answer is in the key, `asked::walks`): its translation then only gives the interface
/// the replacement is checked against, which stays the one it was checked against before.
fn as_taken<R>(container: &[u8], f: impl FnOnce() -> R) -> R {
    use victory_shader::emit::sites;
    let replaced = sites::auto() != sites::Auto::Off
        && sites::enabled()
        && crate::pipeline::replace_covers(&blake3::hash(container).to_hex()[..16]);
    if replaced { sites::without_recognition(f) } else { f() }
}

/// [`translation`] for the translation of `container`: with what its host ray-query sites and
/// the title's rules for it add (`victory_shader::emit::sites::key`, nothing for a program not
/// listed).
fn translation_for(container: &[u8]) -> [u8; 32] {
    let key = victory_shader::emit::sites::key(container);
    if key.is_empty() {
        return translation();
    }
    let mut hash = blake3::Hasher::new();
    hash.update(&translation());
    hash.update(&key);
    *hash.finalize().as_bytes()
}

/// What names a container that did not translate, for the list of them that
/// pipelines from pieces keep between runs (`pipeline::pieces`): the
/// container's BLAKE3 under the translator's identity ([`translation`]), so
/// that a changed translator or setting never meets an entry of an older one.
/// Hashes only: nothing of the title's bytes goes into the list.
pub(crate) fn untranslated_key(container: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&as_taken(container, || translation_for(container)));
    hash.update(blake3::hash(container).as_bytes());
    *hash.finalize().as_bytes()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    if let Some(store) = STORE.get()
        && !check()
    {
        let version = if meta_enabled() { META_VERSION } else { CONVERTER_VERSION };
        if as_taken(container, || find(store, &base(), container, version).is_some()) {
            HITS.fetch_add(1, Ordering::Relaxed);
            return Ok(true);
        }
    }
    let before = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    // (only for the answer; with several threads another's translation may be counted)
    Ok(MISSES.load(Ordering::Relaxed) == before)
}

/// The translation of a console shader container, from the cache when
/// there is one.
/// The programs translated or loaded so far by the counter of `VICTORY_LEGACY_MUL_WATCH` they
/// share (diagnostics builds): the hashes the watch's lines name.
#[cfg(feature = "diagnostics")]
static WATCHED: std::sync::Mutex<Vec<(u32, String)>> = std::sync::Mutex::new(Vec::new());

/// The hashes of the programs on counter `index`, space apart.
#[cfg(feature = "diagnostics")]
pub(crate) fn watch_programs(index: u32) -> String {
    let list = WATCHED.lock().unwrap();
    list.iter().filter(|(i, _)| *i == index).map(|(_, h)| h.as_str()).collect::<Vec<_>>().join(" ")
}

fn note_watch(container: &[u8]) {
    #[cfg(feature = "diagnostics")]
    if std::env::var_os("VICTORY_LEGACY_MUL_WATCH").is_some_and(|v| v != "0") {
        let hash = blake3::hash(container).to_hex();
        let Some(index) = victory_shader::emit::watch_index(&hash[..16]) else {
            return;
        };
        let mut list = WATCHED.lock().unwrap();
        if !list.iter().any(|(_, h)| *h == hash[..16]) {
            list.push((index, hash[..16].to_owned()));
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = container;
}

fn translate_host(c: &[u8]) -> Result<HostShader, String> {
    let hash = blake3::hash(c).to_hex();
    victory_shader::emit::with_shader(&hash[..16], || victory_shader::emit::translate(c)).map_err(|e| e.to_string())
}

pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    if meta_enabled() {
        return host_shader_with_meta(container).map(|(host, _)| host);
    }
    note_watch(container);
    as_taken(container, || match STORE.get() {
        Some(store) => cached(store, &base(), container, translate_host),
        None => translate_host(container),
    })
}

pub(crate) fn host_shader_with_meta(container: &[u8]) -> Result<(HostShader, NativeMeta), String> {
    host_shader_with_meta_receipt(container).map(|(value, _)| value)
}

/// True only for a decoded entry read directly from its exact disk key,
/// never for a newly translated, migrated or fallback result.
pub(crate) fn host_shader_with_meta_receipt(container: &[u8]) -> Result<((HostShader, NativeMeta), bool), String> {
    note_watch(container);
    as_taken(container, || match STORE.get() {
        Some(store) => cached_meta(store, &base(), container, read_native_meta, translate_host),
        None => {
            let meta = read_native_meta(container)?;
            Ok(((translate_host(container)?, meta), false))
        }
    })
}

const CONVERTER_ID: &str = "shader.dxil";
// The build fingerprint in the input does the versioning.
const CONVERTER_VERSION: u32 = 1;
// Keep the ordinary cache format separate when the experiment is off.
const META_VERSION: u32 = 2;

/// The entry's key: the translator and host, the container, and what its translation asked with
/// the answers it got.
fn entry_key(base: &[u8; 32], program: &[u8; 32], asked: &[u8], version: u32) -> CacheKey {
    CacheKey::from_parts(CONVERTER_ID, version, &[base, program, asked])
}

/// The entry that holds what a translation of `container` would be now: of the sets of questions
/// its translations have asked, the first whose answers today name an entry that is there.
fn find(store: &Store, base: &[u8; 32], container: &[u8], version: u32) -> Option<(PathBuf, Arc<Questions>)> {
    let program = *blake3::hash(container).as_bytes();
    store.index(base).of(&program).into_iter().find_map(|questions| {
        let path = store.cache.path_for(&entry_key(base, &program, &questions.now(container), version));
        path.is_file().then_some((path, questions))
    })
}

/// The kept translation, read and decoded; an entry that does not read back is taken away. What
/// it asked goes into a recording around the caller's, if there is one.
fn held<T>(
    store: &Store,
    base: &[u8; 32],
    container: &[u8],
    version: u32,
    decode_entry: impl Fn(&[u8]) -> Option<T>,
    direct_entry: impl Fn(&std::path::Path) -> Option<(T, [u64; 2])>,
) -> Option<T> {
    let (path, questions) = find(store, base, container, version)?;
    if direct_cache_read()
        && let Some((shader, [encoded, dxil])) = direct_entry(&path)
    {
        DIRECT_CACHE_READS[0].fetch_add(1, Ordering::Relaxed);
        DIRECT_CACHE_READS[1].fetch_add(encoded, Ordering::Relaxed);
        DIRECT_CACHE_READS[2].fetch_add(dxil, Ordering::Relaxed);
        tracing::debug!(path = %path.display(), "shader from the cache (direct read)");
        questions.ask_again(container);
        return Some(shader);
    }
    // A missing, busy, oversized, or malformed file follows exactly the
    // existing read/repair/translate path. Never admit a partial entry.
    let bytes = std::fs::read(&path).ok()?;
    let shader = decode_entry(&bytes);
    if shader.is_some() {
        tracing::debug!(path = %path.display(), "shader from the cache");
        questions.ask_again(container);
    } else {
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    shader
}

fn cached(
    store: &Store,
    base: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_entry(store, base, container, CONVERTER_VERSION, |c| translate(c).map(|host| (host, true)), (encode, decode),
        |path| direct_read_entry(path, false).map(|(host, _, stats)| (host, stats))).map(|(host, _)| host)
}

fn cached_meta(
    store: &Store,
    base: &[u8; 32],
    container: &[u8],
    inspect: impl Fn(&[u8]) -> Result<NativeMeta, String>,
    translate: impl Fn(&[u8]) -> Result<HostShader, String>,
) -> Result<((HostShader, NativeMeta), bool), String> {
    cached_entry(store, base, container, META_VERSION, |c| {
        let meta = inspect(c)?;
        // A v1 entry under the same translator, settings and answers already
        // has the correct DXIL. Only its native metadata is missing.
        let old = held(store, base, c, CONVERTER_VERSION, decode, |_| None);
        let (host, translated) = match old {
            Some(host) => (host, false),
            None => (translate(c)?, true),
        };
        Ok(((host, meta), translated))
    }, (encode_meta_entry, decode_meta_entry),
        |path| direct_read_entry(path, true).and_then(|(host, meta, stats)| Some(((host, meta?), stats))))
}

/// The translation and whether it was read from its own entry.
fn cached_entry<T>(
    store: &Store,
    base: &[u8; 32],
    container: &[u8],
    version: u32,
    translate: impl Fn(&[u8]) -> Result<(T, bool), String>,
    codec: (impl Fn(&T) -> Vec<u8>, impl Fn(&[u8]) -> Option<T>),
    direct_entry: impl Fn(&std::path::Path) -> Option<(T, [u64; 2])>,
) -> Result<(T, bool), String> {
    let (encode_entry, decode_entry) = codec;
    if let Some(shader) = held(store, base, container, version, &decode_entry, direct_entry) {
        HITS.fetch_add(1, Ordering::Relaxed);
        if check() {
            CHECKED.fetch_add(1, Ordering::Relaxed);
            let fresh = translate(container).map(|(fresh, _)| encode_entry(&fresh));
            if fresh.as_ref() != Ok(&encode_entry(&shader)) {
                DIFFERED.fetch_add(1, Ordering::Relaxed);
                let hash = blake3::hash(container).to_hex();
                tracing::error!(hash = &hash[..16], error = fresh.err(), id = "E-GPU-SHADER-CACHE-STALE-ENTRY", "the shader cache served a translation that differs from a new one");
                eprintln!("shader cache check: {} differs from a new translation", &hash[..16]);
            }
        }
        return Ok((shader, true));
    }
    let (made, questions) = asked::record(|| translate(container));
    // (failures are not kept)
    let (shader, translated) = made?;
    let program = *blake3::hash(container).as_bytes();
    let key = entry_key(base, &program, &questions.bytes(), version);
    // (an entry no index named, and that does not read back, is written over)
    let path = store.cache.path_for(&key);
    if std::fs::read(&path).is_ok_and(|kept| decode_entry(&kept).is_none()) {
        let _ = std::fs::remove_file(&path);
    }
    let (_, path) = store
        .cache
        .get_or_insert_with(&key, CONVERTER_ID, version, || Ok(encode_entry(&shader)))
        .map_err(|e| format!("{e:#}"))?;
    store.index(base).add(program, questions.questions());
    let (counter, what) = if translated {
        (&MISSES, "translated and cached")
    } else {
        (&HITS, "host from the cache; native metadata added")
    };
    counter.fetch_add(1, Ordering::Relaxed);
    tracing::debug!(path = %path.display(), "shader {what}");
    Ok((shader, false))
}

const MAGIC: &[u8; 4] = b"VSH2";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    encode_fields(s, MAGIC.to_vec())
}

fn encode_fields(s: &HostShader, mut out: Vec<u8>) -> Vec<u8> {
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, u32::from(s.heap_structures));
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.table_reads.len() as u32);
    for read in &s.table_reads {
        for value in [u32::from(read.table_slot), read.first, read.count] {
            word(&mut out, value);
        }
    }
    word(&mut out, u32::from(s.writes_buffers) | u32::from(s.stores_textures) << 1);
    // (Both left out where there are none, so that an entry without them is as it was.)
    if !s.table_cbvs.is_empty() || s.mesh_compute.is_some() {
        word(&mut out, s.table_cbvs.len() as u32);
        for &(slot, off, end) in &s.table_cbvs {
            word(&mut out, u32::from(slot));
            word(&mut out, off);
            word(&mut out, end);
        }
    }
    if let Some(forms) = &s.mesh_compute {
        for code in [&forms.code, &forms.plain] {
            word(&mut out, code.len() as u32);
            out.extend(code);
        }
        word(&mut out, u32::from(forms.takes_textures));
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    let (header, rest) = bytes.split_at_checked(12)?;
    let (stage, n) = host_header(header)?;
    let (dxil, tail) = rest.split_at_checked(n)?;
    decode_tail(stage, dxil.to_vec(), tail)
}

fn host_header(header: &[u8]) -> Option<(HwStage, usize)> {
    if header.len() != 12 || &header[..4] != MAGIC {
        return None;
    }
    let stage = *STAGES.get(u32::from_le_bytes(header[4..8].try_into().ok()?) as usize)?;
    let n = u32::from_le_bytes(header[8..12].try_into().ok()?) as usize;
    Some((stage, n))
}

fn decode_tail(stage: HwStage, dxil: Vec<u8>, bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let heap_structures = match r.word()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut table_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        table_reads.push(TableRead { table_slot: u8::try_from(r.word()?).ok()?, first: r.word()?, count: r.word()? });
    }
    let writes = r.word()?;
    if writes > 3 {
        return None;
    }
    let mut table_cbvs = Vec::new();
    if !r.0.is_empty() {
        let n = r.word()? as usize;
        table_cbvs.reserve(n.min(64));
        for _ in 0..n {
            table_cbvs.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?));
        }
    }
    let mut mesh_compute = None;
    if !r.0.is_empty() {
        let mut code = || {
            let n = r.word()? as usize;
            Some(r.take(n)?.to_vec())
        };
        let (code, plain) = (code()?, code()?);
        mesh_compute = Some(victory_shader::emit::MeshCompute { code, plain, takes_textures: r.word()? != 0 });
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        heap_structures,
        table_cbvs,
        root_indexed_views,
        table_reads,
        writes_buffers: writes & 1 != 0,
        stores_textures: writes & 2 != 0,
        mesh_compute,
    })
}

/// A checksummed native metadata prefix followed by the existing host entry.
/// Other root/resource kinds retain their full raw values without aliasing.
fn encode_meta_entry((host, meta): &(HostShader, NativeMeta)) -> Vec<u8> {
    let mut body = Vec::new();
    let word = |out: &mut Vec<u8>, value: u32| out.extend(value.to_le_bytes());
    word(&mut body, u32::from(meta.stores) | (u32::from(meta.stores_by_address) << 1));
    for n in meta.threads.unwrap_or([0; 3]) {
        word(&mut body, n);
    }
    word(&mut body, meta.used.len() as u32);
    for u in &meta.used {
        let kind = match u.kind {
            ResourceType::Srv => 0,
            ResourceType::Sampler => 1,
            ResourceType::Cbv => 2,
            ResourceType::Uav => 3,
            ResourceType::Other(n) => 4 + u32::from(n),
        };
        let (root, raw) = match u.root {
            RootType::Other(n) => (6, n),
            root => (root_code(root), 0),
        };
        for n in [kind, root, raw, u.table_offset_dwords, u.lower_bound, u.stride, u32::from(u.dwords), u32::from(u.user_data), u32::from(u.slot)] {
            word(&mut body, n);
        }
    }
    let mut out = b"VSM1".to_vec();
    word(&mut out, body.len() as u32);
    out.extend(blake3::hash(&body).as_bytes());
    out.extend(body);
    out.extend(MAGIC);
    encode_fields(host, out)
}

fn decode_meta_entry(bytes: &[u8]) -> Option<(HostShader, NativeMeta)> {
    let (meta, host) = decode_native_prefix(bytes)?;
    Some((decode(host)?, meta))
}

fn decode_native_prefix(bytes: &[u8]) -> Option<(NativeMeta, &[u8])> {
    let (header, rest) = bytes.split_at_checked(40)?;
    if &header[..4] != b"VSM1" {
        return None;
    }
    let len = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
    let (body, host) = rest.split_at_checked(len)?;
    if blake3::hash(body).as_bytes() != &header[8..40] {
        return None;
    }
    let (words, rest) = body.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let mut words = words.iter();
    let mut word = || Some(u32::from_le_bytes(*words.next()?));
    let flags = word()?;
    if !matches!(flags, 0 | 1 | 3) {
        return None;
    }
    let threads = match [word()?, word()?, word()?] {
        [0, 0, 0] => None,
        n if n.iter().all(|&x| x > 0) => Some(n),
        _ => return None,
    };
    let n = word()? as usize;
    if n.checked_mul(36)?.checked_add(20)? != body.len() {
        return None;
    }
    let mut used = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        let kind = match word()? {
            0 => ResourceType::Srv,
            1 => ResourceType::Sampler,
            2 => ResourceType::Cbv,
            3 => ResourceType::Uav,
            n => ResourceType::Other(u8::try_from(n - 4).ok()?),
        };
        let root = match (word()?, word()?) {
            (6, raw) => RootType::Other(raw),
            (code @ 0..=5, 0) => root_type(code),
            _ => return None,
        };
        used.push(UsedResource {
            kind, root, table_offset_dwords: word()?, lower_bound: word()?, stride: word()?,
            dwords: u8::try_from(word()?).ok()?, user_data: u8::try_from(word()?).ok()?, slot: u8::try_from(word()?).ok()?,
        });
    }
    let meta = NativeMeta { used, stores: flags & 1 != 0, stores_by_address: flags & 2 != 0, threads };
    Some((meta, host))
}

/// A warm hit from the exact cache key: read DXIL straight into its final
/// owned Vec instead of allocating a second full serialized entry and
/// copying its DXIL slice. The same host tail and native prefix decoders
/// validate every field, checksum and trailing byte. The file handle pins
/// the exact opened file across reads and denies in-place writes on Windows;
/// atomic replacement of the cache name remains permitted.
/// The small metadata allocations and maximum file size are admission caps,
/// not new format restrictions: larger valid records use the old decoder.
fn direct_read_entry(path: &std::path::Path, with_meta: bool)
    -> Option<(HostShader, Option<NativeMeta>, [u64; 2])>
{
    use std::io::Read;
    const MAX_META: usize = 64 << 10;
    const MAX_ENTRY: u64 = 16 << 20;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1 | 4); // FILE_SHARE_READ | FILE_SHARE_DELETE
    }
    let mut file = options.open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if !(12..=MAX_ENTRY).contains(&size) { return None; }
    let mut remaining = usize::try_from(size).ok()?;
    let meta = if with_meta {
        let mut header = [0u8; 40];
        file.read_exact(&mut header).ok()?;
        if &header[..4] != b"VSM1" { return None; }
        let n = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        if n > MAX_META { return None; }
        let prefix_size = 40usize.checked_add(n)?;
        remaining = remaining.checked_sub(prefix_size)?;
        let mut prefix = Vec::with_capacity(prefix_size);
        prefix.extend_from_slice(&header);
        // Exactly n bytes, no allocation of the full serialized entry.
        (&mut file).take(n as u64).read_to_end(&mut prefix).ok()?;
        if prefix.len() != prefix_size { return None; }
        let (meta, rest) = decode_native_prefix(&prefix)?;
        if !rest.is_empty() { return None; }
        Some(meta)
    } else { None };
    let mut header = [0u8; 12];
    file.read_exact(&mut header).ok()?;
    let (stage, n) = host_header(&header)?;
    let tail_len = remaining.checked_sub(12)?.checked_sub(n)?;
    if tail_len > MAX_META { return None; }
    let mut dxil = Vec::with_capacity(n);
    (&mut file).take(n as u64).read_to_end(&mut dxil).ok()?;
    if dxil.len() != n { return None; }
    let mut tail = Vec::with_capacity(tail_len);
    (&mut file).take(tail_len as u64).read_to_end(&mut tail).ok()?;
    if tail.len() != tail_len { return None; }
    let mut eof = [0u8; 1];
    if file.read(&mut eof).ok()? != 0 { return None; }
    let host = decode_tail(stage, dxil, &tail)?;
    Some((host, meta, [size, n as u64]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            heap_structures: false,
            table_cbvs: vec![(0, 8, 64)],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            table_reads: vec![TableRead { table_slot: 1, first: 3, count: 2 }],
            writes_buffers: true,
            stores_textures: false,
            mesh_compute: None,
        }
    }

    /// A translation is served while what it asked is answered alike, and made again when not;
    /// a switch it did not ask for changes nothing.
    #[test]
    fn a_translation_is_kept_by_what_it_asked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().to_owned()).unwrap();
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |c: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            let _ = victory_shader::emit::translate(c);
            Ok(shader())
        };
        let get = || cached(&store, &[9; 32], container, translate).map(|_| runs.load(Ordering::Relaxed));
        assert_eq!(get(), Ok(1));
        assert_eq!(get(), Ok(1));
        // (read again from the files, as another process does)
        let again = Store::open(dir.path().to_owned()).unwrap();
        assert_eq!(cached(&again, &[9; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Store::open(dir.path().to_owned()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            if e.extension().is_none_or(|x| x != "idx") {
                std::fs::write(e, b"VSH1 broken").unwrap();
            }
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }

    fn metadata() -> NativeMeta {
        NativeMeta {
            used: [ResourceType::Srv, ResourceType::Sampler, ResourceType::Cbv, ResourceType::Uav, ResourceType::Other(255)]
                .into_iter().enumerate().map(|(n, kind)| UsedResource {
                    kind, root: if n == 4 { RootType::Other(u32::MAX) } else { RootType::Table },
                    table_offset_dwords: n as u32, lower_bound: 2, stride: 8,
                    dwords: 4, user_data: 3, slot: 1,
                }).collect(),
            stores: true, stores_by_address: false, threads: Some([8, 4, 1]),
        }
    }

    #[test]
    fn direct_cache_reads_match_original_and_refuse_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entry");
        let mut host = shader();
        host.dxil = (0..1_048_579usize).map(|i| (i.wrapping_mul(13) >> 3) as u8).collect();
        for with_meta in [false, true] {
            let encoded = if with_meta { encode_meta_entry(&(host.clone(), metadata())) } else { encode(&host) };
            std::fs::write(&path, &encoded).unwrap();
            let (actual, meta, stats) = direct_read_entry(&path, with_meta).unwrap();
            assert_eq!(actual, host);
            assert_eq!(meta, with_meta.then(metadata));
            assert_eq!(stats, [encoded.len() as u64, host.dxil.len() as u64]);
            assert!(direct_read_entry(&path, !with_meta).is_none());
            for n in [0, 3, 11, encoded.len() - 1] {
                std::fs::write(&path, &encoded[..n]).unwrap();
                assert!(direct_read_entry(&path, with_meta).is_none());
            }
            let mut extra = encoded.clone();
            extra.push(0);
            std::fs::write(&path, &extra).unwrap();
            assert!(direct_read_entry(&path, with_meta).is_none());
            let mut corrupt = encoded.clone();
            if with_meta { corrupt[40] ^= 1; }
            else { corrupt[8..12].copy_from_slice(&u32::MAX.to_le_bytes()); }
            std::fs::write(&path, &corrupt).unwrap();
            assert!(direct_read_entry(&path, with_meta).is_none());
        }
    }

    #[test]
    fn metadata_round_trips_and_rejects_corruption() {
        let original = (shader(), metadata());
        let bytes = encode_meta_entry(&original);
        assert_eq!(decode_meta_entry(&bytes), Some(original));
        assert!(decode_meta_entry(&bytes[..bytes.len() - 1]).is_none());
        assert!(decode_meta_entry(&encode(&shader())).is_none());
        let mut corrupt = bytes;
        corrupt[40] ^= 1; // a valid-looking changed store flag must not be trusted
        assert!(decode_meta_entry(&corrupt).is_none());
    }

    #[test]
    fn native_metadata_keeps_first_supported_stage_and_nonzero_compute_group() {
        use victory_shader::native::{ComputeIo, StageIo};
        let program = |stage, threads, used| NativeProgram {
            stage, wave64: false, vgprs: 0, layout: vec![], used,
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads }),
            code: 0xBF81_0000u32.to_le_bytes().to_vec(),
        };
        let resources = metadata().used;
        let meta = native_meta(vec![
            program(HwStage::Hs, [0, 0, 0], vec![]),
            program(HwStage::Gs, [0, 4, 1], resources.clone()),
            program(HwStage::Cs, [8, 4, 1], vec![]),
        ]);
        assert_eq!(meta.used, resources);
        assert_eq!(meta.threads, Some([8, 4, 1]));
        assert!(!meta.stores && !meta.stores_by_address);
    }

    #[test]
    fn warm_metadata_cache_never_calls_native_translation_and_recovers_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Store::open(dir.path().to_owned()).unwrap();
        let build = [7; 32];
        let container = b"synthetic input";
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(((shader(), metadata()), true))
        };
        let get = || cached_entry(&cache, &build, container, META_VERSION, translate, (encode_meta_entry, decode_meta_entry),
            |path| direct_read_entry(path, true).and_then(|(host, meta, stats)| Some(((host, meta?), stats))));
        let program = *blake3::hash(container).as_bytes();
        assert_ne!(entry_key(&build, &program, b"", META_VERSION), entry_key(&build, &program, b"", CONVERTER_VERSION));
        assert_eq!(get(), Ok(((shader(), metadata()), false)));
        assert_eq!(get(), Ok(((shader(), metadata()), true)));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        let (path, _) = find(&cache, &build, container, META_VERSION).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[40] ^= 1;
        std::fs::write(path, bytes).unwrap();
        assert_eq!(get(), Ok(((shader(), metadata()), false)));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn metadata_migration_reuses_only_v1_from_the_same_build() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Store::open(dir.path().to_owned()).unwrap();
        let build = [7; 32];
        let container = b"synthetic input";
        cached(&cache, &build, container, |_| Ok(shader())).unwrap();
        let inspections = AtomicU64::new(0);
        let translations = AtomicU64::new(0);
        let inspect = |_: &[u8]| {
            inspections.fetch_add(1, Ordering::Relaxed);
            Ok(metadata())
        };
        let translate = |_: &[u8]| {
            translations.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        let get = |build| cached_meta(&cache, build, container, inspect, translate);
        assert_eq!(get(&build), Ok(((shader(), metadata()), false)));
        assert_eq!(get(&build), Ok(((shader(), metadata()), true)));
        assert_eq!(inspections.load(Ordering::Relaxed), 1);
        assert_eq!(translations.load(Ordering::Relaxed), 0);
        assert_eq!(get(&[8; 32]), Ok(((shader(), metadata()), false)));
        assert_eq!(inspections.load(Ordering::Relaxed), 2);
        assert_eq!(translations.load(Ordering::Relaxed), 1);
    }
}
