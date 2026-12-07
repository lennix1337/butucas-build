//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// Its part in the same stand-in for a container made from pieces, which
    /// carries no name to find it by (`VICTORY_PIECES_IDENTITY`, see
    /// [`Shader::identify`]); set once at creation, empty everywhere else.
    #[cfg(windows)]
    identified: OnceLock<Option<crate::ambient::Role>>,
    /// The title's own hash of the program, only for a container made from pieces ([`pieces`]); None for every container the title passed itself, so with `VICTORY_PIPELINE_PIECES` unset it is None everywhere and `is` behaves as plain hash equality.
    #[cfg(windows)]
    program: Option<victory_shader::pieces::ProgramHash>,
    /// The logged hashes of the title's own containers of the same program, from the containers of earlier runs (`known::stock_hashes`), resolved on first ask by `stands_for`.
    #[cfg(windows)]
    stock: OnceLock<Vec<String>>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// The translation's host code, while in memory ([`Shader::dxil`]).
    #[cfg(windows)]
    code: Mutex<Option<(Arc<Vec<u8>>, std::time::Instant)>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code in memory ([`Shader::dxil`]).
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    shader_of(stage, std::borrow::Cow::Borrowed(bytes))
}

/// [`shader`], for a container whose hash (`full`) is known: one kept already
/// is found without hashing its bytes again.
#[cfg(windows)]
fn shader_known(stage: &'static str, full: [u8; 32], bytes: &[u8]) -> Arc<Shader> {
    let kept = SHADERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.get(&full).cloned());
    kept.unwrap_or_else(|| shader(stage, bytes))
}

/// The shared container for `bytes`, which are kept as they are when they
/// come owned and no pipeline had them yet (a container put together from
/// loose pieces, [`pieces`]: read from title memory once, into this).
fn shader_of(stage: &'static str, bytes: std::borrow::Cow<[u8]>) -> Arc<Shader> {
    #[cfg(windows)]
    let find_program = pieces::asked();
    #[cfg(not(windows))]
    let find_program = false;
    shader_keyed(stage, bytes, find_program)
}

/// `shader_of`, with whether to read the program key of a container made from
/// pieces: only a run that makes some needs it, so with the switch unset the
/// title's containers are not parsed again under the lock.
#[cfg_attr(not(windows), allow(unused_variables))]
fn shader_keyed(stage: &'static str, bytes: std::borrow::Cow<[u8]>, find_program: bool) -> Arc<Shader> {
    let full = blake3::hash(&bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(&bytes)).flatten(),
                #[cfg(windows)]
                identified: OnceLock::new(),
                // the hash above stays the container's own: the pipeline library and the shader
                // cache key on it, and a pipeline from pieces must not share a key with a stock one
                #[cfg(windows)]
                program: find_program.then(|| victory_shader::pieces::program_of_pieces(&bytes)).flatten(),
                #[cfg(windows)]
                stock: OnceLock::new(),
                container: bytes.into_owned(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                code: Mutex::new(None),
            })
        })
        .clone()
}

impl Shader {
    /// The program's own name where its container carries one: the first run of letters, digits and underscores that starts with CS_, PS_, VS_, MS_, GS_, HS_, DS_ or AS_ at a word boundary, up to 96 characters. Scans the whole container, so only the diagnostics that name passes (`streamline::targets`, once per pipeline) call it.
    pub(crate) fn program_name(&self) -> Option<String> {
        program_name_in(&self.container)
    }
}

