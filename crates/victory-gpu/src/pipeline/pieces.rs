//! Pipelines the title makes from loose pieces: device methods 0x218
//! (compute) and 0x1c8 (graphics). Their descriptions name a root
//! signature of ours and then pieces that lie apart in title memory, each
//! as an address and a length (`victory_shader::pieces` has the layouts of
//! the pieces themselves, and how they were worked out):
//!
//! ```text
//! compute, 0x48 bytes           graphics, 0x108 bytes
//! +0x00 root signature          +0x00 root signature
//! +0x08 packet (0x1c bytes)     +0x08 packet
//! +0x18 0x14 bytes, not read    +0x18 state piece
//! +0x28 code                    +0x28 pixel code, +0x38 pixel metadata
//! +0x38 metadata                +0x48 vertex code, +0x58 vertex metadata
//!                               +0x68 20 words, zero in every call seen
//! ```
//!
//! Where the bytes are: all of it is in title memory when the method is
//! called, and stays the title's. The packet and the state piece (under
//! 1 KiB together) are read to the stack, parsed and dropped. Each stage's
//! code and metadata are read once, straight into the container that
//! [`Shader`] then keeps, and from there on the pipeline is one like any
//! other: [`hand_out`] makes the object, translation and the host pipeline
//! wait for the workers. Nothing here goes to the card.
//!
//! Which thread: the title's, during its loading (some 8,000 of these
//! calls arrive within a few milliseconds), so a call reads, hashes and
//! returns. It does not decode the code.

use std::borrow::Cow;
use std::ffi::CString;
use std::sync::Arc;

use victory_shader::ShaderError;
use victory_shader::pieces::{self, Draft, Graphics, Refusal, Registers};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::host::GraphicsState;
use super::{Shader, hand_out, shader_of};
use crate::object::{HRESULT, Iid, This};

/// Whether `VICTORY_PIPELINE_PIECES=1` is set: the switch that makes
/// pipelines from the pieces of the console's two creation methods. Off by
/// default. It is read here once so that `device::unknown_pipeline` and
/// `pipeline::use_pipeline_cache` see the same answer; the latter starts
/// the index of the pipeline book (`known::prime`) that lets a pipeline
/// from pieces match the stock hash lists.
pub(crate) fn asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("VICTORY_PIPELINE_PIECES").is_ok_and(|v| v == "1"))
}

/// A piece of a description: where it is in title memory and how long.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Pair {
    address: u64,
    len: u64,
}

/// The description method 0x218 takes. What follows it in title memory is
/// the title's own (the links and key of the list node that holds the next
/// description), so no more than this is read.
#[repr(C)]
#[derive(Default)]
struct ComputeDesc {
    root: u64,
    packet: Pair,
    /// 0x14 bytes of pipeline metadata nothing here needs; another length
    /// would be another format.
    pipeline: Pair,
    code: Pair,
    metadata: Pair,
}
const _: () = assert!(size_of::<ComputeDesc>() == 0x48);

/// The description method 0x1c8 takes: the pixel stage before the vertex
/// stage (all four of its words zero where the pipeline has none), then
/// words that were zero in every call seen. They would be more stages, so
/// a description with any of them set is refused rather than drawn with
/// two stages of three.
#[repr(C)]
#[derive(Default)]
struct GraphicsDesc {
    root: u64,
    packet: Pair,
    state: Pair,
    pixel_code: Pair,
    pixel_metadata: Pair,
    vertex_code: Pair,
    vertex_metadata: Pair,
    rest: [u64; 20],
}
const _: () = assert!(size_of::<GraphicsDesc>() == 0x108);

/// A description read where the title has it; `None` if fewer than `least`
/// of its bytes are there. `T` is one of the two above: integers only.
fn described<T: Default>(desc: *const u8, least: usize) -> Option<T> {
    let mut d = T::default();
    // SAFETY: the description structures are integers without padding, so
    // any bytes are a value of theirs; the slice is exactly `d`.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut((&raw mut d).cast::<u8>(), size_of::<T>()) };
    (!desc.is_null() && crate::host::read_there(desc, bytes) >= least).then_some(d)
}

/// A piece's length, if it is one a piece of its kind can have.
fn len(piece: Pair, most: usize) -> Result<usize, Refusal> {
    // (nothing of the title's lies in the first 64 KiB)
    if piece.address < 0x1_0000 || piece.len == 0 || piece.len > most as u64 {
        return Err("a piece with no address or an implausible length");
    }
    Ok(piece.len as usize)
}

/// Reads all of a piece into `to`, which has its length.
fn read(piece: Pair, to: &mut [u8]) -> Result<(), Refusal> {
    if crate::host::read_there(piece.address as *const u8, to) != to.len() {
        return Err("a piece that is not all there to read");
    }
    Ok(())
}

/// A stage's container, whole: the code and the metadata read from title
/// memory into their places in `draft`, and the two checked against each
/// other.
fn filled(mut draft: Draft, code: Pair, metadata: Pair) -> Result<Vec<u8>, Refusal> {
    read(code, &mut draft.bytes[draft.code.clone()])?;
    read(metadata, &mut draft.bytes[draft.metadata.clone()])?;
    pieces::check(&draft.bytes).map_err(|e| match e {
        ShaderError::Malformed(why) => why,
        ShaderError::Unsupported { what, .. } => what,
        _ => "pieces that do not parse",
    })?;
    Ok(draft.bytes)
}

/// The root signature a description names must be an object of ours. It is
/// not used further: as with every other pipeline, the root signature in
/// force at a draw is the command list's.
fn rooted(root: u64) -> Result<(), Refusal> {
    if crate::root::is_ours(root as This) {
        Ok(())
    } else {
        Err("a description whose first word is not a root signature of ours")
    }
}

/// The container of the compute program `d` describes.
fn compute_container(d: &ComputeDesc) -> Result<Vec<u8>, Refusal> {
    if d.packet.len != pieces::COMPUTE_PACKET as u64
        || d.pipeline.len != pieces::COMPUTE_PIPELINE_PIECE as u64
    {
        return Err("a compute description whose first pieces are not 0x1c and 0x14 bytes");
    }
    let mut packet = [0u8; pieces::COMPUTE_PACKET];
    len(d.packet, packet.len())?;
    read(d.packet, &mut packet)?;
    // VICTORY_PIECES_COMPUTE_FIX=1 (off unless exactly 1): heap pointers of
    // the compute program get layout entries (see `pieces::compute`). Read
    // here, per pipeline, so that it joins VICTORY_AB in a diagnostics
    // build; the flag is in the container's bytes, so the translation cache
    // keeps both variants apart.
    let draft = pieces::compute_with(
        &packet,
        len(d.code, pieces::MAX_CODE)?,
        len(d.metadata, pieces::MAX_METADATA)?,
        crate::asked_for!("VICTORY_PIECES_COMPUTE_FIX"),
    )?;
    filled(draft, d.code, d.metadata)
}

/// `VICTORY_PIPELINE_PIECES=1`, read once (device.rs makes the pipelines
/// from pieces under the same switch).
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PIPELINE_PIECES").is_ok_and(|v| v == "1"))
}

/// Whether `container` is one made from pieces (it has their part).
pub(crate) fn is_pieces(container: &[u8]) -> bool {
    victory_shader::Container::parse(container)
        .is_ok_and(|c| c.part(victory_shader::FourCC::PIECES).is_some())
}

/// The list of containers from pieces that did not translate, kept beside
/// the library. A stage that does not translate leaves its pipeline with no
/// host pipeline, and every draw of it is dropped; the title was told the
/// pipeline exists and never falls back. A pipeline refused at creation
/// answers as with the switch off: nothing of it is in the title's cache of
/// pipelines from pieces, and the draw or dispatch that wants it makes it
/// from the program's whole containers (`CreatePipelineState`, or
/// `CreateComputePipelineStateX`; read in the title's code, 22/12), so
/// nothing is left undrawn by the refusal.
/// One line a stage: the key (the container's hash under the translator's
/// identity, `shader_cache::untranslated_key`, so a changed translator never
/// meets an old entry and retries), the shader's hash as logs name it, and
/// the reason the translator gave, which [`super::failures`] counts.
const UNTRANSLATED: &str = "pieces-untranslated.txt";

/// `VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED=1`, read once, off by
/// default, and only with `VICTORY_PIPELINE_PIECES=1`: a stage that did not
/// translate in an earlier run of this translator is refused at creation,
/// and the ones that fail now are added to the list and refused the same way
/// ([`refuse_failed`]).
fn refusing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        enabled()
            && std::env::var("VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED").is_ok_and(|v| v == "1")
    })
}

/// The entries of the file `path` (key, then reason); empty if there is no
/// such file. A line that does not parse (a torn end) is ignored.
fn load_untranslated(path: &std::path::Path) -> std::collections::HashMap<[u8; 32], String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut keys = std::collections::HashMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, ' ');
        let (Some(key), Some(hash), Some(reason)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Some(key) = unhex(key) else {
            continue;
        };
        super::failures::earlier(hash, reason);
        keys.insert(key, reason.to_owned());
    }
    keys
}

/// A key written as 64 hexadecimal digits.
fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

/// Adds an entry to the file `path`. Only ever appended to, under a lock: the
/// workers that translate write from several threads.
fn append_untranslated(path: &std::path::Path, key: &[u8; 32], hash: &str, reason: &str) {
    use std::io::Write;
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let line = format!("{hex} {hash} {}\n", reason.replace('\n', " "));
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = written {
        tracing::warn!(error = %e, id = "E-GPU-PIPELINE-PIECES-LIST-PIECES-DID-TRANSLATE", "the list of pieces that did not translate was not written");
    }
}

/// The keys known from earlier runs, with their reasons: empty unless
/// refusing is on.
fn untranslated() -> &'static std::sync::RwLock<std::collections::HashMap<[u8; 32], String>> {
    static KNOWN: std::sync::OnceLock<std::sync::RwLock<std::collections::HashMap<[u8; 32], String>>> =
        std::sync::OnceLock::new();
    KNOWN.get_or_init(|| {
        let keys = super::library::folder()
            .filter(|_| refusing())
            .map(|dir| load_untranslated(&dir.join(UNTRANSLATED)))
            .unwrap_or_default();
        if !keys.is_empty() {
            tracing::info!(stages = keys.len(), id = "E-GPU-PIPELINE-PIECES-PIECES-DID-TRANSLATE-EARLIER", "pieces that did not translate in earlier runs are refused (the reasons are logged at the first world frame)");
        }
        std::sync::RwLock::new(keys)
    })
}

/// Worker side of a failed translation: keeps `container`'s key, hash and
/// the reason for the next run when it is one from pieces and refusing is on.
pub(crate) fn note_untranslated(container: &[u8], hash: &str, error: &str) {
    static DUMP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let dump = *DUMP.get_or_init(|| crate::asked_for!("VICTORY_PIECES_REJECT_DUMP"));
    if !(dump || refusing()) || !is_pieces(container) {
        return;
    }
    if let Some(dir) = super::library::folder() {
        if dump {
            dump_rejected(&dir, container);
        }
        if refusing() {
            let _ = std::fs::create_dir_all(&dir);
            let key = crate::shader_cache::untranslated_key(container);
            let reason = super::failures::reason_of(error);
            append_untranslated(&dir.join(UNTRANSLATED), &key, hash, &reason);
            WHY_NOW.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.to_owned(), reason);
        }
    }
}

/// Diagnostic-only corpus of rejected piece containers. A refusal may happen
/// before the known-pipeline book records the stage. Keep actual input bytes
/// for offline translation, not just the failure's hash. Never write title
/// data into the checkout; no new allocation or file work on the normal path.
fn dump_rejected(cache: &std::path::Path, container: &[u8]) {
    static CORPUS: std::sync::OnceLock<std::sync::Mutex<Option<RejectedCorpus>>> = std::sync::OnceLock::new();
    let mut corpus = CORPUS.get_or_init(|| {
        std::sync::Mutex::new(RejectedCorpus::open(&cache.join("rejected-pieces")).ok())
    }).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(corpus) = corpus.as_mut() {
        let _ = corpus.record(container);
    }
}

struct RejectedCorpus {
    dir: std::path::PathBuf,
    remaining: usize,
    records: usize,
}

impl RejectedCorpus {
    const MAX_BYTES: usize = 128 << 20;
    const MAX_RECORDS: usize = 512;

    fn open(dir: &std::path::Path) -> std::io::Result<Self> {
        victory_core::policy::ensure_outside_repo(dir).map_err(std::io::Error::other)?;
        std::fs::create_dir_all(dir)?;
        // Check the existing directory again, including any junction target.
        let dir = dir.canonicalize()?;
        victory_core::policy::ensure_outside_repo(&dir).map_err(std::io::Error::other)?;
        Ok(Self { dir, remaining: Self::MAX_BYTES, records: 0 })
    }

    fn record(&mut self, container: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        if container.is_empty() || container.len() > self.remaining || self.records >= Self::MAX_RECORDS {
            return Ok(());
        }
        let path = self.dir.join(format!("{}.dxbc", blake3::hash(container).to_hex()));
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
            Err(e) => return Err(e),
        };
        // Charge even a failed write so repeated failures cannot exceed the
        // per-process I/O budget. A partial file is never a reusable input.
        self.records += 1;
        self.remaining -= container.len();
        let result = file.write_all(container).and_then(|()| file.flush());
        drop(file);
        if result.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        result
    }
}

#[cfg(test)]
mod rejected_corpus_tests {
    use super::RejectedCorpus;

    #[test]
    fn rejected_corpus_is_content_addressed_and_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let mut corpus = RejectedCorpus::open(&temp.path().join("rejected")).unwrap();
        corpus.remaining = 4;
        corpus.record(b"abc").unwrap();
        corpus.record(b"abc").unwrap();
        corpus.record(b"too long").unwrap();
        corpus.record(b"d").unwrap();
        corpus.record(b"e").unwrap();
        assert_eq!(corpus.records, 2);
        assert_eq!(corpus.remaining, 0);
        assert_eq!(std::fs::read_dir(&corpus.dir).unwrap().count(), 2);
        assert_eq!(std::fs::read(corpus.dir.join(format!("{}.dxbc", blake3::hash(b"abc").to_hex()))).unwrap(), b"abc");
        assert_eq!(std::fs::read(corpus.dir.join(format!("{}.dxbc", blake3::hash(b"d").to_hex()))).unwrap(), b"d");
        corpus.remaining = 1;
        corpus.records = RejectedCorpus::MAX_RECORDS;
        corpus.record(b"e").unwrap();
        assert_eq!(std::fs::read_dir(&corpus.dir).unwrap().count(), 2);
    }
}

/// The refusal of a description with a stage that did not translate in an
/// earlier run.
pub(crate) const UNTRANSLATED_BEFORE: Refusal = "a stage that did not translate in an earlier run of this translator";

/// The refusal of a description with a stage that does not translate now; its line is
/// said at info by [`refuse_failed`], with the stage and the translator's reason.
pub(crate) const UNTRANSLATED_NOW: Refusal = "a stage that does not translate";

