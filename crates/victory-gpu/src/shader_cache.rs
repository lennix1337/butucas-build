//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `victory-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`], optionally with native
//! metadata: new fields must be added to the corresponding codecs too.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_pipeline::{Cache, CacheKey};
use victory_shader::emit::{HostShader, StaticSampler, UserData};
use victory_shader::resource::{RootIndexedView, TableRead};
use victory_shader::{Container, HwStage, NativeProgram, ResourceType, RootType, UsedResource};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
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
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, id = "E-GPU-SHADER-CACHE-SHADER-CACHE", "no shader cache"),
    }
}

/// Whether there is a cache: a translation comes back from it.
pub(crate) fn there() -> bool {
    CACHE.get().is_some()
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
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

/// The key's entries for `VICTORY_FIRSTLANE_FUSE=1` and `VICTORY_SHADER_HOT`, each only while
/// on, so that the translations cached without them keep their key. Apart from each other:
/// `VICTORY_SHADER_HOT`'s FUSE bit makes `firstlane_fuse()` true too, which must not stand in
/// for the switch itself, or a run of one is served the other's translations.
fn switch_entries(fuse_asked: bool, hot: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    if fuse_asked {
        bytes.extend_from_slice(b"VICTORY_FIRSTLANE_FUSE=1");
        bytes.push(0);
    }
    if hot != 0 {
        bytes.extend_from_slice(b"VICTORY_SHADER_HOT=");
        bytes.extend_from_slice(&hot.to_le_bytes());
        bytes.push(0);
    }
    bytes
}

/// What identifies a translation beside its container: the translator
/// (the BLAKE3 of its sources, `build.rs`), the settings it runs with, and
/// what it was told of the host. Not our executable: a rebuild of anything
/// else used to translate every shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                id = "E-GPU-SHADER-CACHE-VICTORY-SHADER-LOOP-LIMIT",
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = env!("VICTORY_TRANSLATOR").as_bytes().to_vec();
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `VICTORY_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "VICTORY_WAVE_WIDE",
            "VICTORY_WAVE_WIDE_LAST",
            "VICTORY_WAVE_DEEP_SKIPS",
            "VICTORY_WAVE_OWN_BITS",
            "VICTORY_WAVE_LOCAL",
            "VICTORY_F16_NEAREST",
            "VICTORY_FILTER_3D",
            "VICTORY_HELPER_OWN",
            "VICTORY_FIRSTLANE_OWN",
            "VICTORY_FIRST_HALF",
            "VICTORY_STRICT_JOINS",
            "VICTORY_MESH_OUTPUT_STRICT",
            "VICTORY_MESH_FIRSTLANE",
            "VICTORY_BVH_FENCES",
            "VICTORY_BVH_BOUNDS",
            "VICTORY_THREAD_TICKET",
            "VICTORY_SHADER_PACK16",
            "VICTORY_SHADER_ADDR2",
            "VICTORY_SHADER_RAW_GRAPHICS",
            "VICTORY_PIECES_HEAP_PAIR",
            "VICTORY_SHADER_BFM64",
            "VICTORY_MINMAX_NONZERO",
            "VICTORY_MED3_CLAMP",
            "VICTORY_SHADER_LDS_SUB_CAS",
            "VICTORY_LDS_MIXED_GUARD",
            "VICTORY_EMPTY_EXEC_SKIP",
            "VICTORY_EXEC_LOAD_SKIPS",
            "VICTORY_MASK_RESTRICT",
            "VICTORY_WATER_INIT",
            "VICTORY_RCP_QUANTIZED",
            "VICTORY_RAW_CBV_DIAMOND",
            "VICTORY_WAVE_RECOVER",
            "VICTORY_SCC_WAVE",
            "VICTORY_GRAPHICS_GUARDED_SKIP",
            "VICTORY_EXECZ_MASK_PHI",
            "VICTORY_GRAPHICS_EXACT_RECOVERY",
            "VICTORY_MASK_FILL_SCC",
            "VICTORY_COMPLEMENT_PS_SCC",
            "VICTORY_EXECZ_ADJACENT_CLIP",
            "VICTORY_UNIFORM_CBV_SCC",
            "VICTORY_UNIFORM_CBV_SCC_REGION",
            "VICTORY_CFG_UNSPILL",
            "VICTORY_BROADCAST_SCC_DATA",
            "VICTORY_LOCAL_MASK_SELECT_SCC",
            "VICTORY_UNIFORM_HALF_SCC",
            "VICTORY_LANE_SPLIT",
            "VICTORY_PAIRED_LANES",
            "VICTORY_PAIRED_REFUSAL",
            "VICTORY_LEGACY_MUL_PLAIN",
            // These change the emitted loop exits and multiply guards, too.
            // An A/B must not silently reuse the other arm's translation.
            "VICTORY_COUNTED_LOOPS",
            "VICTORY_LOOP_LANE_EXIT",
            "VICTORY_SELF_MUL",
            "VICTORY_USER_ZERO",
            "VICTORY_PERM_COMPACT",
            "VICTORY_BDD_READONLY_IMPLIES",
            "VICTORY_BDD_BATCH_GIVEN",
            "VICTORY_SHADER_PAIR_EQ",
            "VICTORY_SHADER_LOOP_HANDLES",
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // These policies change the translated bytes. With either unset,
        // keep the cache key used by ordinary translations.
        if let Some(keep) = std::env::var_os("VICTORY_LEGACY_MUL_KEEP").filter(|v| !v.is_empty()) {
            bytes.extend_from_slice(b"VICTORY_LEGACY_MUL_KEEP=");
            bytes.extend_from_slice(keep.as_encoded_bytes());
            bytes.push(0);
        }
        if let Some(mode) = std::env::var_os("VICTORY_LEGACY_MUL_WATCH").filter(|v| v == "1" || v == "2") {
            bytes.extend_from_slice(b"VICTORY_LEGACY_MUL_WATCH=");
            bytes.extend_from_slice(mode.as_encoded_bytes());
            bytes.push(0);
        }
        // The paired form's early-outs kept as wave-wide exits (`VICTORY_PAIRED_EARLY_EXIT`, on): only
        // while it is off, so that the key of the default stays the one of ordinary translations.
        if std::env::var_os("VICTORY_PAIRED_EARLY_EXIT").is_some_and(|v| v == "0") {
            bytes.extend_from_slice(b"VICTORY_PAIRED_EARLY_EXIT=0");
            bytes.push(0);
        }
        // Whether a mesh program of several host waves runs as one wave of 32
        // (`VICTORY_MESH_WAVE32`, on): only while it is off, so that the key
        // of the default stays the one of ordinary translations.
        if !victory_shader::emit::mesh_wave32() {
            bytes.extend_from_slice(b"VICTORY_MESH_WAVE32=0");
            bytes.push(0);
        }
        // So is whether pixel programs keep the console's early depth test
        // (`VICTORY_EARLY_DEPTH=1`): only while it is on, so that the
        // translations cached without it are still served without it.
        if victory_shader::emit::early_depth() {
            tracing::info!(
                "VICTORY_EARLY_DEPTH=1: pixel programs whose console code tests depth before them get the host's early depth-stencil test"
            );
            bytes.extend_from_slice(b"VICTORY_EARLY_DEPTH=1");
            bytes.push(0);
        }
        // Which programs take the wave-wide form is read from the title's facts: a changed
        // file is a changed key. Only when there is a list, so that the translations cached
        // without one keep their key.
        let facts = victory_shader::emit::title_key();
        if !facts.is_empty() {
            bytes.extend_from_slice(b"title.wide_kernels=");
            bytes.extend_from_slice(facts.as_bytes());
            bytes.push(0);
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        // Renderer port 5 (`VICTORY_PORT_CBV=1`): constant buffers read as raw
        // bytes. Only when on, so the translations cached without it keep
        // their key.
        if victory_shader::emit::constants_raw() {
            bytes.extend_from_slice(b"VICTORY_PORT_CBV=1");
        }
        // Step D (`VICTORY_ROOT_CBV=1`): static table CBVs promoted to direct
        // 2-dword root SRVs (`TABLE_CBV_SPACE`). Only when on, so existing
        // caches keep their key.
        if victory_shader::emit::root_cbv() {
            bytes.extend_from_slice(b"VICTORY_ROOT_CBV=5");
        }
        // `VICTORY_FIRSTLANE_FUSE=1`: one round of group barriers for a first-lane read's two
        // exchanges. Only when on, so the translations cached without it keep their key.
        bytes.extend_from_slice(&switch_entries(
            victory_shader::emit::firstlane_fuse_asked(),
            victory_shader::emit::shader_hot(),
        ));
        // `VICTORY_WATERFALL_FORMS=1`: a program's waterfall loops are gone from its other forms
        // too. Only while on, so that the translations cached without it keep their key.
        if victory_shader::resource::waterfall_forms() {
            bytes.extend_from_slice(b"VICTORY_WATERFALL_FORMS=1");
            bytes.push(0);
        }
        // `VICTORY_WAVE_BARRIER_CUT=1`: fewer group barriers in wave64 programs.
        // Only while on, so that the translations cached without it keep their key.
        if victory_shader::emit::barrier_cut() {
            bytes.extend_from_slice(b"VICTORY_WAVE_BARRIER_CUT=1");
            bytes.push(0);
        }
        // `VICTORY_COMPUTE_IMPLICIT_LOD=1`: implicit-level samples of compute programs take their
        // gradients from the quad of lanes. Only while on, so the translations cached without it
        // keep their key.
        if victory_shader::emit::compute_implicit_lod() {
            bytes.extend_from_slice(b"VICTORY_COMPUTE_IMPLICIT_LOD=1");
            bytes.push(0);
        }
        // Switches that make programs translate which did not: a lane mask tracked through a
        // select of constants, an input read in two modes, more vertex fetch formats. Only while
        // on, so that the translations and the list of failures kept without them keep their key.
        for name in ["VICTORY_SHADER_MASK_SELECT", "VICTORY_SHADER_PS_MIXED_INTERP", "VICTORY_SHADER_FETCH_FORMATS", "VICTORY_SHADER_PACKED_FETCH"] {
            if std::env::var_os(name).is_some_and(|v| v == "1") {
                bytes.extend_from_slice(name.as_bytes());
                bytes.push(0);
            }
        }
        if victory_shader::emit::fast_memory() {
            bytes.extend_from_slice(b"VICTORY_BVH_FAST_MEM=1");
        }
        // `VICTORY_STORE_MARKS=1`: programs mark the pieces of copies they store to. Only while
        // on, so that the translations cached without it keep their key.
        if victory_shader::emit::store_marks() {
            bytes.extend_from_slice(b"VICTORY_STORE_MARKS=1");
            bytes.push(0);
            // (Typed stores marked too: other translations.)
            if victory_shader::emit::store_marks_typed() {
                bytes.extend_from_slice(b"VICTORY_STORE_MARKS_TYPED=1");
                bytes.push(0);
            }
            if victory_shader::emit::store_marks_wave_coalesce() {
                bytes.extend_from_slice(b"VICTORY_STORE_MARKS_WAVE_COALESCE=1");
                bytes.push(0);
            }
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    hash.update(&[u8::from(victory_shader::emit::host_nvidia())]);
    *hash.finalize().as_bytes()
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// [`build`] for the translation of `container`: with what its host ray-query sites add
/// (`victory_shader::emit::sites::key`, nothing for a program not listed or with
/// `VICTORY_RT_HOST` off), so that an edit of that table retranslates the programs it changes.
fn build_for(container: &[u8]) -> [u8; 32] {
    let key = victory_shader::emit::sites::key(container);
    if key.is_empty() {
        return build();
    }
    let mut hash = blake3::Hasher::new();
    hash.update(&build());
    hash.update(&key);
    *hash.finalize().as_bytes()
}

/// What names a container that did not translate, for the list of them that
/// pipelines from pieces keep between runs (`pipeline::pieces`): the
/// container's BLAKE3 under the translator's identity ([`build`]), so that a
/// changed translator or setting never meets an entry of an older one.
/// Hashes only: nothing of the title's bytes goes into the list.
pub(crate) fn untranslated_key(container: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&build_for(container));
    hash.update(blake3::hash(container).as_bytes());
    *hash.finalize().as_bytes()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    if let Some(cache) = CACHE.get() {
        let key = entry_key(&build_for(container), container, if meta_enabled() { META_VERSION } else { CONVERTER_VERSION });
        if cache.path_for(&key).is_file() {
            return Ok(true);
        }
    }
    host_shader(container)?;
    Ok(false)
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
        let index = victory_shader::emit::watch_index(&hash[..16]);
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
    match CACHE.get() {
        Some(cache) => cached(cache, &build_for(container), container, translate_host),
        None => translate_host(container),
    }
}

pub(crate) fn host_shader_with_meta(container: &[u8]) -> Result<(HostShader, NativeMeta), String> {
    host_shader_with_meta_receipt(container).map(|(value, _)| value)
}

/// True only for a decoded entry read directly from its exact disk key,
/// never for a newly translated, migrated or fallback result.
pub(crate) fn host_shader_with_meta_receipt(container: &[u8]) -> Result<((HostShader, NativeMeta), bool), String> {
    note_watch(container);
    match CACHE.get() {
        Some(cache) => cached_meta(cache, &build_for(container), container, read_native_meta, translate_host),
        None => {
            let meta = read_native_meta(container)?;
            Ok(((translate_host(container)?, meta), false))
        }
    }
}

const CONVERTER_ID: &str = "shader.dxil";
// The build fingerprint in the input does the versioning.
const CONVERTER_VERSION: u32 = 1;
// Keep the ordinary cache format separate when the experiment is off.
const META_VERSION: u32 = 2;

/// Same persisted key as the old build+container concatenation; the original
/// container stays borrowed for both hashing and translation.
fn entry_key(build: &[u8; 32], container: &[u8], version: u32) -> CacheKey {
    CacheKey::from_parts(CONVERTER_ID, version, &[build, container])
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_entry(cache, build, container, CONVERTER_VERSION, |c| translate(c).map(|host| (host, true)), (encode, decode),
        |path| direct_read_entry(path, false).map(|(host, _, stats)| (host, stats))).map(|(host, _)| host)
}

fn cached_meta(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    inspect: impl Fn(&[u8]) -> Result<NativeMeta, String>,
    translate: impl Fn(&[u8]) -> Result<HostShader, String>,
) -> Result<((HostShader, NativeMeta), bool), String> {
    cached_entry(cache, build, container, META_VERSION, |c| {
        let meta = inspect(c)?;
        // A v1 entry under the exact same translator/settings/container key
        // already has the correct DXIL. Only its native metadata is missing.
        let old = cache.path_for(&entry_key(build, c, CONVERTER_VERSION));
        let (host, translated) = match std::fs::read(old).ok().and_then(|bytes| decode(&bytes)) {
            Some(host) => (host, false),
            None => (translate(c)?, true),
        };
        Ok(((host, meta), translated))
    }, (encode_meta_entry, decode_meta_entry),
        |path| direct_read_entry(path, true).and_then(|(host, meta, stats)| Some(((host, meta?), stats))))
}

fn cached_entry<T>(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    version: u32,
    translate: impl Fn(&[u8]) -> Result<(T, bool), String>,
    codec: (impl Fn(&T) -> Vec<u8>, impl Fn(&[u8]) -> Option<T>),
    direct_entry: impl Fn(&std::path::Path) -> Option<(T, [u64; 2])>,
) -> Result<(T, bool), String> {
    let (encode_entry, decode_entry) = codec;
    let key = entry_key(build, container, version);
    if direct_cache_read() {
        let path = cache.path_for(&key);
        if let Some((shader, [encoded, dxil])) = direct_entry(&path) {
            DIRECT_CACHE_READS[0].fetch_add(1, Ordering::Relaxed);
            DIRECT_CACHE_READS[1].fetch_add(encoded, Ordering::Relaxed);
            DIRECT_CACHE_READS[2].fetch_add(dxil, Ordering::Relaxed);
            HITS.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader from the cache (direct read)");
            return Ok((shader, true));
        }
        // A missing, busy, oversized, or malformed file follows exactly the
        // existing read/repair/translate path. Never admit a partial entry.
    }
    let mut filled = false;
    let mut translated = false;
    for _ in 0..2 {
        let (bytes, path) = cache
            .get_or_insert_with(&key, CONVERTER_ID, version, || {
                filled = true;
                let (shader, made) = translate(container).map_err(anyhow::Error::msg)?;
                translated |= made;
                Ok(encode_entry(&shader))
            })
            .map_err(|e| format!("{e:#}"))?;
        if let Some(shader) = decode_entry(&bytes) {
            let (counter, what) = if translated {
                (&MISSES, "translated and cached")
            } else if filled {
                (&HITS, "host from the cache; native metadata added")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok((shader, !filled));
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    let (shader, made) = translate(container)?;
    (if made { &MISSES } else { &HITS }).fetch_add(1, Ordering::Relaxed);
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
    if !s.table_cbvs.is_empty() {
        word(&mut out, s.table_cbvs.len() as u32);
        for &(slot, off) in &s.table_cbvs {
            word(&mut out, u32::from(slot));
            word(&mut out, off);
        }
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
    let mut table_cbvs = Vec::new();
    if !r.0.is_empty() {
        let n = r.word()? as usize;
        table_cbvs.reserve(n.min(64));
        for _ in 0..n {
            table_cbvs.push((u8::try_from(r.word()?).ok()?, r.word()?));
        }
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
        table_cbvs,
        root_indexed_views,
        table_reads,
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
    #[test]
    fn hot_bits_and_first_lane_fuse_key_apart() {
        use super::switch_entries as k;
        assert!(k(false, 0).is_empty());
        let mut seen = vec![k(false, 0), k(true, 0)];
        for bits in [1, 2, 4, 8, 16, 20, 30] {
            seen.push(k(false, bits));
        }
        seen.push(k(true, 30));
        for (i, a) in seen.iter().enumerate() {
            for b in &seen[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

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
            table_cbvs: vec![(0, 8)],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            table_reads: vec![TableRead { table_slot: 1, first: 3, count: 2 }],
        }
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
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
            std::fs::write(e, b"VSH1 broken").unwrap();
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
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7; 32];
        let container = b"synthetic input";
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(((shader(), metadata()), true))
        };
        let get = || cached_entry(&cache, &build, container, META_VERSION, translate, (encode_meta_entry, decode_meta_entry),
            |path| direct_read_entry(path, true).and_then(|(host, meta, stats)| Some(((host, meta?), stats))));
        assert_ne!(entry_key(&build, container, META_VERSION), entry_key(&build, container, CONVERTER_VERSION));
        assert_eq!(get(), Ok(((shader(), metadata()), false)));
        assert_eq!(get(), Ok(((shader(), metadata()), true)));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        let path = cache.path_for(&entry_key(&build, container, META_VERSION));
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[40] ^= 1;
        std::fs::write(path, bytes).unwrap();
        assert_eq!(get(), Ok(((shader(), metadata()), false)));
        assert_eq!(runs.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn metadata_migration_reuses_only_v1_from_the_same_build() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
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