/// The first program name in `bytes`, see [`Shader::program_name`].
fn program_name_in(bytes: &[u8]) -> Option<String> {
    const PREFIXES: [&[u8]; 8] = [
        b"CS_", b"PS_", b"VS_", b"MS_", b"GS_", b"HS_", b"DS_", b"AS_",
    ];
    // a name is cut here so a stray run of text cannot flood a log line
    const LONGEST: usize = 96;
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for i in 0..bytes.len() {
        let rest = &bytes[i..];
        // a prefix only counts at a word boundary, so "xCS_" is not a name
        if i > 0 && is_word(bytes[i - 1]) {
            continue;
        }
        if !PREFIXES.iter().any(|p| rest.starts_with(p)) {
            continue;
        }
        let len = rest.iter().take(LONGEST).take_while(|&&b| is_word(b)).count();
        // a bare prefix is not a name, keep looking
        if len > 3 {
            return Some(String::from_utf8_lossy(&rest[..len]).into_owned());
        }
    }
    None
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether every store it can make is marked (`VICTORY_STORE_MARKS`, `crate::marks`).
    pub(crate) marked: bool,
    /// With the marks' census (`VICTORY_STORE_MARKS_CENSUS`): for an unmarked program, why (the class
    /// of its first store without a mark); empty otherwise.
    pub(crate) why: &'static str,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let mut done = translate(&self.container);
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if done.is_ok() {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if let Ok(t) = &mut done {
                    self.keep_code(std::mem::take(&mut t.host.dxil));
                    // `VICTORY_NATIVE_PASSES`: hand-made code makes no marks (its stores are not
                    // the translation's), so the program counts as unmarked and what it declares
                    // is compared whole.
                    if t.marked && native::code(&self.hash).is_some() {
                        t.marked = false;
                    }
                    // `VICTORY_SHADER_REPLACE`: hand-written code, which marks nothing either.
                    if replace::accept(&self.hash, self.stage, &mut t.host) {
                        t.marked = false;
                    }
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    // Info: one warning for all of them is said by
                    // `failures::report_new` (a boot has hundreds).
                    Err(e) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        id = "E-GPU-PIPELINE-SHADER-DOES-TRANSLATE-PIPELINES",
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                // a container from pieces that did not translate is kept
                // for the next run, which refuses it (`pieces::refuse_untranslated`)
                if let Err(e) = &done {
                    failures::failed(self.stage, &self.hash, e);
                    pieces::note_untranslated(&self.container, &self.hash, e);
                }
                done.ok()
            })
            .as_ref()
    }

    /// The host code of the translation, for making a pipeline. It lies in
    /// the shader cache on the disk and is needed only then, while there were
    /// 611 MB of it in memory for the whole run (17,561 translations, run
    /// ntm2): after [`CODE_KEPT`] without a pipeline it goes, and the next
    /// pipeline reads it again (from the cache, or translated as at first).
    pub(crate) fn dxil(&self) -> Option<Arc<Vec<u8>>> {
        self.translated()?;
        // `VICTORY_NATIVE_PASSES`: hand-made code for this program, if the folder has it (`native`).
        if let Some(native) = native::code(&self.hash) {
            return Some(native);
        }
        // `VICTORY_SHADER_REPLACE`: the replacement taken at the translation.
        if let Some(replaced) = replace::code(&self.hash) {
            return Some(replaced);
        }
        let mut code = self.code.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((bytes, used)) = code.as_mut() {
            *used = std::time::Instant::now();
            return Some(bytes.clone());
        }
        drop(code);
        // (Two workers may read it at once: the same bytes.)
        match crate::shader_cache::host_shader(&self.container) {
            Ok(host) => Some(self.keep_code(host.dxil)),
            Err(e) => {
                tracing::warn!(error = %e, hash = %self.hash, id = "E-GPU-PIPELINE-SHADER-CODE-GONE", "a shader's host code did not come back from the cache");
                None
            }
        }
    }

    fn keep_code(&self, bytes: Vec<u8>) -> Arc<Vec<u8>> {
        use std::sync::atomic::Ordering::Relaxed;
        static SWEEP: std::sync::Once = std::sync::Once::new();
        SWEEP.call_once(|| {
            let _ = std::thread::Builder::new().name("victory-code-sweep".into()).spawn(sweep_code);
        });
        let bytes = Arc::new(bytes);
        let mut code = self.code.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((old, _)) = code.replace((bytes.clone(), std::time::Instant::now())) {
            KEPT[3].fetch_sub(old.len() as u64, Relaxed);
        }
        KEPT[3].fetch_add(bytes.len() as u64, Relaxed);
        bytes
    }
}

/// How long a translation's host code stays after its last pipeline.
#[cfg(windows)]
const CODE_KEPT: std::time::Duration = std::time::Duration::from_secs(30);