/// The reasons of the pieces that failed to translate in this run, by the stage's hash
/// (kept only while refusing is on; one from an earlier run is refused before it is
/// translated, so these are the new ones).
static WHY_NOW: std::sync::Mutex<std::collections::BTreeMap<String, String>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Refuses a description with a stage that did not translate in an earlier
/// run. Title thread: an empty list costs nothing, otherwise one BLAKE3 per
/// stage and a lookup.
fn refuse_untranslated<'a>(stages: impl Iterator<Item = &'a [u8]>, request: u64) -> Result<(), Refusal> {
    let known = untranslated().read().unwrap_or_else(|e| e.into_inner());
    if known.is_empty() {
        return Ok(());
    }
    for stage in stages {
        if let Some(reason) = known.get(&crate::shader_cache::untranslated_key(stage)) {
            super::failures::refused(reason);
            super::packed_provenance::refused(request, stage, "cached-refusal", reason);
            return Err(UNTRANSLATED_BEFORE);
        }
    }
    Ok(())
}

/// Translates `shaders` now, on the title's thread, and refuses the pipeline
/// when one of them does not translate. A pipeline that is handed out and
/// only fails later on a worker can never draw, and the title, told it
/// exists, never falls back to the pipeline it makes when this call fails;
/// refused here it answers as with the switch off, from the first run on.
/// The shader cache makes a stage seen before cost a lookup; a new one is
/// translated here instead of on a worker, once.
fn refuse_failed(shaders: &[Arc<Shader>], request: u64) -> Result<(), Refusal> {
    if !refusing() {
        return Ok(());
    }
    if let Some(stage) = shaders.iter().find(|s| s.translated().is_none()) {
        super::packed_provenance::refused(request, &stage.container, "translation-refusal", stage.stage);
        let why = WHY_NOW.lock().unwrap_or_else(|e| e.into_inner()).get(&stage.hash).cloned();
        let why = why.as_deref().unwrap_or("no reason was kept");
        static SAID: std::sync::Mutex<std::collections::BTreeSet<String>> =
            std::sync::Mutex::new(std::collections::BTreeSet::new());
        if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(why.to_owned()) {
            // Info: nothing is lost by this refusal (see [`UNTRANSLATED`]). A
            // draw or dispatch that is lost because the container's stage does
            // not translate either warns on its own (`super::note_unbuilt`).
            tracing::info!(
                stage = stage.stage,
                hash = %stage.hash,
                id = "E-PIPE-PIECES-NOT-MADE",
                "a pipeline is not made from its pieces, so the title builds it from its containers: its {} shader \
                 does not translate: {why} (said once for this reason)",
                stage.stage
            );
        }
        return Err(UNTRANSLATED_NOW);
    }
    Ok(())
}

/// `VICTORY_PIPELINE_PIECES_ONLY=compute` or `=graphics`, read once: only
/// that kind of pipeline is made from pieces and the other kind is refused
/// as with the switch off, so a wrong picture can be put down to one kind
/// in a run. Unset or `all`, both kinds are made (`all` is for a run through
/// the launcher, which sets `graphics` when the variable is not defined).
fn kind_refused(kind: &str) -> Result<(), Refusal> {
    static ONLY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let only = ONLY.get_or_init(|| std::env::var("VICTORY_PIPELINE_PIECES_ONLY").ok().filter(|v| !v.is_empty() && v != "all"));
    match only {
        Some(only) if only != kind => Err(KIND_LEFT),
        _ => Ok(()),
    }
}

/// What the creation calls came to, for the stats line of [`counted`]:
/// calls made, calls refused, and the refusals by reason with the kind of
/// pipeline that was refused. A refused call answers as with the switch off
/// (the title is told the pipeline was not made and builds it from the
/// program's containers when a draw or dispatch wants it), so this is the
/// list of what does not go through this module, not of what is not drawn.
/// The line is said on a new reason and then at most every [`TALLY_EVERY`]
/// seconds when a call comes: the title's calls all come in the first
/// seconds, so its counts are those at the first refusal of each reason
/// ([`super::failures`] has the whole run's). Diagnostics only, no switch.
/// Runs on the title's creation thread under a small lock.
///
/// A kind left to the title by `VICTORY_PIPELINE_PIECES_ONLY` is a choice,
/// not a fault: it is counted apart (`left_to_title`) and does not start the
/// timer. Before this, the first call of a run is a compute pipeline, which
/// the launcher leaves out, so that refusal printed the one line of the run
/// at `refused=1` and every graphics call (all within the first seconds)
/// came before the next line was due: no census of the real reasons existed.
struct Tally {
    made: u32,
    refused: u32,
    left_to_title: u32,
    calls: u32,
    by_reason: std::collections::BTreeMap<(&'static str, Refusal), (u32, u32)>,
    last_line: Option<std::time::Instant>,
}

static TALLY: std::sync::Mutex<Tally> = std::sync::Mutex::new(Tally {
    made: 0,
    refused: 0,
    left_to_title: 0,
    calls: 0,
    by_reason: std::collections::BTreeMap::new(),
    last_line: None,
});

/// Seconds between two stats lines.
const TALLY_EVERY: u64 = 30;

/// The reason [`kind_refused`] gives, matched to keep it out of the census.
const KIND_LEFT: &str = "a kind of pipeline left to the title (VICTORY_PIPELINE_PIECES_ONLY)";

/// The reason a compute program gets from the lists of
/// [`compute_listed_out`], kept out of the census like [`KIND_LEFT`].
const LISTED_OUT: &str =
    "a compute program left to the title (VICTORY_PIECES_COMPUTE_ONLY or VICTORY_PIECES_COMPUTE_EXCEPT)";

/// Whether `why` is a refusal that is a choice of the run's settings and not a
/// fault of the description: the caller (`device::unknown_pipeline`) says it
/// once as a leave-out instead of a warning, and the title still gets the
/// failure it got before.
pub(crate) fn left_to_title(why: Refusal) -> bool {
    why == KIND_LEFT || why == LISTED_OUT
}

impl Tally {
    /// Counts one call. Returns true when a reason was seen for the first
    /// time (the caller says the line at once, so a reason that appears
    /// after the timer's window is still logged).
    fn record(&mut self, kind: &'static str, result: &Result<HRESULT, Refusal>) -> bool {
        self.calls += 1;
        match result {
            Ok(_) => self.made += 1,
            Err(why) if left_to_title(why) => self.left_to_title += 1,
            Err(why) => {
                self.refused += 1;
                let calls = self.calls;
                let e = self.by_reason.entry((kind, *why)).or_insert((0, calls));
                e.0 += 1;
                return e.0 == 1;
            }
        }
        false
    }

    /// Every reason, most calls first, with the call number it was first
    /// seen at (an index into all creation calls, not a refusal count).
    fn lines(&self) -> Vec<String> {
        let mut all: Vec<_> = self.by_reason.iter().collect();
        all.sort_by_key(|&(_, &(n, _))| std::cmp::Reverse(n));
        all.iter().map(|&(&(k, why), &(n, first))| format!("{n} x {k}: {why} (first at call {first})")).collect()
    }
}

/// Counts one creation call's outcome and says the tally when a refusal
/// reason appears for the first time and at most every [`TALLY_EVERY`]
/// seconds after that (checked on a call, so a run with no calls says
/// nothing): calls made, refused, left to the title, and every reason.
fn counted(kind: &'static str, result: Result<HRESULT, Refusal>) -> Result<HRESULT, Refusal> {
    let mut t = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let new_reason = t.record(kind, &result);
    let now = std::time::Instant::now();
    let due = t.last_line.is_none_or(|at| now.duration_since(at).as_secs() >= TALLY_EVERY);
    if (due || new_reason) && t.refused != 0 {
        t.last_line = Some(now);
        tracing::info!(
            made = t.made,
            refused = t.refused,
            left_to_title = t.left_to_title,
            reasons = ?t.lines(),
            id = "E-GPU-PIPELINE-PIECES-PIPELINES-PIECES-CALLS-REFUSED",
            "pipelines from pieces: calls refused by reason"
        );
    }
    result
}

/// Device method 0x218: a compute pipeline from the pieces `desc` names,
/// or why it is not made.
pub(crate) fn compute(
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> Result<HRESULT, Refusal> {
    counted("compute", compute_made(desc, iid, out))
}

fn compute_made(
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> Result<HRESULT, Refusal> {
    kind_refused("compute")?;
    let d: ComputeDesc = described(desc, size_of::<ComputeDesc>())
        .ok_or("a description that is not there to read")?;
    rooted(d.root)?;
    let container = compute_container(&d)?;
    refuse_untranslated(std::iter::once(container.as_slice()), 0)?;
    let shader = shader_of("compute", Cow::Owned(container));
    compute_listed_out(&shader)?;
    refuse_failed(std::slice::from_ref(&shader), 0)?;
    // VICTORY_PIECES_IDENTITY=1 (off unless exactly 1, per pipeline so that it
    // joins VICTORY_AB in a diagnostics build): the program takes the part in
    // the indirect light's stand-in that its stock containers have by name.
    if crate::asked_for!("VICTORY_PIECES_IDENTITY") {
        shader.identify();
    }
    #[cfg(feature = "diagnostics")]
    derived(&shader);
    Ok(hand_out(vec![shader], None, iid, out))
}

/// The two lists of `VICTORY_PIECES_COMPUTE_ONLY` and
/// `VICTORY_PIECES_COMPUTE_EXCEPT`, read once (a load-time switch: a program
/// refused here is never made, so it cannot come back in the run): comma
/// separated entries of one to sixteen hex digits. An entry matches a compute
/// program from pieces when it begins the container's logged hash (the 16
/// digits of `shader translated` and `first bind` lines), so that the programs
/// can be halved by their first digit without knowing any of them
/// (`ONLY=0,1,2,3,4,5,6,7`), or when it is the logged hash of a stock
/// container of the same program (`Shader::is`). Unset or empty: no list.
fn compute_lists() -> &'static (Option<Vec<String>>, Vec<String>) {
    static LISTS: std::sync::OnceLock<(Option<Vec<String>>, Vec<String>)> = std::sync::OnceLock::new();
    LISTS.get_or_init(|| {
        let read = |name: &str| -> Option<Vec<String>> {
            let list: Vec<String> = std::env::var(name)
                .ok()?
                .split(',')
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty() && h.len() <= 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                .collect();
            (!list.is_empty()).then_some(list)
        };
        let lists = (read("VICTORY_PIECES_COMPUTE_ONLY"), read("VICTORY_PIECES_COMPUTE_EXCEPT").unwrap_or_default());
        if lists.0.is_some() || !lists.1.is_empty() {
            tracing::info!(only = ?lists.0, except = ?lists.1, "compute programs from pieces are picked by hash prefix (VICTORY_PIECES_COMPUTE_ONLY, VICTORY_PIECES_COMPUTE_EXCEPT)");
        }
        lists
    })
}

/// Refuses a compute program the two lists leave out, as a choice (see
/// [`left_to_title`]). With neither list set it is one load and no work.
fn compute_listed_out(shader: &Shader) -> Result<(), Refusal> {
    let (only, except) = compute_lists();
    if only.is_none() && except.is_empty() {
        return Ok(());
    }
    let listed = |list: &[String]| {
        list.iter().any(|h| shader.hash.starts_with(h.as_str()) || (h.len() == 16 && shader.is(h)))
    };
    if only.as_deref().is_some_and(|only| !listed(only)) || listed(except) {
        return Err(LISTED_OUT);
    }
    Ok(())
}

/// What was derived from the pieces of a compute program, once per distinct
/// container, for a run that bisects them: its logged hash, what the packet
/// and the metadata gave (`victory_shader::pieces::describe`) and, when the
/// book's index is built already (it is never waited for here), the logged
/// hashes of its stock containers and its part in the indirect light's
/// stand-in. Nothing the translation says: that is a worker's.
#[cfg(feature = "diagnostics")]
fn derived(shader: &Shader) {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    let new = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert(shader.hash.clone());
    if !new {
        return;
    }
    let book = shader.program.and_then(|p| super::known::peek(&p));
    tracing::info!(
        hash = %shader.hash,
        derived = %victory_shader::pieces::describe(&shader.container).unwrap_or_default(),
        stock = ?book.as_ref().map(|b| &b.0),
        role = ?book.as_ref().and_then(|b| b.1),
        "a compute program made from pieces"
    );
}

/// Refuses a description whose words after the vertex stage are not zero.
/// They are room for five more stage slots of four words (code, then
/// metadata, as the two before them; a guess, no capture had any set), and
/// a title's description of a pipeline with a stage besides the pixel and
/// the vertex stage sets one: run 10 had 11,000 such calls. Which stage a
/// slot is was not captured either (the console's order of stages would
/// make them the geometry, export, hull and local stages, a guess), so
/// each refusal names the slot and the first call of each logs its words.
///
/// What support would take: the host translates the vertex, mesh, pixel and
/// compute stages and builds no pipeline with a geometry, hull or domain
/// stage (`HostPipeline::new` says so), so any such pipeline needs those
/// stage kinds first, whatever the description says. A slot that holds a
/// stage the host does build (a vertex stage that runs as an export stage
/// of the console's geometry path, say) needs its metadata kind and the
/// packet's registers for it understood, which only a capture of such a
/// description gives.
fn other_stages(rest: &[u64; 20]) -> Result<(), Refusal> {
    let Some(slot) = rest.chunks(4).position(|w| w.iter().any(|&v| v != 0)) else {
        return Ok(());
    };
    let why = [
        "a graphics description with a stage in its first extra slot (+0x68)",
        "a graphics description with a stage in its second extra slot (+0x88)",
        "a graphics description with a stage in its third extra slot (+0xa8)",
        "a graphics description with a stage in its fourth extra slot (+0xc8)",
        "a graphics description with a stage in its fifth extra slot (+0xe8)",
    ][slot.min(4)];
    // Once per slot: the words say whether it is a stage (an address and a
    // length that look like one) or something else.
    static SEEN: std::sync::Mutex<[bool; 5]> = std::sync::Mutex::new([false; 5]);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !std::mem::replace(&mut seen[slot.min(4)], true) {
        let w = &rest[slot * 4..slot * 4 + 4];
        // The first three words of the metadata piece, if it is where the
        // slot says (the vertex and pixel stages have 2 in the first and the
        // code's dword count in the third; compute has 0x403): the tag is
        // what tells a mesh or export stage from another kind. Only the
        // numbers go to the log, and only once per slot.
        let mut head = [0u8; 12];
        let got = if w[2] >= 0x1_0000 {
            crate::host::read_there(w[2] as *const u8, &mut head)
        } else {
            0
        };
        let [a, b, c] = std::array::from_fn(|i| {
            head.get(4 * i..4 * i + 4)
                .map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
        });
        tracing::info!(
            words = format_args!("{:#x} {:#x} {:#x} {:#x}", w[0], w[1], w[2], w[3]),
            metadata_head = format_args!("{a:#x} {b:#x} {c:#x} ({got} bytes read)"),
            id = "E-PIPE-PIECES-NOT-MADE-HOST",
            "a pipeline from pieces is not made: {why} (logged once for this slot)"
        );
    }
    Err(why)
}

/// Once per run, for the first description with a stage in an extra slot:
/// what decides which stage it is. The slot's own words say only that it is
/// a graphics-kind stage (metadata tag 2, the code length less 10 dwords
/// counted, as for the vertex and pixel stages). Whether the vertex slot is
/// set beside it separates a stage added to the vertex stage (tessellation
/// or geometry) from one that takes the vertex stage's place (a mesh
/// program, which the stock path builds with no vertex stage); the packet's
/// non-zero dwords (offset and value) show registers that the vertex and
/// pixel layout does not name (a merged-stage or mesh setup would set some),
/// and the first code dwords show the program's entry. Read from title
/// memory on the thread that was refused, a few hundred bytes, once.
fn probe_extra_stage(d: &GraphicsDesc) {
    use std::sync::atomic::{AtomicU32, Ordering};
    // The first call logs the full probe below. Later calls log one short
    // line each, the first 32 and then one in 512 (96 at most), with the
    // program's own hash and the packet's words: with the hash, the lines
    // can be set against the title's containers of the same programs (their
    // mesh stage data holds the thread-group size and output counts that
    // these pieces do not name), which is how the packet words that carry
    // them are found. Reads a few hundred bytes of title memory on the
    // thread that was refused, only for those calls.
    static CALLS: AtomicU32 = AtomicU32::new(0);
    static SHORT: AtomicU32 = AtomicU32::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let slot = d.rest.chunks(4).position(|w| w.iter().any(|&v| v != 0)).unwrap_or(0);
    let w = &d.rest[slot * 4..slot * 4 + 4];
    if call != 0 {
        if (call > 32 && !call.is_multiple_of(512)) || SHORT.fetch_add(1, Ordering::Relaxed) >= 96 {
            return;
        }
        let mut packet = [0u8; pieces::MAX_PACKET];
        let n = (d.packet.len as usize).min(pieces::MAX_PACKET);
        let got = crate::host::read_there(d.packet.address as *const u8, &mut packet[..n]);
        // the metadata's last record is the hash (tag 0x43, 16 bytes after the tag)
        let mut tail = [0u8; 32];
        let end = w[2].wrapping_add(w[3]);
        let read = if w[2] >= 0x1_0000 && w[3] >= 32 && w[3] <= pieces::MAX_METADATA as u64 {
            crate::host::read_there((end - 32) as *const u8, &mut tail)
        } else {
            0
        };
        let hash: String = if read == 32 && tail[0] == 0x43 {
            tail[4..20].iter().map(|b| format!("{b:02x}")).collect()
        } else {
            "unread".into()
        };
        let words: Vec<String> = packet[..got]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let v = u32::from_le_bytes(*c);
                (v != 0).then(|| format!("{:x}={v:x}", i * 4))
            })
            .collect();
        tracing::info!(
            program = %hash,
            code_len = w[1],
            metadata_len = w[3],
            vertex_stage_set = d.vertex_code.address != 0 || d.vertex_metadata.address != 0,
            packet = %words.join(" "),
            id = "E-PIPE-PIECES-NOT-MADE-HOST",
            "a graphics description with an extra stage: the program's hash and the packet's words"
        );
        return;
    }
    let set = |a: Pair, b: Pair| a.address != 0 || a.len != 0 || b.address != 0 || b.len != 0;
    let mut packet = [0u8; pieces::MAX_PACKET];
    let n = (d.packet.len as usize).min(pieces::MAX_PACKET);
    let got = crate::host::read_there(d.packet.address as *const u8, &mut packet[..n]);
    let dwords: Vec<String> = packet[..got]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let v = u32::from_le_bytes(*c);
            (v != 0).then(|| format!("+{:#x}={v:#x}", i * 4))
        })
        .collect();
    let mut code = [0u8; 32];
    let read = if w[0] >= 0x1_0000 { crate::host::read_there(w[0] as *const u8, &mut code) } else { 0 };
    let code: Vec<String> = code[..read]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| format!("{:#x}", u32::from_le_bytes(*c)))
        .collect();
    // Info: a dump kept for the open question of which stage the extra slot
    // holds (logged once per slot); the pipeline's own refusal is the warning.
    tracing::info!(
        slot,
        vertex_stage_set = set(d.vertex_code, d.vertex_metadata),
        pixel_stage_set = set(d.pixel_code, d.pixel_metadata),
        other_slots_set = d.rest.chunks(4).filter(|w| w.iter().any(|&v| v != 0)).count(),
        packet_len = d.packet.len,
        packet_nonzero = ?dwords,
        code_head = ?code,
        id = "E-PIPE-PIECES-NOT-MADE-HOST",
        "a graphics description with an extra stage: what tells which stage it is (logged once)"
    );
}

