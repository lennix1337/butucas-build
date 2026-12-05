//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `victory-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use victory_pipeline::{Cache, Converter};
use victory_shader::emit::{HostShader, StaticSampler, UserData};
use victory_shader::resource::{RootIndexedView, TableRead};
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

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
            "VICTORY_WAVE_RECOVER",
            "VICTORY_SCC_WAVE",
            "VICTORY_LANE_SPLIT",
            "VICTORY_PAIRED_LANES",
            "VICTORY_LEGACY_MUL_PLAIN",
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
        for name in ["VICTORY_SHADER_MASK_SELECT", "VICTORY_SHADER_PS_MIXED_INTERP", "VICTORY_SHADER_FETCH_FORMATS"] {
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
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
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
        let kept = Translate { translate: |_: &[u8]| Err(String::new()), ran: AtomicBool::new(false) };
        if cache.holds(&kept, &[&build_for(container)[..], container].concat()) {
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

pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    #[cfg(feature = "diagnostics")]
    if std::env::var_os("VICTORY_LEGACY_MUL_WATCH").is_some_and(|v| v != "0") {
        let hash = blake3::hash(container).to_hex();
        let index = victory_shader::emit::watch_index(&hash[..16]);
        let mut list = WATCHED.lock().unwrap();
        if !list.iter().any(|(_, h)| *h == hash[..16]) {
            list.push((index, hash[..16].to_owned()));
        }
    }
    let translate = |c: &[u8]| {
        let hash = blake3::hash(c).to_hex();
        victory_shader::emit::with_shader(&hash[..16], || victory_shader::emit::translate(c)).map_err(|e| e.to_string())
    };
    match CACHE.get() {
        Some(cache) => cached(cache, &build_for(container), container, translate),
        None => translate(container),
    }
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader))
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], container].concat();
    let converter = Translate {
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let (bytes, path) = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        if let Some(shader) = decode(&bytes) {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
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
    let mut out = MAGIC.to_vec();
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
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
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
}