/// On a thread of its own: lets go of the host code of [`CODE_KEPT`].
#[cfg(windows)]
fn sweep_code() {
    loop {
        std::thread::sleep(CODE_KEPT / 2);
        // (Without a cache it would be translated again.)
        if !crate::shader_cache::there() {
            continue;
        }
        let all: Vec<Arc<Shader>> = match &*SHADERS.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(shaders) => shaders.values().cloned().collect(),
            None => continue,
        };
        for shader in all {
            let mut code = shader.code.lock().unwrap_or_else(|e| e.into_inner());
            if code.as_ref().is_some_and(|(_, used)| used.elapsed() > CODE_KEPT)
                && let Some((bytes, _)) = code.take()
            {
                KEPT[3].fetch_sub(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

/// With `VICTORY_PIPELINE_PIECES=1`, once per title pipeline (at most 256):
/// what a draw or dispatch dropped without a host pipeline was aimed at, if
/// one of the pipeline's stages is a container from pieces or does not
/// translate (then its draws are dropped for good). `shape` says
/// what was drawn and where, and is built only for a pipeline not yet
/// named. The translation state is only peeked at: the title's thread must
/// not wait for a worker's translation.
#[cfg(windows)]
pub(crate) fn note_unbuilt(this: This, shape: impl FnOnce() -> String) {
    if this.is_null() || !pieces::enabled() {
        return;
    }
    let p = pipeline(this);
    // every pipeline is judged once, and one that is not from pieces is
    // remembered too, so that its dropped draws do not parse containers again
    static SEEN: Mutex<Option<HashMap<usize, bool>>> = Mutex::new(None);
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen.get_or_insert_with(HashMap::new);
        if seen.contains_key(&(this as usize)) || seen.len() >= 4096 {
            return;
        }
        let room = seen.values().filter(|&&named| named).count() < 256;
        // A pipeline still being made is judged at a later drop.
        let state = make::state(&p.host);
        if !matches!(state, "refused" | "never queued" | "left out") && !p.shaders.iter().any(|s| pieces::is_pieces(&s.container)) {
            return;
        }
        let named = room && state != "left out" && p.shaders.iter().any(|s| pieces::is_pieces(&s.container) || matches!(s.translated.get(), Some(None)));
        seen.insert(this as usize, named);
        if !named {
            return;
        }
    }
    let stages: Vec<String> = p
        .shaders
        .iter()
        .map(|s| {
            let state = match s.translated.get() {
                Some(Some(_)) => "translated",
                Some(None) => "not",
                None => "pending",
            };
            format!("{} {} {state}", s.stage, s.hash)
        })
        .collect();
    let host = make::state(&p.host);
    macro_rules! say {
        ($level:ident) => {
            tracing::$level!(
                pipeline = format_args!("{:#x}", this as usize),
                stages = %stages.join(", "),
                host,
                id = "E-GPU-PIPELINE-PIPELINE-PIECES-HAS-HOST",
                "a pipeline has no host pipeline, its draw is dropped: {}",
                shape()
            )
        };
    }
    // A pipeline queued or being made by a worker (a cold cache: the draw
    // waits its budget, then is dropped for this frame and drawn once the
    // pipeline is made) or left out on purpose is expected. One refused by
    // the host, or never queued, drops its draws for good.
    if matches!(host, "refused" | "never queued") {
        say!(warn);
    } else {
        say!(info);
    }
}

#[cfg(windows)]
impl Shader {
    /// The logged hashes of the title's own containers that hold this program, for a shader made from pieces (empty for any other, and when the book of earlier runs has none). The first ask of a shader from pieces may wait for the index of the book that `known::prime` builds on a worker; every later ask is a read.
    fn stands_for(&self) -> &[String] {
        match self.program {
            None => &[],
            Some(p) => self.stock.get_or_init(|| known::stock_hashes(&p)),
        }
    }

    /// Whether this shader is the program that the title's container with logged hash `stock` holds: the same hash, or (for a pipeline made from pieces, whose containers are ours and so have other hashes) a title container of the same program. Every list of stock hashes in the layer (VICTORY_LEAVE_OUT, the interface composite, the bake programs, ...) is matched through this, so a pipeline from pieces is taken for what its program is. Called per draw: for a shader that is not from pieces it is one string comparison.
    pub(crate) fn is(&self, stock: &str) -> bool {
        self.hash == stock || self.stands_for().iter().any(|h| h == stock)
    }

    /// This program's part in the stand-in for the indirect light: by the name
    /// in its container, or, for one made from pieces that [`Shader::identify`]
    /// has looked up, by the name its stock containers carry. Per dispatch: two
    /// loads.
    pub(crate) fn role(&self) -> Option<crate::ambient::Role> {
        self.ambient.or_else(|| self.identified.get().copied().flatten())
    }

    /// Looks up the part of a compute program made from pieces, once, from the
    /// stock containers of the same program in the book of earlier runs
    /// (`known::role_of`; the pieces carry no names, so [`crate::ambient::role`]
    /// finds nothing in them, and the stand-in then never follows the program
    /// while its own dispatch runs on what the title meant the stand-in to
    /// replace). Called on the title's creation thread by the caller that
    /// checked `VICTORY_PIECES_IDENTITY`; waits for the index of the book like
    /// [`Shader::has_name`] does. Nothing for any other container.
    pub(crate) fn identify(&self) {
        if self.stage != "compute" || self.ambient.is_some() || self.identified.get().is_some() {
            return;
        }
        let _ = self.identified.set(self.program.and_then(|p| known::role_of(&p)));
    }

    /// Whether the program carries `name` (one of `known::NAMES`): in its own container, or for a shader from pieces, which holds no names as text, in a title container of the same program that the book of earlier runs has.
    pub(crate) fn has_name(&self, name: &[u8]) -> bool {
        self.container.windows(name.len()).any(|w| w == name)
            || self.program.is_some_and(|p| known::program_named(&p, name))
    }
}

#[cfg(windows)]
impl Shader {
    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::Container;
        let c = Container::parse(&self.container).ok()?;
        victory_shader::native_programs(c.native_part()?.data).ok()
    }
}

#[cfg(windows)]
fn translate(container: &[u8]) -> Result<Translated, String> {
    use victory_shader::{Container, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.native_part() {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = crate::shader_cache::host_shader(container)?;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Gs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new_with_root_cbvs(
        &used,
        &host.root_indexed_views,
        &host.table_reads,
        &host.table_cbvs,
    );
    let marked = host
        .user_data
        .iter()
        .any(|u| u.root == victory_shader::native::RootType::Other(victory_shader::emit::USER_MARK_SLOT));
    // (The translation is made again, here, on this thread, for the class it says: the one in the
    // cache has no memory of it. A census run only.)
    let why = if marked || !stores || !crate::marks::census() {
        ""
    } else {
        let _ = victory_shader::emit::translate(container);
        victory_shader::emit::marks_why().unwrap_or("not marked (the program with no class: a failed marked translation)")
    };
    Ok(Translated {
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        marked,
        why,
        picks: Default::default(),
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use victory_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, id = "E-GPU-PIPELINE-RAY-TRACING-STRUCTURE-BUILDER", "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// See `make::builder_asked`.
#[cfg(windows)]
pub(crate) fn builder_asked() -> bool {
    make::builder_asked()
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    // (`VICTORY_BVH_BUILDER=1`, or `VICTORY_RT_NATIVE=1`, which asks for it.)
    if !make::builder_asked() {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    // Those not made yet (a title that builds right after creating them)
    // all go to the workers first, so that they are made side by side and
    // this thread waits for the slowest instead of making each in turn.
    for p in &b.pipelines {
        make::ahead(p);
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            id = "E-GPU-PIPELINE-RAY-TRACING-STRUCTURE-BUILDER-2",
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// At the title's own call that binds `this` (on its recording thread, long
/// before a thread that translates lists reaches the draw): queues its host
/// pipeline for the workers without waiting, so that the pipelines of a first
/// world frame are made side by side while the lists are still written, and
/// not one per translating thread at the draws, each thread standing in the
/// wait (`VICTORY_THIN_PIPELINE_AHEAD`, see `list::thin`).
#[cfg(windows)]
pub(crate) fn ask_ahead(this: This) {
    if !this.is_null() {
        make::bound_ahead(&pipeline(this).host);
    }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let ready = make::ready(&pipeline(this).host);
    if let Some(stamp) = ready.and_then(|h| h.stamp.as_ref()) {
        let now = crate::memcensus::seconds();
        if stamp.load(std::sync::atomic::Ordering::Relaxed) != now {
            stamp.store(now, std::sync::atomic::Ordering::Relaxed);
        }
    }
    ready
}

/// Whether `this` will never have a host pipeline: refused, or never asked for.
#[cfg(windows)]
pub(crate) fn is_lost(this: This) -> bool {
    !this.is_null() && matches!(make::state(&pipeline(this).host), "refused" | "never queued")
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// [`making`], for the wait at the title's render phases.
#[cfg(windows)]
pub(crate) fn queued() -> u64 {
    make::waiting()
}

/// Something stands waiting for the workers: the boost of a starved draw.
#[cfg(windows)]
pub(crate) fn hurry() {
    make::hurry();
}

/// What is queued and what the workers do (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn queue_line() -> String {
    make::queue_line()
}

/// Draws and dispatches asked of pipelines left out on purpose since the last
/// call (ray-tracing passes without the structure builder).
#[cfg(windows)]
pub(crate) fn take_left_out() -> u64 {
    make::take_left_out()
}

/// The line of the shader patches (`VICTORY_SHADER_PATCH=1`); none with it off.
#[cfg(windows)]
pub(crate) fn patch_line() -> Option<String> {
    make::patch_line()
}

/// The line of the replacement shaders (`VICTORY_SHADER_REPLACE=1`); none with it off.
#[cfg(windows)]
pub(crate) fn replace_line() -> Option<String> {
    replace::line()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    id = "E-GPU-PIPELINE-VICTORY-SKIP-PIPELINES-EXPECTS",
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.iter().any(|h| shader.is(h)))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    let host = {
        let mut pending = make::Pending::new(shaders.clone(), graphics);
        if builder {
            pending.exclude_disabled_builder(make::builder_asked());
        }
        Arc::new(pending)
    };
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
        drop(b);
        // With the builder asked for, its programs go to the workers now:
        // the title creates them minutes before its first build, and that
        // first build needs every one of them in the same frame.
        if make::builder_asked() {
            make::ahead(&host);
        }
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// Device method 0x1b8, `CreateDerivedGraphicsPipelineStateX(source,
/// count, descriptions, iid, out)`: the source pipeline with some of its
/// state replaced, each description a type and a union
/// ([`host::DERIVED_STRIDE`] bytes). Behind `VICTORY_DERIVED_PIPELINES=1`
/// (read once; off: not implemented as before, but `*out` is cleared). Only a
/// source whose host state is known (made from a stream) can be derived
/// from; others fail honestly. Console-only types are ignored and logged
/// once. Compiled only: not run in the game.
pub(crate) extern "system" fn create_derived_graphics(
    _: This,
    source: This,
    count: u32,
    descs: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: `out` is the title's out variable.
    unsafe { *out = std::ptr::null() };
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        if !crate::asked_for!("VICTORY_DERIVED_PIPELINES") {
            static NOTED: AtomicBool = AtomicBool::new(false);
            if !NOTED.swap(true, Ordering::Relaxed) {
                tracing::warn!(count, id = "E-GPU-PIPELINE-DERIVED-GRAPHICS-PIPELINE-MADE", "derived graphics pipeline not made (VICTORY_DERIVED_PIPELINES=1 tries)");
            }
            return object::E_NOTIMPL;
        }
        if source.is_null() || (count > 0 && descs.is_null()) || count > 64 {
            return E_INVALIDARG;
        }
        let source = pipeline(source);
        let Some(state) = source.host.graphics.as_deref() else {
            tracing::warn!(count, id = "E-GPU-PIPELINE-DERIVED-GRAPHICS-PIPELINE-SOURCE", "derived graphics pipeline: the source has no host state");
            return object::E_NOTIMPL;
        };
        let mut state = state.duplicate();
        for i in 0..count as usize {
            // SAFETY: the title passes `count` descriptions of this size.
            let desc = unsafe {
                std::slice::from_raw_parts(descs.add(i * host::DERIVED_STRIDE), host::DERIVED_STRIDE)
            };
            match state.apply_derived(desc) {
                Some((_, true)) => {}
                other => {
                    static IGNORED: AtomicBool = AtomicBool::new(false);
                    if !IGNORED.swap(true, Ordering::Relaxed) {
                        tracing::warn!(?other, id = "E-GPU-PIPELINE-DERIVED-GRAPHICS-PIPELINE-DESCRIPTION", "derived graphics pipeline: a description has no host state and is ignored");
                    }
                }
            }
        }
        hand_out(source.shaders.clone(), Some(Box::new(state)), iid, out)
    }
    #[cfg(not(windows))]
    {
        let _ = (source, count, descs, iid);
        object::E_NOTIMPL
    }
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes before the next subobject.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// The last blend or sample description may omit its four alignment bytes.
/// Every earlier subobject must still occupy its full padded size.
fn subobject_data_size(kind: u32, padded: usize) -> usize {
    match kind {
        // The console's ABI leaves four alignment bytes after these structures.
        8 => 332,
        17 => 12,
        _ => padded,
    }
}

fn subobject_end(at: usize, padded: usize, data: usize, total: usize) -> Option<usize> {
    let data_end = at.checked_add(data)?;
    let padded_end = at.checked_add(padded)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() || desc.size > isize::MAX as usize {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at < desc.size {
        if desc.size - at < 8 {
            return E_INVALIDARG;
        }
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                id = "E-GPU-PIPELINE-PIPELINE-SUBOBJECT-UNKNOWN-SIZE",
                "pipeline subobject of unknown size; the description is rejected"
            );
            return E_INVALIDARG;
        };
        let data_size = subobject_data_size(kind, size);
        let Some(end) = subobject_end(at, size, data_size, desc.size) else {
            tracing::warn!(kind, at, size, data_size, total = desc.size,
                "pipeline subobject: truncated, the description is rejected");
            return E_INVALIDARG;
        };
        if let Some(stage) = stage {
            // SAFETY: the checked subobject includes its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: the checked data contains every byte `graphics.read` uses.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at = end;
    }
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;
#[cfg(windows)]
pub(crate) use make::waits_text;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod replace;
#[cfg(windows)]
pub(crate) mod failures;
#[cfg(windows)]
pub(crate) mod pieces;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
    // pipelines from pieces are matched against the stock hash lists through the book of earlier
    // runs, whose index is built on a worker from here, ahead of the title's first call
    if pieces::asked() {
        known::prime();
    }
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
}

#[cfg(test)]
mod tests {
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    #[test]
    fn program_name_finds_the_first_name_at_a_word_boundary() {
        assert_eq!(
            program_name_in(b"\0\x01..PS_Example_Pass_01\0tail").as_deref(),
            Some("PS_Example_Pass_01")
        );
        assert_eq!(program_name_in(b"xCS_notaname CS_Real").as_deref(), Some("CS_Real"));
        assert_eq!(program_name_in(b"CS_ then VS_Ok").as_deref(), Some("VS_Ok"));
        assert_eq!(program_name_in(b"no names here"), None);
        assert_eq!(program_name_in(b""), None);
    }

    #[test]
    fn program_name_is_cut_at_96() {
        let mut bytes = b"\0CS_".to_vec();
        bytes.extend(std::iter::repeat_n(b'a', 200));
        let name = program_name_in(&bytes).unwrap();
        assert_eq!(name.len(), 96);
        assert!(name.starts_with("CS_aaa"));
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds: root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }

    /// Exercise `create_stream` itself: an absent final alignment tail is
    /// valid, but partial tails, incomplete bodies and unknown kinds are not.
    #[test]
    fn stream_final_padding_bounds_and_recovery() {
        fn checked(stream: &[u8], expected: HRESULT) {
            let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr() };
            let mut out = std::ptr::null();
            let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut out);
            assert_eq!(hr, expected, "stream length {}", stream.len());
            if hr == S_OK {
                assert!(!out.is_null());
                assert_eq!(slot::<extern "system" fn(This) -> u32>(out, 0x10)(out), 0);
            } else {
                assert!(out.is_null(), "invalid stream published a pipeline");
            }
        }

        fn words(kind: u32, len: usize) -> Vec<u8> {
            let mut bytes = vec![0; len];
            bytes[..4].copy_from_slice(&kind.to_le_bytes());
            bytes
        }

        for (kind, body, padded) in [(8, 332, 336), (17, 12, 16)] {
            checked(&words(kind, body), S_OK);
            checked(&words(kind, padded), S_OK);
            for len in body - 1..padded {
                if len != body {
                    checked(&words(kind, len), E_INVALIDARG);
                }
            }
            // A complete earlier object needs its padding before the next.
            let mut full = words(kind, padded);
            full.extend(words(9, 8));
            checked(&full, S_OK);
            let mut missing = words(kind, body);
            missing.extend(words(9, 8));
            checked(&missing, E_INVALIDARG);
            // Reusing the entrypoint after rejection must remain successful.
            checked(&full, S_OK);
        }
        for len in 0..8 {
            if len > 0 {
                checked(&vec![0; len], E_INVALIDARG);
            }
        }
        checked(&words(9, 7), E_INVALIDARG);
        checked(&words(0xffff, 8), E_INVALIDARG);
        checked(&words(10, 47), E_INVALIDARG);
        checked(&words(9, 8), S_OK);
        assert_eq!(subobject_end(usize::MAX, 16, 12, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 16, 12, usize::MAX), None);
    }

    /// a container made from pieces whose metadata ends in a 0x43 record holding `digest`
    #[cfg(windows)]
    fn container_from_pieces(digest: [u8; 16]) -> Vec<u8> {
        let mut packet = [0u8; victory_shader::pieces::COMPUTE_PACKET];
        packet[0x0c..0x12].copy_from_slice(&[8, 0, 8, 0, 1, 0]);
        packet[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        let mut code = 0xBF81_0000u32.to_le_bytes().to_vec();
        code.resize(16, 0);
        // a 0x18 byte header (kind at 0, code dwords at 8), then one 32 byte record
        let mut meta = vec![0u8; 0x18 + 32];
        meta[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        meta[8..12].copy_from_slice(&((code.len() / 4) as u32).to_le_bytes());
        meta[0x18] = 0x43;
        meta[0x18 + 4..0x18 + 20].copy_from_slice(&digest);
        let mut draft = victory_shader::pieces::compute(&packet, code.len(), meta.len()).unwrap();
        let (c, m) = (draft.code.clone(), draft.metadata.clone());
        draft.bytes[c].copy_from_slice(&code);
        draft.bytes[m].copy_from_slice(&meta);
        draft.bytes
    }

    /// a title style container: one HASH part (a dword of flags, then the digest)
    #[cfg(windows)]
    fn container_of_title(digest: [u8; 16]) -> Vec<u8> {
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        out.extend(1u32.to_le_bytes());
        out.extend(64u32.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(36u32.to_le_bytes());
        out.extend(b"HASH");
        out.extend(20u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(digest);
        out
    }

    #[cfg(windows)]
    #[test]
    fn a_shader_from_pieces_stands_for_the_stock_hash_of_its_program() {
        let digest: [u8; 16] = std::array::from_fn(|i| i as u8 + 1);
        let made = shader_keyed("compute", std::borrow::Cow::Owned(container_from_pieces(digest)), true);
        assert_eq!(made.program, Some(digest));
        // the title's own container of the same program is not from pieces
        let stock = shader("compute", &container_of_title(digest));
        assert_eq!(stock.program, None);
        assert_ne!(stock.hash, made.hash);
        // the book's answer is injected so the process wide cache folder stays untouched
        made.stock.set(vec![stock.hash.clone()]).unwrap();
        assert!(made.is(&stock.hash));
        assert!(made.is(&made.hash));
        assert!(!made.is("0000000000000000"));
        // a title container never stands for one from pieces: plain equality
        assert!(!stock.is(&made.hash));
        assert!(stock.is(&stock.hash));
        // a program the book has nothing on matches nothing but its own hash
        let other: [u8; 16] = std::array::from_fn(|i| 0x20 + i as u8);
        let lone = shader_keyed("compute", std::borrow::Cow::Owned(container_from_pieces(other)), true);
        assert_eq!(lone.program, Some(other));
        lone.stock.set(Vec::new()).unwrap();
        assert!(lone.is(&lone.hash));
        assert!(!lone.is(&stock.hash));
        assert!(!lone.is(&made.hash));
    }
}