/// The reason for a description with a stage in its first extra slot alone
/// and no vertex stage: D3D12 has no graphics pipeline without a vertex
/// stage but the mesh pipeline, and the packet of such a description has the
/// register block of the hardware's merged geometry stage (its fixed part is
/// 0x170 bytes where a vertex and pixel pipeline's is 0x11c, as the console's
/// own pipeline serializer gives for a pipeline with a geometry shader, run
/// offline), so it is counted apart as a mesh program. By elimination, not
/// from a field that names it. The title holds 666 mesh programs against 241
/// vertex programs. What stops it being made: nothing in the pieces gives the
/// thread-group size, the vertex and primitive counts, the topology or which
/// outputs are per primitive, which the translation of a mesh program needs
/// (`MeshIo`), and the packet's layout for this stage is not decoded.
fn by_elimination(d: &GraphicsDesc, why: Refusal) -> Refusal {
    let alone = d.rest[4..].iter().all(|&v| v == 0) && d.rest[..4].iter().any(|&v| v != 0);
    let no_vertex = [d.vertex_code, d.vertex_metadata].iter().all(|p| p.address == 0 && p.len == 0);
    if alone && no_vertex {
        "a graphics description with no vertex stage and one stage in its first extra slot (+0x68), a mesh program by elimination"
    } else {
        why
    }
}

/// `VICTORY_PIECES_MESH_DUMP=<dir>` (off unless set, read once): writes the
/// raw pieces of each distinct mesh-by-elimination description (no vertex
/// stage, one stage in the first extra slot) to `<dir>/<program hash>/`:
/// `desc.bin` (the 0x108 description words), `packet.bin`, `state.bin`,
/// `ms_code.bin`, `ms_metadata.bin` and, when there is a pixel stage,
/// `ps_code.bin` and `ps_metadata.bin`. At most 256 programs a run. The
/// directory is outside the repository on purpose: the bytes are the title's
/// and never enter the tree (asset policy); they feed the offline work on the
/// mesh stage's packet and metadata. Runs on the thread that makes the
/// pipeline, once per program, a few hundred KiB at most; with the switch
/// unset it costs one `OnceLock` load.
fn dump_mesh(d: &GraphicsDesc, desc: &[u8]) {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| {
        std::env::var_os("VICTORY_PIECES_MESH_DUMP").filter(|v| !v.is_empty()).map(Into::into)
    }) else {
        return;
    };
    let no_vertex = [d.vertex_code, d.vertex_metadata].iter().all(|p| p.address == 0 && p.len == 0);
    let alone = d.rest[4..].iter().all(|&v| v == 0) && d.rest[..4].iter().any(|&v| v != 0);
    let w = &d.rest[..4];
    if !(alone && no_vertex)
        || w[0] < 0x1_0000
        || w[1] == 0
        || w[1] > pieces::MAX_CODE as u64
        || w[3] < 32
        || w[3] > pieces::MAX_METADATA as u64
    {
        return;
    }
    let read_all = |a: u64, n: u64, max: usize| -> Option<Vec<u8>> {
        if a < 0x1_0000 || n == 0 || n > max as u64 {
            return None;
        }
        let mut v = vec![0u8; n as usize];
        (crate::host::read_there(a as *const u8, &mut v) == v.len()).then_some(v)
    };
    let (Some(code), Some(meta)) = (read_all(w[0], w[1], pieces::MAX_CODE), read_all(w[2], w[3], pieces::MAX_METADATA))
    else {
        return;
    };
    // the metadata's last record is the program's hash (tag 0x43, 16 bytes after the tag)
    let tail = &meta[meta.len() - 32..];
    let name: String = if tail[0] == 0x43 {
        tail[4..20].iter().map(|b| format!("{b:02x}")).collect()
    } else {
        format!("nohash-{:016x}", d.packet.address)
    };
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen.get_or_insert_with(Default::default);
        if seen.len() >= 256 || !seen.insert(name.clone()) {
            return;
        }
    }
    let at = dir.join(&name);
    let packet = read_all(d.packet.address, d.packet.len, pieces::MAX_PACKET);
    let state = read_all(d.state.address, d.state.len, pieces::MAX_STATE);
    let ps_code = read_all(d.pixel_code.address, d.pixel_code.len, pieces::MAX_CODE);
    let ps_meta = read_all(d.pixel_metadata.address, d.pixel_metadata.len, pieces::MAX_METADATA);
    let written = std::fs::create_dir_all(&at).and_then(|()| {
        let put = |f: &str, b: &[u8]| std::fs::write(at.join(f), b);
        put("desc.bin", desc)?;
        put("ms_code.bin", &code)?;
        put("ms_metadata.bin", &meta)?;
        for (f, b) in [("packet.bin", &packet), ("state.bin", &state), ("ps_code.bin", &ps_code), ("ps_metadata.bin", &ps_meta)] {
            if let Some(b) = b {
                put(f, b)?;
            }
        }
        Ok(())
    });
    match written {
        Ok(()) => tracing::info!(program = %name, dir = %at.display(), "mesh description pieces dumped (VICTORY_PIECES_MESH_DUMP)"),
        Err(e) => tracing::info!(program = %name, error = %e, "mesh description dump failed (VICTORY_PIECES_MESH_DUMP)"),
    }
}

/// The program hash a stage's metadata piece ends with (tag 0x43 in its last
/// record, 16 bytes after the tag), read from title memory.
fn piece_program(metadata: Pair) -> Option<pieces::ProgramHash> {
    if metadata.address < 0x1_0000 || metadata.len < 32 || metadata.len > pieces::MAX_METADATA as u64 {
        return None;
    }
    let mut tail = [0u8; 32];
    let end = metadata.address.checked_add(metadata.len)?;
    (crate::host::read_there((end - 32) as *const u8, &mut tail) == 32 && tail[0] == 0x43)
        .then(|| tail[4..20].try_into().ok())?
}

type StockKey = (u8, pieces::ProgramHash);

/// The stock cache may keep the same immutable backing as the shader
/// interner instead of an independent private allocation. Heap fallback
/// keeps the original exact owner and negative/failure policy.
#[derive(Clone)]
enum StockBytes {
    Heap(Arc<Vec<u8>>),
    Mapped(Arc<super::ContainerBytes>),
}

impl StockBytes {
    fn from_read(bytes: super::known::StockRead) -> Self {
        match bytes {
            super::known::StockRead::Heap(bytes) => Self::verified(bytes),
            super::known::StockRead::Backed(bytes) => Self::Mapped(Arc::new(bytes)),
        }
    }

    /// Called only after stock_container_result has performed the original
    /// live book read, length and full digest checks. No stale snapshot may
    /// convert a read error or a different live record into a success.
    fn verified(bytes: Vec<u8>) -> Self {
        let backing = if crate::asked_for!("VICTORY_MESH_STOCK_BACKED") {
            super::known::backed_container(blake3::hash(&bytes).as_bytes(), &bytes)
        } else {
            None
        };
        Self::choose(bytes, backing)
    }

    fn choose(bytes: Vec<u8>, backing: Option<super::ContainerBytes>) -> Self {
        if let Some(mapped @ super::ContainerBytes::Mapped { .. }) = backing
            && mapped.as_ref() == bytes.as_slice()
        {
            // This is private payload capacity not retained by this cache,
            // not a working-set or allocator-release measurement.
            crate::tally!("mesh_stock_backed.private_capacity_avoided", bytes.capacity());
            return Self::Mapped(Arc::new(mapped));
        }
        Self::Heap(Arc::new(bytes))
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Heap(bytes) => bytes.as_slice(),
            Self::Mapped(bytes) => bytes.as_ref().as_ref(),
        }
    }
}

type StockResult = Result<Option<StockBytes>, &'static str>;
type StockFlight = Arc<std::sync::OnceLock<StockResult>>;
type StockKept = std::collections::HashMap<StockKey, Option<StockBytes>>;
static STOCK_KEPT: std::sync::Mutex<Option<StockKept>> = std::sync::Mutex::new(None);
static STOCK_FLIGHTS: std::sync::LazyLock<StockFlights> = std::sync::LazyLock::new(StockFlights::default);

/// Exact retained cache payloads, not OS resident pages. Heap capacities may
/// also be held by the shader interner; mapped ranges may share file pages.
fn stock_payloads<'a>(values: impl Iterator<Item = &'a StockBytes>) -> [u64; 4] {
    let mut counts = [0; 4];
    for value in values {
        match value {
            StockBytes::Heap(bytes) => {
                counts[0] += 1;
                counts[1] += bytes.capacity() as u64;
            }
            StockBytes::Mapped(bytes) => {
                counts[2] += 1;
                counts[3] += bytes.as_ref().as_ref().len() as u64;
            }
        }
    }
    counts
}

/// [heap entries, heap capacity bytes, mapped entries, mapped logical bytes]
/// for each cache. Do not wait for a loading generation or its map lock.
pub(crate) fn stock_cache_audit() -> [Option<[u64; 4]>; 2] {
    let legacy = STOCK_KEPT.try_lock().ok().map(|entries| {
        stock_payloads(entries.iter().flat_map(|m| m.values()).filter_map(Option::as_ref))
    });
    let flights = STOCK_FLIGHTS.entries.try_lock().ok().map(|entries| {
        stock_payloads(entries.values().filter_map(|f| f.get()?.as_ref().ok()?.as_ref()))
    });
    [legacy, flights]
}

/// A single loading generation for each exact stage/program key. The map
/// lock never covers waiting on a flight or opening/reading/hashing a file.
/// A failed generation is shared by its current callers but not cached.
#[derive(Default)]
struct StockFlights {
    entries: std::sync::Mutex<std::collections::HashMap<StockKey, StockFlight>>,
}

// Actual initializer calls, requests encountering an existing incomplete
// flight (not necessarily a blocking wait), and retryable initializer failures.
static STOCK_FLIGHT_STATS: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

impl StockFlights {
    fn acquire(&self, key: StockKey) -> StockFlight {
        use std::collections::hash_map::Entry;
        use std::sync::atomic::Ordering::Relaxed;
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.entry(key) {
            Entry::Occupied(e) => {
                if e.get().get().is_none() {
                    STOCK_FLIGHT_STATS[1].fetch_add(1, Relaxed);
                }
                e.get().clone()
            }
            Entry::Vacant(e) => e.insert(Arc::new(std::sync::OnceLock::new())).clone(),
        }
    }

    fn evict_failed(&self, key: StockKey, flight: &StockFlight) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // A late waiter on a failed flight must not evict a later success
        // or a newer in-progress flight. The old Arc also prevents address reuse.
        if entries.get(&key).is_some_and(|now| Arc::ptr_eq(now, flight)) {
            entries.remove(&key);
        }
    }

    fn resolve_stock(
        &self, key: StockKey, flight: &StockFlight,
        load: impl FnOnce() -> StockResult,
    ) -> Option<StockBytes> {
        use std::sync::atomic::Ordering::Relaxed;
        // OnceLock does not poison after initializer panic: a later caller
        // can initialize the same generation. No map lock is held here.
        let result = flight.get_or_init(|| {
            STOCK_FLIGHT_STATS[0].fetch_add(1, Relaxed);
            let result = load();
            if result.is_err() {
                STOCK_FLIGHT_STATS[2].fetch_add(1, Relaxed);
            }
            result
        });
        match result {
            Ok(bytes) => bytes.clone(),
            Err(_) => {
                self.evict_failed(key, flight);
                None
            }
        }
    }

    fn get_stock(&self, key: StockKey, load: impl FnOnce() -> StockResult) -> Option<StockBytes> {
        let flight = self.acquire(key);
        self.resolve_stock(key, &flight, load)
    }

    #[cfg(test)]
    fn resolve(
        &self, key: StockKey, flight: &StockFlight,
        load: impl FnOnce() -> Result<Option<Vec<u8>>, &'static str>,
    ) -> Option<StockBytes> {
        self.resolve_stock(key, flight, || load().map(|bytes| bytes.map(StockBytes::verified)))
    }

    #[cfg(test)]
    fn get(
        &self, key: StockKey, load: impl FnOnce() -> Result<Option<Vec<u8>>, &'static str>,
    ) -> Option<StockBytes> {
        let flight = self.acquire(key);
        self.resolve(key, &flight, load)
    }
}

pub(crate) fn stock_flight_line() {
    super::known::stock_scratch_line();
    use std::sync::atomic::Ordering::Relaxed;
    let [attempts, encountered_incomplete, retryable_failures] = STOCK_FLIGHT_STATS.each_ref().map(|n| n.swap(0, Relaxed));
    if attempts != 0 || encountered_incomplete != 0 || retryable_failures != 0 {
        tracing::info!(attempts, encountered_incomplete, retryable_failures,
            "stock shader single-flight since last line (not exact wait count)");
    }
}

/// The title's own container of a program, from the pipeline book, kept per
/// program (the book is read once for each, not on every call).
fn stock_of(program: pieces::ProgramHash, stage: u8) -> Option<StockBytes> {
    static SINGLE_FLIGHT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *SINGLE_FLIGHT.get_or_init(|| std::env::var_os("VICTORY_MESH_STOCK_SINGLE_FLIGHT").is_some_and(|v| v == "1")) {
        return STOCK_FLIGHTS.get_stock((stage, program), || {
            super::known::stock_container_result(&program, stage).map(|bytes| bytes.map(StockBytes::from_read))
        });
    }
    if let Some(k) = STOCK_KEPT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&(stage, program))) {
        return k.clone();
    }
    // (not under the lock: the book may be waited for and read)
    let found = super::known::stock_container_result(&program, stage).ok().flatten().map(StockBytes::from_read);
    STOCK_KEPT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert((stage, program), found.clone());
    found
}

#[test]
fn stock_single_flight_shares_one_initializer_and_allocation() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let cache = StockFlights::default();
    let key = (7, [1; 16]);
    let attempts = AtomicUsize::new(0);
    let begin = std::sync::Barrier::new(8);
    let results = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..8).map(|_| {
            let (cache, begin, attempts) = (&cache, &begin, &attempts);
            scope.spawn(move || {
                let flight = cache.acquire(key);
                // Every caller has acquired its flight before any loader
                // starts. No timing assumptions about scheduling.
                begin.wait();
                cache.resolve(key, &flight, || {
                    attempts.fetch_add(1, Relaxed);
                    Ok(Some(vec![1, 2, 3]))
                }).unwrap()
            })
        }).collect();
        jobs.into_iter().map(|job| job.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(attempts.load(Relaxed), 1);
    assert!(results.iter().all(|bytes| bytes.as_slice().as_ptr() == results[0].as_slice().as_ptr()));
    assert_eq!(results[0].as_slice(), &[1, 2, 3]);
    assert_eq!(cache.get(key, || panic!("ready cache reread")).unwrap().as_slice().as_ptr(), results[0].as_slice().as_ptr());
}

#[test]
fn stock_single_flight_retries_failure_without_evicting_new_generation() {
    let cache = StockFlights::default();
    let key = (1, [2; 16]);
    let failed = cache.acquire(key);
    let waiter = cache.acquire(key);
    assert!(Arc::ptr_eq(&failed, &waiter));
    assert!(cache.resolve(key, &failed, || Err("short read")).is_none());
    let replacement = cache.acquire(key);
    assert!(!Arc::ptr_eq(&failed, &replacement));
    let bytes = cache.resolve(key, &replacement, || Ok(Some(vec![4]))).unwrap();
    // A waiter from the original generation sees its original failure.
    assert!(cache.resolve(key, &waiter, || panic!("old generation reread")).is_none());
    assert!(Arc::ptr_eq(&cache.acquire(key), &replacement));
    assert_eq!(cache.get(key, || panic!("replacement lost")).unwrap().as_slice().as_ptr(), bytes.as_slice().as_ptr());
    // Missing immutable index entry, unlike a read error, stays cached.
    let absent = (7, [2; 16]);
    assert!(cache.get(absent, || Ok(None)).is_none());
    assert!(cache.get(absent, || panic!("negative lookup reread")).is_none());
}

#[test]
fn stock_single_flight_does_not_hold_map_lock_during_load() {
    use std::sync::mpsc;
    use std::time::Duration;
    let cache = StockFlights::default();
    let (entered, loading) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    std::thread::scope(|scope| {
        let cache = &cache;
        let first = scope.spawn(move || cache.get((7, [3; 16]), || {
            entered.send(()).unwrap();
            released.recv().unwrap();
            Ok(Some(vec![7]))
        }));
        loading.recv().unwrap();
        let second = scope.spawn(move || {
            let bytes = cache.get((1, [3; 16]), || Ok(Some(vec![1])));
            finished.send(bytes).unwrap();
        });
        let independent = done.recv_timeout(Duration::from_secs(5));
        // Always release and join before asserting, even on timeout.
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap().unwrap().as_slice(), &[7]);
        second.join().unwrap();
        assert_eq!(independent.unwrap().unwrap().as_slice(), &[1]);
    });
}

#[test]
fn stock_single_flight_initializer_panic_can_retry() {
    let cache = StockFlights::default();
    let key = (7, [4; 16]);
    let flight = cache.acquire(key);
    let panicked = std::panic::catch_unwind(|| cache.resolve(key, &flight, || panic!("loader panic")));
    assert!(panicked.is_err());
    assert!(flight.get().is_none());
    assert_eq!(cache.get(key, || Ok(Some(vec![8]))).unwrap().as_slice(), &[8]);
}

/// The mesh-by-elimination description made through the title's own
/// containers (`VICTORY_PIECES_MESH=1`, off unless exactly 1, read once; not
/// run in the game). The pieces of such a description lack what a mesh
/// program's translation needs (thread-group size, output counts, topology,
/// per-primitive outputs), but the title holds the same programs as
/// containers, which the pipeline book of earlier runs keeps, keyed by the
/// program hash that ends each metadata piece: all 45 programs logged by the
/// first description probes were in it, as mesh containers. So the stages
/// are the book's containers (mesh, and pixel when there is one: a pixel
/// stage from pieces names its inputs `TEXCOORD<n>` by register, which the
/// book's mesh outputs do not), and only the state comes from the pieces.
/// The packet is the standard graphics layout with 0x54 bytes of the merged
/// stage's registers inserted at +0x58 (fixed block 0x170 where the other
/// has 0x11c): every field the parser reads from there on lies 0x54 later,
/// as the values of the captured packets show (pixel `RSRC1` at +0x4c stays;
/// `SPI_PS_INPUT_ADDR` +0xac, `SPI_PS_IN_CONTROL` +0xb0, `DB_SHADER_CONTROL`
/// +0xbc, `CB_COLOR_CONTROL` +0xd0, `SPI_VS_OUT_CONFIG` +0xd8 (5 parameters
/// against `NUM_INTERP` 5), `PA_CL_CLIP_CNTL` +0xf0, `DB_DEPTH_CONTROL`
/// +0x10c, `SPI_PS_INPUT_CNTL` from +0x154); the block is cut out and the
/// rest parsed as before. A guess: that the book's container is the program
/// of this pipeline and not a variant that declares other outputs (programs
/// with several distinct containers are refused), and that the title's
/// pixel container of this program links to the mesh one (they come from the
/// same stock pipelines).
fn mesh_parts(d: &GraphicsDesc) -> Result<(Vec<(&'static str, StageBytes)>, GraphicsState), Refusal> {
    const INSERT: std::ops::Range<usize> = 0x58..0xac;
    let ms_program = piece_program(Pair { address: d.rest[2], len: d.rest[3] })
        .ok_or("a mesh description whose metadata has no program hash")?;
    let ms = stock_of(ms_program, 7).ok_or("a mesh description whose program has no single container in the pipeline book")?;
    let has_pixel = [d.pixel_code, d.pixel_metadata].iter().any(|p| p.address != 0 || p.len != 0);
    let ps = if has_pixel {
        let program = piece_program(d.pixel_metadata).ok_or("a mesh description whose pixel metadata has no program hash")?;
        Some(stock_of(program, 1).ok_or("a mesh description whose pixel program has no single container in the pipeline book")?)
    } else {
        None
    };
    let (mut packet, mut state) = ([0u8; pieces::MAX_PACKET], [0u8; pieces::MAX_STATE]);
    let packet = &mut packet[..len(d.packet, pieces::MAX_PACKET)?];
    let state = &mut state[..len(d.state, pieces::MAX_STATE)?];
    read(d.packet, packet)?;
    read(d.state, state)?;
    if packet.len() < INSERT.end + 4 || u16::from_le_bytes([packet[0x28], packet[0x29]]) != 0x170 {
        return Err("a mesh description whose packet has not the 0x170 byte fixed block");
    }
    let mut normal = Vec::with_capacity(packet.len() - INSERT.len());
    normal.extend_from_slice(&packet[..INSERT.start]);
    normal.extend_from_slice(&packet[INSERT.end..]);
    normal[0x28..0x2a].copy_from_slice(&0x11c_u16.to_le_bytes());
    let g = Graphics::parse(&normal, state, has_pixel).inspect_err(|why| unparsed(why, &normal, state))?;
    let host = state_phso(&g, second_colour(&normal, has_pixel), dual_source(), pieces::phso())?;
    let shared = crate::asked_for!("VICTORY_MESH_STOCK_SHARED");
    let mut stages = vec![("mesh", StageBytes::stock(ms, shared))];
    stages.extend(ps.map(|p| ("pixel", StageBytes::stock(p, shared))));
    Ok((stages, host))
}

/// Generated containers retain their original owned Vec. Stock mesh and
/// pixel containers can keep the exact immutable allocation of stock_of.
enum StageBytes {
    Owned(Vec<u8>),
    Stock(StockBytes),
}

static STOCK_CLONES_AVOIDED: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Count actual clone operations/bytes eliminated, including requests later
/// refused. These cumulative logical bytes are not a live memory estimate.
pub(crate) fn stock_shared_census() -> [u64; 2] {
    STOCK_CLONES_AVOIDED.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed))
}

impl StageBytes {
    fn stock(bytes: StockBytes, shared: bool) -> Self {
        if shared || matches!(&bytes, StockBytes::Mapped(_)) {
            use std::sync::atomic::Ordering::Relaxed;
            STOCK_CLONES_AVOIDED[0].fetch_add(1, Relaxed);
            STOCK_CLONES_AVOIDED[1].fetch_add(bytes.as_slice().len() as u64, Relaxed);
            Self::Stock(bytes)
        } else {
            Self::Owned(bytes.as_slice().to_vec())
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Stock(bytes) => bytes.as_slice(),
        }
    }

    fn into_shader(self, stage: &'static str) -> Arc<Shader> {
        match self {
            Self::Owned(bytes) => shader_of(stage, Cow::Owned(bytes)),
            Self::Stock(StockBytes::Heap(bytes)) => super::shader_stock(stage, bytes),
            // The mapping is owned until interning completes. The existing
            // interner uses its own exact backing comparison and shares the
            // same immutable mapping (or finds an already interned shader).
            Self::Stock(StockBytes::Mapped(bytes)) => shader_of(stage, Cow::Borrowed(bytes.as_ref().as_ref())),
        }
    }
}

#[test]
fn stock_backing_keeps_exact_immutable_bytes_and_refuses_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stock.bin");
    let payload = b"actual verified stock payload";
    std::fs::write(&path, payload).unwrap();
    let file = Arc::new(super::library::Mapped::open_immutable(&path).unwrap());
    let mapped = || super::ContainerBytes::Mapped { file: file.clone(), range: 0..payload.len() };
    let found = StockBytes::choose(payload.to_vec(), Some(mapped()));
    assert!(matches!(&found, StockBytes::Mapped(_)));
    assert_eq!(found.as_slice().as_ptr(), file.bytes().as_ptr());
    let repeated = found.clone();
    let stage = StageBytes::stock(found, false);
    assert_eq!(stage.as_slice().as_ptr(), file.bytes().as_ptr());
    assert_eq!(repeated.as_slice(), payload);
    let other = b"other verified stock payload!";
    let not = StockBytes::choose(other.to_vec(), Some(mapped()));
    assert!(matches!(&not, StockBytes::Heap(_)));
    assert_eq!(not.as_slice(), other);
    let absent = StockBytes::choose(payload.to_vec(), None);
    assert!(matches!(&absent, StockBytes::Heap(_)));
    assert_eq!(absent.as_slice(), payload);
    assert_eq!(stock_payloads([&not, &absent, &repeated].into_iter()),
        [2, (other.len() + payload.len()) as u64, 1, payload.len() as u64]);
    // Drop the temporary owner; cached stage and repeat keep the view alive.
    drop(file);
    assert_eq!(stage.as_slice(), payload);
    assert_eq!(repeated.as_slice(), payload);
}

#[test]
fn stock_stage_shares_exact_bytes_until_interned() {
    // A unique synthetic container which is not in the stock book. The
    // test exercises the interner only, not translation or GPU creation.
    let bytes = Arc::new(b"worker12 synthetic exact stock container sharing regression".to_vec());
    let legacy = StageBytes::stock(StockBytes::Heap(bytes.clone()), false);
    let shared = StageBytes::stock(StockBytes::Heap(bytes.clone()), true);
    assert_eq!(legacy.as_slice(), shared.as_slice());
    assert_eq!(shared.as_slice().as_ptr(), bytes.as_ptr());
    assert_ne!(legacy.as_slice().as_ptr(), bytes.as_ptr());
    let shader = shared.into_shader("mesh");
    assert_eq!(shader.container.as_ref(), bytes.as_slice());
    assert!(matches!(&shader.container, super::ContainerBytes::Shared(owner) if Arc::ptr_eq(owner, &bytes)));
    let repeat = StageBytes::stock(StockBytes::Heap(bytes.clone()), true).into_shader("mesh");
    assert!(Arc::ptr_eq(&shader, &repeat));
    // The old path finds the same interned shader and still has identical
    // full digest, but its transient allocation is no longer needed.
    assert!(Arc::ptr_eq(&shader, &legacy.into_shader("mesh")));
}

/// The containers of the stages `d` describes, vertex first, and the
/// pipeline's state.
fn graphics_parts(
    d: &GraphicsDesc,
) -> Result<(Vec<(&'static str, StageBytes)>, GraphicsState), Refusal> {
    if d.rest.iter().any(|&v| v != 0) {
        probe_extra_stage(d);
        // SAFETY: `GraphicsDesc` is integers without padding; the slice is exactly `d`.
        let raw = unsafe { std::slice::from_raw_parts((d as *const GraphicsDesc).cast::<u8>(), size_of::<GraphicsDesc>()) };
        dump_mesh(d, raw);
    }
    if crate::asked_for!("VICTORY_PIECES_MESH")
        && d.rest[4..].iter().all(|&v| v == 0)
        && d.rest[..4].iter().any(|&v| v != 0)
        && [d.vertex_code, d.vertex_metadata].iter().all(|p| p.address == 0 && p.len == 0)
    {
        return mesh_parts(d);
    }
    other_stages(&d.rest).map_err(|why| by_elimination(d, why))?;
    // A pixel stage is there whole or not at all.
    let pixel = [d.pixel_code, d.pixel_metadata];
    let has_pixel = pixel.iter().any(|p| p.address != 0 || p.len != 0);
    // The packet and the state piece, on the stack.
    let (mut packet, mut state) = ([0u8; pieces::MAX_PACKET], [0u8; pieces::MAX_STATE]);
    let packet = &mut packet[..len(d.packet, pieces::MAX_PACKET)?];
    let state = &mut state[..len(d.state, pieces::MAX_STATE)?];
    read(d.packet, packet)?;
    read(d.state, state)?;
    let g = Graphics::parse(packet, state, has_pixel).inspect_err(|why| unparsed(why, packet, state))?;
    // The state before any code is read: most refusals are decided here.
    let phso = pieces::phso();
    let host = state_phso(&g, second_colour(packet, has_pixel), dual_source(), phso)?;
    // VICTORY_PIECES_GRAPHICS_FIX=1 (off unless exactly 1): the heap pointers
    // of the vertex and pixel programs get layout entries, as
    // VICTORY_PIECES_COMPUTE_FIX does for compute (see `pieces::compute_with`;
    // the readers are `Graphics::vertex_with` and `pixel_with`). Read here,
    // per pipeline and once for both stages, so that it joins VICTORY_AB in a
    // diagnostics build; the flag is in the container's bytes, so the
    // translation cache keeps both variants apart, and with the switch off
    // the containers are byte for byte what they were.
    let heaps = crate::asked_for!("VICTORY_PIECES_GRAPHICS_FIX");
    let stage = |code: Pair,
                 metadata: Pair,
                 draft: fn(&Graphics, usize, usize, bool) -> Result<Draft, Refusal>| {
        let draft = draft(
            &g,
            len(code, pieces::MAX_CODE)?,
            len(metadata, pieces::MAX_METADATA)?,
            heaps,
        )?;
        filled(draft, code, metadata)
    };
    let mut stages = vec![(
        "vertex",
        StageBytes::Owned(stage(d.vertex_code, d.vertex_metadata, Graphics::vertex_with)?),
    )];
    if has_pixel {
        stages.push((
            "pixel",
            StageBytes::Owned(stage(d.pixel_code, d.pixel_metadata, Graphics::pixel_with)?),
        ));
    }
    Ok((stages, host))
}

/// Device method 0x1c8: a graphics pipeline from the pieces `desc` names,
/// or why it is not made.
pub(crate) fn graphics(
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> Result<HRESULT, Refusal> {
    counted("graphics", graphics_made(desc, iid, out))
}

fn graphics_made(
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> Result<HRESULT, Refusal> {
    // (what is not there of the words after the stages reads as zero)
    kind_refused("graphics")?;
    let d: GraphicsDesc = described(desc, 0x68).ok_or("a description that is not there to read")?;
    let family_refusal = |phase: &'static str, why: &str| {
        if super::packed_provenance::family_enabled()
            && let Some(program) = piece_program(d.vertex_metadata) {
            super::packed_provenance::family_raw_refusal(program, phase, why);
        }
    };
    rooted(d.root).inspect_err(|why| family_refusal("root", why))?;
    let (stages, state) = graphics_parts(&d).inspect_err(|why| family_refusal("graphics-parts", why))?;
    // Actual title request, before either stage refusal and before the book.
    let request = super::packed_provenance::request(stages.iter().map(|(stage, bytes)| (*stage, bytes.as_slice())),
        Some(&state), "live-graphics-pieces");
    refuse_untranslated(stages.iter().map(|(_, bytes)| bytes.as_slice()), request)?;
    let shaders: Vec<Arc<Shader>> = stages
        .into_iter()
        .map(|(stage, bytes)| bytes.into_shader(stage))
        .collect();
    refuse_failed(&shaders, request)?;
    Ok(super::hand_out_with_request(shaders, Some(Box::new(state)), Some(request), iid, out))
}

/// Says once per reason what the registers of a packet that does not parse
/// hold. A reason names a field; the values say what it held, which is what
/// a later change has to cover. Log only: nothing is kept.
fn unparsed(why: Refusal, packet: &[u8], state: &[u8]) {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.contains(&why) {
        return;
    }
    seen.push(why);
    tracing::warn!(
        registers = %Graphics::describe(packet, state),
        id = "E-PIPE-PACKET-NOT-PARSED",
        "a graphics packet is not parsed: {why} (logged once for this reason)"
    );
}

/// A register value this module has no host state for.
fn unknown(what: Refusal, register: &'static str, value: u32) -> Refusal {
    // Once per reason: the value says what a later change must cover, and
    // a register refused for two fields shows the value of each.
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&what) {
        seen.push(what);
        tracing::warn!(
            register,
            value = format_args!("{value:#x}"),
            id = "E-PIPE-PIECES-NOT-MADE-HOST",
            "a pipeline from pieces is not made: {what} (logged once for this reason)"
        );
    }
    what
}

/// Why `CB_BLENDn_CONTROL` `v` is refused, by the first field that has no
/// host value, so the log says which switch (if any) would take it instead
/// of one reason for all of them. `dual_src` is `VICTORY_PIECES_DUALSRC`
/// (on by default) and `dual` whether the pipeline can use it (a second colour exported,
/// one render target). Only names a reason: what is mapped is decided by
/// `state_phso`, whose closures this follows (the factor values are the
/// hardware's, as in Mesa's blend factor table: 11 and 12 are the legacy
/// both-source-alpha ones, 13 and 14 constant colour, 15 to 18 the second
/// colour's, 19 and 20 constant alpha).
fn blend_refusal(v: u32, phso: bool, dual_src: bool, dual: bool) -> Refusal {
    // (the field, whether it is a factor, whether it sits in an alpha slot)
    let alpha = if v & 1 << 29 != 0 { v >> 16 } else { v };
    let fields = [
        (v & 0x1f, true, false),
        (v >> 8 & 0x1f, true, false),
        (v >> 5 & 7, false, false),
        (alpha & 0x1f, true, true),
        (alpha >> 8 & 0x1f, true, true),
        (alpha >> 5 & 7, false, true),
    ];
    for (f, is_factor, alpha_slot) in fields {
        let why = match (is_factor, f) {
            (false, 0..=4) | (true, 0..=10) => continue,
            (false, _) => "a blend function above 4 (the hardware defines 0 to 4)",
            (true, 11 | 12) => {
                "a legacy both-source-alpha blend factor (11, 12), which D3D12 has no value for"
            }
            (true, 13 | 14) if phso => continue,
            (true, 13 | 14) => "a constant colour blend factor (13, 14) without VICTORY_PIECES_PHSO=1",
            (true, 19 | 20) if phso && alpha_slot => continue,
            (true, 19 | 20) if phso => "a constant alpha blend factor (19, 20) in a colour slot",
            (true, 19 | 20) => "a constant alpha blend factor (19, 20) without VICTORY_PIECES_PHSO=1",
            (true, 15..=18) if dual => continue,
            (true, 15..=18) if dual_src => {
                "a second-colour blend factor (15 to 18) in a pipeline that does not export both colours or has more than one render target"
            }
            (true, 15..=18) => "a second-colour blend factor (15 to 18) with VICTORY_PIECES_DUALSRC=0",
            (true, _) => "a blend factor above 20, which the hardware does not define",
        };
        return why;
    }
    "a blend factor or function that is not handled"
}

/// The depth-stencil view format for the state piece's depth format byte,
/// `None` for one that has no depth-stencil format. D3D12 has four of
/// those (D32_FLOAT_S8X24_UINT 20, D32_FLOAT 40, D24_UNORM_S8_UINT 45,
/// D16_UNORM 55) and a pipeline's must be one of them. The same bits are
/// also named by the typeless and shader-view formats of their families,
/// which a title may give for the texture it renders depth into, so those
/// map to the member of the family that is a depth-stencil format. The
/// console's 16-bit depth with 8-bit stencil (118, and its two view
/// formats) stays 118 here: the host's description makes it the 24-bit one,
/// as for the title's textures, and scales the depth bias with it (see
/// `GraphicsState::host_rasterizer`).
fn depth_format_of(format: u8) -> Option<DXGI_FORMAT> {
    let family = match u32::from(format) {
        0 => return Some(DXGI_FORMAT_UNKNOWN),
        118..=120 => DXGI_FORMAT(crate::resource::DEPTH16_STENCIL8 as i32),
        // R32G8X24_TYPELESS, R32_FLOAT_X8X24_TYPELESS, X32_TYPELESS_G8X24_UINT
        19..=22 => DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
        // R32_TYPELESS and R32_FLOAT (as a depth texture's view)
        39..=41 => DXGI_FORMAT_D32_FLOAT,
        // R24G8_TYPELESS, R24_UNORM_X8_TYPELESS, X24_TYPELESS_G8_UINT
        44..=47 => DXGI_FORMAT_D24_UNORM_S8_UINT,
        // R16_TYPELESS, D16_UNORM and R16_UNORM
        53 | 55 | 56 => DXGI_FORMAT_D16_UNORM,
        _ => return None,
    };
    Some(family)
}

/// The host's graphics state for a packet's registers and its state piece.
///
/// The registers are the console GPU's own, and nothing in a description
/// says what the title asked for in D3D12 terms, so each field is mapped by
/// the hardware's definition of it and a value outside what that covers
/// refuses the pipeline: a pipeline that draws with the wrong state is
/// worse than one that is missing. Seen in the calls captured: blend
/// factors 0, 1, 4, 5 and 8 with function 0, comparisons 1, 2, 3, 5, 6 and
/// 7, stencil operations 0, 1, 3 and 7, back-face culling or none, and
/// `FACE` 0 only (taken as counter-clockwise front faces, as the hardware
/// defines it; one capture, a pass over the screen drawn that way round
/// with back faces culled, agrees).
#[cfg(test)]
fn state_of(g: &Graphics) -> Result<GraphicsState, Refusal> {
    state_in(g, false, false)
}

/// `VICTORY_PIECES_DUALSRC`, on unless `0` (read once, joins `VICTORY_AB` in
/// a diagnostics build): blend factors that read the pixel program's second
/// colour (the hardware's SRC1 ones, 15 to 18, which D3D12 numbers 16 to 19)
/// map to D3D12's, for a pipeline with one render target whose pixel
/// program exports both colours (`second_colour`). D3D12's dual-source
/// blending wants exactly that: `SV_Target0` and `SV_Target1` written, one
/// bound render target, the second export not bound to anything. The
/// pixel stage declares `SV_Target1` from the same export format field
/// (`native/pieces.rs`), so what the program writes and what the blend reads
/// are decided by one value. With `0`, the factors are refused as before.
/// What is checked: factors decode and the pipeline makes. What is not: a
/// run that draws with it.
fn dual_source() -> bool {
    crate::toggled!("VICTORY_PIECES_DUALSRC")
}

/// Whether the pixel stage exports both colours dual-source blending needs:
/// `SPI_SHADER_COL_FORMAT` (packet +0x70, as `native/pieces.rs` lays the
/// packet out) has a format for its first and for its second target. The
/// packet is the caller's, parsed already.
fn second_colour(packet: &[u8], has_pixel: bool) -> bool {
    has_pixel
        && packet.get(0x70..0x74).is_some_and(|w| {
            let f = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            f & 0xf != 0 && f >> 4 & 0xf != 0
        })
}

/// [`state_of`] with what the packet's bytes say beyond `Graphics`:
/// `second_colour` (see above) and `dual_src` (the switch).
#[cfg(test)]
fn state_in(g: &Graphics, second_colour: bool, dual_src: bool) -> Result<GraphicsState, Refusal> {
    state_phso(g, second_colour, dual_src, false)
}

/// [`state_in`] with `phso`, `VICTORY_PIECES_PHSO=1` (see
/// `victory_shader::pieces::phso`), which adds to what the state covers:
/// the constant colour and constant alpha blend factors (D3D12 has one
/// blend factor of four channels, set by the draw state, so the constant
/// colour is its colour and the constant alpha is its alpha, which is only
/// right in an alpha slot; a constant alpha in a colour slot would need the
/// alpha broadcast to colour and stays refused), and alpha to coverage
/// (parsed into `registers.alpha_to_coverage`). The dual-source factors need
/// `dual_src`, which the caller takes from `VICTORY_PIECES_DUALSRC`. What is
/// checked is the mapping to the description; a run with a pipeline that
/// blends this way is not.
fn state_phso(
    g: &Graphics,
    second_colour: bool,
    dual_src: bool,
    phso: bool,
) -> Result<GraphicsState, Refusal> {
    let r: &Registers = &g.registers;
    let mut s = GraphicsState::default();

    // Render targets and the depth buffer: DXGI numbers, as in a stream.
    s.targets.NumRenderTargets = u32::from(g.targets);
    for (to, &format) in s.targets.RTFormats.iter_mut().zip(&g.target_formats) {
        let host = crate::resource::target_texel_format(format.into());
        *to = DXGI_FORMAT(host as i32);
        // (an integer target is fed by the program's own integer exports,
        // which the pixel stage's signature declares as such; the host
        // creation turns blending off on it, as D3D12 requires)
    }
    let Some(depth_format) = depth_format_of(g.depth_format) else {
        return Err(unknown(
            "a depth format that is not handled",
            "the state piece's depth format",
            g.depth_format.into(),
        ));
    };
    s.depth_format = depth_format;
    s.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(g.topology.into());

    // The input layout: per vertex, at the byte offset, semantic index and
    // slot the piece gives (the parser refuses a value in either unless
    // `VICTORY_PIECES_ELEMENT_WORDS` is on, which it is by default, so
    // with it off every element is in slot 0 with index 0 as before).
    s.names = g
        .elements
        .iter()
        .filter_map(|e| CString::new(e.name.as_str()).ok())
        .collect();
    if s.names.len() != g.elements.len() {
        return Err("an input element with a name that is not a plain semantic");
    }
    s.inputs = g
        .elements
        .iter()
        .zip(&s.names)
        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: e.semantic_index,
            Format: DXGI_FORMAT({
                crate::resource::note_console_format(e.format, crate::resource::SEEN_INPUT);
                crate::resource::pc_format(e.format)
            } as i32),
            InputSlot: e.slot,
            AlignedByteOffset: e.offset,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        })
        .collect();

    // CB_COLOR_CONTROL: DISABLE_DUAL_QUAD (bit 0), ENABLE_1FRAG_PS_INVOKE
    // (1), DEGAMMA_ENABLE (3), MODE (4-6: 1 normal, 0 no colour written)
    // and ROP3 (16-23: 0xcc copies the source). DISABLE_DUAL_QUAD turns the
    // render backend's blend optimisations off (Mesa sets it for dual
    // source blending and logic operations, which they cannot do); what is
    // drawn is the same, so it maps to nothing.
    let cc = r.cb_color_control;
    if cc & !0x00ff_0071 != 0 {
        return Err(unknown(
            if cc & 2 != 0 {
                "CB_COLOR_CONTROL ENABLE_1FRAG_PS_INVOKE (bit 1)"
            } else if cc & 8 != 0 {
                "CB_COLOR_CONTROL DEGAMMA_ENABLE (bit 3)"
            } else {
                "CB_COLOR_CONTROL bits outside its documented fields"
            },
            "CB_COLOR_CONTROL",
            cc,
        ));
    }
    if cc >> 16 != 0xcc {
        return Err(unknown(
            "CB_COLOR_CONTROL ROP3 (bits 16-23) other than copy",
            "CB_COLOR_CONTROL",
            cc,
        ));
    }
    let colour = match cc >> 4 & 7 {
        1 => true,
        0 => false,
        _ => {
            return Err(unknown(
                "CB_COLOR_CONTROL MODE (bits 4-6) other than disabled and normal",
                "CB_COLOR_CONTROL",
                cc,
            ));
        }
    };
    // CB_BLENDn_CONTROL: colour source (bits 0-4), function (5-7) and
    // destination (8-12), the same for alpha from bit 16, separate alpha
    // (29), enable (30). CB_TARGET_MASK: four write bits a target.
    // The hardware's 11 and 12 (both-source-alpha, legacy) have no D3D12
    // value and stay refused; 13 and 14 (constant colour) and 19 and 20
    // (constant alpha) are mapped only with `VICTORY_PIECES_PHSO=1`, see
    // `state_phso`. 15 to 18 are the second
    // colour's, D3D12's 16 to 19 (Mesa's blend factor table), and only with
    // `VICTORY_PIECES_DUALSRC` (on unless 0), a pixel program that exports
    // both colours and one render target.
    let dual = dual_src && second_colour && g.targets == 1;
    // `alpha_slot`: the factor is one of the alpha channel's.
    let factor = |v: u32, alpha_slot: bool| match v {
        // zero, one, source colour and its inverse, source alpha and its
        // inverse, destination alpha and its inverse, destination colour
        // and its inverse, source alpha saturated
        0..=10 => Some(D3D12_BLEND(v as i32 + 1)),
        15..=18 if dual => Some(D3D12_BLEND(v as i32 + 1)),
        // D3D12_BLEND_BLEND_FACTOR (14) and its inverse (15)
        13 | 14 if phso => Some(D3D12_BLEND(v as i32 + 1)),
        19 | 20 if phso && alpha_slot => Some(D3D12_BLEND(v as i32 - 5)),
        _ => None,
    };
    // The alpha channel has no colour to blend with: the hardware reads a
    // colour factor there as the alpha of the same operand, while D3D12
    // refuses the colour factors in the alpha slots outright. This matters
    // most when SEPARATE_ALPHA_BLEND is clear and alpha reuses colour's
    // table, but a separate alpha table may name them too.
    let for_alpha = |b: Option<D3D12_BLEND>| {
        b.map(|b| match b {
            D3D12_BLEND_SRC_COLOR => D3D12_BLEND_SRC_ALPHA,
            D3D12_BLEND_INV_SRC_COLOR => D3D12_BLEND_INV_SRC_ALPHA,
            D3D12_BLEND_DEST_COLOR => D3D12_BLEND_DEST_ALPHA,
            D3D12_BLEND_INV_DEST_COLOR => D3D12_BLEND_INV_DEST_ALPHA,
            D3D12_BLEND_SRC1_COLOR => D3D12_BLEND_SRC1_ALPHA,
            D3D12_BLEND_INV_SRC1_COLOR => D3D12_BLEND_INV_SRC1_ALPHA,
            other => other,
        })
    };
    let function = |v: u32| match v {
        0 => Some(D3D12_BLEND_OP_ADD),
        1 => Some(D3D12_BLEND_OP_SUBTRACT),
        2 => Some(D3D12_BLEND_OP_MIN),
        3 => Some(D3D12_BLEND_OP_MAX),
        4 => Some(D3D12_BLEND_OP_REV_SUBTRACT),
        _ => None,
    };
    for (n, to) in s.blend.RenderTarget.iter_mut().enumerate() {
        let v = r.cb_blend_control[n];
        let mask = if colour {
            r.cb_target_mask >> (4 * n) & 0xf
        } else {
            0
        };
        to.RenderTargetWriteMask = mask as u8;
        if v & 1 << 30 == 0 {
            continue;
        }
        // With one set of factors for both, alpha takes colour's (as alpha
        // factors, see `for_alpha`).
        let alpha = if v & 1 << 29 != 0 { v >> 16 } else { v };
        let fields = (
            factor(v & 0x1f, false),
            factor(v >> 8 & 0x1f, false),
            function(v >> 5 & 7),
            for_alpha(factor(alpha & 0x1f, true)),
            for_alpha(factor(alpha >> 8 & 0x1f, true)),
            function(alpha >> 5 & 7),
        );
        let (Some(src), Some(dst), Some(op), Some(src_alpha), Some(dst_alpha), Some(op_alpha)) =
            fields
        else {
            return Err(unknown(
                blend_refusal(v, phso, dual_src, dual),
                "CB_BLEND_CONTROL",
                v,
            ));
        };
        // (bits 13-15 and 31, the latter the raster operation's switch,
        // were set or clear without any other change)
        to.BlendEnable = true.into();
        (to.SrcBlend, to.DestBlend, to.BlendOp) = (src, dst, op);
        (to.SrcBlendAlpha, to.DestBlendAlpha, to.BlendOpAlpha) = (src_alpha, dst_alpha, op_alpha);
    }
    // One description for all targets where they agree, as the title's
    // other pipelines have it.
    let first = (
        r.cb_blend_control[0],
        s.blend.RenderTarget[0].RenderTargetWriteMask,
    );
    // (dual-source blending binds one target; the other descriptions are
    // not read then, so they must not make the blend state independent)
    let used = if dual { 1 } else { 8 };
    let same = (0..used).all(|n| {
        (
            r.cb_blend_control[n],
            s.blend.RenderTarget[n].RenderTargetWriteMask,
        ) == first
    });
    s.blend.IndependentBlendEnable = (!same).into();
    // DB_ALPHA_TO_MASK: the parser sets this only with the switch.
    s.blend.AlphaToCoverageEnable = r.alpha_to_coverage.into();

    // PA_SU_SC_MODE_CNTL: cull front (bit 0), cull back (1), FACE (2);
    // every other bit as in all calls seen (filled polygons). The offset
    // enables (bits 11 and 12) are among them; the three dwords of the offset
    // were zero in those calls, and are carried below where
    // the parser reads them unless `VICTORY_PIECES_DEPTH_BIAS=0`
    // (then a nonzero one is refused by the parser, so the zeros here are
    // exact).
    let raster = r.pa_su_sc_mode_cntl;
    if raster & !7 != 0x0020_1a40 {
        return Err(unknown(
            "a polygon mode that is not handled",
            "PA_SU_SC_MODE_CNTL",
            raster,
        ));
    }
    s.rasterizer.CullMode = match raster & 3 {
        0 => D3D12_CULL_MODE_NONE,
        1 => D3D12_CULL_MODE_FRONT,
        2 => D3D12_CULL_MODE_BACK,
        _ => {
            return Err(unknown(
                "culling of both faces",
                "PA_SU_SC_MODE_CNTL",
                raster,
            ));
        }
    };
    s.rasterizer.FrontCounterClockwise = (raster & 4 == 0).into();
    s.rasterizer.DepthBias = r.depth_bias.bias;
    s.rasterizer.DepthBiasClamp = r.depth_bias.clamp();
    s.rasterizer.SlopeScaledDepthBias = r.depth_bias.slope();
    // PA_CL_CLIP_CNTL: the D3D clip space, with or without the depth clip
    // (near and far together).
    s.rasterizer.DepthClipEnable = match r.pa_cl_clip_cntl {
        0x0008_0000 => true.into(),
        0x0c08_0000 => false.into(),
        v => {
            return Err(unknown(
                "a clip control that is not handled",
                "PA_CL_CLIP_CNTL",
                v,
            ));
        }
    };

    // DB_DEPTH_CONTROL: stencil enable (bit 0), depth enable (1), depth
    // write (2), depth function (4-6), back face stencil (7), stencil
    // function (8-10), back face stencil function (20-22). Bit 3 is the
    // depth bounds test, which needs bounds no one sets for these.
    let depth = r.db_depth_control;
    if depth & !0x0070_07f7 != 0 {
        return Err(unknown(
            "a depth control bit that is not handled",
            "DB_DEPTH_CONTROL",
            depth,
        ));
    }
    // The hardware counts comparisons from never (0) to always (7), D3D12
    // from 1.
    let compare = |v: u32| D3D12_COMPARISON_FUNC((v & 7) as i32 + 1);
    s.depth.DepthEnable = (depth & 2 != 0).into();
    s.depth.DepthWriteMask = if depth & 4 != 0 {
        D3D12_DEPTH_WRITE_MASK_ALL
    } else {
        D3D12_DEPTH_WRITE_MASK_ZERO
    };
    s.depth.DepthFunc = compare(depth >> 4);
    s.depth.StencilEnable = (depth & 1 != 0).into();
    if depth & 1 != 0 {
        // DB_STENCILREFMASK: read mask (bits 8-15), write mask (16-23),
        // the value operations add (24-31); D3D12 has one of each for both
        // faces and adds 1. The reference is the draw's.
        let masks = r.db_stencilrefmask;
        if masks != r.db_stencilrefmask_bf || masks >> 24 != 1 {
            return Err(unknown(
                "stencil masks that differ by face",
                "DB_STENCILREFMASK",
                masks,
            ));
        }
        s.depth.StencilReadMask = (masks >> 8) as u8;
        s.depth.StencilWriteMask = (masks >> 16) as u8;
        // DB_STENCIL_CONTROL: fail, pass, depth fail, four bits each, then
        // the same for back faces.
        let operation = |v: u32| match v & 0xf {
            0 => Some(D3D12_STENCIL_OP_KEEP),
            1 => Some(D3D12_STENCIL_OP_ZERO),
            3 => Some(D3D12_STENCIL_OP_REPLACE),
            5 => Some(D3D12_STENCIL_OP_INCR_SAT),
            6 => Some(D3D12_STENCIL_OP_DECR_SAT),
            7 => Some(D3D12_STENCIL_OP_INVERT),
            8 => Some(D3D12_STENCIL_OP_INCR),
            9 => Some(D3D12_STENCIL_OP_DECR),
            _ => None,
        };
        let face = |ops: u32, func: u32| {
            Some(D3D12_DEPTH_STENCILOP_DESC {
                StencilFailOp: operation(ops)?,
                StencilPassOp: operation(ops >> 4)?,
                StencilDepthFailOp: operation(ops >> 8)?,
                StencilFunc: compare(func),
            })
        };
        let ops = r.db_stencil_control;
        let front = face(ops, depth >> 8);
        // Without the back face's own state, back faces take the front's.
        let back = if depth & 0x80 != 0 {
            face(ops >> 12, depth >> 20)
        } else {
            front
        };
        let (Some(front), Some(back)) = (front, back) else {
            return Err(unknown(
                "a stencil operation that is not handled",
                "DB_STENCIL_CONTROL",
                ops,
            ));
        };
        (s.depth.FrontFace, s.depth.BackFace) = (front, back);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tally_leaves_kind_choice_out_and_logs_new_reasons() {
        let mut t = Tally {
            made: 0,
            refused: 0,
            left_to_title: 0,
            calls: 0,
            by_reason: std::collections::BTreeMap::new(),
            last_line: None,
        };
        // the first call of a run is a compute pipeline left to the title
        assert!(!t.record("compute", &Err(KIND_LEFT)));
        assert_eq!((t.refused, t.left_to_title, t.last_line.is_none()), (0, 1, true));
        assert!(t.record("graphics", &Err("reason a")));
        assert!(!t.record("graphics", &Err("reason a")));
        assert!(!t.record("graphics", &Ok(0 as HRESULT)));
        assert!(t.record("graphics", &Err("reason b")));
        assert_eq!((t.made, t.refused, t.calls), (1, 3, 5));
        let l = t.lines();
        assert_eq!(l.len(), 2);
        assert!(l[0].starts_with("2 x graphics: reason a (first at call 2)"), "{}", l[0]);
        assert!(l[1].contains("first at call 5"), "{}", l[1]);
    }

    use super::*;
    use crate::object::{S_OK, slot};
    use std::io::Write;

    fn put(to: &mut [u8], at: usize, v: u32) {
        to[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn pair(bytes: &[u8]) -> Pair {
        Pair {
            address: bytes.as_ptr() as u64,
            len: bytes.len() as u64,
        }
    }

    /// A metadata piece whose only record is the last one: `tag` and
    /// `records` say the stage's kind, `dwords` the code it counts.
    fn metadata(tag: u32, records: usize, dwords: u32) -> Vec<u8> {
        let mut m = vec![0u8; records + 32];
        put(&mut m, 0, tag);
        put(&mut m, 8, dwords);
        m[records] = 0x43;
        m
    }

    /// A compute packet: an 8x8x1 group, 6 user SGPRs.
    fn compute_packet() -> [u8; 0x1c] {
        let mut p = [0u8; 0x1c];
        p[0x0c..0x12].copy_from_slice(&[8, 0, 8, 0, 1, 0]);
        put(&mut p, 0x18, 6 << 1);
        p
    }

    /// A root signature of ours, as the title would have one.
    fn root() -> This {
        let blob = [1u8, 2, 3, 4];
        let iid = crate::object::guid(
            0xc54a6b66,
            0x72df,
            0x4ee8,
            [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
        );
        let mut out = std::ptr::null();
        assert_eq!(
            crate::root::create(
                std::ptr::null(),
                0,
                blob.as_ptr(),
                blob.len(),
                &iid,
                &mut out
            ),
            S_OK
        );
        out
    }

    #[test]
    fn a_compute_pipeline_from_pieces_is_a_pipeline() {
        let packet = compute_packet();
        let piece = [0u8; 0x14];
        // `s_endpgm`, then a dword the program never reaches.
        let code = [0x00, 0x00, 0x81, 0xbf, 0, 0, 0, 0];
        let meta = metadata(0x403, 0x18, 2);
        let mut d = ComputeDesc {
            root: root() as u64,
            packet: pair(&packet),
            pipeline: pair(&piece),
            code: pair(&code),
            metadata: pair(&meta),
        };
        let iid = super::super::PIPELINE_IIDS[0];
        let mut out = std::ptr::null();
        assert_eq!(compute((&raw const d).cast(), &iid, &mut out), Ok(S_OK));
        let p = super::super::pipeline(out);
        assert_eq!(p.shaders.len(), 1);
        assert_eq!(p.shaders[0].stage, "compute");
        // The container holds the pieces as they were read, and is found
        // as the program it is.
        let programs = p.shaders[0].programs().unwrap();
        assert_eq!(programs[0].code, code);
        assert_eq!(programs[0].stage, victory_shader::HwStage::Cs);
        // The same pieces again share the shader.
        let mut again = std::ptr::null();
        assert_eq!(compute((&raw const d).cast(), &iid, &mut again), Ok(S_OK));
        assert!(Arc::ptr_eq(
            &p.shaders[0],
            &super::super::pipeline(again).shaders[0]
        ));
        for p in [out, again] {
            assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
        }

        // What is not a description of this kind makes nothing.
        let mut none = std::ptr::null();
        let mut refused =
            |d: &ComputeDesc| compute((&raw const *d).cast(), &iid, &mut none).is_err();
        d.root = packet.as_ptr() as u64;
        assert!(refused(&d), "a first word that is no root signature");
        d.root = 8;
        assert!(refused(&d), "a first word that is no address");
        d.root = root() as u64;
        d.packet.len = 0x20;
        assert!(refused(&d), "a packet of another length");
        d.packet = pair(&packet);
        d.code.len = 6;
        assert!(refused(&d), "code that is not whole dwords");
        d.code.len = u64::MAX;
        assert!(refused(&d), "an absurd code length");
        d.code = pair(&code);
        d.code.address = 0x10;
        assert!(refused(&d), "code at no address");
        d.code = pair(&code);
        d.metadata.len = 0x39;
        assert!(refused(&d), "metadata that is not whole records");
        d.metadata = pair(&meta[..0x18]);
        assert!(refused(&d), "metadata without a record");
        let wrong = metadata(0x403, 0x18, 3);
        d.metadata = pair(&wrong);
        assert!(refused(&d), "metadata that counts another code size");
        assert!(none.is_null());
        assert!(compute(std::ptr::null(), &iid, &mut none).is_err());
        assert!(compute(0x10 as *const u8, &iid, &mut none).is_err());
    }

    /// A graphics packet without a pixel stage: registers as the calls
    /// seen had them, with nothing enabled.
    fn graphics_packet() -> Vec<u8> {
        let mut p = vec![0u8; 0x17c];
        p[0x28..0x2c].copy_from_slice(&[0x1c, 0x01, 0x44, 0x00]);
        // 2 VGPR granules and 9 user SGPRs for the vertex stage, no
        // parameter exports, one position.
        put(&mut p, 0x38, 1);
        put(&mut p, 0x3c, 9 << 1);
        put(&mut p, 0x84, 0x80);
        put(&mut p, 0x90, 4);
        put(&mut p, 0x7c, 0x00cc_0000);
        put(&mut p, 0x9c, 0x0008_0000);
        put(&mut p, 0xa0, 0x0020_1a42);
        // Depth test and write, less-or-equal; stencil off.
        put(&mut p, 0xb8, 0x36);
        put(&mut p, 0xc0, 0x0100_ff00);
        put(&mut p, 0xc4, 0x0100_ff00);
        put(&mut p, 0xcc, u32::MAX);
        for n in 0..8 {
            put(&mut p, 0xd0 + 4 * n, 1 << 31);
        }
        p
    }

    /// A state piece: no target, a 32-bit float depth buffer, triangles,
    /// one element of three floats.
    fn state_piece() -> Vec<u8> {
        let mut s = vec![0u8; 0x4c];
        (s[0x24], s[0x26]) = (40, 3);
        put(&mut s, 0x1c, u32::MAX);
        put(&mut s, 0x28, 1);
        s.extend(1u32.to_le_bytes());
        s.extend(9u32.to_le_bytes());
        s.extend(b"POSITION\0");
        for v in [0u32, 6, 0, 0, 0, 0] {
            s.extend(v.to_le_bytes());
        }
        let block = (s.len() - 0x4c) as u32;
        put(&mut s, 0x38, block);
        s.resize(s.len().next_multiple_of(4), 0);
        s
    }

    #[test]
    fn an_element_keeps_its_semantic_index_and_slot_in_the_host_layout() {
        // POSITION in slot 0 and a second POSITION, index 1, in slot 3
        let mut s = state_piece();
        s[0x38..0x3c].copy_from_slice(&0u32.to_le_bytes());
        s.truncate(0x4c);
        s.extend(2u32.to_le_bytes());
        for (index, slot) in [(0u32, 0u32), (1, 3)] {
            s.extend(9u32.to_le_bytes());
            s.extend(b"POSITION\0");
            for v in [index, 6, slot, 4 * index, 0, 0] {
                s.extend(v.to_le_bytes());
            }
        }
        let block = (s.len() - 0x4c) as u32;
        put(&mut s, 0x38, block);
        s.resize(s.len().next_multiple_of(4), 0);
        let g = Graphics::parse(&graphics_packet(), &s, false).unwrap();
        let host = state_of(&g).unwrap();
        let seen: Vec<_> = host.inputs.iter().map(|e| (e.SemanticIndex, e.InputSlot, e.AlignedByteOffset)).collect();
        assert_eq!(seen, [(0, 0, 0), (1, 3, 4)]);
    }

    #[test]
    fn a_depth_bias_reaches_the_rasterizer_description() {
        let mut g = Graphics::parse(&graphics_packet(), &state_piece(), false).unwrap();
        let none = state_of(&g).unwrap().rasterizer;
        assert_eq!(
            (none.DepthBias, none.DepthBiasClamp, none.SlopeScaledDepthBias),
            (0, 0.0, 0.0)
        );
        g.registers.depth_bias = pieces::DepthBias::new(-7, 0.5, 1.5);
        let r = state_of(&g).unwrap().rasterizer;
        assert_eq!(
            (r.DepthBias, r.DepthBiasClamp, r.SlopeScaledDepthBias),
            (-7, 0.5, 1.5)
        );
    }

    #[test]
    fn a_graphics_pipeline_from_pieces_keeps_its_state() {
        let (packet, state) = (graphics_packet(), state_piece());
        // `s_endpgm` and the ten dwords the metadata does not count.
        let mut code = vec![0u8; 44];
        code[..4].copy_from_slice(&[0x00, 0x00, 0x81, 0xbf]);
        let meta = metadata(2, 0x10, 1);
        let mut d = GraphicsDesc {
            root: root() as u64,
            packet: pair(&packet),
            state: pair(&state),
            vertex_code: pair(&code),
            vertex_metadata: pair(&meta),
            ..Default::default()
        };
        let iid = super::super::PIPELINE_IIDS[0];
        let mut out = std::ptr::null();
        assert_eq!(graphics((&raw const d).cast(), &iid, &mut out), Ok(S_OK));
        let p = super::super::pipeline(out);
        assert_eq!(
            p.shaders.iter().map(|s| s.stage).collect::<Vec<_>>(),
            ["vertex"]
        );
        assert_eq!(
            p.shaders[0].programs().unwrap()[0].stage,
            victory_shader::HwStage::Vs
        );
        let g = p.host.graphics.as_deref().unwrap();
        assert_eq!(
            (g.topology.0, g.targets.NumRenderTargets, g.depth_format.0),
            (3, 0, 40)
        );
        assert!(g.depth.DepthEnable.as_bool() && !g.depth.StencilEnable.as_bool());
        assert_eq!(
            (g.depth.DepthWriteMask, g.depth.DepthFunc),
            (D3D12_DEPTH_WRITE_MASK_ALL, D3D12_COMPARISON_FUNC_LESS_EQUAL)
        );
        assert_eq!(g.rasterizer.CullMode, D3D12_CULL_MODE_BACK);
        assert!(
            g.rasterizer.FrontCounterClockwise.as_bool() && g.rasterizer.DepthClipEnable.as_bool()
        );
        // No colour is written, and nothing blends.
        assert!(
            g.blend
                .RenderTarget
                .iter()
                .all(|t| t.RenderTargetWriteMask == 0 && !t.BlendEnable.as_bool())
        );
        assert_eq!(
            (
                g.inputs.len(),
                g.inputs[0].Format.0,
                g.inputs[0].AlignedByteOffset
            ),
            (1, 6, 0)
        );
        assert_eq!(g.names[0].to_bytes(), b"POSITION");
        assert_eq!(slot::<extern "system" fn(This) -> u32>(out, 0x10)(out), 0);

        // A third stage, a pixel stage the packet has none for, and
        // registers outside what is mapped make nothing.
        let mut none = std::ptr::null();
        let mut refused =
            |d: &GraphicsDesc| graphics((&raw const *d).cast(), &iid, &mut none).is_err();
        d.rest[0] = 1;
        assert!(refused(&d), "a word after the two stages");
        d.rest[0] = 0;
        d.pixel_code = pair(&code);
        d.pixel_metadata = pair(&meta);
        assert!(refused(&d), "a pixel stage without its registers");
        (d.pixel_code, d.pixel_metadata) = Default::default();
        d.vertex_code = Pair::default();
        assert!(refused(&d), "no vertex stage");
        d.vertex_code = pair(&code);
        for (at, value) in [
            (0xa0, 0x0020_1a48),
            (0xb8, 0x3e),
            (0x9c, 0x0408_0000),
            (0x7c, 0x00aa_0010),
        ] {
            let mut other = packet.clone();
            put(&mut other, at, value);
            d.packet = pair(&other);
            assert!(refused(&d), "register at {at:#x}");
        }
        assert!(none.is_null());
    }

    #[test]
    fn registers_become_blend_and_stencil_state() {
        let mut packet = graphics_packet();
        // Colour on, target 1 without its alpha; source alpha over, with
        // its own alpha factors (one, inverse source alpha).
        put(&mut packet, 0x7c, 0x00cc_0010);
        put(&mut packet, 0xcc, 0xffff_ff7f);
        let over = 1 << 30 | 1 << 29 | 5 << 24 | 1 << 16 | 5 << 8 | 4;
        for n in 0..8 {
            put(&mut packet, 0xd0 + 4 * n, over);
        }
        // Stencil on with its own back face: front replaces where it
        // passes, back inverts where depth fails; functions equal and
        // not-equal; masks 0xf0 and 0x0f.
        put(&mut packet, 0xb8, 1 | 0x80 | 2 << 8 | 5 << 20 | 7 << 4);
        put(&mut packet, 0xbc, 3 << 4 | 7 << 20);
        for at in [0xc0, 0xc4] {
            put(&mut packet, at, 1 << 24 | 0x0f << 16 | 0xf0 << 8);
        }
        let g = Graphics::parse(&packet, &state_piece(), false).unwrap();
        let s = state_of(&g).unwrap();
        let t = &s.blend.RenderTarget[0];
        assert!(t.BlendEnable.as_bool());
        assert_eq!(
            (t.SrcBlend, t.DestBlend, t.BlendOp),
            (
                D3D12_BLEND_SRC_ALPHA,
                D3D12_BLEND_INV_SRC_ALPHA,
                D3D12_BLEND_OP_ADD
            )
        );
        assert_eq!(
            (t.SrcBlendAlpha, t.DestBlendAlpha),
            (D3D12_BLEND_ONE, D3D12_BLEND_INV_SRC_ALPHA)
        );
        assert_eq!(
            (
                t.RenderTargetWriteMask,
                s.blend.RenderTarget[1].RenderTargetWriteMask
            ),
            (0xf, 0x7)
        );
        assert!(s.blend.IndependentBlendEnable.as_bool());
        assert!(s.depth.StencilEnable.as_bool() && !s.depth.DepthEnable.as_bool());
        assert_eq!(
            (s.depth.StencilReadMask, s.depth.StencilWriteMask),
            (0xf0, 0x0f)
        );
        assert_eq!(
            (
                s.depth.FrontFace.StencilPassOp,
                s.depth.FrontFace.StencilFunc
            ),
            (D3D12_STENCIL_OP_REPLACE, D3D12_COMPARISON_FUNC_EQUAL)
        );
        assert_eq!(
            (
                s.depth.BackFace.StencilDepthFailOp,
                s.depth.BackFace.StencilFunc
            ),
            (D3D12_STENCIL_OP_INVERT, D3D12_COMPARISON_FUNC_NOT_EQUAL)
        );
        assert_eq!(s.depth.DepthFunc, D3D12_COMPARISON_FUNC_ALWAYS);
        // A factor outside the table, and masks that differ by face.
        let mut odd = packet.clone();
        put(&mut odd, 0xd0, over | 13);
        assert!(state_of(&Graphics::parse(&odd, &state_piece(), false).unwrap()).is_err());
        let mut faces = packet.clone();
        put(&mut faces, 0xc4, 1 << 24);
        assert!(state_of(&Graphics::parse(&faces, &state_piece(), false).unwrap()).is_err());
    }

    /// The state of a packet with `blend` in every target's blend register.
    fn blended(blend: u32) -> GraphicsState {
        let mut packet = graphics_packet();
        put(&mut packet, 0x7c, 0x00cc_0010);
        for n in 0..8 {
            put(&mut packet, 0xd0 + 4 * n, blend);
        }
        state_of(&Graphics::parse(&packet, &state_piece(), false).unwrap()).unwrap()
    }

    #[test]
    fn a_refused_blend_names_its_field_and_the_switch_that_takes_it() {
        let why = |v: u32, phso: bool, dual_src: bool, dual: bool| blend_refusal(v, phso, dual_src, dual);
        // the logged dual-source value: one, then the second colour
        let logged = 0xe001_0f01;
        assert!(why(logged, false, false, false).contains("VICTORY_PIECES_DUALSRC=0"));
        assert!(why(logged, false, true, false).contains("does not export both colours"));
        assert!(!why(logged, false, true, true).contains("second-colour"));
        assert!(why(1 << 30 | 13, false, false, false).contains("VICTORY_PIECES_PHSO=1"));
        assert!(why(1 << 30 | 19 << 8, true, false, false).contains("in a colour slot"));
        assert!(why(1 << 30 | 11, true, true, true).contains("legacy"));
        assert!(why(1 << 30 | 21, true, true, true).contains("above 20"));
        assert!(why(1 << 30 | 5 << 5, true, true, true).contains("function above 4"));
        // a value the state maps has no reason to give
        assert_eq!(
            why(1 << 30 | 5 << 8 | 4, false, false, false),
            "a blend factor or function that is not handled"
        );
    }

    #[test]
    fn colour_factors_in_the_alpha_slots_become_alpha_factors() {
        // One table for both (bit 29 clear): source and inverse source
        // colour, then destination and its inverse. D3D12 refuses the
        // colour factors for alpha, the hardware reads them as alpha.
        for (src, dst, want) in [
            (2, 3, (D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_INV_SRC_ALPHA)),
            (8, 9, (D3D12_BLEND_DEST_ALPHA, D3D12_BLEND_INV_DEST_ALPHA)),
            // factors that are alpha ones already stay
            (4, 5, (D3D12_BLEND_SRC_ALPHA, D3D12_BLEND_INV_SRC_ALPHA)),
            (0, 1, (D3D12_BLEND_ZERO, D3D12_BLEND_ONE)),
        ] {
            let s = blended(1 << 30 | dst << 8 | src);
            let t = &s.blend.RenderTarget[0];
            assert_eq!((t.SrcBlendAlpha, t.DestBlendAlpha), want);
            // colour keeps the colour factors
            assert_eq!(t.SrcBlend.0, src as i32 + 1);
            assert_eq!(t.DestBlend.0, dst as i32 + 1);
        }
        // Separate alpha factors that name colour ones are read the same.
        let s = blended(1 << 30 | 1 << 29 | 9 << 24 | 8 << 16 | 1 << 8 | 1);
        let t = &s.blend.RenderTarget[0];
        assert_eq!(
            (t.SrcBlendAlpha, t.DestBlendAlpha),
            (D3D12_BLEND_DEST_ALPHA, D3D12_BLEND_INV_DEST_ALPHA)
        );
    }

    #[test]
    fn second_colour_factors_need_the_switch_and_a_second_export() {
        // one render target (format 28), as dual-source needs
        let one_target = || {
            let mut s = state_piece();
            (s[0x10], s[0x25]) = (28, 1);
            s
        };
        let mut packet = graphics_packet();
        put(&mut packet, 0x7c, 0x00cc_0011);
        // One then source-1 colour, the value a dual-source pass has.
        for n in 0..8 {
            put(&mut packet, 0xd0 + 4 * n, 0xe001_0f01);
        }
        let g = Graphics::parse(&packet, &one_target(), false).unwrap();
        assert!(state_in(&g, true, false).is_err(), "switch off");
        assert!(state_in(&g, false, true).is_err(), "no second export");
        let t = state_in(&g, true, true).unwrap().blend.RenderTarget[0];
        assert_eq!((t.SrcBlend, t.DestBlend), (D3D12_BLEND_ONE, D3D12_BLEND_SRC1_COLOR));
        assert_eq!((t.SrcBlendAlpha, t.DestBlendAlpha), (D3D12_BLEND_ONE, D3D12_BLEND_ZERO));
        // The colour factor in an alpha slot becomes its alpha twin.
        for n in 0..8 {
            put(&mut packet, 0xd0 + 4 * n, 1 << 30 | 16 << 8 | 15);
        }
        let g = Graphics::parse(&packet, &one_target(), false).unwrap();
        let t = state_in(&g, true, true).unwrap().blend.RenderTarget[0];
        assert_eq!((t.SrcBlendAlpha, t.DestBlendAlpha), (D3D12_BLEND_SRC1_ALPHA, D3D12_BLEND_INV_SRC1_ALPHA));
        // The legacy both-source-alpha factors stay refused.
        for n in 0..8 {
            put(&mut packet, 0xd0 + 4 * n, 1 << 30 | 11);
        }
        let g = Graphics::parse(&packet, &one_target(), false).unwrap();
        assert!(state_in(&g, true, true).is_err());
        // The packet's second export field.
        assert!(!second_colour(&[0; 0x74], true));
        let mut p = [0u8; 0x74];
        p[0x70] = 0x94;
        assert!(second_colour(&p, true) && !second_colour(&p, false));
    }

    /// The state of `packet` with `VICTORY_PIECES_PHSO` on, from the words
    /// to the host description; one render target (format 28), as the
    /// dual-source factors need.
    fn phso_state(packet: &[u8], second: bool) -> Result<GraphicsState, Refusal> {
        let mut state = state_piece();
        (state[0x10], state[0x25]) = (28, 1);
        let g = Graphics::parse_switched(packet, &state, false, false, true, false)?;
        state_phso(&g, second, true, true)
    }

    #[test]
    fn phso_carries_depth_bias_from_the_packet_words_to_the_rasterizer() {
        let mut packet = graphics_packet();
        // clamp 0.5, slope scale 32 (D3D12's 2), constant 100, as the
        // console's serializer wrote a description of those values.
        for (at, v) in [(0xac, 0.5f32), (0xb0, 32.0), (0xb4, 100.0)] {
            put(&mut packet, at, v.to_bits());
        }
        // Without the switch the parser refuses the words, as before.
        assert!(Graphics::parse_switched(&packet, &state_piece(), false, false, false, false).is_err());
        let r = phso_state(&packet, false).unwrap().rasterizer;
        assert_eq!((r.DepthBias, r.DepthBiasClamp, r.SlopeScaledDepthBias), (100, 0.5, 2.0));
        // Negative constant, and a clamp and slope scale as a run logged.
        for (at, v) in [(0xac, 0.003f32), (0xb0, 16.0), (0xb4, -3.0)] {
            put(&mut packet, at, v.to_bits());
        }
        let r = phso_state(&packet, false).unwrap().rasterizer;
        assert_eq!((r.DepthBias, r.DepthBiasClamp, r.SlopeScaledDepthBias), (-3, 0.003, 1.0));
    }

    #[test]
    fn phso_maps_alpha_to_coverage_and_refuses_other_dither_words() {
        let mut packet = graphics_packet();
        assert!(!phso_state(&packet, false).unwrap().blend.AlphaToCoverageEnable.as_bool());
        put(&mut packet, 0xc8, 0x1_8701);
        assert!(Graphics::parse_switched(&packet, &state_piece(), false, false, false, false).is_err());
        assert!(phso_state(&packet, false).unwrap().blend.AlphaToCoverageEnable.as_bool());
        put(&mut packet, 0xc8, 0x1_8700);
        assert!(phso_state(&packet, false).is_err());
        put(&mut packet, 0xc8, 0x1_0701);
        assert!(phso_state(&packet, false).is_err());
    }

    #[test]
    fn phso_maps_the_constant_and_second_colour_blend_factors() {
        let with = |blend: u32, second: bool| {
            let mut packet = graphics_packet();
            put(&mut packet, 0x7c, 0x00cc_0011);
            for n in 0..8 {
                put(&mut packet, 0xd0 + 4 * n, blend);
            }
            phso_state(&packet, second).map(|s| s.blend.RenderTarget[0])
        };
        // constant colour and its inverse (13, 14)
        let t = with(1 << 30 | 14 << 8 | 13, false).unwrap();
        assert_eq!((t.SrcBlend, t.DestBlend), (D3D12_BLEND_BLEND_FACTOR, D3D12_BLEND_INV_BLEND_FACTOR));
        assert_eq!(
            (t.SrcBlendAlpha, t.DestBlendAlpha),
            (D3D12_BLEND_BLEND_FACTOR, D3D12_BLEND_INV_BLEND_FACTOR)
        );
        // constant alpha (19, 20): only in separate alpha slots
        let t = with(1 << 30 | 1 << 29 | 20 << 24 | 19 << 16 | 1 << 8 | 1, false).unwrap();
        assert_eq!((t.SrcBlend, t.DestBlend), (D3D12_BLEND_ONE, D3D12_BLEND_ONE));
        assert_eq!(
            (t.SrcBlendAlpha, t.DestBlendAlpha),
            (D3D12_BLEND_BLEND_FACTOR, D3D12_BLEND_INV_BLEND_FACTOR)
        );
        assert!(with(1 << 30 | 20 << 8 | 19, false).is_err(), "constant alpha as a colour factor");
        // the legacy both-source-alpha factors stay refused
        assert!(with(1 << 30 | 11, false).is_err());
        // the logged dual-source value, with a second export
        assert!(with(0xe001_0f01, false).is_err(), "no second export");
        let t = with(0xe001_0f01, true).unwrap();
        assert_eq!((t.SrcBlend, t.DestBlend), (D3D12_BLEND_ONE, D3D12_BLEND_SRC1_COLOR));
    }

    #[test]
    fn colour_control_with_the_dual_quad_bit_is_a_plain_copy() {
        let mut packet = graphics_packet();
        put(&mut packet, 0x7c, 0x00cc_0011);
        let g = Graphics::parse(&packet, &state_piece(), false).unwrap();
        assert!(state_of(&g).is_ok());
        // A raster operation other than copy, and a mode other than normal.
        for cc in [0x0066_0010, 0x00cc_0020] {
            put(&mut packet, 0x7c, cc);
            let g = Graphics::parse(&packet, &state_piece(), false).unwrap();
            assert!(state_of(&g).is_err(), "{cc:#x}");
        }
    }

    #[test]
    fn depth_formats_are_depth_stencil_formats() {
        assert_eq!(depth_format_of(0), Some(DXGI_FORMAT_UNKNOWN));
        for (given, want) in [
            (20, DXGI_FORMAT_D32_FLOAT_S8X24_UINT),
            (19, DXGI_FORMAT_D32_FLOAT_S8X24_UINT),
            (40, DXGI_FORMAT_D32_FLOAT),
            (39, DXGI_FORMAT_D32_FLOAT),
            (41, DXGI_FORMAT_D32_FLOAT),
            (45, DXGI_FORMAT_D24_UNORM_S8_UINT),
            (44, DXGI_FORMAT_D24_UNORM_S8_UINT),
            (118, DXGI_FORMAT(118)),
            (119, DXGI_FORMAT(118)),
            (55, DXGI_FORMAT_D16_UNORM),
            (53, DXGI_FORMAT_D16_UNORM),
            (56, DXGI_FORMAT_D16_UNORM),
        ] {
            assert_eq!(depth_format_of(given), Some(want), "{given}");
        }
        // The constant depth bias in the host format's steps, for the
        // stand-in of 16-bit depth with stencil alone.
        let mut s = GraphicsState::default();
        s.rasterizer.DepthBias = -3;
        for (format, host, bias) in [(118, 45, -768), (45, 45, -3), (55, 55, -3), (40, 40, -3)] {
            s.depth_format = DXGI_FORMAT(format);
            assert_eq!((s.host_depth_format().0, s.host_rasterizer().DepthBias), (host, bias));
        }
        // Colour formats are no depth format.
        for given in [1, 2, 10, 28, 87, 255] {
            assert_eq!(depth_format_of(given), None, "{given}");
        }
    }

    #[test]
    fn extra_stage_slots_are_refused_by_slot() {
        assert_eq!(other_stages(&[0; 20]), Ok(()));
        let mut rest = [0u64; 20];
        let mut reasons = Vec::new();
        for slot in 0..5 {
            rest = [0; 20];
            rest[slot * 4 + 3] = 0x40;
            reasons.push(other_stages(&rest).unwrap_err());
        }
        // Each slot has a reason of its own.
        reasons.sort_unstable();
        reasons.dedup();
        assert_eq!(reasons.len(), 5);
        assert_ne!(rest, [0; 20]);
    }

    /// The packet and state piece of every graphics description captured
    /// by `VICTORY_PIPELINE_DUMP`, in the folder that variable names,
    /// through the parser and [`state_of`]: how many get a host state, and
    /// each distinct reason one does not. Skipped when the variable is not
    /// set: the files are a title's and stay outside the repository.
    #[test]
    fn captured_states_map() {
        use std::collections::BTreeMap;
        let Some(folder) = std::env::var_os("VICTORY_PIPELINE_DUMP").map(std::path::PathBuf::from)
        else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&folder) else {
            panic!(
                "VICTORY_PIPELINE_DUMP names no folder: {}",
                folder.display()
            );
        };
        let names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        // Pair n of call `call` (`1c8-<call>-blob<n>-<length>.bin`).
        let blob = |call: &str, n: usize| {
            let start = format!("{call}-blob{n:02}-");
            let name = names.iter().find(|name| name.starts_with(&start))?;
            std::fs::read(folder.join(name)).ok()
        };
        let (mut calls, mut mapped) = (0, 0);
        let mut why: BTreeMap<Refusal, u32> = BTreeMap::new();
        for desc in names
            .iter()
            .filter(|n| n.starts_with("1c8-") && n.ends_with("-desc.bin"))
        {
            let call = &desc[..desc.len() - "-desc.bin".len()];
            calls += 1;
            // The description's sixth word is the pixel code's address.
            let pixel = std::fs::read(folder.join(desc))
                .ok()
                .and_then(|d| d.get(0x28..0x30).map(|w| w.iter().any(|&b| b != 0)));
            let (Some(pixel), Some(packet), Some(state)) = (pixel, blob(call, 0), blob(call, 1))
            else {
                *why.entry("the dump lacks the packet or the state piece")
                    .or_default() += 1;
                continue;
            };
            match Graphics::parse(&packet, &state, pixel).and_then(|g| state_of(&g)) {
                Ok(_) => mapped += 1,
                Err(reason) => *why.entry(reason).or_default() += 1,
            }
        }
        println!("0x1c8: {calls} calls, {mapped} with a host state");
        for (reason, n) in &why {
            println!("    {n:3} x {reason}");
        }
        assert!(
            calls != 0,
            "no captured description in {}",
            folder.display()
        );
    }

    /// A stage known not to translate is refused at creation (the title
    /// then builds the pipeline from its containers, as with the switch
    /// off), and made again once it is no longer on the list.
    #[test]
    fn a_stage_that_did_not_translate_is_refused() {
        // another group size than the test above, so that no other test
        // shares this container while its key is on the list
        let mut packet = compute_packet();
        packet[0x0c..0x12].copy_from_slice(&[4, 0, 4, 0, 1, 0]);
        let piece = [0u8; 0x14];
        let code = [0x00, 0x00, 0x81, 0xbf, 0, 0, 0, 0];
        let meta = metadata(0x403, 0x18, 2);
        let d = ComputeDesc {
            root: root() as u64,
            packet: pair(&packet),
            pipeline: pair(&piece),
            code: pair(&code),
            metadata: pair(&meta),
        };
        let iid = super::super::PIPELINE_IIDS[0];
        let key = crate::shader_cache::untranslated_key(&compute_container(&d).unwrap());
        untranslated().write().unwrap().insert(key, "a reason".to_owned());
        let mut out = std::ptr::null();
        assert!(compute((&raw const d).cast(), &iid, &mut out).is_err());
        assert!(out.is_null());
        untranslated().write().unwrap().remove(&key);
        assert_eq!(compute((&raw const d).cast(), &iid, &mut out), Ok(S_OK));
        assert!(!out.is_null());
    }

    /// The list on disk is only added to, reads back whole keys, and cuts
    /// a torn end.
    #[test]
    fn the_list_of_untranslated_stages_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNTRANSLATED);
        assert!(load_untranslated(&path).is_empty());
        let (a, b) = ([1u8; 32], [2u8; 32]);
        append_untranslated(&path, &a, "0123456789abcdef", "no lowering for this program");
        append_untranslated(&path, &b, "fedcba9876543210", "an address that is no root parameter");
        append_untranslated(&path, &a, "0123456789abcdef", "no lowering for this program");
        // a write that stopped half way
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"0909090")
            .unwrap();
        let known = load_untranslated(&path);
        assert_eq!(known.len(), 2);
        assert_eq!(known[&a], "no lowering for this program");
        assert_eq!(known[&b], "an address that is no root parameter");
    }
}
