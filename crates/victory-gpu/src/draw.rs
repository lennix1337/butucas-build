//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use victory_shader::resource::{RootIndexedView, TableRead};
use victory_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

mod dedupe;

/// Shader interface metadata shared by every pipeline variant and draw.
pub(crate) struct TablePlan {
    groups: Vec<TableGroup>,
    // Direct entries can interleave slots. Preserve their declaration order
    // when recording resource reads, writes, and transitions.
    direct: Vec<(usize, usize)>,
}

struct TableGroup {
    slot: u8,
    has_cbv: bool,
    has_uav: bool,
    max_dword: u32,
    entries: Vec<UsedResource>,
    indexed: Vec<RootIndexedView>,
    // Descriptor number -> first declaration, matching the bind-time search.
    by_descriptor: Vec<(u32, usize)>,
    // The descriptors the code reads or its declarations name, a bit each; none when the code
    // computes which it reads, or when there are more than 64.
    named: Option<u64>,
    // The descriptors (of the first 64) the declarations make constant buffers, a bit each.
    cbv_bits: u64,
}

/// `VICTORY_TABLE_NAMED=1` (off by default): of a table made afresh only the slots the
/// shader's code reads ([`victory_shader::resource::table_reads`]) are made, not all up to
/// the last one it declares; another shader that reads the same table of the list has those it
/// lacks added to it (a table of its own for each set of slots made the frame 18 ms longer,
/// s3-1129-1214). A frame of the title makes 12,700 such tables of 102,000 slots, of which
/// shaders name 69,000 (s1-1129-1158). A shader that computes a slot still gets the whole range.
fn table_named() -> bool {
    crate::toggled_off!("VICTORY_TABLE_NAMED")
}

/// See the key of a table in [`State::tables`]: only the slots a table is made of count
/// (`VICTORY_TABLE_KEY_WANTED=1`, off by default).
fn key_wanted() -> bool {
    crate::toggled_off!("VICTORY_TABLE_KEY_WANTED")
}

thread_local! {
    /// Set by the list thread while it translates a recording anew because a write after a
    /// draw touched a constant buffer that draw reads in place: the tables are made afresh then
    /// ([`tables_inplace`]).
    static INPLACE_VETO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A constant buffer's slot made and brought up to date in a list at an epoch: nothing to do
    /// again for the same record while the stamp holds ([`State::constant_inplace`]).
    static INPLACE_SEEN: std::cell::RefCell<(ReadyStamp, ReadyMap<()>)> = std::cell::RefCell::new(((0, 0, 0, 0), Default::default()));
    /// Resolved GPU address for a promoted root-SRV constant `(handle, words)`
    /// (`VICTORY_ROOT_CBV=1`), valid while `ready_stamp(list)` holds.
    static ROOT_CBV_SEEN: std::cell::RefCell<(ReadyStamp, ReadyMap<u64>)> = std::cell::RefCell::new(((0, 0, 0, 0), Default::default()));
}

/// The translation that follows on this thread makes no table in place (see [`INPLACE_VETO`]).
pub(crate) fn set_inplace_veto(on: bool) {
    INPLACE_VETO.set(on);
}

/// `VICTORY_TABLES_INPLACE=1` (see [`crate::port_cbv::inplace_on`]): the tables that hold constant
/// buffers are the title's own, like those that hold none, where each constant buffer can be.
fn tables_inplace() -> bool {
    crate::port_cbv::inplace_on() && !INPLACE_VETO.get()
}

impl TablePlan {
    #[cfg(all(test, feature = "diagnostics"))]
    pub(crate) fn new(used: &[UsedResource], indexed: &[RootIndexedView], reads: &[TableRead]) -> Self {
        Self::new_with_root_cbvs(used, indexed, reads, &[])
    }

    /// Like [`Self::new`], excluding table CBVs promoted to direct root SRVs
    /// (`VICTORY_ROOT_CBV=1`) so tables with no remaining CBVs take the direct
    /// mirrored path without dynamic slot allocation or descriptor copying.
    pub(crate) fn new_with_root_cbvs(
        used: &[UsedResource],
        indexed: &[RootIndexedView],
        reads: &[TableRead],
        promoted_cbvs: &[(u8, u32)],
    ) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| {
                u.root == RootType::Table
                    && !(u.kind == ResourceType::Cbv
                        && promoted_cbvs.contains(&(u.slot, u.table_offset_dwords)))
            })
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                by_descriptor: Vec::new(),
                named: None,
                cbv_bits: 0,
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| {
            u.root == RootType::Table
                && !(u.kind == ResourceType::Cbv
                    && promoted_cbvs.contains(&(u.slot, u.table_offset_dwords)))
        }) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            if u.kind == ResourceType::Cbv && u.table_offset_dwords / 8 < 64 {
                group.cbv_bits |= 1 << (u.table_offset_dwords / 8);
            }
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push((i, group.entries.len()));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            group.entries.push(u);
        }
        for group in &mut groups {
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
            let mut of = reads.iter().filter(|r| r.table_slot == group.slot);
            if of.clone().all(|r| r.count != TableRead::ANY) {
                let last = group.max_dword / 8;
                let mut bits = 0u64;
                let mut name = |k: u32| {
                    if k <= last {
                        bits |= 1u64.checked_shl(k).unwrap_or(0);
                    }
                };
                group.by_descriptor.iter().for_each(|&(k, _)| name(k));
                of.by_ref().for_each(|r| (r.first..=last.min(r.first + (r.count - 1))).for_each(&mut name));
                group.named = (last < 64).then_some(bits);
            }
        }
        Self { groups, direct }
    }
}

impl TableGroup {
    fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default, PartialEq)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address.
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct VertexView {
    pub(crate) address: u64,
    pub(crate) size: u32,
    pub(crate) stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct IndexView {
    pub(crate) address: u64,
    pub(crate) size: u32,
    pub(crate) format: u32,
}

/// Host states of a depth target, and of a texture shaders read.
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

/// Tables made afresh, their slots, and of them the ones the shader names.
#[cfg(feature = "ab")]
pub(crate) static TABLES_MADE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Of them: with a constant buffer; only past the host heap's slots; and (what they hold but
/// constant buffers) seen this frame, in the eight before, never; the constant buffers; with
/// entries picked by a constant.
#[cfg(feature = "ab")]
pub(crate) static TABLES_OF: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// What a table holds but constant buffers, noted in [`TABLES_OF`] (any list thread; a lock of 64).
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
fn table_seen(hash: u64, constants: usize, indexed: bool) {
    use std::sync::Mutex;
    static SEEN: [Mutex<Option<std::collections::HashMap<u64, u64>>>; 64] = [const { Mutex::new(None) }; 64];
    let frame = crate::frames::presents();
    let mut seen = SEEN[(hash >> 58) as usize].lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_default();
    if seen.len() > 4096 {
        seen.retain(|_, f| *f + 16 > frame);
    }
    let kind = match seen.insert(hash, frame) {
        Some(f) if f == frame => 0,
        Some(f) if f + 8 >= frame => 1,
        _ => 2,
    };
    TABLES_OF[2 + kind].fetch_add(1, Ordering::Relaxed);
    TABLES_OF[5].fetch_add(constants as u64, Ordering::Relaxed);
    TABLES_OF[6].fetch_add(u64::from(indexed), Ordering::Relaxed);
}

thread_local! {
    /// While a draw is prepared (`State::bind`, then its targets' states):
    /// the depth target the draw only tests (0: none, or one it writes),
    /// and whether a view its shaders read is of that same texture.
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    /// While a stage's tables are walked (`State::tables`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// While `State::early_textures` runs the texture pass: the
    /// milliseconds and the bytes that run may take, in place of the
    /// pass's own per frame.
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
}

/// The milliseconds of every frame the pass that uploads textures picked
/// by index takes before a shader that picks by index has asked for it
/// (`VICTORY_EARLY_TEXTURES_MS`, 12; 0: never, as before), and the
/// milliseconds it may take just before a draw of the title's decoration
/// bake (`VICTORY_BAKE_TEXTURES_MS`, 1500; 0: nothing special).
///
/// The pass ran only from the first world frame on, where it met some
/// 24,000 slots at once and needed 60-80 frames for them. The title bakes
/// its characters' skin and decorations into textures of its own while it
/// loads, 159-1,165 frames before that (runs 156-174), with a pixel shader
/// that picks its sources by index: whatever was not on the card then was
/// baked as nothing, once, for the run. On the console a texture is there
/// when its bytes are.
fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let ms = |name: &str, default: u64| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
        };
        (ms("VICTORY_EARLY_TEXTURES_MS", 12), ms("VICTORY_BAKE_TEXTURES_MS", 1500))
    })
}

/// Whether a draw of the title's bake finds the textures it picks by index
/// as title memory has them at that moment (`VICTORY_BAKE_EXACT=0`: as the
/// pass leaves them, as before). The pass looks at a slot whose memory was
/// written or mapped a frame or two later, by when the rest of it has
/// landed, and at one uploaded whole a few frames later again, for a title
/// that fills memory unnoticed: a bake in between took the bytes from before
/// (another texture's), and what it bakes stays: coloured specks all over
/// the waitress's face for the whole diner scene (run n01), none in other
/// runs. So the pass ahead of a bake takes those slots too, and its uploads
/// wait for title memory that is being remapped (`crate::texture` `BAKING`).
fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_EXACT").is_none_or(|v| v != "0"))
}

/// Whether a texture found changed with nothing to tell of it is looked at
/// again in the next frame (`VICTORY_RECHECK_SOON=0`: after four, as
/// before).
fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RECHECK_SOON").is_none_or(|v| v != "0"))
}

/// Frames ahead the pass before a bake takes slots from that are due only
/// then ([`bake_exact`]): those of notices (1 and 2), and the first looks
/// again ([`RECHECK_FRAMES`]), these at the frame's first bake alone (a
/// look reads 48 KiB, and a frame bakes up to sixteen times).
const BAKE_AHEAD: [u64; 2] = [12, 2];

/// What [`crate::descriptor::host::HostHeap::texture_news`] said when the
/// pass before a bake last served all there was, plus one (0: it did not):
/// until something is new, the next bakes of the frame need no pass.
static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

/// The counts [`State::bring_bake_sources`] keeps, since the start: bake
/// draws; sources found; of them, already what title memory holds; slots
/// that showed another view; textures without a host copy yet; host
/// written textures published; sources whose memory is not mapped; host
/// copies that held other bytes; uploads that could not be made.
const BAKE_SOURCE_COUNTS: usize = 9;
static BAKE_SOURCES: [AtomicU64; BAKE_SOURCE_COUNTS] = [const { AtomicU64::new(0) }; BAKE_SOURCE_COUNTS];

/// The records of its decorations a bake reads ([`State::bake_sources`]),
/// from the words of a constant buffer of its: the first and the end record
/// at byte 0x78, if they make a range of at most 256 records.
fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {
    const RANGE_AT: usize = 0x78 / 4;
    const MOST_RECORDS: u32 = 256;
    match constants.get(RANGE_AT..RANGE_AT + 2) {
        Some(&[first, end]) if end > first && end - first <= MOST_RECORDS => Some((first, end)),
        _ => None,
    }
}

/// The slot numbers among `words` (each once, in the order they come: the
/// constants' first, at most 1,024): those not 0 that `names_texture` says
/// hold a texture view.
fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> Vec<u32> {
    const MOST_SOURCES: usize = 1024;
    let mut seen = std::collections::HashSet::new();
    words
        .into_iter()
        .filter(|&w| w != 0 && seen.insert(w) && names_texture(w))
        .take(MOST_SOURCES)
        .collect()
}

/// Says why a bake's source could not be brought up to date (the first
/// 64 times): the bake reads it as it stands.
fn bake_source_failed(index: u32, view: &View, why: &str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 64 {
        let text: String = format!("{view:?}").chars().take(200).collect();
        tracing::warn!(slot = index, frame = crate::frame::current(), id = "E-GPU-DRAW-DECORATION-BAKE-S-SOURCE", "a decoration bake's source was not brought up to date: {why}; {text}");
    }
}

/// Adds one bake's counts to [`BAKE_SOURCES`] and says them: every bake
/// that found a source not up to date (the first 256), and the totals at
/// bakes 1, 2, 4, 8 ...
fn note_bake_sources(frame: u64, n: [u64; BAKE_SOURCE_COUNTS]) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let all: Vec<u64> = BAKE_SOURCES
        .iter()
        .zip(n)
        .map(|(total, one)| total.fetch_add(one, Ordering::Relaxed) + one)
        .collect();
    let stale = n[3] + n[4] + n[7] + n[5];
    if stale > 0 && SAID.fetch_add(1, Ordering::Relaxed) < 256 {
        tracing::info!(
            frame,
            sources = n[1],
            current = n[2],
            showed_another_view = n[3],
            no_host_copy = n[4],
            other_bytes = n[7],
            host_written_published = n[5],
            not_mapped = n[6],
            failed = n[8],
            "a decoration bake's sources were not what title memory holds: brought up to date before the bake (VICTORY_BAKE_SOURCES=0: not)"
        );
    }
    if all[0].is_power_of_two() {
        tracing::info!(
            bakes = all[0],
            sources = all[1],
            current = all[2],
            showed_another_view = all[3],
            no_host_copy = all[4],
            other_bytes = all[7],
            host_written_published = all[5],
            not_mapped = all[6],
            failed = all[8],
            "decoration bakes' sources, since the start"
        );
    }
}

/// Free-threaded wrapper around a reusable upload-only [`HostList`] protected
/// by [`BAKE_UPLOAD`]. D3D12 command allocators, lists, and retained COM
/// resources are free-threaded when externally synchronized.
struct BakeList(HostList);
// SAFETY: accessed exclusively under `BAKE_UPLOAD`'s mutex.
unsafe impl Send for BakeList {}

/// Serializes synchronous one-shot ped/decoration bake uploads across
/// concurrent `VICTORY_THIN=1` recording threads and owns the reusable
/// upload-only host command list.
static BAKE_UPLOAD: std::sync::Mutex<Option<BakeList>> = std::sync::Mutex::new(None);

/// Pending descriptor publications for a synchronous bake upload pass: slots
/// stay on `neutral()` (or their previous compatible view) until the dedicated
/// upload list has finished executing on the host GPU.
struct BakeSync {
    publish: Vec<(u32, u64, u64)>,
    keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

/// The pixel shaders of the title's decoration bake, by the first 16 hex digits
/// of their hash as the frame listings print it (`draw.bake_pixel` of the
/// title's facts, [`victory_core::title`]; none without them). They draw into
/// a 256x256 corner of 2048x2048 targets and name no texture in a table. Made
/// once: asked at every draw of a pipeline not yet judged.
pub(crate) fn bake_pixel_shaders() -> &'static [&'static str] {
    static LIST: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("draw.bake_pixel"))
}

/// Geometry stages shared by every ped texture compositor / decoration bake
/// permutation (a fullscreen-triangle ped baker and a decoration projection
/// mesh program; `draw.bake_geometry`), catching pixel-shader permutations
/// beyond [`bake_pixel_shaders`].
fn bake_geometry_shaders() -> &'static [&'static str] {
    static LIST: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("draw.bake_geometry"))
}

/// Since the start: early runs of the texture pass, and those of them
/// made for a bake draw.
pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `VICTORY_WRITE_SKIP=0` declares
/// every such range, as before.
fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`VICTORY_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^27. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `VICTORY_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer.
///
/// `VICTORY_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// The records clamped by the pass opened last ([`batches`]).
struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`VICTORY_INDIRECT_BATCH=2`).
    wrote: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

/// A draw of the title's UI meshes ([`State::ui_mesh`]).
pub(crate) struct UiMesh {
    pub(crate) vertex: VertexView,
    pub(crate) index: IndexView,
    /// The constant buffer view: title address and size.
    pub(crate) cbv: (u64, u32),
    /// The viewport's width, in pixels.
    pub(crate) width: f32,
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The host state the bound depth view needs ([`depth_state`]).
    depth_state: u32,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The render target views and the depth view the host list has, once
    /// it has any ([`State::set_targets`]): per view the host texture (0:
    /// a null view) and what its descriptor says.
    host_targets: Option<(Vec<TargetKey>, Option<TargetKey>)>,
    /// Last `(list_ptr, list_epoch, targets[..n], n, depth, depth_state)` for
    /// which `prepare_inner` already ensured host states and depth twin use
    /// (`VICTORY_TARGETS_READY_CACHE=1`).
    targets_ready: Option<(usize, u64, [usize; 8], u8, usize, u32)>,
    /// Last `(list_ptr, list_epoch, copies_mark, pipeline_slots)` for which
    /// `prepare_inner` already resolved, refreshed and bound `self.vertex`
    /// (`VICTORY_INPUT_READY_CACHE=1`).
    vertex_ready: Option<(usize, u64, u64, u32)>,
    /// Last `(list_ptr, list_epoch, copies_mark)` for which `prepare_inner`
    /// already resolved, refreshed and bound `self.index`
    /// (`VICTORY_INPUT_READY_CACHE=1`).
    index_ready: Option<(usize, u64, u64)>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The indirect records clamped last, if later draws may still read
    /// them ([`windows`]).
    window: Option<Window>,
    /// The records clamped in a batch, if later executions may still read
    /// them ([`batches`]).
    batch: Option<Batch>,
    /// The copy whose arguments the last execution that read them where they
    /// lie waited for (`indirect::straight`), until shaders may write again.
    straight: Option<u64>,
    /// The copies (by `Shadow::id`) a barrier of the title's made visible to
    /// indirect reads in this list, and nothing of ours has written since
    /// (`VICTORY_CLAMP_GONE`, `indirect::straight`).
    named: std::collections::HashSet<u64>,
    /// The copies of `named` that a copy into them ended the note of, in this list.
    cleared: std::collections::HashSet<u64>,
    /// Title address ranges `[from, to)` a barrier of the title's made visible to indirect reads in this list
    /// where no single copy could be told (`VICTORY_CLAMP_RANGE`, `indirect::straight::range_on`).
    named_ranges: Vec<(u64, u64)>,
    /// Whether a title barrier of this list named indirect reads on all of memory (a global group); counted only.
    global_named: bool,
    /// `VICTORY_CLAMP_PROVED`: the title address ranges `[from, to)` a barrier of the title's made readable as
    /// indirect arguments in this list, and whether the state it left them in also lets a shader write them
    /// ("volatile": the note ends at the next shader that may write).
    proved: Vec<(u64, u64, bool)>,
    /// The volatile notes a shader write ended, to tell why an execution was clamped (at most 64).
    proved_ended: Vec<(u64, u64)>,
    /// The user data bound last, of the last stage that has some (for the
    /// report of a removed device, `crate::host::indirects`).
    #[cfg(feature = "diagnostics")]
    user: Vec<u32>,
    /// The tables the last bind made afresh for a program the stand-in for
    /// the indirect light follows (`crate::ambient`): root parameter, bytes
    /// into the view heap.
    ambient_tables: Vec<(u8, u32)>,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// What the host list was given for its root arguments and its vertex
    /// and index buffers, to leave out the calls that set what is set
    /// (`VICTORY_ROOT_DEDUPE=1`, [`root_dedupe`]); made at the first use.
    dedupe: Option<Box<dedupe::Dedupe>>,
    host_heaps: [usize; 2],
    host_heaps_set: bool,
    /// The tail of the bound sampler heap that holds the tables of the
    /// pipelines' samplers (`VICTORY_PIPELINE_SAMPLER_TABLE`), and how many
    /// of the blocks this list has seen written into it.
    sampler_tail: Option<crate::pipeline::host::SamplerTail>,
    sampler_seen: usize,
    /// Tables made afresh in this list: (table, slot count, contents) → first
    /// dynamic slot.
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// `VICTORY_TABLE_REST`: the descriptors of tables made afresh in this list, by what they
    /// hold but constant buffers.
    rests: std::collections::HashMap<u64, Rest, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The slots of the [`Rest`]s, one after the other (a rest names its part): no allocation for
    /// each. Kept with the list's other state, emptied with it.
    rest_slots: Vec<crate::descriptor::host::ListedSlot>,
    /// The slots a table made that a later one may take, with the epoch each was up to date at
    /// (the table being made; emptied for each, its allocation kept).
    rest_harvest: Vec<(crate::descriptor::host::ListedSlot, u64)>,
    /// The descriptor copies of the table being made (`VICTORY_TABLE_LEAN`), kept: 2 KiB the
    /// table would have to clear each time as a local.
    copies: crate::descriptor::host::CopyBatch,
    /// The dynamic slots the list holds: title heap, host heap id, first,
    /// count; given back when the list has run, is reset or released.
    dynamic: Vec<(usize, u64, u32, u32)>,
    /// Root SRVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_srv_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The resources the dynamic slots of this recording's tables show
    /// (`VICTORY_LIST_HOLDS`): each distinct one once, in place of every slot
    /// owning it. Let go with the slots (`tables_done`, or when this goes).
    holds: crate::descriptor::host::Holds,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    /// `VICTORY_NATIVE_DRAW`: the tables' entries, views and slots of this recording.
    native: native::Native,
    /// See [`State::rebinds`].
    rebinds: [u64; 2],
}

impl Drop for State {
    fn drop(&mut self) {
        for &(heap, id, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, id, first, n);
        }
        self.native.done();
        self.let_go_holds();
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its tables were made in are given back, not kept
    /// until the title resets the list. A frame of the opening cutscene
    /// asks for 12,500 tables; held until the resets they ran the 131,072
    /// slots out, and up to 4,900 draws a frame went without their tables.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    /// The holds of the list's dynamic slots let go through the retire
    /// queue, which waits for the submissions that may still read them.
    fn let_go_holds(&mut self) {
        for held in self.holds.take() {
            crate::host::retire_resource_batched(held);
        }
    }

    pub(crate) fn tables_done(&mut self) {
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(id = "E-GPU-DRAW-LIST-RAN-AGAIN-AFTER", "a list ran again after its descriptor tables were given back"));
        }
        for (heap, id, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, id, first, n);
        }
        self.native.done();
        self.let_go_holds();
        self.fresh_tables.clear();
        self.rests.clear();
        self.rest_slots.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.tables_gone = true;
    }
}

/// An experiment on the title's scissor rectangles (`VICTORY_SCISSOR_TEST=full`):
/// they are all widened to the whole target. The title's room at
/// the start of the prologue lost its walls in five runs of seven, and in
/// those runs the player's body and the world outside were cut by one
/// rectangle around the window (run 85, frame 2046): one run with this on
/// says whether the walls are drawn and cut away by such a rectangle, or
/// not drawn at all. Off by default: a rectangle the title sets is part of
/// its picture.
fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_SCISSOR_TEST").as_deref() == Ok("full"))
}

/// An experiment on mesh draws (`VICTORY_MESH_TEST`): 1 for `skip` (none
/// is issued), 2 for `scissor` (each runs its shaders but rasterises one
/// pixel), 0 otherwise. It tells a card hung by a mesh shader from one hung
/// by what the shader's triangles cover.
fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

/// `VICTORY_MESH_TEST=keep:<hex digits>[:<hex digits>]`: only the mesh
/// draws whose mesh shader's hash ends in one of the first digits (and
/// whose digit before it is one of the second, if given) are issued: a
/// search for the shaders that stop the card.
fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("VICTORY_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: AtomicU64 = AtomicU64::new(0);

// VICTORY_DROP_REASONS=1 (off by default): a release-frame census of calls
// the host did not execute, separated by the point at which they stopped.
// Without this split, disabled builder stages were counted together with
// missing pipelines, so the 109 dropped/frame reported by the frame meter
// could not establish a rendering fault. Extra relaxed counters are taken only
// on this diagnostic opt-in; the existing DROPPED total is unchanged.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
const DROP_LABELS: [&str; 7] = [
    "diagnostics intentionally skipped pipeline",
    "disabled structure builder stage",
    "dispatch missing host pipeline",
    "dispatch could not bind",
    "mesh dispatch did not run",
    "draw did not run",
    "indexed draw did not run",
];
static DROP_REASONS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[derive(Clone, Copy)]
enum DropReason {
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    DiagnosticsSkip,
    BuilderDisabled,
    PipelineMissing,
    DispatchBind,
    Mesh,
    Draw,
    Indexed,
}

fn drop_reasons_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DROP_REASONS").is_some_and(|v| v == "1"))
}

#[inline]
fn dropped_for(reason: DropReason) {
    DROPPED.fetch_add(1, Ordering::Relaxed);
    if drop_reasons_on() {
        DROP_REASONS[reason as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// Only printed in a release when the frame meter is on and the diagnostic
/// switch is requested. Per-frame values are rates over the frame meter's
/// current window, not a count of missing pixels or a PSO compilation time.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn drop_reasons_line(frames: f64) {
    if !drop_reasons_on() {
        return;
    }
    let values = DROP_REASONS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    let names: Vec<_> = DROP_LABELS
        .iter()
        .zip(values)
        .filter(|(_, count)| *count != 0)
        .map(|(name, count)| format!("{name} {:.1}/frame", count as f64 / frames.max(1.0)))
        .collect();
    tracing::info!(target: "victory_gpu::frames",
        "VICTORY_DROP_REASONS per frame: {}",
        if names.is_empty() { "none".to_owned() } else { names.join(", ") });
}

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// `VICTORY_ROOT_DEDUPE=0` turns it off (on by default; read once, but in diagnostics
/// builds a switch named in `VICTORY_AB` is read per call and can be flipped
/// while the title runs, see [`State::dedupe_on`]): a draw or dispatch
/// does not record the root argument and vertex and index buffer calls that
/// set what the host list already has. The title sets the same constant
/// buffers, tables and buffers draw after draw; each call is the driver's
/// work on the recording thread. The cache is per list and per side; it is
/// forgotten wherever the list's root signatures are (`State::forget_roots`,
/// `State::replay`). Idea from the RAZDA4A-XEN fork (measured there on an
/// AMD RX 9060 XT; no number for this card yet).
fn root_dedupe() -> bool {
    crate::toggled!("VICTORY_ROOT_DEDUPE")
}

/// Since the last stats line, with [`root_dedupe`] on: root argument calls
/// skipped and recorded, then vertex and index buffer calls skipped and
/// recorded.
static DEDUPE_CALLS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The periodic stats line of [`root_dedupe`], per frame (nothing with it
/// off).
pub(crate) fn dedupe_line(frames: f64) {
    if !root_dedupe() {
        return;
    }
    let [roots_skipped, roots_set, input_skipped, input_set] =
        [0, 1, 2, 3].map(|i| DEDUPE_CALLS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let share = |skipped: f64, set: f64| if skipped + set > 0.0 { 100.0 * skipped / (skipped + set) } else { 0.0 };
    tracing::info!(
        "VICTORY_ROOT_DEDUPE per frame: root argument calls {roots_set:.0} recorded and {roots_skipped:.0} left out ({:.0}%); \
         vertex and index buffer calls {input_set:.0} recorded and {input_skipped:.0} left out ({:.0}%)",
        share(roots_skipped, roots_set),
        share(input_skipped, input_set)
    );
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The draws dropped since [`take_dropped`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    let n = DROPPED.swap(0, Ordering::Relaxed);
    DROPPED_BEFORE.fetch_add(n, Ordering::Relaxed);
    n
}

/// The draws dropped since the start (the frame lines of a build without diagnostics).
#[cfg(not(feature = "diagnostics"))]
pub(crate) fn dropped_ever() -> u64 {
    DROPPED_BEFORE.load(Ordering::Relaxed) + DROPPED.load(Ordering::Relaxed)
}
static DROPPED_BEFORE: AtomicU64 = AtomicU64::new(0);
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `VICTORY_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`VICTORY_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot.
#[derive(Default)]
struct HeapRanges<T>(Vec<Option<(T, u64, u64)>>);

mod heap_sweep;
#[cfg(test)]
mod heap_sweep_tests;

/// Descriptor-derived references belong to the heap that produced them.
#[derive(Default)]
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: heap_sweep::Sweep<crate::shadow::Shadow>,
    // Last refresh frame and covered interval for throttled, unwatched copies.
    unwatched: std::collections::HashMap<u64, (u64, u64, u64)>,
    // Slots the warm pass (`VICTORY_HEAP_PASS_WARM`) took from the title's
    // changes and has not looked at yet; the next real pass looks at them.
    // Empty with the switch off.
    backlog: Vec<u32>,
    // With `VICTORY_HEAP_INCREMENTAL`: per slot, the record key its range
    // was found from and the mark ([`copies_mark`]) it was found at; and the
    // refreshes the last pass returned, which the next one returns again
    // while no range changed. Empty / None with the switch off.
    verdict: Vec<[AtomicU64; 2]>,
    cache: Option<Vec<crate::host::aside::Refresh>>,
    incremental: bool,
}

/// Whether the pass over the heap's buffer views looks again only at the
/// slots whose record, or whose host copy or view, changed
/// (`VICTORY_HEAP_INCREMENTAL=1`; off by default, and then the pass is as it
/// was; flips live under `VICTORY_AB`).
///
/// What it was: every pass looked at the slots the title wrote since the last
/// and a sixteenth of all the others (the title's records are the same nearly
/// always), each look reading the record, finding the view, finding the host
/// copy and its range (14 ms a frame on the thread beside the recording,
/// run causal-1129-1128), then walked all 70,000 ranges to join them into a
/// span a copy, and made the same 7,000 refreshes as the pass before.
///
/// What it is: a slot is skipped if its record is the one its range was found
/// from and still the one its host slot was made from, and none of the
/// things its range was found from changed since: the table of host copies
/// of buffers and of windows ([`crate::shadow::copies_mark`]: a copy made,
/// let go, replaced or taken in place), the views of the registry
/// ([`crate::descriptor::views_gone`]: a view freed, or its resource
/// released) and the copy itself (`Shadow::is_dead`). A skipped slot keeps its
/// range as it is. Each slot is looked at in full every 16 rounds anyway
/// ([`RELOOK`]), for what no mark tells. The refreshes of the pass are the
/// last pass's while no slot's range changed. Not with the warm pass, nor with
/// picked writes (they read what each look found).
fn heap_incremental() -> bool {
    crate::asked_for!("VICTORY_HEAP_INCREMENTAL")
}

/// Whether a slot's range is as it was.
fn same_range<T>(
    old: Option<(&std::sync::Arc<T>, u64, u64)>,
    new: &Option<(std::sync::Arc<T>, u64, u64)>,
) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some((copy, from, to)), Some(b)) => std::sync::Arc::ptr_eq(copy, &b.0) && from == b.1 && to == b.2,
        _ => false,
    }
}

/// Rounds of [`HEAP_ROUND`] passes after which a slot is looked at in full,
/// whatever its marks say.
const RELOOK: u64 = 16;

/// Since the last frame line: slots looked at in full, slots skipped by their
/// marks, skipped slots looked at in full after all (no range, or a copy
/// dead), passes, passes that returned the last pass's refreshes, and
/// nanoseconds the passes took.
pub(crate) static HEAP_INC: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// What a look at one slot found.
enum Looked {
    /// The slot's range stands as it is.
    Same,
    /// The slot's range now (and whether it is an unordered view's).
    Now(Option<((std::sync::Arc<crate::shadow::Shadow>, u64, u64), bool)>),
}

impl<T> HeapRanges<T> {
    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let slot = slot as usize;
        if range.is_none() && slot >= self.0.len() {
            return;
        }
        if slot >= self.0.len() {
            self.0.resize_with(slot + 1, || None);
        }
        self.0[slot] = range;
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    fn forget_part(&mut self, part: u32, parts: u32) {
        self.0.iter_mut().skip(part as usize).step_by(parts as usize).for_each(|r| *r = None);
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.0.iter().flatten()
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges(Vec::new());
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.0[slot as usize].is_none(), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges(Vec::new()));
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

/// Frames between the looks at a large texture's memory once the scheduled
/// ones are used, and the cap on how many (`VICTORY_RECHECK_LARGE=<frames>`,
/// off by default: the schedule above, as before). Nine frame-sized textures
/// at neighbouring slots were found rewritten 576 frames after their upload,
/// at the last scheduled look, by a title that writes them through no view
/// the guards watch, with no descriptor written; the write itself came some
/// time after the third look and was shown late all that while. A look reads
/// 48 KiB whatever the texture's size and there are few large textures, so
/// looking every so many frames costs next to nothing; small textures keep
/// the schedule (there are tens of thousands of them). Read once.
fn recheck_large() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| std::env::var("VICTORY_RECHECK_LARGE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Frames to the look number `look` (from 1) at a texture of `len` bytes,
/// or none if it is the last: [`RECHECK_FRAMES`], and for a texture of a
/// MiB or more with [`recheck_large`] on, at most that many frames apart
/// for 40 looks.
fn recheck_wait(look: usize, len: u64) -> Option<u64> {
    let every = recheck_large();
    if every == 0 || len < 1 << 20 || look > 40 {
        return RECHECK_FRAMES.get(look).copied();
    }
    Some(RECHECK_FRAMES.get(look).copied().unwrap_or(every).min(every))
}

/// Whether the look that found slot `index` changed after its upload is
/// told in the log: the first of each slot, then every 64th of it, for at
/// most 512 slots (the others are not told).
/// By the pass's total count a single texture the title rewrites every
/// frame (one slot, 105 lines in a run) used the whole budget of 200 lines
/// and hid every other slot, which is what the lines are for: telling
/// which textures change with nothing to tell of it (and, with `guarded`,
/// whether the write watch had their memory at all).
fn changed_slot_logged(index: u32) -> bool {
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<u32, u32>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() >= 512 && !seen.contains_key(&index) {
        return false;
    }
    let count = seen.entry(index).or_insert(0);
    *count += 1;
    *count == 1 || count.is_multiple_of(64)
}

thread_local! {
    /// Why the last indirect execution of this thread did not run on the
    /// host (`State::execute_indirect`), for the line that names the first of
    /// each signature.
    static INDIRECT_WHY: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Clears the reason of a drop before an indirect execution is tried.
pub(crate) fn indirect_why_clear() {
    INDIRECT_WHY.with(|c| c.set(""));
}

/// The reason the last indirect execution of this thread was dropped ("" when
/// it never reached the host's checks).
pub(crate) fn indirect_why() -> &'static str {
    INDIRECT_WHY.with(|c| c.get())
}

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`VICTORY_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`VICTORY_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`VICTORY_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, the frames the oldest due one has waited, and those
/// uploaded whole that wait for a look again.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Microseconds the pass over textures picked by index spent, since the
/// last 5-second line, on: looks again at slots uploaded whole (a
/// fingerprint of 48 KiB), asking how much of a texture's memory is mapped,
/// asking whether a host copy holds what memory holds (a digest of all of
/// it), staging uploads (`readable`); the passes in all; making host copies
/// (`resource::host_resource`: creation, residency); and making the slots'
/// views (`mirror`, the placed texture's resource). In the first runs with
/// the line (2026-11-26 16:52) the first four were a third of the passes'
/// time. The pass stops at `VICTORY_TEXTURE_STAGE_MS` (16 in
/// the launcher), and in play it ran 18-20 ms a frame for about 20
/// textures: these say what took the time.
/// In nanoseconds: in microseconds each call lost what it took below the
/// next whole one, and a slot asks five or six such short questions.
pub(crate) static HEAP_TEXTURE_NANOS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// `f`'s result, its time added to [`HEAP_TEXTURE_NANOS`]' place `slot`.
fn timed<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_NANOS[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Nanoseconds of the pass over textures picked by index outside the parts
/// of [`HEAP_TEXTURE_NANOS`], since the last 5-second line (2026-11-26 in a
/// cutscene: 846 of 1,408 ms were none of those): telling the queue what
/// came of each slot (`TextureQueue`, its lock included); reading the slots'
/// records (the view a slot holds, what its host slot was made from);
/// fingerprints made after an upload or a look that found the host copy
/// the same (for the looks again, `RECHECK_FRAMES`); handing first uploads
/// to the copy queue ahead (`texture::ahead`: the staging buffer is made
/// here); slots shown after their upload, flipped, or made at once; asking
/// whether a staged texture's memory is all there (`texture::staged`); the
/// other checks of an upload (the device, the staging map, the commit
/// reserve); and the pass's work before its loop over the slots (not in
/// [`HEAP_TEXTURE_NANOS`]' place 4: what was due made due, the slots due
/// found and ordered, the flips and remade views of earlier uploads).
pub(crate) static HEAP_TEXTURE_REST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// `f`'s result, its time added to [`HEAP_TEXTURE_REST`]' place `slot`.
fn rest<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_REST[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Slots the pass took up since the last 5-second line, and what came of
/// them: looked at again after an upload and found unchanged; memory not
/// mapped; no more of it mapped than at its upload in part; nothing to
/// bring up to date (a texture the host writes, no texture); held back for
/// want of room on the card; the host copy held those bytes; uploaded by
/// the copy queue ahead; uploaded in the pass's list; read through tables
/// (the draws upload it). Places: [`slot_outcome`].
pub(crate) static HEAP_TEXTURE_SLOTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
/// Places of [`HEAP_TEXTURE_SLOTS`].
mod slot_outcome {
    pub(super) const TAKEN: usize = 0;
    pub(super) const UNCHANGED: usize = 1;
    pub(super) const AWAY: usize = 2;
    pub(super) const NO_MORE: usize = 3;
    pub(super) const NOTHING: usize = 4;
    pub(super) const HELD: usize = 5;
    pub(super) const SAME: usize = 6;
    pub(super) const AHEAD: usize = 7;
    pub(super) const LISTED: usize = 8;
    pub(super) const TABLED: usize = 9;
}

fn outcome(which: usize) {
    HEAP_TEXTURE_SLOTS[which].fetch_add(1, Ordering::Relaxed);
}

/// Whether the pass over textures picked by index tells the queue what came
/// of its slots a batch at a time ([`Tells`]), and takes what the queue
/// knows of a slot looked at again with the slots due
/// (`HostHeap::texture_slots_due_known`; `VICTORY_QUEUE_BATCH=0`: each told
/// and asked at its turn, a take of the queue's lock each, as before).
fn queue_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_BATCH").is_none_or(|v| v != "0"))
}

/// What the pass over textures picked by index found of its slots, told to
/// the queue [`Tells::BATCH`] slots at a time and when the pass ends
/// (`HostHeap::texture_slots_told`): a take of the queue's lock for a batch,
/// where each slot took it once or twice (90,000-250,000 slots in 5 s of a
/// cutscene, coolfox-20261126-233017, while the recording threads took it for
/// every record they made). A slot's entry is told of after a few more slots'
/// work, as it would be if the pass's thread had been held up for that long;
/// the queue drops what is told of a write that is not the one it holds
/// (`TextureQueue::same`), as before. With [`queue_batch`] off, each at once.
struct Tells<'a> {
    host: &'a crate::descriptor::host::HostHeap,
    told: Vec<(u32, u64, u64, crate::descriptor::host::Told)>,
}

impl Tells<'_> {
    /// Few slots' work (some microseconds each), so that a pass that takes
    /// the slots due meanwhile on another thread finds few of these told
    /// late.
    const BATCH: usize = 16;

    fn tell(&mut self, index: u32, write: u64, what: crate::descriptor::host::Told) {
        use crate::descriptor::host::Told;
        let host = self.host;
        if !queue_batch() {
            rest(0, || match what {
                Told::Done(again) => host.texture_slot_done(index, write, again),
                Told::Recheck(due, at, print, looks, uploaded) => {
                    host.texture_slot_recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(frame, most) => host.texture_slot_later(index, write, frame, most),
                Told::Held(due) => host.texture_slot_held(index, write, due),
            });
            return;
        }
        self.told.push((index, write, crate::frame::current(), what));
        if self.told.len() >= Self::BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.told.is_empty() {
            let host = self.host;
            rest(0, || host.texture_slots_told(&mut self.told));
        }
    }
}

impl Drop for Tells<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Of [`HEAP_TEXTURE_REST`]' place 4 (slots shown after their upload,
/// flipped or made at once), since the last 5-second line: nanoseconds and
/// calls of slots made at once (`HostHeap::mirror` by the pass), of slots
/// shown after their upload (`texture_slot_show_after`), and of slots
/// flipped (`texture_slot_flip`, or made at once as they show an earlier
/// view of the same texture): [ns made, ns after, ns flipped, made, after,
/// flipped].
pub(crate) static HEAP_TEXTURE_SHOWN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// `f`'s result, its time added to [`HEAP_TEXTURE_REST`]' place 4 and to
/// [`HEAP_TEXTURE_SHOWN`]' place `which`.
fn shown<T>(which: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    let ns = started.elapsed().as_nanos() as u64;
    HEAP_TEXTURE_REST[4].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[which].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[3 + which].fetch_add(1, Ordering::Relaxed);
    out
}

/// Of the slots the pass found nothing to bring up to date for
/// ([`slot_outcome::NOTHING`]), since the last 5-second line: views of a
/// texture object the host renders to or writes (the queue held them for
/// nothing: a host texture is never uploaded); slots with no texture view
/// or no texture the host can make; slots whose host texture is the host's
/// own (a target, depth or unordered access texture placed in title
/// memory); and of all these, the ones the pass made at once.
pub(crate) static HEAP_TEXTURE_NOTHING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Of [`HEAP_TEXTURE_REST`]' place 7 (the passes' work before their loops),
/// since the last 5-second line, in nanoseconds: slots made due (room on the
/// card again, memory mapped, unmapped or written, levels waiting); views
/// made again and slots flipped after earlier uploads; the slots due taken
/// from the queue and ordered. (The rest of it: budgets, counts, the card
/// accounting line.)
pub(crate) static HEAP_TEXTURE_BEFORE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `f`'s result, its time added to [`HEAP_TEXTURE_BEFORE`]' place `slot`.
fn before<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_BEFORE[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Passes since the last 5-second line by kind (the frame's, from
/// [`State::heap_buffers`]; the early one at a frame's first draw; before a
/// bake draw), their loops' nanoseconds by kind, and the passes that stopped
/// at their time and at their bytes.
pub(crate) static HEAP_TEXTURE_PASSES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// For `VICTORY_TEXTURE_FIRST_UPLOAD`, since the last 5-second line: passes
/// that served the never-uploaded slots before the looks again, looks again
/// left for later by a pass that stopped at its time or bytes, passes whose
/// byte budget `prefetch_limit` cut (pressured or critical commit), and the most frames the oldest slot waiting for
/// its first upload had waited at a pass's start. All count only with the
/// switch on, so the off path adds nothing.
pub(crate) static HEAP_TEXTURE_FIRST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
type TargetKey = (usize, (usize, [u32; 7]));

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `VICTORY_ROOT_VIEW_MB` sets a limit again.)
/// 64 KiB of zeros in a process-lifetime buffer, bound to any promoted
/// `table_cbvs` root SRV (`VICTORY_ROOT_CBV=1`) whose slot is unset or null so
/// a root descriptor is never left unbound on D3D12.
fn zero_root_cbv_gpu() -> Option<u64> {
    static ZERO: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *ZERO.get_or_init(|| {
        let host = crate::host::host()?;
        let (buffer, data) = host.shared_buffer(65536)?;
        // SAFETY: `shared_buffer` maps 65,536 writable bytes.
        unsafe { std::ptr::write_bytes(data, 0, 65536) };
        // SAFETY: a live buffer kept for the process.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        std::mem::forget(buffer);
        Some(gpu)
    })
}

fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    let shadow = crate::shadow::find(address, 1)?;
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if srv || gpu % 256 == 0 {
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some(gpu);
    }
    list.fill_scratch(address as *const u8, len)
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// `VICTORY_MISSING_VIEW_DETAILS=1`: diagnose which *shader* requested a
/// descriptor that could not be resolved. The ordinary WARN below remains
/// visible without the switch; this bounded, opt-in second line supplies the
/// pipeline/slot identity needed to investigate black materials without
/// guessing that an arbitrary missing root-table slot belongs to skin.
fn missing_view_details_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MISSING_VIEW_DETAILS").is_some_and(|v| v == "1"))
}

const MISSING_VIEW_DETAIL_CAP: usize = 256;

/// Keep one occurrence per (pipeline, root slot, descriptor offset), rather
/// than log thousands of copies of the same missing view every frame. Never
/// evict earlier entries: later duplicates remain suppressed at the cap.
fn first_missing_view_detail(seen: &mut Vec<(usize, u8, u32)>, identity: (usize, u8, u32)) -> bool {
    if seen.len() >= MISSING_VIEW_DETAIL_CAP || seen.contains(&identity) {
        return false;
    }
    seen.push(identity);
    true
}

#[cfg(test)]
mod missing_view_detail_tests {
    use super::*;

    #[test]
    fn missing_view_details_are_unique_bounded_and_keep_pipeline_identity() {
        let mut seen = Vec::new();
        assert!(first_missing_view_detail(&mut seen, (0x1234, 0, 0)));
        assert!(!first_missing_view_detail(&mut seen, (0x1234, 0, 0)));
        assert!(first_missing_view_detail(&mut seen, (0x5678, 0, 0)));
        assert!(first_missing_view_detail(&mut seen, (0x1234, 1, 0)));
        for i in seen.len()..MISSING_VIEW_DETAIL_CAP {
            assert!(first_missing_view_detail(&mut seen, (0x7777, 2, i as u32)));
        }
        assert_eq!(seen.len(), MISSING_VIEW_DETAIL_CAP);
        assert!(!first_missing_view_detail(&mut seen, (0xbeef, 2, 0)));
        assert!(!first_missing_view_detail(&mut seen, (0x1234, 0, 0)));
        assert_eq!(seen.len(), MISSING_VIEW_DETAIL_CAP);
    }
}

pub(crate) mod native;
#[path = "draw/native_kept.rs"]
mod native_kept;
#[path = "draw/native_census.rs"]
pub(crate) mod native_census;

/// Whether this is the first dropped dispatch of `pipeline`. The set is capped
/// so a title that makes endless pipelines cannot grow it without bound; past
/// the cap every pipeline counts as seen.
fn first_unbuilt_dispatch(pipeline: usize) -> bool {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    const CAP: usize = 256;
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.contains(&pipeline) || seen.len() >= CAP {
        return false;
    }
    seen.push(pipeline);
    true
}

/// Sets root argument `slot`: whether that changed it.
fn set(roots: &mut Vec<Root>, slot: u32, root: Root) -> bool {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    let changed = roots[slot] != root;
    roots[slot] = root;
    changed
}

/// [`State::rebinds`]'s counts: of root constants, of the rest.
const CONSTANTS: usize = 0;
const OTHERS: usize = 1;

/// Whether the heap's buffer views are made during the loading screen
/// (`VICTORY_HEAP_PASS_WARM=1`, off; read once).
///
/// The first world frame made 56,000 to 58,000 buffer-view slots at once
/// (the pass's first, and what the load wrote), the worst freeze of each of
/// seven load runs at 1.5 to 2.9 s (abwide 2761, abwideA 1520, abwideB 1762,
/// probes 2865, wide1b 2613, up1 2463, up1skip 1805 ms; "heap views: a slot
/// made" 0.9 to 1.5 s of it). While frames carry few draws, the aside thread
/// runs the pass in slices of [`WARM_MS`] a frame, so the world's pass finds
/// the slots made and only the slots written since to look at. Not measured
/// in the game: read the line "heap pass warm" for slots, time and backlog.
pub(crate) fn warm_on() -> bool {
    crate::asked_for!("VICTORY_HEAP_PASS_WARM")
}

/// Milliseconds a slice of the warm pass takes at most.
const WARM_MS: u64 = 3;
/// Slots a thread makes at a time in the warm pass, and per batch.
const WARM_PIECE: usize = 32;
const WARM_BATCH: usize = 2 * WARM_PIECE;
/// A frame with fewer draws than this is a loading screen's.
const WARM_BELOW: u64 = 100;

/// Since the last line: slots made, microseconds, slices, slices cut by the
/// deadline, and the slots still waiting (last value).
static HEAP_WARM: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static WARM_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Up to [`WARM_BATCH`] slots off the end of `backlog`.
fn warm_batch(backlog: &mut Vec<u32>) -> Vec<u32> {
    let at = backlog.len().saturating_sub(WARM_BATCH);
    backlog.split_off(at)
}

/// Whether a frame with `draws` draws is one the warm pass runs at: a
/// loading screen's. From 1000 draws on it is the world, and between the
/// two the pass leaves the threads to the title.
fn warm_wants(draws: u64) -> bool {
    draws < WARM_BELOW
}

/// A frame was presented with `draws` draws since the one before: begins a
/// slice of the warm pass beside, unless one is still at it. Called from the
/// present; only queues a job.
pub(crate) fn warm_tick(draws: u64) {
    if !warm_on() || !warm_wants(draws) || WARM_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::host::aside::beside(|| {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(WARM_MS);
        let _span = crate::timeline::span("beside: the heap's views, warm");
        // (However it ends: a panic must not end the aside thread, which the
        // lists' passes run on, nor leave the flag set.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::descriptor::each_view_heap(|heap| {
                if let Some(host) = heap.host()
                    && std::time::Instant::now() < until
                {
                    heap_buffer_pass_with(heap, host, crate::frame::current(), Some(until));
                }
            });
        }));
        WARM_BUSY.store(false, Ordering::Release);
    });
}

/// The warm pass's line, with what it did since the last: only when it did
/// something.
pub(crate) fn warm_log() {
    if !warm_on() {
        return;
    }
    let [slots, micros, slices, cut] = [0, 1, 2, 3].map(|i| HEAP_WARM[i].swap(0, Ordering::Relaxed));
    if slices > 0 {
        tracing::info!(
            slots,
            ms = micros / 1000,
            slices,
            cut,
            backlog = HEAP_WARM[4].load(Ordering::Relaxed),
            "heap pass warm: buffer-view slots made during the loading screen since the last line"
        );
    }
}

#[cfg(test)]
mod warm_tests {
    use super::*;

    /// A loading screen's frames are warmed at, the world's are not.
    #[test]
    fn only_frames_with_few_draws_are_warmed_at() {
        assert!(warm_wants(0));
        assert!(warm_wants(WARM_BELOW - 1));
        assert!(!warm_wants(WARM_BELOW));
        assert!(!warm_wants(1000));
    }

    /// Batches leave nothing out and take nothing twice.
    #[test]
    fn batches_take_every_slot_once() {
        let mut backlog: Vec<u32> = (0..(3 * WARM_BATCH as u32 + 5)).collect();
        let mut seen = Vec::new();
        while !backlog.is_empty() {
            let batch = warm_batch(&mut backlog);
            assert!(!batch.is_empty() && batch.len() <= WARM_BATCH);
            seen.extend(batch);
        }
        seen.sort_unstable();
        assert!(seen.iter().copied().eq(0..(3 * WARM_BATCH as u32 + 5)));
    }
}

/// Whether the heap pass leaves out the slots it made itself from the next
/// pass's changes, and each slot written twice is made once
/// (`VICTORY_HEAP_QUIET`, off; ported from maren-halv/VIctory-Fast 7da8eb5,
/// 79a92c7).
pub(crate) fn heap_quiet() -> bool {
    crate::toggled_off!("VICTORY_HEAP_QUIET")
}

/// Whether the pass over the buffer views holds the copies it spans by
/// reference (`VICTORY_SPANS_BORROW`, off by default, live): see
/// [`heap_buffer_pass_with`]. Same refreshes either way.
fn spans_borrow() -> bool {
    crate::toggled_off!("VICTORY_SPANS_BORROW")
}

/// Maintain each copy's bounding span as the heap's observed slots change
/// (VICTORY_INDEX_HEAP_SPANS=1; off by default, read once, live with VICTORY_AB).
/// This replaces only CPU aggregation: descriptor invalidation, warm work,
/// incremental verdicts and the refreshes' bytes and timing remain as before.
/// The legacy backend still honors VICTORY_SPANS_BORROW. The indexed backend
/// already holds one reference per copy, so it needs no borrowed span table.
fn indexed_heap_spans() -> bool {
    crate::asked_for!("VICTORY_INDEX_HEAP_SPANS")
}

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    heap_buffer_pass_with(heap, host, frame, None)
}

/// [`heap_buffer_pass`]; `warm` a deadline: the warm pass of the loading
/// screen (see [`warm_tick`]). It makes the slots of the backlog (all of the
/// heap's at its first pass, then what the title wrote since) a few at a
/// time until the deadline, keeps what they show in `ranges`, and returns no
/// refreshes: the real pass derives its refreshes from all of `ranges`, so
/// none is lost, and it looks at what the warm pass left in the backlog.
/// Where the bytes are: nothing here touches title bytes or the card, only
/// host descriptors (the same ones the real pass makes).
fn heap_buffer_pass_with(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    frame: u64,
    warm: Option<std::time::Instant>,
) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then.
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let BufferSweep { passes, ranges, unwatched, backlog, verdict, cache, incremental } = &mut *kept;
    let indexed = indexed_heap_spans();
    if ranges.is_indexed() != indexed {
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        ranges.select(indexed);
        #[cfg(feature = "diagnostics")]
        tracing::info!(
            indexed,
            ms = began.elapsed().as_secs_f64() * 1000.0,
            "heap span backend changed"
        );
    }
    let changed = host.buffer_changes();
    let all = warm.is_none() && (*passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread()));
    let inc = warm.is_none() && heap_incremental() && !crate::picked::on();
    if inc != *incremental {
        // A flip: what the verdicts say of the ranges is not known.
        verdict.iter().for_each(|v| v[0].store(0, Ordering::Relaxed));
        *cache = None;
        *incremental = inc;
    }
    // Whether any slot's range changed in this pass.
    let mut dirty = all || warm.is_some() || !inc;
    let mut slots = if warm.is_some() {
        if *passes == 0 {
            // The first pass's "all", done a piece at a time: the real
            // pass then is the second, and looks at the written ones.
            *passes = 1;
            ranges.clear();
            backlog.extend(host.buffer_slots());
        }
        backlog.extend(changed);
        Vec::new()
    } else if all {
        ranges.clear();
        // (No range stands now: no verdict either.)
        verdict.iter().for_each(|v| v[0].store(0, Ordering::Relaxed));
        host.buffer_slots()
    } else if heap_spread() {
        // The written ones, and this pass's part of the others.
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        let mut slots;
        if inc {
            // The ranges stay; those of the part that hold no buffer view
            // now are the ones `forget_part` would have dropped for good.
            slots = host.buffer_slots_of(part, parts);
            for index in (part as usize..ranges.slot_len()).step_by(parts as usize) {
                if ranges.get(index as u32).is_some() && slots.binary_search(&(index as u32)).is_err() {
                    ranges.set(index as u32, None);
                    if let Some(v) = verdict.get(index) {
                        v[0].store(0, Ordering::Relaxed);
                    }
                    dirty = true;
                }
            }
        } else {
            ranges.forget_part(part, parts);
            slots = host.buffer_slots_of(part, parts);
        }
        slots.extend(changed);
        slots
    } else {
        changed
    };
    if warm.is_none() && !backlog.is_empty() {
        // What the warm pass did not get to.
        slots.extend(std::mem::take(backlog));
    }
    if heap_quiet() || inc {
        // A slot written twice since the last pass is made once.
        slots.sort_unstable();
        slots.dedup();
    }
    if warm.is_none() {
        *passes += 1;
    }
    // The mark the verdicts of this pass are made at, read before any look:
    // what changes during the pass is looked at again by the next.
    let mark = if inc { crate::shadow::copies_mark().wrapping_add(crate::descriptor::views_gone()) } else { 0 };
    if inc && let Some(&last) = slots.last() {
        // (Sorted: the last is the highest.)
        let need = last as usize + 1;
        if verdict.len() < need {
            verdict.resize_with(need, Default::default);
        }
    }
    let verdict: &[[AtomicU64; 2]] = verdict;
    let round = *passes / HEAP_ROUND;
    // Slots skipped, looked at in full, and skipped but looked at in full.
    let (mut skipped, mut looked_full, mut relooked) = (0u64, 0u64, 0u64);
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // The warm pass never records the slots it makes as changed: the next
    // slice would take them into its backlog again and make them for ever
    // (the title's own writes still record themselves).
    let quiet = heap_quiet() || warm.is_some();
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    let full = |index: u32| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let handle = heap.handle(index)?;
        // (Named for `freeze`: what a pass of seconds waits in.)
        let making = crate::timeline::span("heap views: a slot made");
        let view = crate::slowmake::mirror(|| host.mirror_heap_pass_as(index, handle, quiet))?;
        drop(making);
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find.
        let _finding = crate::timeline::span("heap views: the host copy of a view found");
        let (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        #[cfg(feature = "diagnostics")]
        {
            crate::census::heap_view(view_kind(&view), &shadow, len);
            crate::origin::bound(address as usize, len as usize, view_kind(&view) == Some(ResourceType::Uav));
        }
        Some(((shadow, address, address + len), written))
    };
    // With `VICTORY_HEAP_INCREMENTAL`: a slot whose record is the one its
    // range was found from, still the one its host slot was made from, with
    // nothing marked since ([`heap_incremental`]), stands as it is. The
    // verdict (key, mark) is cleared before a full look and set after it only
    // if the record did not change under the look and was found to be made.
    let skipping = inc && !all;
    let look = |index: u32, force: bool| -> Looked {
        let Some(v) = verdict.get(index as usize) else {
            return Looked::Now(full(index));
        };
        if skipping
            && !force
            && !(u64::from(index) + round).is_multiple_of(RELOOK)
            && !host.copied_tabled(index, frame)
            && let Some(handle) = heap.handle(index)
            && let Some(key) = crate::descriptor::host::HostHeap::record_key(handle)
            && host.made_from(index, key)
            && v[0].load(Ordering::Relaxed) == key
            && v[1].load(Ordering::Relaxed) == mark
        {
            return Looked::Same;
        }
        v[0].store(0, Ordering::Relaxed);
        let before = heap.handle(index).and_then(crate::descriptor::host::HostHeap::record_key);
        let found = full(index);
        if found.is_some()
            && let Some(key) = before
            && heap.handle(index).and_then(crate::descriptor::host::HostHeap::record_key) == Some(key)
            && host.made_from(index, key)
        {
            v[1].store(mark, Ordering::Relaxed);
            v[0].store(key, Ordering::Relaxed);
        }
        Looked::Now(found)
    };
    // Some slots at a time, on several threads (`piece` slots to a thread).
    let mut run = |slots: &[u32], piece: usize| {
        let parts: Vec<&[u32]> = slots.chunks(piece).collect();
        let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
        crate::land::each_view(false, parts.len(), &|n| {
            let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index, false))).collect();
            // (After each piece while the device lives: a cheap query.)
            if alive
                && let Some(why) = crate::descriptor::host::device_removed()
                && !GONE.swap(true, Ordering::Relaxed)
            {
                let last: Vec<String> = parts[n]
                    .iter()
                    .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                    .map(|s| s.chars().take(200).collect())
                    .collect();
                tracing::error!(why, id = "E-GPU-DRAW-HOST-DEVICE-WENT-WHILE", "the host device was found removed by the pass that makes buffer views of the heap (a poll after each piece: the removal may be older, so these views are no sign of its cause); the views of that piece: {last:#?}");
                crate::host::log_removal_context();
            }
            let _ = found[n].set(looked);
        });
        for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
            let shows = match shows {
                Looked::Same => match ranges.get(index) {
                    // (A copy let go for good, or no range after all: in full.)
                    Some((held, _, _)) if !held.is_dead() => {
                        skipped += 1;
                        continue;
                    }
                    _ => {
                        relooked += 1;
                        look(index, true)
                    }
                },
                now => now,
            };
            let Looked::Now(shows) = shows else { continue };
            looked_full += 1;
            let range = shows.map(|(range, written)| {
                if written {
                    unordered.push(range.clone());
                }
                range
            });
            if inc && !dirty && !same_range(ranges.get(index), &range) {
                dirty = true;
            }
            ranges.set(index, range);
        }
    };
    if let Some(until) = warm {
        // A few slots at a time (two pieces: two threads at most, since the
        // title's streaming takes the rest) until the deadline.
        let mut made = 0u64;
        let mut cut = false;
        while !backlog.is_empty() {
            if std::time::Instant::now() >= until {
                cut = true;
                break;
            }
            let batch = warm_batch(backlog);
            made += batch.len() as u64;
            run(&batch, WARM_PIECE);
        }
        if crate::picked::on() {
            crate::picked::shown(unordered, false);
        }
        HEAP_WARM[0].fetch_add(made, Ordering::Relaxed);
        HEAP_WARM[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        HEAP_WARM[2].fetch_add(1, Ordering::Relaxed);
        HEAP_WARM[3].fetch_add(u64::from(cut), Ordering::Relaxed);
        HEAP_WARM[4].store(backlog.len() as u64, Ordering::Relaxed);
        return Vec::new();
    }
    run(&slots, 256);
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    let looked_ms = started.elapsed().as_millis();
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("VICTORY_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    // The last pass's refreshes again while no range changed (`dirty`):
    // the spans are a function of the ranges and of nothing else (a copy's
    // `left` is its own length), unless unwatched copies are thinned by
    // frame.
    let reuse = if inc && !dirty && every <= 1 { cache.clone() } else { None };
    let (found, views, copies, bytes) = if let Some(last) = reuse {
        HEAP_INC[4].fetch_add(1, Ordering::Relaxed);
        (last, 0u32, 0usize, 0u64)
    } else {
        // Per host copy, the span its picked views cover.
        ranges.finish();
        let indexed = ranges.indexed();
        let mut views = indexed.map_or(0, |sweep| sweep.views());
        let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
        // `VICTORY_SPANS_BORROW`: the spans hold the copies by reference
        // (`ranges` keeps them alive for the pass), and a copy's count is
        // touched once, when it goes into `found`, not twice. Those counts
        // are lines the list threads write all the time (profile
        // f-prof-1129-1107: the span loop is 30 % of the aside thread).
        let mut borrowed: crate::host::ByCopy<(&std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
        let borrow = spans_borrow();
        if let Some(legacy) = ranges.legacy() {
            for (shadow, from, to) in legacy.ranges() {
                views += 1;
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                let span = if borrow {
                    let b = borrowed.entry(key).or_insert((shadow, *from, *to));
                    (&mut b.1, &mut b.2)
                } else {
                    let s = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
                    (&mut s.1, &mut s.2)
                };
                *span.0 = (*span.0).min(*from);
                *span.1 = (*span.1).max(*to);
            }
        }
        let bytes: u64 = if let Some(indexed) = indexed {
            indexed.values().map(|s| s.2 - s.1).sum()
        } else if borrow {
            borrowed.values().map(|s| s.2 - s.1).sum()
        } else {
            spans.values().map(|s| s.2 - s.1).sum()
        };
        let distinct = if let Some(indexed) = indexed {
            indexed.len()
        } else if borrow {
            borrowed.len()
        } else {
            spans.len()
        };
        let mut found = Vec::with_capacity(distinct);
        let mut next_unwatched = std::collections::HashMap::new();
        let mut emit = |shadow: &std::sync::Arc<crate::shadow::Shadow>, from: u64, to: u64| {
            if every > 1 && shadow.unwatched() {
                let id = shadow.id();
                if let Some(&(last, low, high)) = unwatched.get(&id)
                    && frame >= last && frame - last < every && low <= from && to <= high
                {
                    next_unwatched.insert(id, (last, low, high));
                    return;
                }
                next_unwatched.insert(id, (frame, from, to));
            }
            found.push((shadow.clone(), from, to.min(from + shadow.left(from))));
        };
        if let Some(indexed) = indexed {
            indexed.values().for_each(|(shadow, from, to)| emit(shadow, *from, *to));
        } else if borrow {
            borrowed.values().for_each(|&(shadow, from, to)| emit(shadow, from, to));
        } else {
            spans.values().for_each(|(shadow, from, to)| emit(shadow, *from, *to));
        }
        *unwatched = next_unwatched;
        *cache = (inc && every <= 1).then(|| found.clone());
        (found, views, distinct, bytes)
    };
    if inc {
        for (count, n) in HEAP_INC.iter().zip([looked_full, skipped, relooked, 1]) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        HEAP_INC[5].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    crate::dirty::per_frame();
    crate::shadow::pretake_per_frame();
    crate::host::send_ahead();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies,
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            looked_ms,
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

/// `VICTORY_TEXTURE_FRAME_MS=<n>` (off by default, read once): cap the total
/// non-bake wall time (`early_textures` plus all lists' `heap_textures` passes,
/// including `before(...)` queue walks) in a single frame to `<n>` ms. Without
/// it, `heap_buffers` uses `VICTORY_TEXTURE_STAGE_MS` (250 ms, tripled on
/// catchup) per list and can stall a `victory-list-*` thread for 30-40 ms while
/// `victory-submit` waits for it. Synchronous decoration bake draws (`required`)
/// ignore this cap.
fn texture_frame_cap_ns() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| parse_texture_frame_cap_ns(std::env::var("VICTORY_TEXTURE_FRAME_MS").ok().as_deref()))
}

fn parse_texture_frame_cap_ns(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(|ms| ms.saturating_mul(1_000_000))
}

struct FrameTextureBudget {
    frame: u64,
    spent_ns: u64,
    active: u32,
}

impl FrameTextureBudget {
    const fn new() -> Self {
        Self { frame: u64::MAX, spent_ns: 0, active: 0 }
    }

    fn try_enter(&mut self, frame: u64, cap_ns: u64) -> Option<u64> {
        if self.frame != frame {
            self.frame = frame;
            self.spent_ns = 0;
            self.active = 0;
        }
        if self.active > 0 || self.spent_ns >= cap_ns {
            return None;
        }
        self.active += 1;
        Some(cap_ns - self.spent_ns)
    }

    fn exit(&mut self, frame: u64, elapsed_ns: u64) {
        if self.frame == frame {
            self.active = self.active.saturating_sub(1);
            self.spent_ns = self.spent_ns.saturating_add(elapsed_ns);
        }
    }
}

static FRAME_TEXTURE_BUDGET: std::sync::Mutex<FrameTextureBudget> =
    std::sync::Mutex::new(FrameTextureBudget::new());

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        *self = State::default();
        self.pipeline = pipeline as usize;
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if self.cache_topology(topology, fixed_state_dedupe()) {
            Self::emit_topology(list, topology);
        }
    }

    fn cache_topology(&mut self, topology: u32, dedupe: bool) -> bool {
        if dedupe && self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    fn emit_topology(list: &HostList, topology: u32) {
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, id = "E-GPU-DRAW-CONSOLE-TOPOLOGY-DRAWN-TRIANGLE", "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.rebound(OTHERS, self.pipeline != pipeline as usize);
        self.pipeline = pipeline as usize;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        let was = std::mem::take(&mut self.heaps);
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
        self.rebound(OTHERS, was != self.heaps);
    }

    /// The title changed (`changed`) what the next draw or dispatch binds:
    /// root constants ([`CONSTANTS`]) or the rest ([`OTHERS`]).
    fn rebound(&mut self, what: usize, changed: bool) {
        self.rebinds[what] += u64::from(changed);
    }

    /// The host list's root signature of `which` (0 graphics, 1 compute; None:
    /// both) is not known any more: something of ours recorded one of its own
    /// into the list, or the heaps changed. The next draw sets its own
    /// ([`State::bind`]), and with it the root arguments are undefined, so
    /// the cache of what was set is dropped here too.
    fn forget_roots(&mut self, which: Option<usize>) {
        match which {
            Some(side) => self.host_roots[side] = 0,
            None => self.host_roots = [0; 2],
        }
        if let Some(d) = self.dedupe.as_mut() {
            match which {
                Some(side) => d.roots_set(side),
                None => {
                    d.roots_set(0);
                    d.roots_set(1);
                }
            }
        }
    }

    /// [`root_dedupe`] for a call about to be recorded. With the switch off
    /// the cache is dropped here: a call recorded while it is off changes what
    /// the list has without the cache seeing it, and a flip back on (a
    /// `VICTORY_AB` phase) would skip a call against a stale value. Dropping
    /// is one `is_some` per call while off (and nothing at all in a run where
    /// the switch is never on), cheaper than keeping the cache current with
    /// compares and stores on every call; the next on call starts empty,
    /// which records everything once, as after a root signature.
    fn dedupe_on(&mut self) -> bool {
        if root_dedupe() {
            return true;
        }
        if self.dedupe.is_some() {
            self.dedupe = None;
        }
        false
    }

    /// With [`root_dedupe`]: whether the host list has `value` of `kind` (a
    /// constant buffer, shader resource or unordered access view address, or
    /// a table's handle) at root parameter `param` already, so the call that
    /// sets it is left out. If not, it is remembered: the caller records it.
    /// Called after the root signature of the list is the draw's.
    fn root_hit(&mut self, compute: bool, param: u32, kind: u8, value: u64) -> bool {
        if !self.dedupe_on() {
            return false;
        }
        let d = self.dedupe.get_or_insert_with(Default::default);
        let hit = d.roots[usize::from(compute)].value_hit(param, kind, value);
        d.count(0, hit)
    }

    /// As [`State::root_hit`], for the root constants of `param`.
    fn consts_hit(&mut self, compute: bool, param: u32, values: &[u32]) -> bool {
        if !self.dedupe_on() {
            return false;
        }
        let d = self.dedupe.get_or_insert_with(Default::default);
        let hit = d.roots[usize::from(compute)].consts_hit(param, values);
        d.count(0, hit)
    }

    /// The counts of [`root_dedupe`] into the stats, once per draw.
    fn flush_dedupe(&mut self) {
        if let Some(d) = self.dedupe.as_mut() {
            let (skipped, recorded) = d.take();
            for (i, n) in [skipped[0], recorded[0], skipped[1], recorded[1]].into_iter().enumerate() {
                if n != 0 {
                    DEDUPE_CALLS[i].fetch_add(u64::from(n), Ordering::Relaxed);
                }
            }
        }
    }

    /// The times the title changed what the next draw or dispatch binds:
    /// root constants, and the rest (pipeline, heaps, tables, root views,
    /// vertex and index buffers). Setting what is set changes nothing
    /// ([`crate::indirect::merge`]).
    pub(crate) fn rebinds(&self) -> [u64; 2] {
        self.rebinds
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let changed = set(self.roots(compute), slot, Root::Table(handle));
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        let changed = set(self.roots(compute), slot, Root::View(address));
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        let mut changed = false;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            changed = set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
                changed = true;
            }
            changed |= c[offset as usize..end] != *values;
            c[offset as usize..end].copy_from_slice(values);
        }
        self.rebound(CONSTANTS, changed);
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        let mut changed = false;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                changed |= *slot != *v;
                *slot = *v;
            }
        }
        if changed {
            self.vertex_ready = None;
        }
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let mut changed = false;
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            changed |= *slot != VertexView::default();
            *slot = VertexView::default();
        }
        if changed {
            self.vertex_ready = None;
        }
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let index = view.copied().unwrap_or_default();
        if self.index != index {
            self.index_ready = None;
        }
        self.rebound(OTHERS, self.index != index);
        self.index = index;
    }

    /// Render targets and depth, set on the host list at once, unless it has
    /// the same ones already: the title sets the same targets again and
    /// again, each time a host view per target and a call of the driver
    /// (25,662 times in a frame of another fork). `VICTORY_BIND_CACHE=0`
    /// sets them every time.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.targets.clear();
        let mut views = Vec::with_capacity(handles.len());
        let mut keys = Vec::with_capacity(handles.len());
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    id = "E-GPU-DRAW-RENDER-TARGET-WITHOUT-RECORDED",
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record))
        });
        let now = (keys, dsv.as_ref().map(|(texture, record)| (texture.as_raw() as usize, record.key())));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("VICTORY_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref() == Some(&now)
        {
            return;
        }
        self.host_targets = Some(now);
        let rtvs: Vec<_> = views.iter().map(|(texture, desc)| host.rtv(*texture, desc.as_ref())).collect();
        let dsv = dsv.map(|(texture, record)| host.dsv(texture, record.depth_desc().as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if scissor_test() {
            // The experiment: every rectangle the title sets is widened to
            // the largest target there is, so nothing is cut by one. What
            // the listing shows (`op_text`) stays the title's own.
            let full = RECT {
                left: 0,
                top: 0,
                right: 16384,
                bottom: 16384,
            };
            crate::draw::scissors(list, &vec![full; rects.len()]);
            return;
        }
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if self.cache_blend(factor.copied(), fixed_state_dedupe()) {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_blend(&mut self, factor: Option<[f32; 4]>, dedupe: bool) -> bool {
        if dedupe && same_fixed_floats(self.blend, factor) {
            return false;
        }
        self.blend = factor;
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if self.cache_stencil(reference, fixed_state_dedupe()) {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_stencil(&mut self, reference: u32, dedupe: bool) -> bool {
        if dedupe && self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if self.cache_depth_bounds([min, max], fixed_state_dedupe()) {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    fn cache_depth_bounds(&mut self, bounds: [f32; 2], dedupe: bool) -> bool {
        if dedupe && same_fixed_floats(self.depth_bounds, Some(bounds)) {
            return false;
        }
        self.depth_bounds = Some(bounds);
        true
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the tables made in
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list is reset.
    /// shortcut: the render target views are made again from the handles'
    /// descriptors as they are now, not as they were when the title set
    /// the targets (a descriptor rewritten in between names another view).
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.forget_roots(None);
        // Their constant buffers lie in the scratch memory of the host list
        // before (their slots go with the list's state, as the others').
        if cbv_snapshots() {
            CBV_SNAPSHOTS[1].fetch_add(self.fresh_tables.len() as u64, Ordering::Relaxed);
            self.fresh_tables.clear();
        }
        // A new host list, or one that something of ours recorded into (DLSS
        // in place of the upscaling, `crate::list::external`): it has no
        // vertex or index buffers we know of either.
        if let Some(d) = self.dedupe.as_mut() {
            d.input.clear();
        }
        self.vertex_ready = None;
        self.index_ready = None;
        self.proved.clear();
        self.proved_ended.clear();
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        self.sampler_tail = None;
        self.sampler_seen = 0;
        if self.topology_set {
            Self::emit_topology(list, self.topology);
        }
        self.host_targets = None;
        if self.targets_set {
            let handles = std::mem::take(&mut self.target_handles);
            self.set_targets(list, &handles, self.depth_handle);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            // (A table no plan made: the entries that are null.)
            (Some(Root::Table(handle)), RootType::Table)
                if native::on() && self.heap_of(*handle).is_none_or(|h| !h.samplers()) =>
            {
                0
            }
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        id = "E-GPU-DRAW-DESCRIPTOR-TABLE-OUTSIDE-BOUND",
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    id = "E-GPU-DRAW-SHADER-READS-ROOT-ARGUMENT",
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`victory_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use victory_shader::emit::{
            USER_MARK_ELEMENT, USER_MARK_ORIGIN, USER_MARK_SLOT, USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
        };
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_MARK_ORIGIN || kind == USER_MARK_ORIGIN + 1 {
            // (Resolved once for the draw, [`Self::resolve_marks`]; a draw that is not a covered one
            // has no words, and its program's marks go to the null view.)
            return crate::marks::bound_words(slot, dword)[(kind - USER_MARK_ORIGIN) as usize];
        }
        if kind == USER_MARK_ELEMENT {
            // (Resolved with the words, [`Self::resolve_marks`].)
            return crate::marks::bound_element(slot, dword);
        }
        if kind == USER_MARK_SLOT {
            return self.mark_slot();
        }
        // All of every group, unless the dispatch says otherwise.
        if kind == victory_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, `root_srv_table`).
            // shortcut: found again here, not taken from the list's slot.
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1).map_or(0, |s| {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    ((s.gpu(address) - base) & 15) as u32
                }),
                _ => 0,
            };
        }
        if kind.wrapping_sub(victory_shader::emit::sites::USER_RTAS) < u32::from(victory_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader does
            // not read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, id = "E-GPU-DRAW-SHADER-READS-HOST-VALUE", "a shader reads a host value this build does not know");
            return 0;
        }
        let mut address = self.view_address(compute, slot, dword);
        if address == 0 {
            // A ray-tracing structure view: the passes that walk structures take its address
            // dwords as numbers.
            address = self.structure_view_address(compute, slot, dword).unwrap_or(0);
        }
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            let view = match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                _ => None,
            };
            // (A null descriptor, a view of no resource, is the title's own
            // way to bind nothing: 0 is what it reads as.)
            let null = matches!(view, Some(crate::descriptor::View::Shader(0, Some(_)) | crate::descriptor::View::Unordered(0, _, Some(_))));
            if !null && SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(slot, dword, ?view, id = "E-GPU-DRAW-SHADER-TAKES-ADDRESS-BUFFER", "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// Whether the marks' view is in the bound view heap, for a marked program's draw.
    fn marks_ready(&self) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        };
        crate::marks::address() != 0 && heap.is_some_and(|h| crate::marks::slot(h).is_some())
    }

    /// The view heap slot a marked program writes its marks through: the marks' view in a marked
    /// draw, else a null view (its marks are dropped).
    fn mark_slot(&self) -> u32 {
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }) else {
            return u32::MAX;
        };
        match crate::marks::covered().then(|| crate::marks::slot(heap)).flatten() {
            Some(slot) => slot,
            None => crate::marks::null_slot(heap),
        }
    }

    /// Resolves, for the draw of stage program `t`, every view a marked program stores through
    /// (the places [`Self::view_address`] and `root_uav` find them at), each with the two words
    /// `crate::marks::words` gives it. `None` if one is not found, or has no place in the marks'
    /// space: the draw is then no covered one (its program's marks go nowhere, and what it
    /// declares is compared whole), which is the only way a store is never left unmarked.
    ///
    /// A binding through which nothing is declared (the title's view there is null, or names no copy:
    /// `descriptor::host::buffer_copy` and `shadow::find`, which `readable_now` asks too) is bound
    /// with the words that send a program's marks past the marks' buffer: a store through it reaches
    /// no compared copy, so no piece is left unmarked by it. A copy that has no place in the marks'
    /// space (not compared, or no room) is bound the same way: what is declared of it is compared
    /// whole or not at all (`marks_plan::declared`). Err: the binding, and why it is not resolved.
    fn resolve_marks(&self, compute: bool, t: &crate::pipeline::Translated) -> Result<Vec<crate::marks::Bound>, (u8, u32, &'static str)> {
        use victory_shader::emit::{USER_MARK_ELEMENT, USER_MARK_ORIGIN};
        let mut out: Vec<crate::marks::Bound> = Vec::new();
        for u in &t.host.user_data {
            if u.root != RootType::Other(USER_MARK_ORIGIN) {
                continue;
            }
            if out.iter().any(|b| (b.slot, b.dword) == (u.slot, u.dword)) {
                continue;
            }
            let typed = t.host.user_data.iter().any(|e| e.root == RootType::Other(USER_MARK_ELEMENT) && (e.slot, e.dword) == (u.slot, u.dword));
            let Some((shadow, at, address, len, _)) = self.mark_view(compute, u.slot, u.dword) else {
                match self.mark_nothing(compute, u.slot, u.dword) {
                    None => return Err((u.slot, u.dword, "the view is found but its place in the copy is not")),
                    Some(_) => {
                        out.push(crate::marks::Bound {
                            slot: u.slot,
                            dword: u.dword,
                            shadow: 0,
                            address: 0,
                            len: 0,
                            words: crate::marks::AWAY,
                            element: u32::from(typed),
                        });
                        continue;
                    }
                }
            };
            let words = crate::marks::words(&shadow, at);
            if words == crate::marks::AWAY {
                if crate::marks::base_of(&shadow).is_some() {
                    return Err((u.slot, u.dword, "the view's place in the copy is outside the marks' space"));
                }
                // (No base: not compared, or no room; its ranges are whole or not read, see above.)
                out.push(crate::marks::Bound {
                    slot: u.slot,
                    dword: u.dword,
                    shadow: std::sync::Arc::as_ptr(&shadow) as usize,
                    address,
                    len,
                    words,
                    element: u32::from(typed),
                });
                continue;
            }
            // A typed store of the program is at element * the format's size of the view: asked
            // for only by a program that has one (`VICTORY_STORE_MARKS_TYPED=1`); a view with no
            // element size leaves the draw unmarked.
            let element = if typed {
                match self.mark_element(compute, u.slot, u.dword) {
                    0 => return Err((u.slot, u.dword, "the typed view has no element size")),
                    n => n,
                }
            } else {
                0
            };
            if crate::marks::check() {
                // The host view of a table entry begins at the title address (`view_own`, `raw_window`:
                // its first element is `shadow.offset(address)` bytes into the buffer, and a raw twin
                // only where that is on 16 bytes): `at` counts from there. A start off dwords would
                // shift every offset the program adds to it.
                // SAFETY: a live buffer.
                let base = unsafe { shadow.buffer.GetGPUVirtualAddress() };
                let begins = shadow.gpu(address) - base;
                if begins % 4 != 0 {
                    once!(slot = u.slot, dword = u.dword, begins, id = "E-GPU-STORE-MARKS-VIEW-START", "a marked program's view does not begin on a dword of its copy's buffer");
                }
            }
            out.push(crate::marks::Bound {
                slot: u.slot,
                dword: u.dword,
                shadow: std::sync::Arc::as_ptr(&shadow) as usize,
                address,
                len,
                words,
                element,
            });
        }
        Ok(out)
    }

    /// Why a binding of a marked program names no copy, when it names none: `Some` if the table
    /// entry holds no buffer view or one `buffer_copy` finds no copy for, or the root view finds
    /// none (what a draw declares through it is nothing then); `None` if it does name one.
    fn mark_nothing(&self, compute: bool, slot: u8, dword: u32) -> Option<&'static str> {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => match crate::descriptor::view(table + u64::from(dword) * 4) {
                None => Some("no view in the table entry"),
                Some(view) => crate::descriptor::host::buffer_copy(&view).is_none().then_some("the view names no copy"),
            },
            Some(&Root::View(address)) => crate::shadow::find(address, 1).is_none().then_some("the root view names no copy"),
            _ => None,
        }
    }

    /// The bytes of one element of the typed view at dword `dword` of the table in root slot
    /// `slot`, 0 if there is none (a root view is never typed).
    fn mark_element(&self, compute: bool, slot: u8, dword: u32) -> u32 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .map_or(0, |view| crate::descriptor::host::view_element_bytes(&view)),
            _ => 0,
        }
    }

    /// The copy, the byte of its title memory the host's raw view starts at (an offset in the copy,
    /// not in its buffer: a copy may begin inside its buffer), the title address and bytes of the
    /// view and how the program reaches it ("table" or "root"), for [`Self::resolve_marks`].
    #[allow(clippy::type_complexity)]
    fn mark_view(&self, compute: bool, slot: u8, dword: u32) -> Option<(std::sync::Arc<crate::shadow::Shadow>, i64, u64, u64, &'static str)> {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::buffer_copy(&view))
                .and_then(|(shadow, address, len)| {
                    let at = address.checked_sub(shadow.span().0)? as i64;
                    Some((shadow, at, address, len, "table"))
                }),
            // (Raw views of a root view begin on 16 bytes of the copy's buffer: `root_uav`; the
            // shader's offsets count from there.)
            Some(&Root::View(address)) => crate::shadow::find(address, 1).and_then(|shadow| {
                // SAFETY: a live buffer.
                let base = unsafe { shadow.buffer.GetGPUVirtualAddress() };
                let early = (shadow.gpu(address) - base) & 15;
                let at = address.checked_sub(shadow.span().0)? as i64 - early as i64;
                let len = shadow.left(address);
                Some((shadow, at, address, len, "root"))
            }),
            _ => None,
        }
    }

    /// With the marks' check: says once how each marked binding of the stage's program was
    /// resolved, for the misses to be matched with them.
    fn mark_trace(&self, compute: bool, t: &crate::pipeline::Translated, program: &str) {
        for u in &t.host.user_data {
            if u.root != RootType::Other(victory_shader::emit::USER_MARK_ORIGIN) {
                continue;
            }
            let found = self.mark_view(compute, u.slot, u.dword);
            let (copy, at, address, how) = found.as_ref().map_or((0, 0, 0, "none"), |(s, at, a, _, how)| (s.id(), *at, *a, *how));
            let root = match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(Root::Table(_)) => "table",
                Some(Root::View(_)) => "view",
                Some(Root::Constants(_)) => "constants",
                Some(Root::None) | None => "unset",
            };
            if crate::marks::trace_once(program, u.slot, u.dword, copy) {
                tracing::info!(
                    program,
                    slot = u.slot,
                    dword = u.dword,
                    root,
                    how,
                    copy,
                    at,
                    address = format_args!("{address:#x}"),
                    compute,
                    id = "E-GPU-STORE-MARKS-BINDING",
                    "a marked program's binding of a view"
                );
            }
        }
    }

    /// The title address the view at dword `dword` of the table in root
    /// slot `slot` starts at, 0 without one.
    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages made ready of the root views the list has set and of
    /// the views whose addresses it takes (`t`: the ray-tracing structures
    /// it walks).
    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
    ) -> Option<crate::memory::Ready> {
        // What this declares (arena copies, written by programs that store by address, none of
        // them marked) is not a marked draw's, whatever draw it is made in.
        let _outside = crate::marks::Outside::new();
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let (mut addresses, mut constants) = (Vec::new(), Vec::new());
        // (What it may write: its root views of unordered access.)
        let written: Vec<u64> = t
            .used
            .iter()
            .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
            .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(&Root::View(address)) => Some(address),
                _ => None,
            })
            .collect();
        for root in self.roots_ref(compute) {
            match root {
                // (Of a program that only walks structures, the structures'
                // views below: its root views are constants and tables.)
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        for u in &t.host.user_data {
            if u.root == RootType::Other(victory_shader::emit::USER_VIEW_ADDRESS) {
                addresses.push(self.view_address(compute, u.slot, u.dword));
            }
        }
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        let ready = self.prepare_inner(list, indexed, mesh);
        self.flush_dedupe();
        ready
    }

    fn prepare_inner(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, id = "E-GPU-DRAW-DRAW-MESH-DISPATCH-ANOTHER", "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!(id = "E-GPU-DRAW-RECTANGLE-PIPELINE-DRAWN-ANOTHER", "a rectangle pipeline drawn with another topology");
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = &list.list;
        let input_cache = input_ready_cache() && self.dedupe_on();
        let list_ptr = std::ptr::from_ref(list) as usize;
        let copies_mark = if input_cache { crate::shadow::copies_mark() } else { 0 };
        let vertex_key = (list_ptr, list.epoch(), copies_mark, p.slots);
        if !input_cache || self.vertex_ready != Some(vertex_key) {
            // Vertex buffers the input layout reads.
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if p.slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                    continue;
                };
                shadow.refresh(list, v.address, u64::from(v.size));
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                    StrideInBytes: v.stride,
                };
            }
            // the views as the host list has them once recorded: the same ones
            // again are left out (`VICTORY_ROOT_DEDUPE=1`)
            let same = count > 0 && self.dedupe_on() && {
                let keys: [dedupe::VertexKey; 32] =
                    std::array::from_fn(|i| (views[i].BufferLocation, views[i].SizeInBytes, views[i].StrideInBytes));
                let d = self.dedupe.get_or_insert_with(Default::default);
                let hit = d.input.vertex_hit(&keys[..count]);
                d.count(1, hit)
            };
            // SAFETY: an open list; the views name live host buffers.
            unsafe {
                if count > 0 && !same {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                }
            }
            if input_cache {
                self.vertex_ready = Some((list_ptr, list.epoch(), copies_mark, p.slots));
            }
        }
        if indexed {
            let index_key = (list_ptr, list.epoch(), copies_mark);
            if !input_cache || self.index_ready != Some(index_key) {
                let v = self.index;
                let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                    return false;
                };
                shadow.refresh(list, v.address, u64::from(v.size));
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                    Format: DXGI_FORMAT(v.format as i32),
                };
                let same = self.dedupe_on() && {
                    let d = self.dedupe.get_or_insert_with(Default::default);
                    let hit = d.input.index_hit((view.BufferLocation, view.SizeInBytes, view.Format.0));
                    d.count(1, hit)
                };
                if !same {
                    // SAFETY: an open list; the view names a live host buffer.
                    unsafe { l.IASetIndexBuffer(Some(&view)) };
                }
                if input_cache {
                    self.index_ready = Some((list_ptr, list.epoch(), copies_mark));
                }
            }
        }
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth != 0 {
            if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            }
        } else {
            0
        };
        let cache_key = (targets_ready_cache() && self.targets.len() <= 8).then(|| {
            let mut rts = [0usize; 8];
            for (dst, &src) in rts.iter_mut().zip(&self.targets) {
                *dst = src;
            }
            (
                std::ptr::from_ref(list) as usize,
                list.epoch(),
                rts,
                self.targets.len() as u8,
                self.depth,
                depth_state,
            )
        });
        if cache_key.is_none() || self.targets_ready != cache_key {
            for &t in &self.targets {
                crate::list::ensure_state(list, t as This, RENDER_TARGET);
            }
            if self.depth != 0 {
                // A depth texture shaders also write: what they wrote, first.
                // With `VICTORY_COPY_SKIP` a view read-only in every plane is
                // not a write: the twin is then not behind afterwards, and its
                // next use copies nothing.
                list.twin_use(self.depth as This, false, crate::copyskip::depth_use_writes(self.depth_state == DEPTH_READ));
                // A view that writes neither plane keeps the texture readable:
                // the depth read state, together with the shader read states
                // if this draw's shaders read the same texture (the write state
                // put it out of the state those views need, and a move to it
                // and back for every such draw).
                crate::list::ensure_state(list, self.depth as This, depth_state);
            }
            self.targets_ready = cache_key.map(|(ptr, _, rts, n, depth, ds)| (ptr, list.epoch(), rts, n, depth, ds));
        }
        true
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let bound = self.bind_inner(list, p, compute);
        self.flush_dedupe();
        bound
    }

    fn bind_inner(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let l = &list.list;
        // the pass the next views belong to, for the diagnostics that name the title's render targets (VICTORY_RR_TARGETS)
        crate::streamline::targets::pass(list, p, compute, self.depth, &self.targets);
        // Textures picked by index, before anything asks for them.
        self.early_textures(list, p, compute);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!(id = "E-GPU-DRAW-DISPATCH-WITHOUT-VIEW-HEAP", "a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them, with both a view heap and a sampler heap bound.
        if !self.host_heaps_set || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            // Where the title's slots end in the sampler heap bound, for the
            // tables of the pipelines' samplers.
            let mut tail_from = 0;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                        tail_from = host_heap.count();
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                    }
                }
            }
            if view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if sampler_heap.is_none() && crate::pipeline::host::sampler_table() {
                // Our own long heap, so that the tables have a place.
                sampler_heap = crate::pipeline::host::table_heap().cloned();
            }
            if sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            self.sampler_tail = sampler_heap
                .as_ref()
                .filter(|_| crate::pipeline::host::sampler_table())
                .and_then(|h| crate::pipeline::host::SamplerTail::new(h, tail_from));
            self.sampler_seen = 0;
            let mut heaps: Vec<Option<ID3D12DescriptorHeap>> = Vec::with_capacity(2);
            if let Some(h) = view_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if let Some(h) = sampler_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if !heaps.is_empty() {
                // SAFETY: an open list and shader-visible heaps.
                unsafe { l.SetDescriptorHeaps(&heaps) };
            }
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            // (Descriptor tables are not defined after other heaps are set.)
            self.forget_roots(None);
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`).
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
            // A root signature set leaves the arguments of its side
            // undefined: nothing of what was set before is there.
            if let Some(d) = self.dedupe.as_mut() {
                d.roots_set(usize::from(compute));
            }
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, &p.pso, &p.root);
        }
        for stage in &p.stages {
            let t = stage.translated();
            // Host ray tracing (all false with it off).
            #[cfg(feature = "diagnostics")]
            if compute && crate::bvh::on() && t.host.root_srvs.iter().any(|&s| {
                s == victory_shader::emit::SLOT_MEMORY || victory_shader::emit::sites::is_rtas_slot(s)
            }) {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            if stage.walks_unbuilt {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            STORES.set(t.stores);
            // With the store marks: what this draw declares is declared by a marked program,
            // and the program has its marks' words (`host_word`).
            let bound = (t.marked && crate::marks::loaded() && self.marks_ready()).then(|| self.resolve_marks(compute, t));
            if let Some(Err((slot, dword, why))) = &bound {
                crate::marks::STATS[4].fetch_add(1, Ordering::Relaxed);
                // (Said once for a binding: the next run need not guess which one it is.)
                if crate::marks::census() && crate::marks::trace_once(&stage.shader.hash.to_string(), *slot, *dword, why.len() as u64) {
                    tracing::info!(program = %stage.shader.hash, slot, dword, why, id = "E-GPU-STORE-MARKS-UNRESOLVED", "a marked program's binding is not resolved: the draw is not a covered one");
                }
            }
            // (With the census: why this draw is not a covered one, if it is not.)
            let why = match &bound {
                Some(Ok(_)) => "",
                Some(Err((_, _, why))) => *why,
                None if !t.marked => if t.why.is_empty() { "unmarked program (no class kept: swapped by VICTORY_NATIVE_PASSES, or not translated here)" } else { t.why },
                None => "the marks' view is not in the draw's heap",
            };
            let bound = bound.and_then(Result::ok);
            if let Some(views) = bound.as_ref().filter(|_| crate::marks::check()) {
                list.note_marked_views(views);
            }
            let _marked = crate::marks::Covered::new(
                bound.is_some(),
                &if crate::marks::check() || crate::marks::census() { stage.shader.hash.to_string() } else { String::new() },
                bound.unwrap_or_default(),
                why,
            );
            if crate::marks::covered() && crate::marks::check() {
                self.mark_trace(compute, t, &stage.shader.hash.to_string());
            }
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            #[cfg(feature = "diagnostics")]
            crate::census::set_stage(stage.shader.stage);
            let made = if native::on() && null_tables(compute, &t.tables) {
                let mut none = Few::default();
                for group in &t.tables.groups {
                    none.push((group.slot, 0));
                }
                none
            } else if native::on() {
                self.native.note = stage.shader.role().is_some();
                self.tables_native(list, &t.tables, compute)
            } else {
                self.tables(list, &t.tables, compute)
            };
            #[cfg(feature = "diagnostics")]
            crate::census::set_stage("");
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(id = "E-GPU-DRAW-DRAW-WHOSE-DESCRIPTOR-TABLE", "a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if !self.sampler_table(list, stage, compute) {
                return false;
            }
            if stage.shader.role().is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                let Some(ready) = self.memory_ready(list, t, compute, use_) else {
                    once!(id = "E-GPU-DRAW-SHADER-READS-TITLE-MEMORY", "a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                if !self.consts_hit(compute, param, values) {
                    // SAFETY: an open list; `values` covers the parameter.
                    unsafe {
                        if compute {
                            l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                        } else {
                            l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                        }
                    }
                }
            }
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; victory_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == victory_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory
                            && !self.root_hit(compute, param, dedupe::SRV, m.directory)
                        {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, m.directory);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, m.directory);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_ARENA {
                        // Ours: uniform root SRV of the unified reserved arena
                        // (`copy == 1`), or the directory when not active.
                        if let Some(m) = &memory {
                            let gpu = if m.arena != 0 { m.arena } else { m.directory };
                            if !self.root_hit(compute, param, dedupe::SRV, gpu) {
                                // SAFETY: an open list; the arena/directory lives
                                // for the process lifetime.
                                unsafe {
                                    if compute {
                                        l.SetComputeRootShaderResourceView(param, gpu);
                                    } else {
                                        l.SetGraphicsRootShaderResourceView(param, gpu);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if srv && victory_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's query
                        // traces (`crate::rt`).
                        let k = u32::from(slot - victory_shader::emit::sites::SLOT_RTAS);
                        let title = t
                            .host
                            .user_data
                            .iter()
                            .find(|u| u.root == RootType::Other(victory_shader::emit::sites::USER_RTAS + k))
                            .and_then(|u| self.structure_view_address(compute, u.slot, u.dword));
                        // (without host ray tracing the dispatch is dropped: a query of no
                        // structure is undefined)
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        if !self.root_hit(compute, param, dedupe::SRV, gpu) {
                            // SAFETY: an open list; the structure lives while the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) if !self.root_hit(compute, param, dedupe::SRV, gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            Some(_) => {}
                            None => once!(id = "E-GPU-DRAW-SHADER-PICKS-BUFFERS-VIEW", "a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_TABLE_STRIDES {
                        // Ours: the shader inspects typed view kinds for its
                        // descriptor tables only (already mirrored by `tables`),
                        // so bind the strides buffer without sweeping the heap.
                        match self.heap_strides(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) if !self.root_hit(compute, param, dedupe::SRV, gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                }
                            },
                            Some(_) => {}
                            None => once!(id = "E-GPU-DRAW-SHADER-INSPECTS-TABLE-VIEW", "a shader inspects table view kinds without a view heap set"),
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, id = "E-GPU-DRAW-SHADER-READS-ROOT-VIEW", "a shader reads a root view the title did not set");
                        // A table left unset is undefined: a null view.
                        if tabled && !self.root_srv_table(list, None, param, compute, false) {
                            return false;
                        }
                        continue;
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(victory_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = root_view(list, address, srv) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            victory_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    if self.root_hit(compute, param, if srv { dedupe::SRV } else { dedupe::CBV }, gpu) {
                        continue;
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                }
            }
            for &(slot, offset_dwords, param) in &stage.table_cbvs {
                let gpu = self
                    .roots_ref(compute)
                    .get(usize::from(slot))
                    .and_then(|r| match r {
                        &Root::Table(table) => Some(table),
                        _ => None,
                    })
                    .and_then(|table| {
                        let handle = table + u64::from(offset_dwords) * 4;
                        // SAFETY: a descriptor slot in title memory.
                        let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
                        let stamp = ready_stamp(list);
                        let key = {
                            let mut h = RecordHash(handle);
                            h.add(words);
                            h.0
                        };
                        if let Some(gpu) = ROOT_CBV_SEEN.with(|m| {
                            let m = m.borrow();
                            (m.0 == stamp).then(|| m.1.get(&key).copied()).flatten()
                        }) {
                            crate::list::thin::looked_at(handle, words);
                            return Some(gpu);
                        }
                        // Mark the title slot as table-owned so `victory-heap-sync` does not
                        // waste CPU mirroring promoted CBV slots into the shader-visible heap.
                        if let Some(heap) = self.heap_of(handle)
                            && let (Some(host), Some(index)) = (heap.host(), heap.index(handle))
                        {
                            host.slot_tabled(index);
                        }
                        let gpu = match crate::descriptor::view(handle) {
                            Some(View::Constant(address, size)) if size > 0 => {
                                let len = u64::from(size).next_multiple_of(16);
                                let shadow = crate::shadow::find(address, len);
                                let direct = (!INPLACE_VETO.get())
                                    .then_some(shadow.as_ref())
                                    .flatten()
                                    .filter(|s| s.left(address) >= len.max(65536))
                                    .and_then(|shadow| {
                                        if !list.note_inplace(address as usize, size as usize) {
                                            return None;
                                        }
                                        list.keep(&shadow.buffer);
                                        if !shadow.in_place() {
                                            crate::declare::constants_read(address as usize);
                                            shadow.refresh(list, address, len);
                                        }
                                        Some(shadow.gpu(address))
                                    });
                                direct
                                    .or_else(|| {
                                        // Snapshot any existing host copy on the GPU (`card_fill`)
                                        // instead of stalling `victory-submit` waiting for a CPU
                                        // readback of shader-written memory (`FillTo::None`).
                                        let shadow = shadow.as_ref()?;
                                        if !shadow.in_place() {
                                            crate::declare::constants_read(address as usize);
                                            shadow.refresh(list, address, len);
                                        }
                                        list.card_fill_any(shadow, address, len).map(|(_, gpu)| gpu)
                                    })
                                    .or_else(|| list.fill_scratch(address as *const u8, len))
                            }
                            _ => None,
                        }?;
                        let stamp = ready_stamp(list);
                        ROOT_CBV_SEEN.with(|m| {
                            let mut m = m.borrow_mut();
                            if m.0 != stamp {
                                m.0 = stamp;
                                m.1.clear();
                            }
                            if m.1.len() < READY_MOST {
                                m.1.insert(key, gpu);
                            }
                        });
                        Some(gpu)
                    })
                    .or_else(zero_root_cbv_gpu);
                let Some(gpu) = gpu else {
                    continue;
                };
                if self.root_hit(compute, param, dedupe::SRV, gpu) {
                    continue;
                }
                // SAFETY: an open list; the address is in live card/scratch/zero memory held by `list`.
                unsafe {
                    if compute {
                        l.SetComputeRootShaderResourceView(param, gpu);
                    } else {
                        l.SetGraphicsRootShaderResourceView(param, gpu);
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                // Ours: the positions' pool, the instance array of the top level bound to
                // structure view k, and the sites' counters (`crate::rt`).
                if crate::rt::is_positions_slot(slot) || slot == victory_shader::emit::sites::SLOT_RT_COUNTS {
                    let gpu = if slot == victory_shader::emit::sites::SLOT_RT_COUNTS {
                        crate::rt::counters()
                    } else if let Some(k) = crate::rt::instances_view(slot) {
                        arrays[k]
                    } else {
                        crate::rt::pool()
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, id = "E-GPU-DRAW-RAY-TRACING-SLOT", "a shader reads a ray tracing buffer the host side does not have: the draw is dropped");
                        return false;
                    };
                    if !self.root_hit(compute, param, dedupe::UAV, gpu) {
                        // SAFETY: an open list; the pool and counters live as long as the
                        // process, the array while the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, gpu);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, gpu);
                            }
                        }
                    }
                    continue;
                }
                if slot == victory_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty. (A program with the
                    // slot and no title memory is one the watch of `VICTORY_LEGACY_MUL_WATCH`
                    // gave it: bound to the watch's stand-in, never left unset.)
                    let faults = memory.as_ref().map(|m| m.faults).or_else(crate::memory::watch_only_buffer);
                    if let Some(faults) = faults
                        && !self.root_hit(compute, param, dedupe::UAV, faults)
                    {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, faults);
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, faults);
                            }
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, id = "E-GPU-DRAW-SHADER-WRITES-THROUGH-ROOT", "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
        }
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        true
    }

    /// Binds the table of a stage's immediate samplers
    /// (`VICTORY_PIPELINE_SAMPLER_TABLE`): the blocks not yet written into
    /// the bound sampler heap are written, once per heap, and the table
    /// parameter points at the stage's block in its tail. True if the stage
    /// has none. False, counted, if the heap has no room for the block (a
    /// sampler heap made without the tail): the draw is dropped, never
    /// drawn through other samplers.
    fn sampler_table(&mut self, list: &HostList, stage: &crate::pipeline::host::Stage, compute: bool) -> bool {
        let Some((param, offset, n)) = stage.samplers else { return true };
        let handle = self.sampler_tail.as_ref().and_then(|tail| {
            if self.sampler_seen < crate::pipeline::host::sampler_blocks() {
                self.sampler_seen = tail.fill();
            }
            tail.handle(offset, n)
        });
        let Some(handle) = handle else {
            crate::pipeline::host::sampler_refused();
            once!(id = "E-GPU-DRAW-DRAW-WHOSE-SAMPLER-TABLE", "a draw whose sampler table has no room in the sampler heap bound is dropped");
            return false;
        };
        if self.root_hit(compute, param, dedupe::TABLE, handle) {
            return true;
        }
        // SAFETY: an open list; the block is in the tail of the bound sampler
        // heap, written above.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: handle });
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: handle });
            }
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `VICTORY_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`VICTORY_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("VICTORY_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!(id = "E-GPU-DRAW-ROOT-UAV-BUFFER-WHOSE", "a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a).min(limit);
            s.refresh(list, a, len);
            if writes {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(a, len, self.pipeline);
                s.gpu_writes(list, a, len);
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!(id = "E-GPU-DRAW-ROOT-UAV-NOTHING-BIND", "a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            if self.root_hit(compute, param, dedupe::UAV, gpu) {
                return true;
            }
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!(id = "E-GPU-DRAW-ROOT-UAV-WITHOUT-BOUND", "a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic_waiting(1) else {
                    return false;
                };
                self.dynamic.push((key.0, host.id(), index, 1));
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`victory_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        if self.root_hit(compute, param, dedupe::TABLE, handle.ptr) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, given back with the list's
    /// others. False if no slot could be had or no view heap is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!(id = "E-GPU-DRAW-ROOT-SRV-WITHOUT-BOUND", "a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        // A view that begins early is another view than one that does not
        // (title addresses stay below bit 63).
        let key = (
            std::ptr::from_ref(heap) as usize,
            address.unwrap_or(0) | u64::from(biased) << 63,
        );
        // `VICTORY_ROOT_SRV_FAST` (off, live): a slot this list made already
        // is found without cloning and dropping the copy's `Arc` (two
        // atomics on a count all the threads share): the copy is brought up
        // to date through the reference the map holds.
        if crate::toggled_off!("VICTORY_ROOT_SRV_FAST")
            && let Some((index, shadow)) = self.root_srv_slots.get(&key)
        {
            if let (Some(a), Some(s)) = (address, shadow) {
                s.refresh(list, a, s.left(a));
            }
            let handle = host.gpu_handle(*index);
            if self.root_hit(compute, param, dedupe::TABLE, handle.ptr) {
                return true;
            }
            // SAFETY: an open list; the slot is in the bound view heap.
            unsafe {
                if compute {
                    list.list.SetComputeRootDescriptorTable(param, handle);
                } else {
                    list.list.SetGraphicsRootDescriptorTable(param, handle);
                }
            }
            return true;
        }
        let (index, shadow) = match self.root_srv_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| crate::shadow::find(a, 1).map(|s| (a, s)));
                let Some(index) = host.dynamic_waiting(1) else {
                    return false;
                };
                self.dynamic.push((key.0, host.id(), index, 1));
                self.root_srv_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                match &shadow {
                    Some((a, s)) => {
                        // SAFETY: a live buffer.
                        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                        let offset = s.gpu(*a) - base;
                        if biased {
                            // From the 16 bytes below; the shader adds the
                            // rest (`victory_shader::emit::USER_VIEW_BIAS`).
                            let bias = offset & 15;
                            host.raw_at_sized(index, &s.buffer, Some(s.width()), offset - bias, s.left(*a) + bias);
                        } else if offset.is_multiple_of(16) {
                            host.raw_at_sized(index, &s.buffer, Some(s.width()), offset, s.left(*a));
                        } else {
                            // Raw views start on 16 bytes; one from the
                            // aligned start would shift every read.
                            once!(
                                address = format_args!("{a:#x}"),
                                id = "E-GPU-DRAW-ROOT-SRV-16-BYTES",
                                "a root SRV not on 16 bytes reads zeros"
                            );
                            host.null_raw_at(index);
                        }
                    }
                    None => host.null_raw_at(index),
                }
                (index, shadow)
            }
        };
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        if let Some((a, s)) = &shadow {
            s.refresh(list, *a, s.left(*a));
        }
        let handle = host.gpu_handle(index);
        if self.root_hit(compute, param, dedupe::TABLE, handle.ptr) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
            }
        }
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Stride buffers have aligned GPU addresses. Tag the list key so it
        // is distinct from aligned guest resource pointers.
        if !list.first_use_heap(gpu as usize | 1) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        let frame = crate::frame::current();
        if host.buffer_frame.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                crate::descriptor::with_heap(at, |heap| {
                    // The list retains the original stride buffer. A newly
                    // allocated heap at the same CPU address has another one.
                    heap.host().filter(|h| h.strides_gpu() == Some(gpu)).map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default()
            });
        } else {
            for (shadow, from, to) in heap_buffer_pass(heap, host, frame) {
                shadow.refresh(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        let _ = self.heap_textures(list, heap, host, None);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// The GPU address of the bound view heap's stride/kind table without
    /// running the bindless heap buffer/texture sweep (for shaders that only
    /// inspect descriptors already mirrored via their descriptor tables).
    fn heap_strides(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Tag bit 1 (distinct from `heap_buffers`'s `| 1` and aligned guest pointers).
        if list.first_use(gpu as usize | 2)
            && let Some(buffer) = host.strides_buffer()
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// Ensures textures claimed by background copy-queue uploads
    /// (`VICTORY_UPLOAD_AHEAD=1`) or deferred behind the `neutral()` gray
    /// stand-in (`VICTORY_SHOW_AFTER=1` / `shows_other`) have finished
    /// uploading and flipped to their real descriptors before a one-shot
    /// decoration bake draw samples them.
    fn flush_for_bake(
        &self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) {
        static RESCUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let drained = crate::texture::ahead::drain();
        let mut settled = false;
        let mut flipped = 0usize;
        for _ in 0..4 {
            let need_settle = host.needs_gpu_settle_for_bake();
            if need_settle {
                settled = true;
                crate::host::settle_for_fence();
            }
            flipped += host.texture_views_remade();
            flipped += host.texture_slots_flip();
            if !need_settle || !host.needs_gpu_settle_for_bake() {
                break;
            }
        }
        let pending = host.take_pending_list_flips();
        let mut promoted = 0usize;
        if !pending.is_empty() {
            let this_list = (std::ptr::from_ref(list) as usize, list.epoch());
            let sampled = UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            };
            for item in pending {
                let (origin, index, handle, key) = (item.origin, item.index(), item.handle(), item.key());
                if !host.slot_still_at(handle, key) {
                    continue;
                }
                let Some(view) = crate::descriptor::view(handle) else {
                    continue;
                };
                if let View::Placed(_, resource, desc) = &view {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                    if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                        host.restore_pending_list_flip(item);
                        continue;
                    }
                }
                if sync.is_some() || origin != this_list {
                    let placed = crate::descriptor::host::placed_texture(&view);
                    if let Some(&View::Shader(resource, _)) = placed.as_ref().or(Some(&view)) {
                        let resource = resource as This;
                        let texture = crate::resource::host_resource(resource);
                        let title_fills = texture.is_some_and(crate::texture::title_written);
                        let first = match (&placed, &view) {
                            (Some(_), View::Placed(_, _, desc)) => crate::resource::first_mip(desc),
                            _ => 0,
                        };
                        if let (Some(sync), Some(copy)) = (sync.as_deref_mut(), crate::resource::host_copy(resource)) {
                            sync.keep.push(copy);
                        }
                        if title_fills
                            && !crate::texture::ahead::there(resource)
                            && (sync.is_some() || !crate::texture::unchanged(resource, first))
                        {
                            let was_staged = crate::texture::is_staged(resource);
                            let _ = crate::residency::take_staging_deferred();
                            readable(list, sampled.kind, &view);
                            let failed = crate::residency::take_staging_deferred() || crate::residency::upload_refused();
                            if !was_staged {
                                crate::texture::unstage(resource);
                            }
                            if failed {
                                host.restore_pending_list_flip(item);
                                continue;
                            }
                        }
                    }
                }
                if let Some(sync) = sync.as_deref_mut() {
                    sync.publish.push((index, handle, key));
                } else {
                    let _ = host.mirror(index, handle, true);
                }
                promoted += 1;
            }
        }
        if drained > 0 || settled || flipped > 0 || promoted > 0 {
            let n = RESCUED[0].fetch_add(1, Ordering::Relaxed) + 1;
            let all_drained = RESCUED[1].fetch_add(drained as u64, Ordering::Relaxed) + drained as u64;
            let all_flipped = RESCUED[2].fetch_add(flipped as u64, Ordering::Relaxed) + flipped as u64;
            let all_promoted = RESCUED[3].fetch_add(promoted as u64, Ordering::Relaxed) + promoted as u64;
            if n.is_power_of_two() {
                tracing::info!(
                    frame = crate::frame::current(),
                    flushes = n,
                    drained_ahead = all_drained,
                    flipped = all_flipped,
                    promoted_from_lists = all_promoted,
                    settled,
                    "flushed deferred texture stand-ins before decoration bake"
                );
            }
        }
    }

    /// Whether a graphics draw is a one-shot texture compositor / decoration
    /// bake whose bindless texture inputs must be flushed and up to date
    /// before recording the draw. Matches known bake pixel/geometry shaders
    /// and structurally detects depth-less 4+ MRT square atlas bakes
    /// (`>= 512x512`) so unseen NPC/head/clothing shader permutations never
    /// bake `neutral()` or `null` stand-ins into permanent ped textures.
    /// The lists name the title's own containers; a pipeline made from pieces
    /// is taken for its program (`Shader::is`).
    fn is_bake_draw(&self, p: &HostPipeline) -> bool {
        let by_shader = || {
            p.stages.iter().any(|s| {
                bake_pixel_shaders().iter().chain(bake_geometry_shaders()).any(|h| s.shader.is(h))
            })
        };
        // `VICTORY_EARLY_QUICK`: nine string compares a stage at every draw,
        // asked once a pipeline.
        let by_shader = if crate::toggled_off!("VICTORY_EARLY_QUICK") {
            *p.bake_shader.get_or_init(by_shader)
        } else {
            by_shader()
        };
        if by_shader {
            return true;
        }
        self.depth == 0
            && self.targets.len() >= 4
            && self
                .targets
                .first()
                .and_then(|&t| crate::resource::texture_kind(t as This))
                .is_some_and(|(w, h, _)| w >= 512 && w == u64::from(h))
    }

    /// The title slots a draw of the title's bake can pick textures from.
    ///
    /// The bake programs (the decoration bake and blend programs,
    /// from their native code) name no texture in a table: the skin's own
    /// texture is the heap slot at byte 0x20 of the constants at table 1,
    /// and each decoration's textures are slots named in its record of the
    /// structured buffer at table 1 (304 bytes a record), the records from
    /// the one the constants hold at 0x78 to the one at 0x7c. So: every
    /// word of the draw's constants (root and table) and of the records of
    /// its buffers that is the number of a slot holding a texture view. The
    /// records of a buffer are those the constants' words at 0x78 and 0x7c
    /// name when they make a range of a few records inside it; else its
    /// first 64 KiB. A word that is a slot number by chance costs one look
    /// at that texture's memory (and its upload if the card's copy is not
    /// what that memory holds).
    fn bake_sources(&self, p: &HostPipeline, heap: &crate::descriptor::Heap) -> Vec<u32> {
        const MOST_BYTES: u64 = 64 << 10;
        let read = |address: u64, len: u64, words: &mut Vec<u32>| {
            let mut bytes = vec![0u8; (len.min(MOST_BYTES) as usize) & !3];
            if !bytes.is_empty() && crate::host::read_into(address as *const u8, &mut bytes) {
                words.extend(bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])));
            }
        };
        let roots = self.roots_ref(false);
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = roots.get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut words = Vec::new();
        // (Vertex or mesh stage, then the pixel stage: the one that samples.)
        let last = p.stages.len().saturating_sub(1);
        for (i, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            // Constants first: they say which records the buffers' are.
            let mut range = None;
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv) {
                let Some(View::Constant(address, size)) = entry(u.slot, u.table_offset_dwords) else {
                    continue;
                };
                let from = words.len();
                read(address, u64::from(size), &mut words);
                range = bake_record_range(&words[from..]).or(range);
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Constants) {
                if let Some(Root::Constants(constants)) = roots.get(usize::from(u.slot)) {
                    words.extend_from_slice(constants);
                }
            }
            // The pixel stage's buffers alone: a mesh stage's are vertices and
            // meshlets, whose small integers would name slots by the hundred.
            if i != last {
                continue;
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Srv) {
                let Some((address, len)) = entry(u.slot, u.table_offset_dwords)
                    .as_ref()
                    .and_then(crate::descriptor::host::buffer_range)
                else {
                    continue;
                };
                let stride = u64::from(u.stride);
                match range {
                    Some((first, end)) if stride > 0 && u64::from(end) * stride <= len => {
                        let at = u64::from(first) * stride;
                        read(address + at, u64::from(end - first) * stride, &mut words);
                    }
                    _ => read(address, len, &mut words),
                }
            }
        }
        // (Not a null view: slot 1 and others hold views of no resource,
        // which small numbers among the words name all the time; they were
        // the "failed" sources of the first runs, 588 of 3,720.)
        bake_candidates(words, |w| {
            heap.handle(w).and_then(crate::descriptor::view).as_ref().is_some_and(|view| {
                crate::descriptor::host::is_texture_view(view) && !matches!(view, View::Shader(0, _))
            })
        })
    }

    /// Before a draw of the title's bake: every slot it can pick a texture
    /// from ([`State::bake_sources`]) shows that texture as title memory
    /// holds it now, whatever the pass over the queue got to. That pass
    /// serves due slots newest write first within a budget, refuses new
    /// host copies while the card has no room (and holds such slots back
    /// for about four seconds), and does not look at a slot it served
    /// before unless something told of a change: a bake that ran with one
    /// of its sources missed baked that slot's stand-in (another texture of
    /// the same kind, `VICTORY_KEEP_SHOWN`) or the texture's old bytes, for
    /// good. Here, a source whose host slot is not made from its present
    /// view, or whose host copy was not filled from the bytes its memory
    /// holds now (`crate::texture::unchanged`), is uploaded on `list` (the
    /// bake's own, run before the bake) whatever the card's room and the
    /// pass's budget, and published with the others in `sync`. Returns
    /// the counts for the line ([`BAKE_SOURCES`]). `VICTORY_BAKE_SOURCES=0`:
    /// not done (only the pass, as before).
    fn bring_bake_sources(
        &self,
        list: &HostList,
        p: &HostPipeline,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        sync: &mut BakeSync,
    ) -> Option<[u64; BAKE_SOURCE_COUNTS]> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_SOURCES").is_none_or(|v| v != "0")) {
            return None;
        }
        let mut n = [0u64; BAKE_SOURCE_COUNTS];
        n[0] = 1;
        for index in self.bake_sources(p, heap) {
            let Some(handle) = heap.handle(index) else { continue };
            let Some((view, key)) = host.prepare_bake_slot(index, handle) else { continue };
            n[1] += 1;
            let placed = crate::descriptor::host::placed_texture(&view);
            let resource = match placed.as_ref().or(Some(&view)) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => continue,
            };
            let mut first = 0;
            if let View::Placed(false, desc_words, desc) = &view {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(desc_words, first).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    // Not there (yet): what the console reads there is no
                    // texture either.
                    n[6] += 1;
                    continue;
                }
            }
            let shown = host.texture_slot_made_from(index, handle);
            let had_copy = crate::resource::made_copy(resource).is_some();
            let Some(texture) = crate::resource::host_resource(resource) else {
                // The host refused it (its creation failed).
                n[8] += 1;
                bake_source_failed(index, &view, "the host has no copy of it (refused)");
                continue;
            };
            // A view placed in the memory of a texture the host writes, in
            // another format (`crate::resource::alias_of`): `readable`
            // copies that texture's texels into it on the host, no upload.
            // (Lighting tables read as R9G9B9E5: 6 to 13 sources a run were
            // counted as failed for want of an upload.)
            if crate::resource::alias_of(resource).is_some() {
                readable(list, ResourceType::Srv, &view);
                n[if shown { 2 } else { 5 }] += 1;
                if !shown {
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            if !crate::texture::title_written(texture) || crate::texture::host_wrote(resource as usize) {
                // A texture the host renders to, writes or copied into: its
                // contents are the host's own; the slot only has to show it.
                if shown {
                    n[2] += 1;
                } else {
                    n[5] += 1;
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            if shown && crate::texture::unchanged(resource, first) {
                n[2] += 1;
                continue;
            }
            // Why it is not what the bake must read: the slot shows
            // another view; the texture has no host copy yet; its host copy
            // holds other bytes than its memory now.
            n[if !shown { 3 } else if !had_copy { 4 } else { 7 }] += 1;
            // The pass recorded its upload on this list already (with
            // `BAKING`: read exactly at submission): nothing more to do.
            if crate::texture::upload_listed(list, resource, first) {
                sync.publish.push((index, handle, key));
                continue;
            }
            let was_staged = crate::texture::is_staged(resource);
            let _ = crate::residency::take_staging_deferred();
            crate::texture::UPLOAD_STAGED.set(false);
            readable(list, ResourceType::Srv, &view);
            let why = if crate::residency::take_staging_deferred() {
                Some("its staging buffer was deferred")
            } else if crate::residency::upload_refused() {
                Some("uploads are refused for a moment after the host ran out of memory")
            } else if !crate::texture::UPLOAD_STAGED.get() {
                Some("no upload was recorded (no console layout, an XOR mode, or no staging buffer)")
            } else {
                None
            };
            if !was_staged {
                crate::texture::unstage(resource);
            }
            if let Some(why) = why {
                n[8] += 1;
                bake_source_failed(index, &view, why);
                continue;
            }
            if let Some(copy) = crate::resource::host_copy(resource) {
                sync.keep.push(copy);
            }
            sync.publish.push((index, handle, key));
        }
        Some(n)
    }

    /// Runs the pass that uploads textures picked by index
    /// ([`State::heap_textures`]) where nothing has asked for it yet
    /// ([`early_budgets`]): once a frame for a few milliseconds, at the
    /// frame's first draw with a view heap set, and with a larger budget
    /// of its own before every draw whose pixel shader is one of the
    /// title's bake programs. For decoration bakes, uploads run synchronously
    /// on a dedicated internal command list and descriptors are published only
    /// after the GPU copy finishes so concurrent `VICTORY_THIN=1` lists can
    /// never submit a bake draw ahead of its texture uploads.
    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        if compute || (early_ms == 0 && bake_ms == 0) {
            return;
        }
        let is_bake = bake_ms > 0 && self.is_bake_draw(p);
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        // The milliseconds this frame's bake draws have taken so far: a
        // frame has several, and together they get `bake_ms`.
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        // `VICTORY_EARLY_QUICK` (off, live): the frame's word is read before
        // it is written. Every draw of the six recording threads wrote it,
        // and the line moved between their cores; one write a frame is
        // left. Whoever sees the old frame still swaps, so one thread is
        // first, as before.
        let first = if crate::toggled_off!("VICTORY_EARLY_QUICK") {
            FRAME.load(Ordering::Relaxed) != frame && FRAME.swap(frame, Ordering::Relaxed) != frame
        } else {
            FRAME.swap(frame, Ordering::Relaxed) != frame
        };
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        if !is_bake && !(first && early_ms > 0) {
            return;
        }
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        if is_bake {
            let began = std::time::Instant::now();
            let mut bake_slot = BAKE_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
            let gpu = crate::host::host();
            if bake_slot.is_none()
                && let Some(gpu) = gpu
            {
                match gpu.new_list() {
                    Ok(upload_list) => *bake_slot = Some(BakeList(upload_list)),
                    Err(e) => tracing::warn!(error = %e, id = "E-GPU-DRAW-HOST-LIST-SYNCHRONOUS-BAKE", "no host list for synchronous bake uploads"),
                }
            }
            let exact = bake_exact();
            if let (Some(gpu), Some(BakeList(bake_list))) = (gpu, bake_slot.as_ref()) {
                let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new() };
                crate::texture::BAKING.set(exact);
                self.flush_for_bake(bake_list, host, Some(&mut sync));
                let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
                let run_pass = left > 0
                    && (first
                        || !exact
                        || {
                            let (writes, noted) = host.texture_news();
                            noted || BAKE_SERVED.load(Ordering::Relaxed) != writes + 1
                        });
                let mut served = false;
                if run_pass {
                    let n = EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
                        tracing::info!(
                            frame,
                            bakes = n,
                            queued_at_the_last_pass = slots,
                            due_at_the_last_pass = due,
                            uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                            "a draw of the title's decoration bake: textures picked by index are uploaded synchronously first (VICTORY_BAKE_TEXTURES_MS=0: not)"
                        );
                    }
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                    PASS_BUDGET.set(Some((left, 2 << 30, true)));
                    served = self.heap_textures(bake_list, heap, host, Some(&mut sync));
                    PASS_BUDGET.set(None);
                }
                // Whatever the pass got to: the slots this very draw picks
                // from are what title memory holds (still uploading with
                // `BAKING`, on the bake's own list).
                if let Some(n) = self.bring_bake_sources(bake_list, p, heap, host, &mut sync) {
                    note_bake_sources(frame, n);
                }
                crate::texture::BAKING.set(false);
                if bake_list.has_recorded_work() {
                    bake_list.close();
                    gpu.execute_sync_internal(bake_list);
                    bake_list.reset();
                } else if !sync.publish.is_empty() {
                    crate::host::settle_for_fence();
                }
                for (index, handle, key) in sync.publish {
                    let _ = host.publish_uploaded_slot(index, handle, key);
                }
                host.texture_views_remade();
                host.texture_slots_flip();
                drop(sync.keep);
                if run_pass && served && exact {
                    BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
                }
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                return;
            }
            // Fallback when no host GPU list can be created (e.g. headless tests).
            crate::texture::BAKING.set(exact);
            self.flush_for_bake(list, host, None);
            crate::texture::BAKING.set(false);
            let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
            if left == 0 {
                return;
            }
            if !first && exact {
                let (writes, noted) = host.texture_news();
                if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                    return;
                }
            }
            EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed);
            PASS_BUDGET.set(Some((left, 2 << 30, true)));
            crate::texture::BAKING.set(exact);
            let _ = self.heap_textures(list, heap, host, None);
            crate::texture::BAKING.set(false);
            PASS_BUDGET.set(None);
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            return;
        }
        let budget = if first && early_ms > 0 {
            (early_ms, 64 << 20)
        } else {
            return;
        };
        EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
        PASS_BUDGET.set(Some((budget.0, budget.1, false)));
        let _ = self.heap_textures(list, heap, host, None);
        PASS_BUDGET.set(None);
    }

    /// The queue's side of the card accounting line
    /// (`crate::resource::card_accounting`, which says what the line
    /// holds): the slots that are due, by what their texture has on the
    /// card. Off unless `VICTORY_CARD_ACCOUNTING=1`; then at the first pass
    /// that finds the card without room, and every five seconds after it.
    /// Nothing is made, uploaded or counted as used here. For 18,000 due
    /// slots: 18,000 looks at a title slot and at the texture it views, a
    /// lock each, some milliseconds of the thread that records the frame.
    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        // When the next line is due (0: none yet, the card has had room).
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        // (With levels on demand the card may never be without room: the
        // lines then start with the first texture made that way.)
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        // Due slots; of them uploaded before; of them viewing nothing the
        // title fills; and the textures (each once) whose host copy is
        // alive, with their bytes on the card.
        let mut due = [0u64; 5];
        // Textures (each once) that never had a host copy, and ones whose
        // host copy was let go: where their memory is, and its bytes.
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        // No title texture was made for it: the pass never
                        // got as far as making one.
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all; the rest waits for later lists and frames.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `VICTORY_HEAP_TEXTURES=0` turns it off.
    fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return true;
        }
        /// Marks this thread as the pass's while it runs
        /// (`crate::descriptor::IN_TEXTURE_PASS`).
        struct InPass(bool);
        impl Drop for InPass {
            fn drop(&mut self) {
                crate::descriptor::IN_TEXTURE_PASS.set(self.0);
            }
        }
        let _in_pass = InPass(crate::descriptor::IN_TEXTURE_PASS.replace(true));
        let entered = std::time::Instant::now();
        let frame = crate::frame::current();
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        struct FrameBudgetRecord {
            frame: u64,
            entered: std::time::Instant,
            active: bool,
        }
        impl Drop for FrameBudgetRecord {
            fn drop(&mut self) {
                if self.active {
                    let ns = self.entered.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                    FRAME_TEXTURE_BUDGET
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .exit(self.frame, ns);
                }
            }
        }
        let frame_cap_ns = if !required {
            texture_frame_cap_ns().map(|cap_ns| {
                FRAME_TEXTURE_BUDGET
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_enter(frame, cap_ns)
            })
        } else {
            None
        };
        let frame_cap_ns = match frame_cap_ns {
            Some(None) => {
                if sync.is_none() {
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                }
                return false;
            }
            Some(Some(rem)) => Some(rem),
            None => None,
        };
        let _frame_budget_record = FrameBudgetRecord { frame, entered, active: frame_cap_ns.is_some() };
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `VICTORY_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                if crate::residency::limited_host_ram() {
                    base.min(128 << 20)
                } else {
                    base
                }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        let baking = crate::texture::BAKING.get();
        let must_serve = required || baking;
        let mut room = crate::resource::room(memory);
        // New blocks of textures only while the card has room for a block
        // beyond what it holds ([`crate::resource::blocks_room`]): else a
        // texture is cut from a free range or waits (as with no room).
        // One-shot bake passes (`must_serve`) bypass both gates so a ped
        // decoration draw does not sample a null descriptor and bake black.
        let _holes = crate::pool::OnlyHoles;
        let mut blocks_ok = crate::resource::blocks_room(memory);
        crate::pool::only_holes(!blocks_ok && !must_serve);
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        if !room && !must_serve {
            // Said on the first pass and then at most every 30 s, with the count of passes that found no
            // room since the start and what the card holds then (`memory`: the budget the layer plans
            // with, the use of the card's own memory, the PC's memory shared with it, its use): a single
            // line could not tell a pass from a minute of them.
            let passes = HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed) + 1;
            static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if said.is_none_or(|at| at.elapsed().as_secs() >= 30) {
                *said = Some(std::time::Instant::now());
                let mb = |bytes: u64| bytes >> 20;
                let [budget, used, shared_budget, shared_used] = memory.unwrap_or_default();
                let filled_tex_mb = mb(crate::resource::KINDS[1].load(Ordering::Relaxed));
                // HOST_TEXTURES holds the title-filled copies too; they are filled_tex, not targets.
                let targets_mb = mb(crate::resource::HOST_TEXTURES[1].load(Ordering::Relaxed).saturating_sub(crate::resource::KINDS[1].load(Ordering::Relaxed)));
                let queued_slots = HEAP_TEXTURES_QUEUE[0].load(Ordering::Relaxed);
                let due_slots = HEAP_TEXTURES_QUEUE[1].load(Ordering::Relaxed);
                let waiting_slots = HEAP_TEXTURES_QUEUE[5].load(Ordering::Relaxed);
                let room_terms_mb = crate::resource::room_terms(memory);
                crate::host::trail(|| {
                    format!(
                        "no-card-room: passes={passes} used={}M/{}M shared={}M filled_tex={filled_tex_mb}M targets={targets_mb}M queue=[slots={queued_slots} due={due_slots} wait={waiting_slots}] room_terms={room_terms_mb:?}",
                        mb(used),
                        mb(budget),
                        mb(shared_used),
                    )
                });
                tracing::warn!(
                    id = "E-DRAW-TEX-NO-CARD-ROOM",
                    passes,
                    card_in_use_mb = mb(used),
                    card_budget_mb = mb(budget),
                    shared_in_use_mb = mb(shared_used),
                    shared_budget_mb = mb(shared_budget),
                    filled_tex_mb,
                    targets_mb,
                    queued_slots,
                    due_slots,
                    waiting_slots,
                    // [budget, used, pool holes, held for buffers, held for targets, admission line], in MiB.
                    // This is an inexpensive snapshot, not the full texture/accounting walk.
                    room_terms_mb = ?room_terms_mb,
                    "textures picked by index: the card has no room for more; they wait ({passes} passes without room since the start; the card has {} MB in use of a budget of {} MB, {} MB of the PC's shared memory in use, filled_tex={filled_tex_mb} MB, targets={targets_mb} MB, queued={queued_slots}, due={due_slots})",
                    mb(used),
                    mb(budget),
                    mb(shared_used)
                );
            }
        }
        let mut refused = 0;
        before(0, || {
            // Room again: the slots held back while the card was full are
            // due now (`full_card_pass`).
            if room && blocks_ok {
                host.texture_slots_room(frame);
            }
            // Slots whose texture's memory the runtime mapped, unmapped or
            // wrote since the last pass are due again.
            host.texture_slots_remapped(frame);
            if baking {
                host.texture_slots_bake_written(frame);
            }
            host.texture_slots_short(frame);
        });
        before(1, || {
            // The slots of textures whose first level with memory (levels
            // on demand), or whose host copy for one with more levels,
            // changed since the last pass are made again from it; those
            // whose new view's upload has run are made from that.
            host.texture_views_remade();
            host.texture_slots_flip();
        });
        // And with room, the textures whose upload left a held level
        // without the card's memory are uploaded again.
        if room {
            before(0, || host.texture_slots_waiting(frame));
        }
        // (And what the queue knew of each, `known`: see `Tells`.)
        // `VICTORY_TEXTURE_FIRST_UPLOAD=1`: prefer new textures while the card
        // has room. Without room those first uploads need new card memory and
        // are held back; looking at them first can exhaust the pass before
        // reaching reuploads of copies already on the card. Those reuploads
        // use the same GPU bytes and keep materials current. A bake keeps its
        // own ordering. Not measured yet.
        let first_uploads = room && !required && !baking && crate::asked_for!("VICTORY_TEXTURE_FIRST_UPLOAD");
        let (mut due, mut known, census) = before(2, || {
            host.texture_slots_due_known(frame, if baking { 1 << 16 } else { 4096 }, first_uploads)
        });
        if first_uploads {
            HEAP_TEXTURE_FIRST[3].fetch_max(census[4], Ordering::Relaxed);
        }
        // (Those that are due later after all that are due.)
        let on_time = due.len();
        if baking {
            before(2, || {
                let taken: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
                static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
                let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
                let (ahead, ahead_known, _) = host.texture_slots_due_known(frame + BAKE_AHEAD[usize::from(again)], 1 << 16, false);
                for (slot, knew) in ahead.into_iter().zip(ahead_known) {
                    if !taken.contains(&slot.0) {
                        due.push(slot);
                        known.push(knew);
                    }
                }
            });
        }
        HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
        for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
            count.store(now, Ordering::Relaxed);
        }
        // Where the card's memory is, and what the due slots would need
        // (`VICTORY_CARD_ACCOUNTING=1`; a line when the card first has no
        // room, and every five seconds after it).
        Self::card_accounting(heap, host, frame, room);
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        let most = (4000 / took).clamp(16, 256);
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes and the time until it
        // drains; `VICTORY_TEXTURE_CATCHUP=0` keeps the plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let (per_frame, span) = if catchup && on_time >= 1024 { (per_frame * 3, span * 3) } else { (per_frame, span) };
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // Apply the shared frame ceiling after early-pass and catch-up budgets.
        // A bake samples its inputs immediately and cannot retry that draw.
        let bytes_at_most = if required || asked.is_some() {
            bytes_at_most
        } else {
            let limited = crate::residency::prefetch_limit(
                bytes_at_most,
                crate::residency::pressured(),
                crate::residency::critical_commit(),
                crate::residency::limited_host_ram(),
                crate::texture::live_staging_bytes(),
            );
            if first_uploads && limited < bytes_at_most {
                HEAP_TEXTURE_FIRST[2].fetch_add(1, Ordering::Relaxed);
            }
            limited
        };

        let began = std::time::Instant::now();
        HEAP_TEXTURE_REST[7].fetch_add(began.duration_since(entered).as_nanos() as u64, Ordering::Relaxed);
        // The frame's pass, the early one, or the one before a bake.
        let kind = match PASS_BUDGET.get() {
            None => 0,
            Some((_, _, false)) => 1,
            Some((_, _, true)) => 2,
        };
        HEAP_TEXTURE_PASSES[kind].fetch_add(1, Ordering::Relaxed);
        if sync.is_none() {
            BAKE_SERVED.store(0, Ordering::Relaxed);
        }
        let mut served = true;
        let mut tells = Tells { host, told: Vec::with_capacity(Tells::BATCH) };
        use crate::descriptor::host::Told;
        if first_uploads {
            HEAP_TEXTURE_FIRST[0].fetch_add(1, Ordering::Relaxed);
        }
        let mut items = due.into_iter().zip(known);
        while let Some(((index, write), knew)) = items.next() {
            let at_time = began.elapsed() > span
                || frame_cap_ns.is_some_and(|rem| (entered.elapsed().as_nanos() as u64) >= rem);
            if at_time || SPENT.load(Ordering::Relaxed) >= bytes_at_most {
                HEAP_TEXTURE_PASSES[if at_time { 6 } else { 7 }].fetch_add(1, Ordering::Relaxed);
                if first_uploads {
                    let left = usize::from(knew.is_some()) + items.filter(|(_, k)| k.is_some()).count();
                    HEAP_TEXTURE_FIRST[1].fetch_add(left as u64, Ordering::Relaxed);
                }
                served = false;
                break;
            }
            outcome(slot_outcome::TAKEN);
            let _ = crate::pool::no_hole();
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again.
            // `VICTORY_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            // What the queue knew of it when the slots due were taken, while
            // its marks say it holds the write handed out still; else (or with
            // `VICTORY_QUEUE_BATCH=0`) asked now.
            let checked = match knew {
                knew if queue_batch() && host.texture_slot_write(index) == Some(write) => knew,
                _ => rest(0, || host.texture_slot_checked(index)),
            };
            if let Some((at, len, print, looks, uploaded)) = checked {
                let looked = timed(0, || crate::texture::print_again(at, len, print));
                if looked == print {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::UNCHANGED);
                    tells.tell(index, write, match recheck_wait(usize::from(looks) + 1, len) {
                        Some(wait) => Told::Recheck(frame + wait, (at, len), print, looks + 1, uploaded),
                        None => Told::Done(None),
                    });
                    continue;
                }
                if recheck_soon() {
                    again_in = 1;
                }
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                if changed_slot_logged(index) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    let guarded = crate::watch::guarded(at as usize, (at + len) as usize);
                    let by_watch = crate::texture::told_on();
                    macro_rules! say {
                        ($level:ident) => {
                            tracing::$level!(
                                first_level = first,
                                blocks_shown_elsewhere = elsewhere.len(),
                                slot = index,
                                address = format_args!("{at:#x}"),
                                bytes = len,
                                frames_after_upload = frame.saturating_sub(uploaded),
                                looks,
                                changed = n + 1,
                                guarded,
                                last_told = %crate::watch::last_told(at as usize, len as usize),
                                looked_by = if by_watch { "write watch" } else { "hash" },
                                id = "E-DRAW-TEX-CHANGED-AFTER-UPLOAD",
                                "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                            )
                        };
                    }
                    // The look through the write watch over memory it
                    // guards is the way such a write is found (the title
                    // paints these through other views of their pages): the
                    // texture is uploaded again at the next look, so this is
                    // a count at info. Where the watch does not hold the
                    // memory (small textures, 64 KiB blocks they share with
                    // others) the look is a hash of 48 KiB; that finds the
                    // change too, a few frames late, and uploads again.
                    // Nothing is dropped either way; what is open is the
                    // write through another view reaching the slot at once
                    // (the error ledger's entry for this kind).
                    say!(info);
                }
            }
            let mut partly = None;
            let mut there = None;
            // The view the slot holds now, read once for the looks below.
            let held = rest(1, || heap.handle(index).and_then(crate::descriptor::view));
            if let Some(View::Placed(false, resource, desc)) = &held {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(resource, first).unwrap_or(1);
                let mapped = timed(1, || crate::texture::mapped_bytes(address as *const u8, len as usize));
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::AWAY);
                    // Streamed out: what the slot showed is let go.
                    rest(0, || host.texture_slot_gone(index));
                    tells.tell(index, write, Told::Later(frame, most));
                    continue;
                }
                rest(0, || host.texture_slot_here(index));
                there = Some(mapped);
                if mapped < len {
                    if mapped <= rest(0, || host.texture_slot_mapped(index)) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        outcome(slot_outcome::NO_MORE);
                        tells.tell(index, write, Told::Later(frame, most));
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                }
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = held
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[0].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // A slot whose handle currently holds no recorded view (null,
            // cleared, or freed) has nothing to upload. Skip the late/mirror
            // detour unless the host slot still holds state that must be
            // cleared (`VICTORY_TEXTURE_SKIP_NON_TEX=1`, flips live under
            // `VICTORY_AB`).
            if held.is_none() && crate::asked_for!("VICTORY_TEXTURE_SKIP_NON_TEX") {
                if host.texture_slot_needs_clear(index)
                    && let Some(handle) = heap.handle(index)
                {
                    let _ = host.mirror(index, handle, true);
                }
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[1].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `VICTORY_REUPLOAD_WHEN_FULL=0`: refused, as
            // before.
            if !room && !must_serve {
                let has_its_texture = reupload_when_full()
                    && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle)));
                if !has_its_texture {
                    refused += 1;
                    outcome(slot_outcome::HELD);
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        tells.tell(index, write, Told::Held(frame + most));
                        if refused > 1024 {
                            break;
                        }
                    } else if refused > 256 {
                        break;
                    }
                    continue;
                }
                let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(500) {
                    tracing::info!(
                        so_far = n,
                        slot = index,
                        id = "E-GPU-DRAW-TEXTURE-ALREADY-CARD-BROUGHT",
                        "a texture already on the card is brought up to date although the card has no room for new ones"
                    );
                }
            }
            // Gate new host texture creation / staging on commit reserve after
            // `mapped == 0` reclamation (`texture_slot_gone`) has run, and
            // before mirroring a slot to an unuploaded texture.
            if !rest(6, || crate::residency::admit_texture_pass(required)) {
                served = false;
                break;
            }
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let sync_bake = sync.is_some();
            let shows_other = !baking
                && !sync_bake
                && crate::resource::held_only()
                && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle)));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && !sync_bake
                && crate::descriptor::host::show_after()
                && rest(1, || heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle)));
            let (view, bake_key) = timed(6, || {
                if sync_bake {
                    match heap.handle(index).and_then(|handle| host.prepare_bake_slot(index, handle)) {
                        Some((view, key)) => (Some(view), Some(key)),
                        None => (None, None),
                    }
                } else if shows_other || late {
                    // The view read at the start of this slot's turn (read
                    // again, the views' table was asked twice a slot).
                    (held.clone(), None)
                } else {
                    (heap.handle(index).and_then(|handle| host.mirror(index, handle, true)), None)
                }
            });
            // (`nothing`: the slot has nothing to bring up to date.)
            let at_once = |nothing: bool| {
                if (late || bake_key.is_some()) && let Some(handle) = heap.handle(index) {
                    HEAP_TEXTURE_NOTHING[3].fetch_add(u64::from(nothing), Ordering::Relaxed);
                    shown(0, || {
                        let _ = host.mirror(index, handle, true);
                    });
                }
            };
            let placed = timed(6, || view.as_ref().and_then(crate::descriptor::host::placed_texture));
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            if crate::pool::no_hole() {
                refused += 1;
                host.texture_slot_held(index, write, frame + most);
                if refused > 1024 {
                    break;
                }
                continue;
            }
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once(true);
                    outcome(slot_outcome::NOTHING);
                    HEAP_TEXTURE_NOTHING[1].fetch_add(1, Ordering::Relaxed);
                    tells.tell(index, write, Told::Done(None));
                    continue;
                }
            };
            let texture = timed(5, || crate::resource::host_resource(resource));
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            // No free range in the blocks fits its host copy and no block
            // may be made: held back as when the card has no room.
            if crate::pool::no_hole() {
                refused += 1;
                host.texture_slot_held(index, write, frame + most);
                if refused > 1024 {
                    break;
                }
                continue;
            }
            let title_fills = rest(6, || texture.is_some_and(crate::texture::title_written));
            if !title_fills {
                at_once(true);
                // a render target, a depth or unordered access texture: the host's own
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[2].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let tabled = rest(6, || crate::texture::is_staged(resource));
            // The host copy holds these very bytes: nothing to upload.
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            let same = !tabled && timed(2, || crate::texture::unchanged(resource, first));
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::SAME);
                if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                    if let Some(copy) = crate::resource::host_copy(resource) {
                        sync.keep.push(copy);
                    }
                    sync.publish.push((index, handle, key));
                } else {
                    if shows_other && let Some(handle) = heap.handle(index) {
                        shown(2, || {
                            let _ = host.mirror(index, handle, true);
                        });
                    }
                    // Its bytes are in, or on the way there in a list before.
                    if late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource) {
                        if let Some(handle) = heap.handle(index) {
                            shown(1, || host.texture_slot_show_after(list, index, handle));
                        }
                    } else {
                        at_once(false);
                    }
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = rest(2, || {
                    let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                    memory.map(|(at, len)| (at, len, crate::texture::print(at, len)))
                });
                tells.tell(index, write, match memory {
                    Some((at, len, print)) => Told::Recheck(frame + again_in, (at, len), print, 0, frame),
                    None => Told::Done(again),
                });
                continue;
            }
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                rest(3, || {
                    crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
                })
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                rest(3, || {
                    if let Some(handle) = heap.handle(index) {
                        host.texture_slot_show_ahead(job, index, handle);
                    }
                    if let Taken::New(job) = ahead {
                        crate::texture::ahead::send(job);
                    }
                });
            }
            if ahead.is_none() && crate::residency::upload_refused() {
                served = false;
                break;
            }
            let late = late && ahead.is_none();
            let _ = crate::residency::take_staging_deferred();
            if let Some(view) = &view
                && ahead.is_none()
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                timed(3, || readable(list, sampled.kind, view));
                crate::texture::PICKING.set(None);
            }
            if ahead.is_none() && crate::pool::no_hole() {
                refused += 1;
                host.texture_slot_held(index, write, frame + most);
                if refused > 1024 {
                    break;
                }
                continue;
            }
            // A failed or deferred staging allocation leaves this slot due.
            // Publishing it or marking it served would lose the only retry for
            // some materials.
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                served = false;
                break;
            }
            if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                if let Some(copy) = crate::resource::host_copy(resource) {
                    sync.keep.push(copy);
                }
                sync.publish.push((index, handle, key));
            }
            if shows_other && let Some(handle) = heap.handle(index) {
                shown(2, || host.texture_slot_flip(list, index, handle));
            }
            if late && let Some(handle) = heap.handle(index) {
                shown(1, || host.texture_slot_show_after(list, index, handle));
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = rest(6, crate::descriptor::host::device_removed)
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, id = "E-GPU-DRAW-HOST-DEVICE-WENT-WHILE-2", "the host device was found removed by the pass that makes textures picked by index ready (a poll after each slot: the removal may be older, so this slot is no sign of its cause); the slot it was at: {text}");
                crate::host::log_removal_context();
                return false;
            }
            let (bytes, whole) = rest(5, || crate::texture::staged(resource, there.is_none())).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::TABLED);
                tells.tell(index, write, Told::Done(again));
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            outcome(if ahead.is_some() { slot_outcome::AHEAD } else { slot_outcome::LISTED });
            let memory = rest(2, || {
                let memory = if again.is_none() && heap_recheck() { crate::texture::staged_memory(resource) } else { None };
                memory.map(|(at, len)| (at, len, crate::texture::print(at, len)))
            });
            let staged = rest(6, || crate::texture::unstage(resource));
            // Read by threads of ours from here, after the fingerprint for
            // the later look ([`crate::texture::ahead::read_ahead`]): not a
            // bake's, not one taken ahead, not one looked at again by
            // mapped bytes alone.
            if let Some(staging) = staged
                && crate::texture::ahead::read_ahead()
                && ahead.is_none()
                && sync.is_none()
                && !baking
                && memory.is_some()
            {
                crate::texture::ahead::read_soon(staging);
            }
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if room && since_asked >= 32 << 20 {
                since_asked = 0;
                let memory = rest(6, || crate::host::host().and_then(|h| h.video_memory()));
                room = crate::resource::room(memory);
                blocks_ok = crate::resource::blocks_room(memory);
                crate::pool::only_holes(!blocks_ok && !must_serve);
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            tells.tell(index, write, match memory {
                // Whole and uploaded: looked at again (see above).
                Some((at, len, print)) => Told::Recheck(frame + again_in, (at, len), print, 0, frame),
                None => Told::Done(again),
            });
        }
        // Told before anything after the loop looks at the queue.
        tells.flush();
        if sync.is_none() && baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        let took = began.elapsed().as_nanos() as u64;
        HEAP_TEXTURE_NANOS[4].fetch_add(took, Ordering::Relaxed);
        HEAP_TEXTURE_PASSES[3 + kind].fetch_add(took, Ordering::Relaxed);
        served
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written (the
    /// ray-tracing structure builder passes its buffers this way).
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Runs a dispatch on the host.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        // It may write the arguments a window holds clamped.
        self.window = None;
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            dropped_for(DropReason::DiagnosticsSkip);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // (A builder dispatch's recording is timed in three parts for the
        // by-address memory's line: the all-or-none check, the binding with
        // its memory made ready, and the dispatch with what it writes.)
        let timed = crate::pipeline::is_builder(self.pipeline as This).then(std::time::Instant::now);
        // The ray-tracing structure builder's stages run all or none.
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            dropped_for(DropReason::BuilderDisabled);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            // One line per pipeline: a process-wide once named only the first
            // pipeline whose host pipeline was not ready at its first bind, which
            // read as a permanent drop of that one program.
            // A pipeline left out on purpose (`VICTORY_LEAVE_OUT` and the
            // like) is not a fault: `pipeline::make::ready` counted the
            // dispatch in the frame line's left-out figure.
            // One still being made runs once it is made.
            if crate::pipeline::is_lost(self.pipeline as This) && first_unbuilt_dispatch(self.pipeline) {
                tracing::warn!(
                    pipeline = format_args!("{:#x}", self.pipeline),
                    id = "E-DRAW-DISPATCH-NO-PIPELINE",
                    "a dispatch without a host pipeline dropped"
                );
            }
            dropped_for(DropReason::PipelineMissing);
            self.note_unbuilt("dispatch", [x, y, z]);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!(id = "E-GPU-DRAW-DISPATCH-GRAPHICS-PIPELINE", "a dispatch with a graphics pipeline");
            return;
        }
        let timed = timed.map(|began| crate::memory::builder_time(0, began));
        self.march(list, p);
        if !self.bind(list, p, true) {
            dropped_for(DropReason::DispatchBind);
            // A stage of the structure builder that cannot be bound is a
            // dropped stage: the others stop too.
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        let timed = timed.map(|began| crate::memory::builder_time(1, began));
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        // Counted in threads: whole groups of them, and the program is told
        // how many of the last one run, where it asks (its `bind` set that to
        // all of them).
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, id = "E-GPU-DRAW-DISPATCH-COUNTED-THREADS-STRUCTURE", "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, victory_shader::emit::USER_DISPATCH_THREADS_X) {
                // (a word of the parameter is set: what was kept of it is not what it has)
                if let Some(d) = self.dedupe.as_mut() {
                    d.roots[1].forget_consts(param);
                }
                // SAFETY: an open list; the root signature has the word.
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
            }
        }
        // SAFETY: an open list with everything set.
        if !null_gpu(false) {
            unsafe { list.list.Dispatch(x, y, z) };
        }
        #[cfg(feature = "diagnostics")]
        crate::indirect::trace::direct(list, p, "dispatch", threads, [x, y, z]);
        self.buffers_written();
        if let Some(began) = timed {
            crate::memory::builder_time(2, began);
        }
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.role())
            && crate::ambient::on()
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.forget_roots(Some(1));
        }
    }

    /// Before a dispatch of `p` that reads the in-scatter marched along rays
    /// (`crate::ambient::MARCH`), with `VICTORY_AMBIENT_MARCH` on: that image
    /// held to the light of the room. Every such dispatch, not once a frame:
    /// the clamp changes nothing the second time, and a frame may gather
    /// twice. The list then has our heap, root signature and pipeline, so
    /// the next `bind` sets the title's again. With the switch off this
    /// returns at its first test, before any title pointer is read.
    fn march(&mut self, list: &HostList, p: &HostPipeline) {
        use crate::ambient::{MARCH, Role};
        if crate::ambient::march() == 0.0 || !crate::ambient::on() {
            return;
        }
        let Some(s) = p.stages.first().filter(|s| s.shader.role() == Some(Role::March)) else {
            return;
        };
        let mut any = false;
        for (slot, offset) in MARCH {
            let reads = s.translated().used.iter().any(|u| {
                u.kind == ResourceType::Srv && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            });
            if !reads {
                continue;
            }
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                continue;
            };
            let Some(view) = crate::descriptor::view(table + u64::from(offset) * 4) else {
                continue;
            };
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            if let View::Shader(r, _) = view
                && r != 0
            {
                any |= crate::ambient::clear_march(list, r as This);
            }
        }
        if any {
            self.host_pipeline = 0;
            self.host_heaps_set = false;
            self.forget_roots(Some(1));
        }
    }

    /// The stand-in for the indirect light after a dispatch of `p`
    /// (`crate::ambient`). Whether it recorded anything.
    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, PROBES, RADIANCE, Role, Views};
        // (Before its dispatch: `State::march`.)
        if role == Role::March {
            return false;
        }
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        // Which surfaces the miss program's rays are of (its first root
        // constant): water's reflections are left as they are (the depth
        // here is of what lies under it).
        let layer = match role {
            Role::Miss => t
                .used
                .iter()
                .find(|u| u.root == RootType::Constants)
                .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                    Some(Root::Constants(c)) => c.first().copied(),
                    _ => None,
                })
                .unwrap_or(u32::MAX),
            _ => 0,
        };
        // The alpha layer only with VICTORY_AMBIENT_SPECULAR_ALPHA=1 or 2: its
        // pixels are of transparent surfaces (glass, foam, wakes on water) and
        // the depth read is the opaque one behind them; outdoors on water that
        // is the bottom, the reflected direction is wrong and the estimate dark
        // (play session 2026-11-27: dark patches on the water around a boat).
        // With 2 no depth is read: the light the title wrote is only held to a
        // multiple of the room's mean (`Role::MissBound`).
        let alpha = crate::ambient::alpha_layer();
        let mut bound_only = false;
        if role == Role::Miss && !(layer == crate::ambient::MISS_OPAQUE || (alpha == 1 && layer == crate::ambient::MISS_ALPHA)) {
            if alpha == 2 && layer == crate::ambient::MISS_ALPHA {
                bound_only = true;
            } else {
                crate::ambient::note_miss(MissNote::Water);
                return false;
            }
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        let null_depth = heap.gpu_handle(victory_shader::emit::view_heap_limit());
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            // A view of a texture the title placed in its memory is a placed
            // record; its host texture is the one placed_texture names (run
            // final-3: the miss program's depth and most of its textures).
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match (kind, view) {
                (ResourceType::Srv, View::Shader(r, _)) | (ResourceType::Uav, View::Unordered(r, ..)) => r,
                _ => return None,
            };
            let host = crate::resource::host_resource(resource as This)?;
            // SAFETY: a live resource.
            let desc = unsafe { host.GetDesc() };
            if native::on() {
                let &(_, _, index) = self.native.made.iter().find(|m| m.0 == slot && m.1 == offset / 8)?;
                return Some((desc, heap.gpu_handle(index)));
            }
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            Some((desc, heap.gpu_handle((start + offset * 4) / 32)))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Probes => PROBES,
            Role::Miss => MISS_LIGHT,
            Role::March | Role::MissBound => return false,
        };
        // Variants of the miss program bind the rays' image and the depth at
        // other places of their tables than the one found first (run
        // final-1: 416 of 472 dispatches had "other tables"): where the
        // usual place has none, the first table entry of that kind that
        // fits (a 2D R11G11B10 image; a 2D 32-bit depth at least its size).
        // A depth-stencil texture's view of its stencil plane (formats
        // X32_TYPELESS_G8X24_UINT, X24_TYPELESS_G8_UINT, or a 2D view of plane
        // 1) is no depth: the estimate made of it puts every point far away
        // with its normal to the camera (flat floors). Seen in the capture
        // haze2: after a reflective caustics variant the
        // place (0,464) named #6481's stencil plane.
        // (The description's words are D3D12_SHADER_RESOURCE_VIEW_DESC's: its
        // union starts at word 4, so a 2D view's plane is word 6; word 5 is
        // its levels, which run final-3 mistook for the plane.)
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = match role {
            Role::Miss => entry(ResourceType::Uav, at).or_else(|| {
                scan(ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            _ => entry(ResourceType::Uav, at),
        };
        let usual_depth = |at: (u8, u32)| {
            if stencil_at(at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(?role, ?at, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
                }
                None
            } else {
                entry(ResourceType::Srv, at)
            }
        };
        let depth = match role {
            // (The bound reads none.)
            Role::Miss if bound_only => None,
            Role::Resolve => usual_depth(DEPTH).or_else(|| {
                let size = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
            }),
            Role::Miss => usual_depth(MISS_DEPTH)
                .filter(|(d, _)| {
                    image.as_ref().is_some_and(|(i, _)| {
                        d.Width.abs_diff(i.Width * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
                    })
                })
                .or_else(|| {
                let half = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                // The picture's depth: twice the rays' image each way (run
                // final-4: a looser match took another depth texture, which the
                // size check then refused, "another image").
                scan(ResourceType::Srv, &|d| {
                    use windows::Win32::Graphics::Dxgi::Common::{
                        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                        DXGI_FORMAT_R32G8X24_TYPELESS,
                    };
                    depth_like(d)
                        && matches!(
                            d.Format,
                            DXGI_FORMAT_R32_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT
                                | DXGI_FORMAT_R32G8X24_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        )
                        && half.is_some_and(|(w, h)| {
                            d.Width.abs_diff(w * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
                        })
                })
            }),
            // The shared root signature still requires an SRV at the depth
            // slot. These programs never read it; the image's UAV is not one.
            Role::Radiance | Role::Air | Role::Probes | Role::March | Role::MissBound => image.map(|(desc, _)| (desc, null_depth)),
        };
        // A miss variant with the rays' image but no depth of the picture (its
        // depth place holds a 1x1 dummy, the other views are half size) has
        // nothing to estimate from. The title's program has run and its sky
        // light stays as written, so nothing is stale: it is counted in the
        // reflections stats line and said once at info.
        let no_depth = role == Role::Miss && !bound_only && image.is_some() && depth.is_none();
        // No depth to estimate from, or the alpha layer with ALPHA=2: the
        // light is held to a multiple of the room's mean instead (with
        // VICTORY_AMBIENT_SPECULAR_NODEPTH=1 for the first kind).
        if role == Role::Miss && (bound_only || (no_depth && crate::ambient::bounds_without_depth())) {
            let Some((of, image)) = image.filter(|(of, _)| of.Format.0 == 26 && of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D)
            else {
                once!(?role, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light: no image to hold the reflected light to the room's mean");
                crate::ambient::note_miss(MissNote::NotReady);
                return false;
            };
            let ran = crate::ambient::after(list, Role::MissBound, &Views {
                image,
                depth: null_depth,
                size: [of.Width as u32, of.Height],
                slices: 1,
                depth_size: [of.Width as u32, of.Height],
            });
            if ran {
                crate::ambient::note_miss(MissNote::Bound(layer));
            }
            return ran;
        }
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            if no_depth {
                static NO_DEPTH: std::sync::Once = std::sync::Once::new();
                NO_DEPTH.call_once(|| tracing::info!("reflections stand-in: a miss variant with no depth of the picture in its tables is left as the title wrote it"));
                crate::ambient::note_miss(MissNote::NoDepth);
            } else {
                once!(?role, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light: other tables");
            }
            if role == Role::Miss && !no_depth {
                crate::ambient::note_miss(MissNote::NotReady);
                // Once per program: what its tables hold, so one run names
                // the place of the rays' image and of the depth.
                static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                if seen.len() < 16 && !seen.contains(&p.name) {
                    seen.push(p.name.clone());
                    let held: Vec<String> = t
                        .used
                        .iter()
                        .filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv))
                        .map(|u| {
                            let at = (u.slot, u.table_offset_dwords);
                            match entry(u.kind, at) {
                                Some((d, _)) => format!(
                                    "{:?}{:?} {}x{} f{} dim{}{}",
                                    u.kind,
                                    at,
                                    d.Width,
                                    d.Height,
                                    d.Format.0,
                                    d.Dimension.0,
                                    if stencil_at(at) { " stencil" } else { "" }
                                ),
                                None => format!("{:?}{:?} -", u.kind, at),
                            }
                        })
                        .collect();
                    tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
                }
            }
            return false;
        };
        // (R32_UINT holding R9G9B9E5; R11G11B10_FLOAT; the probes' volume also
        // R16G16B16A16, typeless or float, not known which it is.)
        let format_ok = match role {
            Role::Resolve => of.Format.0 == 42,
            Role::Probes => matches!(of.Format.0, 26 | 9 | 10),
            _ => of.Format.0 == 26,
        };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        // The miss program's image is of half the picture's size, its depth
        // (32-bit) of the whole.
        let sizes = match role {
            Role::Miss => {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_FLOAT,
                    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                matches!(
                    seen.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_R32_FLOAT
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                ) && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            _ => (seen.Width, seen.Height) == (of.Width, of.Height),
        };
        if !format_ok || !sizes || volume != matches!(role, Role::Air | Role::Probes) {
            once!(?role, format = of.Format.0, id = "E-DRAW-NO-INDIRECT-STANDIN", "no stand-in for the indirect light: another image");
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }
        let ran = crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [seen.Width as u32, seen.Height],
        });
        if ran && role == Role::Miss {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        ran
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // `VICTORY_GPU_TIMING_LITE`: the kind and pipeline are all the sums
        // by command use; the rest of the text is most of a timed frame's cost.
        if crate::host::timing_light() {
            return text;
        }
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    /// For the frame listing, after a draw whose shader `VICTORY_LIST_SLOTS`
    /// names: the heap slots it will pick textures from by index, and what
    /// the title and the host hold there (one `~slot` line each), with the
    /// words they were read from (`~raw` lines, to decode offline what is
    /// not decoded here).
    ///
    /// Where the slots are, for the title's character shaders
    /// (a deferred ped program, from their native code): in the small
    /// buffers and constants of the draw's own table (every word of those
    /// that names a texture view gets a line); in the material record, at
    /// the byte offset the draw's constants (table 1, dword 56) hold at
    /// 0x1c, of the buffer at table 0, dword 160; and in the record at the
    /// byte offset the second root constant holds of the buffer at table 0,
    /// dword 688. A word that is a small number by chance and names a
    /// texture gets a line too.
    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                // A small buffer or constants: its words.
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                // A texture read through the table: the title slot it sits in.
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    /// Up to 512 bytes of title memory at `address` as hex words (a `~raw`
    /// line), and a `~slot` line for every word of them that names a
    /// texture view in `heap`.
    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    /// One `~slot` line: where the slot number was read (`from`, byte
    /// `at`), what the title's heap holds in slot `index` with the state
    /// of that texture ([`view_state`]), what the host slot was made from,
    /// and what the queue of textures picked by index knows of it.
    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    /// A mesh draw under `VICTORY_MESH_TEST=scissor` rasterises one pixel:
    /// the scissors before it (`on`), the title's after it.
    fn mesh_scissor(&self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = RECT { left: 0, top: 0, right: 1, bottom: 1 };
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else if !self.scissors.is_empty() {
            crate::draw::scissors(list, &self.scissors);
        }
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        self.window = None;
        self.proved_written();
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
            && match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}"), false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, x, &self.user);
                    }
                    // (The host takes 65,535 groups in a dimension: more is
                    // undefined there.)
                    if x > 65_535 {
                        once!(x, id = "E-GPU-DRAW-MESH-DISPATCH-MORE-GROUPS", "a mesh dispatch of more groups than the host takes: cut");
                    }
                    #[cfg(feature = "diagnostics")]
                    let stats = crate::pipeline::host_pipeline(self.pipeline as This).and_then(|p|
                        crate::indirect::stats::begin(list, p, crate::indirect::stats::Operation::Direct(x.min(65_535))));
                    // SAFETY: an open list with everything set.
                    if !null_gpu(true) {
                        unsafe { l6.DispatchMesh(x.min(65_535), 1, 1) };
                    }
                    #[cfg(feature = "diagnostics")]
                    list.end_mesh_stats(stats);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        crate::indirect::trace::direct(list, p, "mesh", [x, 1, 1], [x.min(65_535), 1, 1]);
                    }
                    self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            dropped_for(DropReason::Mesh);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// The walls trace (`crate::host::walls_trace`): one log line per
    /// frame with the draws of its main pass (four or more colour targets)
    /// by scissor rectangle, and how often each of the title's culling
    /// programs was dispatched. The title clips what it draws
    /// through a window or door to that opening's rectangle while it holds
    /// the camera to be in a room (run 182, frame 1529: 1,386 draws under
    /// `531 0 1789 1337`); in a launch without the room's walls the same
    /// shot has no such rectangle (run 187, frame 1414). The line shows
    /// the frame in which that changes.
    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        // the names, in the order of the hashes of `draw.cull` of the title's facts
        // (without them, or with another count, nothing is counted)
        const CULL: [&str; 9] =
            ["tree", "tree_imposter", "grass", "prop", "prop_nocull", "simple", "slod", "meshlet_args", "depth_pyramid_cpu_occlusion"];
        static HASHES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        let hashes = HASHES.get_or_init(|| victory_core::title::list("draw.cull"));
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{c}={n}"))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, h) in hashes.iter().take(CULL.len()).enumerate() {
                if p.stages.iter().any(|s| s.shader.is(h)) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// `VICTORY_TABLES_INPLACE`: whether the table of `group` at `table`, which holds constant
    /// buffers, is the title's own like a table without any, and its constant buffers are
    /// looked after (see [`State::constant_inplace`]). `false` (the table is made afresh as
    /// before): a shader that picks slots by a computed number, a table past the host heap's
    /// slots, or one of its constant buffers cannot be read where it lies.
    ///
    /// Bytes: a constant buffer stays where the title wrote it (title memory read in place,
    /// or the host copy in the card's memory, brought up to date at submission): no fill, no
    /// scratch, no copy of the slots' descriptors. Threads: a list thread, as `tables`.
    fn constants_inplace(&self, list: &HostList, group: &TableGroup, table: u64) -> bool {
        use crate::port_cbv::{count, inplace_count};
        // (Each way out is counted once: the census of what the tables made afresh were refused for.)
        let Some(heap) = self.heap_of(table) else {
            inplace_count(count::NO_HEAP);
            return false;
        };
        let Some(host) = heap.host() else {
            inplace_count(count::NO_HEAP);
            return false;
        };
        crate::port_cbv::slot_seen((table - heap.start) / 32, host.count());
        if heap.samplers() || !(table - heap.start).is_multiple_of(32) {
            inplace_count(count::SAMPLERS);
            return false;
        }
        if !group.indexed.is_empty() {
            inplace_count(count::INDEXED);
            return false;
        }
        if group.named.is_none() {
            inplace_count(count::UNNAMED);
            return false;
        }
        if group.needs_snapshot(heap, host.count(), table) {
            inplace_count(count::PAST_HOST);
            return false;
        }
        let kept = group.entries.iter().filter(|u| u.kind == ResourceType::Cbv).all(|u| {
            let handle = table + u64::from(u.table_offset_dwords) * 4;
            heap.index(handle).is_some_and(|index| Self::constant_inplace(list, host, index, handle))
        });
        if !kept {
            inplace_count(count::ENTRY);
        }
        kept
    }

    /// One constant buffer of a table kept in place: the title's slot `index` (its record at
    /// `handle`) is made as the raw twin of the buffer's bytes in their host copy (once per
    /// record: `HostHeap::mirror`), and the list brings those bytes up to date when it is
    /// submitted, as it does for the range of any buffer view. Where the bytes are, who reads
    /// them: title memory in place or the host copy's card side (written at submission, before
    /// the list runs), read by the shaders of the draw through the twin; one hop, as a buffer
    /// view's. The list notes the range ([`HostList::note_inplace`]): a later write of its own
    /// to it has the recording made anew without the switch.
    fn constant_inplace(list: &HostList, host: &crate::descriptor::host::HostHeap, index: u32, handle: u64) -> bool {
        use crate::port_cbv::{count, inplace_count};
        // SAFETY: a descriptor slot in title memory.
        let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
        // (`descriptor::view` below tells `thin` the record was read.)
        let key = {
            let mut h = RecordHash(std::ptr::from_ref(host) as u64);
            h.add([words[0], words[1], words[2] ^ index.rotate_left(20)]);
            h.0
        };
        let stamp = ready_stamp(list);
        if INPLACE_SEEN.with(|m| {
            let m = m.borrow();
            m.0 == stamp && m.1.contains_key(&key)
        }) {
            inplace_count(count::MEMO);
            inplace_count(count::CONSTANTS);
            return true;
        }
        // The record's view, looked at before the slot is made from it: a constant that cannot be
        // in place must not get the slot's own copy of its bytes ([`make`]'s `exact`).
        let Some(View::Constant(address, size)) = crate::descriptor::view(handle).filter(|v| matches!(v, View::Constant(_, s) if *s > 0)) else {
            inplace_count(count::NOT_VIEW);
            return false;
        };
        let Some(shadow) = crate::shadow::find(address, u64::from(size)) else {
            inplace_count(count::NOT_CARD);
            return false;
        };
        // What is read without a fill: title memory in place, or a copy in the card's memory
        // (not one in the PC's memory, which a view would read over the bus).
        if !(shadow.in_place() || shadow.carded()) {
            inplace_count(count::NOT_CARD);
            return false;
        }
        // What the shaders read: the slot's raw twin where the host has twins (made on 16 bytes
        // inside the copy), else the slot's constant buffer view, which starts on 256 bytes of
        // the copy and is read in whole 256s up to the copy's end.
        let raw = crate::port_cbv::on() && victory_shader::emit::raw_views() != 0;
        if !raw {
            if !shadow.gpu(address).is_multiple_of(256) || shadow.left(address) < u64::from(size).next_multiple_of(256) {
                inplace_count(count::UNALIGNED);
                return false;
            }
            inplace_count(count::ALIGNED_SEEN);
        }
        if host.mirror(index, handle, true).is_none() {
            inplace_count(count::NOT_VIEW);
            return false;
        }
        if raw && !host.twin_shown(index) {
            inplace_count(count::NO_TWIN);
            return false;
        }
        if !list.note_inplace(address as usize, size as usize) {
            inplace_count(count::WRITTEN);
            return false;
        }
        if !shadow.in_place() {
            crate::declare::constants_read(address as usize);
            shadow.refresh(list, address, u64::from(size));
        }
        host.slot_tabled(index);
        // (The stamp as it is now: what the refresh changed itself need not be done again.)
        let stamp = ready_stamp(list);
        INPLACE_SEEN.with(|m| {
            let mut m = m.borrow_mut();
            if m.0 != stamp {
                m.0 = stamp;
                m.1.clear();
            }
            if m.1.len() < READY_MOST {
                m.1.insert(key, ());
            }
        });
        inplace_count(count::CONSTANTS);
        true
    }

    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        // `VICTORY_TABLE_ENTRY_ONCE`: this entry, made and brought up to date
        // in this list at this epoch from the same record, is not gone
        // through again (see [`EntryOnce`]).
        let once = entry_once() && matches!(u.kind, ResourceType::Srv | ResourceType::Cbv);
        let tested = TESTED_DEPTH.get();
        let mut spot = None;
        if once {
            // SAFETY: a descriptor slot in title memory.
            let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
            crate::list::thin::looked_at(handle, words);
            let spot_now = (std::ptr::from_ref(host) as usize, index, u.kind, words, tested.0);
            let stamp = ready_stamp(list);
            let hit = ENTRY_ONCE.with(|m| {
                let m = m.borrow();
                if m.stamp != stamp {
                    return None;
                }
                m.seen.get(&entry_key(&spot_now)).filter(|(s, _)| *s == spot_now).map(|(_, d)| *d)
            });
            if let Some(depth) = hit {
                if depth {
                    TESTED_DEPTH.set((tested.0, true));
                }
                return;
            }
            spot = Some(spot_now);
        }
        let mirrored = if victory_shader::emit::root_cbv() {
            host.mirror_listed(self.recording, index, handle)
        } else {
            host.mirror(index, handle, true)
        };
        if let Some(view) = mirrored {
            let deferred_before = spot.is_some() && crate::residency::take_staging_deferred();
            if spot.is_some() {
                TESTED_DEPTH.set((tested.0, false));
            }
            readable(list, u.kind, &view);
            // Up to date by this draw: not the texture pass's to make.
            if crate::descriptor::host::is_texture_view(&view) {
                host.texture_slot_tabled(index, true);
            } else {
                host.slot_tabled(index);
            }
            if let Some(spot) = spot {
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((tested.0, tested.1 || depth));
                let deferred = crate::residency::take_staging_deferred();
                if deferred_before || deferred {
                    crate::residency::note_staging_deferred();
                } else {
                    // (The stamp as it is now: what this changed itself it
                    // need not do again.)
                    let stamp = ready_stamp(list);
                    ENTRY_ONCE.with(|m| {
                        let mut m = m.borrow_mut();
                        if m.stamp != stamp {
                            m.stamp = stamp;
                            m.seen.clear();
                        }
                        if m.seen.len() < READY_MOST {
                            m.seen.insert(entry_key(&spot), (spot, depth));
                        }
                    });
                }
            }
        }
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        let mut fresh = [0u64; 4];
        // `VICTORY_TABLES_INPLACE`: the tables with constant buffers that are the title's own.
        let mut inplace = [0u64; 4];
        let inplace_on = tables_inplace();
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        for group in &plan.groups {
            let slot = group.slot;
            let kept = inplace_on
                && group.has_cbv
                && match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.constants_inplace(list, group, table),
                    _ => false,
                };
            if kept {
                inplace[usize::from(slot / 64)] |= 1u64 << (slot % 64);
                crate::port_cbv::inplace_count(crate::port_cbv::count::TABLES);
            } else if inplace_on && group.has_cbv {
                crate::port_cbv::inplace_count(crate::port_cbv::count::REFUSED_TABLES);
            }
            let needs_snapshot = (group.has_cbv && !kept)
                || match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.heap_of(table).is_some_and(|heap| {
                        heap.host()
                            .is_some_and(|host| group.needs_snapshot(heap, host.count(), table))
                    }),
                    _ => false,
                };
            if needs_snapshot {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            }
        }
        for &(g, e) in &plan.direct {
            let group = &plan.groups[g];
            if !selected_slot(&fresh, group.slot) {
                // (The constant buffers of a table kept in place were looked after already.)
                if group.entries[e].kind == ResourceType::Cbv && selected_slot(&inplace, group.slot) {
                    continue;
                }
                self.table_entry(list, &group.entries[e], compute);
            }
        }
        let mut made = Few::default();
        for group in &plan.groups {
            let slot = group.slot;
            if !selected_slot(&fresh, slot) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let entries = &group.entries;
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                continue;
            }
            let Some(host) = heap.host() else {
                continue;
            };
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| {
                    let constant = self.user_value(
                        compute,
                        index.constant_slot,
                        RootType::Constants,
                        index.constant_dword,
                    );
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                })
                .collect();
            selected.sort_unstable();
            selected.dedup();
            let n = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, id = "E-GPU-DRAW-FRESH-DESCRIPTOR-TABLE-EXCEEDS", "fresh descriptor table exceeds the available span");
                continue;
            }
            // The table and what its entries hold (record words).
            let wanted = match group.named {
                Some(bits) if n <= 64 && table_named() => selected.iter().fold(bits, |bits, &k| bits | 1 << k),
                _ => u64::MAX,
            };
            // `VICTORY_TABLE_KEY_WANTED=1` (off by default; live with `VICTORY_AB`): with
            // `VICTORY_TABLE_NAMED` a table is made of the `wanted` slots only, so what the
            // other slots hold (stale records the title left in them, none of them read) cannot
            // change the table and is left out of its key: the same table seen again with
            // other words in a slot nothing reads is the table made already, not another range
            // of dynamic slots. Slots past 64, or a shader that computes its slots (`wanted`
            // all ones), are hashed whole as before.
            let key_slots = if wanted != u64::MAX && key_wanted() { wanted } else { u64::MAX };
            // `VICTORY_TABLE_WORDS_REUSE=1` (off by default, live with `VICTORY_AB`): keep the 12-byte
            // records read while hashing the table key (for slots < 64) so the slot loop avoids
            // re-reading title memory, skips `make_listed_with` for inline CBV records, and keys
            // `fresh_tables` `known.ready` by `(wanted, TESTED_DEPTH)` instead of `plan_ptr`.
            let reuse_words = crate::toggled_off!("VICTORY_TABLE_WORDS_REUSE");
            let mut table_words = [[0u32; 3]; 64];
            let mut table_words_mask = 0u64;
            let key = {
                let mut h = RecordHash::default();
                if key_slots != u64::MAX {
                    h.add([key_slots as u32, (key_slots >> 32) as u32, 0]);
                }
                for k in (0..n).filter(|&k| key_slots >> k & 1 != 0) {
                    let at = table + u64::from(k) * 32;
                    // SAFETY: a descriptor slot in title memory.
                    let words = unsafe { (crate::native_r2::seen(at) as *const [u32; 3]).read_unaligned() };
                    if wanted >> k.min(63) & 1 != 0 {
                        crate::list::thin::looked_at(at, words);
                    }
                    if reuse_words && k < 64 {
                        table_words[k as usize] = words;
                        table_words_mask |= 1u64 << k;
                    }
                    h.add(words);
                }
                (table, n, h.0)
            };
            // `VICTORY_TABLE_FILL=1`: what the title's fill said of this table against what
            // this pass reads of it (`crate::table_fill`).
            if victory_core::table_fill::on() {
                let named = entries.iter().map(|u| (u.table_offset_dwords / 8, Some(u.kind)));
                let picked = selected.iter().map(|&k| (k, None));
                crate::table_fill::census(table, named.chain(picked), self.fresh_tables.contains_key(&key));
            }
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = if reuse_words && selected.is_empty() && !group.has_uav {
                (wanted as usize, 0, false, TESTED_DEPTH.get().0)
            } else {
                (std::ptr::from_ref(plan) as usize, plan.direct.len(), STORES.get(), TESTED_DEPTH.get().0)
            };
            // (The slots to make: all the reader wants, or those of them a table made already lacks.)
            let mut fill = wanted;
            let mut there = None;
            let written = if cbv_snapshots() { list.writes_recorded() } else { 0 };
            // The title's copies recorded since may have written its constant
            // buffers: then this reader gets a table of its own, whose bytes are
            // taken after them.
            if let Some(known) = self.fresh_tables.get_mut(&key)
                && known.written != written
            {
                let made = known.made;
                let constants = (0..n).filter(|&k| k >= 64 || made >> k & 1 != 0).filter_map(|k| {
                    match crate::descriptor::view(table + u64::from(k) * 32) {
                        Some(View::Constant(address, size)) => Some((address as usize, size as usize)),
                        _ => None,
                    }
                });
                if list.written_over(known.written, constants) {
                    CBV_SNAPSHOTS[0].fetch_add(1, Ordering::Relaxed);
                    self.fresh_tables.remove(&key);
                } else {
                    known.written = written;
                }
            }
            if let Some(known) = self.fresh_tables.get_mut(&key) {
                let first = known.first;
                fill = if n <= 64 { wanted & !known.made & (u64::MAX >> (64 - n)) } else { 0 };
                known.made |= fill;
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && fill == 0
                    && known.epoch == list.epoch()
                    && let Some((_, depth)) = known.ready.iter().find(|(r, _)| *r == reader)
                {
                    if *depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = crate::descriptor::view(handle) {
                        readable(list, u.kind, &view);
                    }
                }
                for &k in &selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_tables.get_mut(&key) {
                    // (The epoch as it is now: what this changed itself it
                    // need not do again.)
                    let epoch = list.epoch();
                    if known.epoch != epoch {
                        known.epoch = epoch;
                        known.ready.clear();
                    }
                    if known.ready.len() < 16 {
                        known.ready.push((reader, depth));
                    }
                }
                if fill == 0 {
                    made.push((slot, first * 32));
                    continue;
                }
                there = Some(first);
            }
            // `VICTORY_LT_CENSUS=1` (off by default, was `VICTORY_LT_NO_CENSUS`, which
            // ran it by default; live with `VICTORY_AB`, `ab` builds only, the census
            // does not exist in the others): the census of the tables made (atomics on
            // lines every list thread writes, a hash of each table's records and a
            // mutex of 64 with a SipHash map in `table_seen`) is taken only when asked
            // for, so a measuring build pays what a release build pays (the sampled
            // profile of the six list threads, us5-1130-1202, had the map's insert and
            // the locks in `tables`). Nothing reads it but the stats line (its
            // "tables made" numbers read 0 without it); the tables made are the same.
            #[cfg(feature = "ab")]
            if crate::asked_for!("VICTORY_LT_CENSUS") {
                TABLES_MADE[0].fetch_add(u64::from(there.is_none()), Ordering::Relaxed);
                TABLES_MADE[1].fetch_add(if there.is_none() { u64::from(n) } else { 0 }, Ordering::Relaxed);
                let made = if n <= 64 { (fill & (u64::MAX >> (64 - n))).count_ones() } else { n };
                TABLES_MADE[2].fetch_add(u64::from(made), Ordering::Relaxed);
                if there.is_none() {
                    TABLES_OF[usize::from(!group.has_cbv)].fetch_add(1, Ordering::Relaxed);
                    let (mut h, mut constants) = (RecordHash::default(), 0);
                    for k in (0..n).filter(|&k| k >= 64 || group.named.unwrap_or(u64::MAX) >> k & 1 != 0) {
                        if group.entry(k).is_some_and(|u| u.kind == ResourceType::Cbv) {
                            constants += 1;
                            continue;
                        }
                        let at = table + u64::from(k) * 32;
                        // SAFETY: a descriptor slot in title memory.
                        h.add(unsafe { (crate::native_r2::seen(at) as *const [u32; 3]).read_unaligned() });
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    table_seen(h.0 ^ u64::from(n), constants, !group.indexed.is_empty());
                    #[cfg(feature = "diagnostics")]
                    let _ = (h, constants);
                }
            }
            let first = match there {
                Some(first) => first,
                None => {
                    let Some(first) = host.dynamic_waiting(n) else {
                        // No room: the draw must not run with the title's own
                        // offsets (slots never made for it); `bind` drops it.
                        made.push((slot, u32::MAX));
                        continue;
                    };
                    self.fresh_tables.insert(key, FreshTable { first, made: wanted, epoch: 0, ready: Vec::new(), written });
                    self.dynamic
                        .push((std::ptr::from_ref(heap) as usize, host.id(), first, n));
                    first
                }
            };
            // `VICTORY_TABLE_PREFETCH`: the state of the slots this table fills, asked for ahead.
            if crate::descriptor::host::table_prefetch() {
                host.warm_run(first, n);
            }
            // The title's own slots of this table: what the draw reads of
            // them it brings up to date here, in the dynamic slots.
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names.)
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            let list_views = crate::descriptor::host::list_views();
            let mut owned_batch;
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            // `VICTORY_DESCRIPTOR_FAST`: the table's descriptor copies gather
            // in `batch` and go out as runs after the loop, and a constant
            // buffer view of a title copy is made from what the copy knows
            // of its buffer (idea from the RAZDA4A-XEN fork).
            let fast = crate::descriptor::host::descriptor_fast();
            // `VICTORY_TABLE_LEAN` gathers them too, in the batch the list keeps.
            let lean = crate::descriptor::host::table_lean();
            let mut batch = if fast || lean {
                if lean {
                    self.copies.clear();
                    Some(&mut self.copies)
                } else {
                    // (A batch of its own, as `VICTORY_DESCRIPTOR_FAST` alone has made it.)
                    owned_batch = crate::descriptor::host::CopyBatch::new();
                    Some(&mut owned_batch)
                }
            } else {
                None
            };
            // `VICTORY_CBV_FAST`, read once for the table (a flip never
            // splits it), and the scratch chunk's buffer its slots share.
            let cbv_fast = crate::descriptor::host::cbv_fast();
            let mut scratch_cache: Option<(ID3D12Resource, u64)> = None;
            // `VICTORY_TABLE_REST`: what this table holds but constant buffers, looked for among
            // the tables of the list made before (see [`Rest`]). The key says the table's size,
            // which slots are made and which of them are constant buffers, and what the others
            // hold: not where the table lies (the title gives each draw a ring of its own).
            let rest_key = (there.is_none()
                && fill == wanted
                && n <= 64
                && selected.is_empty()
                && !group.has_uav
                && list_views
                && table_rest()
                && crate::descriptor::host::lists_hold()
                && ready_once())
            .then(|| {
                let mut h = RecordHash::default();
                h.add([n, wanted as u32, (wanted >> 32) as u32]);
                h.add([group.cbv_bits as u32, (group.cbv_bits >> 32) as u32, 0]);
                for k in (0..n).filter(|&k| fill >> k & 1 != 0 && group.cbv_bits >> k & 1 == 0) {
                    // SAFETY: a descriptor slot in title memory.
                    h.add(unsafe { (crate::native_r2::seen(table + u64::from(k) * 32) as *const [u32; 3]).read_unaligned() });
                }
                h.0
            });
            let tested_now = TESTED_DEPTH.get().0;
            let mut rest_done = 0u64;
            if let Some(key) = &rest_key
                && let Some(r) = self.rests.get(key)
                && r.recording == recording
                && r.epoch == list.epoch()
                && r.tested == tested_now
                && r.n == n
                && r.wanted == wanted
                && let Some(run) = self.rest_slots.get(r.first as usize..(r.first + r.len) as usize)
                && host.listed_run_write(recording, r.views, run, first, batch.as_deref_mut())
            {
                rest_done = r.mask;
                // The title's slots of this table, one for each texture the run shows: told as the
                // table's, and made in place (what a slot does the first time it is made in a
                // list, `listed.tabled` below), since this table's slots are not the other's.
                if let Some(title) = title_first {
                    for s in run.iter().filter(|s| s.texture) {
                        host.texture_slot_tabled(title + u32::from(s.k), true);
                        host.mirror_after(list, title + u32::from(s.k), table + u64::from(s.k) * 32);
                    }
                }
                if r.depth {
                    TESTED_DEPTH.set((tested_now, true));
                }
                REST_USED[0].fetch_add(1, Ordering::Relaxed);
                REST_USED[1].fetch_add(u64::from(r.mask.count_ones()), Ordering::Relaxed);
            }
            // (Slots of a first such table that a later one may take: with the epoch they were
            // up to date at, in the list's scratch.)
            let harvesting = rest_key.is_some() && rest_done == 0;
            if harvesting {
                self.rest_harvest.clear();
            }
            let mut harvest_depth = false;
            let views_now = if harvesting { crate::descriptor::host::views_gen(recording) } else { 0 };
            // The whole range: a shader may index past the entries its
            // used-resource list names (descriptor arrays).
            for k in (0..n).filter(|&k| k >= 64 || fill >> k & 1 != 0) {
                if k < 64 && rest_done >> k & 1 != 0 {
                    continue;
                }
                let index = first + k;
                let cached = (reuse_words && k < 64 && table_words_mask >> k & 1 != 0).then(|| table_words[k as usize]);
                let inline_cbv = cached.and_then(crate::descriptor::inline_constant);
                // A view this list has made before: its descriptor copied,
                // and nothing more if nothing changed in the list since.
                if list_views
                    && inline_cbv.is_none()
                    && let Some(words) = match cached {
                        Some(w) => crate::descriptor::is_view_tag(w).then_some(w),
                        None => crate::descriptor::record_at(table + u64::from(k) * 32),
                    }
                    && let Some(mut listed) = host.make_listed_with(recording, words, index, batch.as_deref_mut(), Some(&mut self.holds))
                {
                    let kind = group
                        .entry(k)
                        .map(|u| u.kind)
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = TESTED_DEPTH.get();
                        if kind == ResourceType::Srv && listed.ready.0 == list.epoch() && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some(view) = crate::descriptor::host::listed_view(recording, words) {
                            let _ = crate::residency::take_staging_deferred();
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                        }
                    }
                    // (Told once per record and recording; with
                    // `VICTORY_TABLED_REREAD=1` also of a slot the queue
                    // holds again since: written after its first read.)
                    if let Some(title) = title_first
                        && listed.texture
                        && (listed.tabled != Some((title + k, kind.is_some()))
                            || (crate::descriptor::host::tabled_reread()
                                && kind.is_some()
                                && host.texture_slot_queued(title + k)))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, listed);
                    }
                    if harvesting
                        && k < 64
                        && kind == Some(ResourceType::Srv)
                        && listed.ready.1 == tested_now
                        && listed.place.views == views_now
                        && views_now != 0
                    {
                        self.rest_harvest.push((
                            crate::descriptor::host::ListedSlot { k: k as u8, texture: listed.texture, place: listed.place },
                            listed.ready.0,
                        ));
                        harvest_depth |= listed.ready.2;
                    }
                    continue;
                }
                let used = group.entry(k);
                let resolved = match inline_cbv {
                    Some((address, size)) => Some(View::Constant(address, size)),
                    None => match cached {
                        Some(w) => crate::descriptor::is_view_tag(w)
                            .then(|| crate::descriptor::view_at(w[1], w[2]))
                            .flatten(),
                        None => crate::descriptor::view(table + u64::from(k) * 32),
                    },
                };
                match resolved {
                    Some(View::Constant(address, size)) => {
                        // A constant view of a piece (`crate::pieces`): the card reads its buffer. Off 256 bytes
                        // of it, bytes no program was declared to write are read from the system copy below,
                        // and written ones are moved on the card.
                        if crate::pieces::holds(address, u64::from(size))
                            && let Some(shadow) = crate::shadow::find(address, u64::from(size))
                        {
                            let gpu = shadow.gpu(address);
                            if gpu.is_multiple_of(256) && shadow.left(address) >= u64::from(size).next_multiple_of(256) {
                                shadow.refresh(list, address, u64::from(size));
                                host.constant_at(index, &shadow.buffer, gpu, size);
                                continue;
                            }
                            if crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants).is_none()
                                && let Some((buffer, gpu)) = list.card_fill_any(&shadow, address, u64::from(size))
                            {
                                host.constant_at(index, &buffer, gpu, size);
                                continue;
                            }
                        }
                        // Renderer port 5: title memory in place is the
                        // card's to read where it is; nothing is copied.
                        if crate::port_cbv::in_place_on() {
                            match crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) {
                                Some(shadow) => {
                                    let known = if fast { shadow.view_known(address) } else { None };
                                    if host.constant_raw_at_known(index, &shadow.buffer, shadow.gpu(address), size, known) {
                                        crate::port_cbv::in_place(size);
                                        continue;
                                    }
                                    crate::port_cbv::copied(false);
                                }
                                None => crate::port_cbv::copied(true),
                            }
                        }
                        // Constants in the card's own memory (`crate::native_r2`)
                        // that the raw twin did not take (the port is off, or
                        // not on 16 bytes): moved on the card into a buffer of
                        // ours, not read on the CPU across the bus.
                        if let Some((buffer, gpu)) = list.card_fill_at(address, u64::from(size)) {
                            if crate::descriptor::host::card_held() {
                                host.constant_held_at(index, &buffer, gpu, size);
                            } else {
                                host.constant_at(index, &buffer, gpu, size);
                            }
                            continue;
                        }
                        // `VICTORY_CBV_FAST`: the chunk's buffer is the table's
                        // loop's, not cloned for each slot.
                        let owned;
                        let (buffer, gpu, to, base) = if cbv_fast {
                            let Some((gpu, to, base)) = list.scratch_cached(u64::from(size), &mut scratch_cache) else {
                                host.make_null(index);
                                continue;
                            };
                            let Some((buffer, _)) = scratch_cache.as_ref() else {
                                host.make_null(index);
                                continue;
                            };
                            (buffer, gpu, to, Some(base))
                        } else {
                            let Some((buffer, gpu, to, base)) = (if fast {
                                list.scratch_held_based(u64::from(size)).map(|(b, g, t, base)| (b, g, t, Some(base)))
                            } else {
                                list.scratch_held(u64::from(size)).map(|(b, g, t)| (b, g, t, None))
                            }) else {
                                host.make_null(index);
                                continue;
                            };
                            owned = buffer;
                            (&owned, gpu, to, base)
                        };
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        // Inside a title buffer whose host copy is in the
                        // card's memory: read there (`port_cbv::card_on`).
                        if crate::port_cbv::card_on()
                            && let Some(shadow) = crate::shadow::peek(address, u64::from(size)).filter(|s| s.carded())
                            && host.constant_raw_at_known(
                                index,
                                &shadow.buffer,
                                shadow.gpu(address),
                                size,
                                if fast { shadow.view_known(address) } else { None },
                            )
                        {
                            crate::declare::constants_read(address as usize);
                            shadow.refresh(list, address, u64::from(size));
                            list.defer_constants_viewed(to, address as *const u8, slot, shadow, (buffer.clone(), gpu, size));
                            continue;
                        }
                        list.defer_constants(to, address as *const u8, size as usize, slot);
                        match base {
                            Some(base) if cbv_fast => host.constant_made_held(index, buffer, gpu, size, base),
                            _ => {
                                if let Some(old) = host.constant_made_from(index, buffer, gpu, size, base) {
                                    crate::host::retire_resource(old);
                                }
                            }
                        }
                    }
                    Some(view) => {
                        host.make_at(index, &view);
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        if let Some(kind) = kind {
                            readable(list, kind, &view);
                        }
                        // The title's slot is a table's: out of the queue
                        // of textures picked by index if the draw read it
                        // (its texture is up to date now), and made in
                        // place as the texture pass would have made it,
                        // for a shader that picks it by index all the same.
                        if let Some(title) = title_first
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some());
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                    }
                    None => {
                        host.make_null(index);
                        if used.is_some() {
                            once!(slot, id = "E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW", "a table entry without a view");
                            if missing_view_details_on() {
                                static SEEN: std::sync::Mutex<Vec<(usize, u8, u32)>> = std::sync::Mutex::new(Vec::new());
                                let first = {
                                    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                                    first_missing_view_detail(&mut seen, (self.pipeline, slot, k))
                                };
                                if first {
                                    let shaders = crate::pipeline::host_pipeline(self.pipeline as This)
                                        .map(|p| {
                                            p.stages
                                                .iter()
                                                .map(|s| format!("{}:{}", s.shader.stage, s.shader.hash))
                                                .collect::<Vec<_>>()
                                                .join(",")
                                        })
                                        .unwrap_or_else(|| "host pipeline unavailable".to_owned());
                                    tracing::warn!(
                                        id = "E-GPU-DRAW-MISSING-VIEW-DETAILS",
                                        frame = crate::frame::current(),
                                        pipeline = format_args!("{:#x}", self.pipeline),
                                        root_slot = slot,
                                        descriptor_offset = k,
                                        table = format_args!("{table:#x}"),
                                        source = if cached.is_some() { "cached words" } else { "title descriptor" },
                                        kind = ?used.map(|u| u.kind),
                                        shaders = %shaders,
                                        "a shader-declared descriptor was unresolved (host null view retained); diagnostic identity, not proof of a black-skin cause"
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if let Some(batch) = batch {
                host.flush_copies(batch);
            }
            if let (Some(key), true) = (rest_key, harvesting) {
                // Only what was up to date at the epoch the list is at now.
                let epoch = list.epoch();
                if self.rests.len() < READY_MOST && self.rest_harvest.iter().any(|(_, ready)| *ready == epoch) {
                    let first = self.rest_slots.len() as u32;
                    let mut mask = 0u64;
                    for (s, ready) in &self.rest_harvest {
                        if *ready == epoch {
                            mask |= 1 << s.k;
                            self.rest_slots.push(*s);
                        }
                    }
                    let len = self.rest_slots.len() as u32 - first;
                    self.rests.insert(
                        key,
                        Rest { recording, views: views_now, epoch, tested: tested_now, n, wanted, depth: harvest_depth, mask, first, len },
                    );
                }
            }
            made.push((slot, first * 32));
        }
        made
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// The bound draw's meshes if it is one of the title's UI meshes: its
    /// pipeline reads vertices of a colour, a word and a position (`aux`
    /// bytes, `crate::prompts`), and one constant buffer view; with the
    /// view, and the width of the first viewport.
    pub(crate) fn ui_mesh(&self) -> Option<UiMesh> {
        thread_local! {
            static KNOWN: std::cell::RefCell<std::collections::HashMap<usize, bool>> = Default::default();
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let key = p.pso.as_raw() as usize;
        let is_ui = KNOWN.with(|k| {
            *k.borrow_mut().entry(key).or_insert_with(|| {
                const FORMATS: [(u32, u32, u32); 3] = [(0, 0, 28), (0, 4, 28), (0, 8, 16)];
                p.inputs.len() == 3
                    && p.inputs.iter().zip(FORMATS).all(|(i, f)| (i.slot, i.offset, i.format) == f && !i.per_instance)
            })
        });
        if !is_ui || self.vertex[0].stride != 16 || self.index.format != 57 {
            return None;
        }
        let cbv = self.constant_views().into_iter().next()?;
        let width = self.viewports.first().map_or(1920.0, |v| v.Width.max(1.0));
        Some(UiMesh { vertex: self.vertex[0], index: self.index, cbv, width })
    }

    #[cfg(feature = "diagnostics")]
    /// The vertex buffer of slot 0, the index buffer, and the bound
    /// pipeline's vertex and pixel shader hashes (empty: no host pipeline).
    pub(crate) fn mesh_inputs(&self) -> (VertexView, IndexView, [String; 2], Vec<(u32, u32, u32)>) {
        let hashes = crate::pipeline::host_pipeline(self.pipeline as This)
            .map(|p| {
                let of = |stage: &str| p.stages.iter().find(|s| s.shader.stage == stage).map(|s| s.shader.hash.clone());
                [of("vertex").unwrap_or_default(), of("pixel").unwrap_or_default()]
            })
            .unwrap_or_default();
        let inputs = crate::pipeline::host_pipeline(self.pipeline as This)
            .map(|p| p.inputs.iter().map(|i| (i.slot, i.offset, i.format)).collect())
            .unwrap_or_default();
        (self.vertex[0], self.index, hashes, inputs)
    }

    /// The constant buffer views the bound pipeline's stages read through
    /// their tables, in the stages' order: title address and size.
    pub(crate) fn constant_views(&self) -> Vec<(u64, u32)> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            for u in &stage.translated().used {
                if u.kind != ResourceType::Cbv || u.root != RootType::Table {
                    continue;
                }
                if let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot))
                    && let Some(View::Constant(address, size)) =
                        crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4)
                {
                    out.push((address, size));
                }
            }
        }
        out
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let count = if rects { expanded_rect_vertices(vertices) } else { Some(vertices) };
        let ran = ready && count.is_some() && (!rects || self.rectangles(list, vertices, first));
        if let Some(count) = count.filter(|_| ran) {
            // Rectangles were expanded into their own vertex buffers.
            let from = if rects { 0 } else { first };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            let frontend = if count == 3 && instances == 1 { self.frontend_place() } else { None };
            if let Some((viewport, scissor)) = &frontend {
                viewports(list, &[*viewport]);
                if let Some(rect) = scissor {
                    scissors(list, &[*rect]);
                }
            }
            // SAFETY: an open list with everything set.
            if !null_gpu(true) {
                unsafe {
                    list.list
                        .DrawInstanced(count, instances, from, first_instance)
                };
            }
            if let Some((_, scissor)) = &frontend {
                viewports(list, &self.viewports);
                // interface_band only answers with a scissor when the title set one
                if scissor.is_some() {
                    scissors(list, &self.scissors);
                }
            }
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            dropped_for(DropReason::Draw);
            self.note_unbuilt("draw", [vertices, instances, 1]);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// With frame generation (`crate::streamline`), before a draw into one
    /// colour target without depth: if the target is one the title presents,
    /// the draw is told there, where the colour without the interface is
    /// copied in front of the title's interface composite. `triangle`: one
    /// triangle, one instance (the composite's shape). Only copies and
    /// barriers are recorded; the target is moved back to a render target by
    /// the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::streamline::before_target_draw(list, target as This, p, triangle);
    }

    /// With `VICTORY_PIPELINE_PIECES=1`: names once per pipeline from pieces
    /// what its dropped draw or dispatch (`what`, with its counts) was aimed
    /// at, when it has no host pipeline: the topology and every target's
    /// size and format, and whether the target is a texture the title
    /// presents. A scene composite that was lost shows as a presented
    /// target of the output's size drawn with one triangle.
    fn note_unbuilt(&self, what: &str, n: [u32; 3]) {
        if !crate::pipeline::pieces::enabled() || crate::pipeline::host_pipeline(self.pipeline as This).is_some() {
            return;
        }
        crate::pipeline::note_unbuilt(self.pipeline as This, || {
            let targets: Vec<String> = self
                .targets
                .iter()
                .map(|&t| match crate::resource::host_resource(t as This) {
                    Some(texture) => {
                        // SAFETY: `texture` is a live host resource held by its title resource.
                        let d = unsafe { texture.GetDesc() };
                        format!(
                            "{}x{} format {} presented {}",
                            d.Width,
                            d.Height,
                            d.Format.0,
                            crate::streamline::presented(texture)
                        )
                    }
                    None => "no host texture".to_owned(),
                })
                .collect();
            format!(
                "{what} {}x{}x{}, topology {}, depth {}, targets [{}]",
                n[0],
                n[1],
                n[2],
                self.topology,
                self.depth != 0,
                targets.join("; ")
            )
        });
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Width, height and format of the draw's one render target, as the title made it (`crate::resource::texture_kind`, from our record of the title's description: no GetDesc, so it is cheap per draw); `None` for no target, several, or a buffer.
    fn single_target_kind(&self) -> Option<(u64, u32, u32)> {
        let &[target] = self.targets.as_slice() else {
            return None;
        };
        crate::resource::texture_kind(target as This)
    }

    /// whether the bound pipeline's one-triangle draw is the title's interface composite.
    /// `Some(true)`: the title's own hashes (`crate::streamline::interface_composite`, all of
    /// which must be among the stages), trusted as before.
    /// `Some(false)`: by shape (`HostPipeline::over`) when the draw's one target is the
    /// output's size (`output_sized` with `crate::dxgi::display_size()`).
    /// `None`: anything else.
    /// a shape fits more than the composite (a layer blended over another inside the
    /// interface's own target), and the presented texture is not known at draw time (the
    /// present learns it, in queue.rs and pipeline/host.rs), so the shape also has to draw
    /// into a target of the output's size. the output's format is not known here either;
    /// `name_taken` logs the taken target's size and format so a run shows whether it would
    /// tell them apart. a shape-only draw that fails the target says so once, with the
    /// target's kind, so a run explains a band that never fired.
    fn interface_composite(&self, pipeline: &HostPipeline) -> Option<bool> {
        let hashes = crate::streamline::interface_composite();
        let stock = !hashes.is_empty() && hashes.iter().all(|hash| pipeline.stages.iter().any(|stage| stage.shader.is(hash)));
        if stock {
            return Some(true);
        }
        if !pipeline.over {
            return None;
        }
        let kind = self.single_target_kind();
        let output = crate::dxgi::display_size();
        if output_sized(kind, output) {
            return Some(false);
        }
        static WHY: std::sync::Once = std::sync::Once::new();
        WHY.call_once(|| {
            tracing::info!(
                pipeline = %pipeline.name,
                target = ?kind,
                output = ?output,
                "a one-triangle draw of the interface composite's shape draws into a target that is not the output's size, so it is left alone (a layer blended inside the interface's own target); target is width, height, format"
            )
        });
        None
    }

    /// With a 1440p output (`VICTORY_NATIVE_1440P=1`, set by the runner when
    /// it patches the image for it): the frontend's last triangle is drawn
    /// in output pixels, but some screens project it against the legacy
    /// 3840x2160 canvas; for that draw the viewport is the canvas, so that
    /// the projection lands on the output-sized target. The scissor and target
    /// stay output-sized. The draw is found by the title's hashes or by the
    /// composite's shape (`interface_composite`), the same draw
    /// `interface_band` places. From DexNom's fork (`State::native_frontend_viewport`,
    /// GPL-3.0-or-later).
    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var("VICTORY_NATIVE_1440P").as_deref() == Ok("1"))
            || self.depth != 0
        {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        // the output size, not a literal: a wide output (VICTORY_DISPLAY_WIDE)
        // makes the title's viewport that wide too
        let (out_w, out_h) = crate::dxgi::display_size();
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, out_w as f32, out_h as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // the same rule as interface_band, so the pair of draws agrees: the
        // title's hashes, or the composite's shape into an output-sized target
        // (the hashes are ours-or-the-title's depending on VICTORY_PIPELINE_PIECES)
        self.interface_composite(pipeline)?;
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// With a 1440p-class output (`VICTORY_NATIVE_1440P=1`) wider than the
    /// interface's ratio (`VICTORY_UI_LETTERBOX`, parsed once by
    /// `compose::ui_band`): where the title's interface composite (one
    /// triangle into the presented texture: the pair of
    /// `streamline::interface_composite`, or a pipeline of its shape,
    /// `HostPipeline::over`, taken only into a target of the output's size)
    /// goes. Answers the band's left edge, its width
    /// and the scissor for this draw (the title's first rect cut to the
    /// band), or `None` for any other draw and whenever the switches are off.
    /// Called for one-triangle draws.
    fn interface_band(&self) -> Option<(u32, u32, RECT)> {
        static BAND: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
        let (left, band) = (*BAND.get_or_init(|| {
            if std::env::var("VICTORY_NATIVE_1440P").as_deref() != Ok("1") {
                return None;
            }
            let (w, h) = crate::dxgi::display_size();
            crate::compose::ui_band(w, h)
        }))?;
        if self.depth != 0 {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (w, h) = crate::dxgi::display_size();
        // the composite is the title's pair of programs, or a pipeline of its
        // shape drawing into an output-sized target (`interface_composite`):
        // with VICTORY_PIPELINE_PIECES=1 the stage containers are ours, so the
        // pair has other hashes there (the 2026-11-27 runs with it bound a
        // pair that matched nothing, and the band never fired)
        let stock = self.interface_composite(pipeline)?;
        // each pipeline taken is named once, with where it draws, so that a
        // run says which draws this took for the interface
        self.name_taken(pipeline, stock, w, h);
        // the composite is ours; if its viewport is not the whole output the
        // interface stays stretched, and the log says why once
        let placed = match (self.viewports.as_slice(), self.scissors.first()) {
            ([viewport], Some(title))
                if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height)
                    == (0.0, 0.0, w as f32, h as f32) =>
            {
                Some(title)
            }
            _ => None,
        };
        let Some(title) = placed else {
            static WHY: std::sync::Once = std::sync::Once::new();
            WHY.call_once(|| {
                let first = self.viewports.first();
                tracing::warn!(
                    viewports = self.viewports.len(),
                    scissors = self.scissors.len(),
                    x = first.map(|v| v.TopLeftX),
                    y = first.map(|v| v.TopLeftY),
                    width = first.map(|v| v.Width),
                    height = first.map(|v| v.Height),
                    output = ?(w, h),
                    id = "E-GPU-DRAW-INTERFACE-COMPOSITE-PLACED-MIDDLE",
                    "the interface composite is not placed in the middle: its viewport is not the whole output, or the title set no scissor"
                )
            });
            return None;
        };
        // the title's own rect, cut to the band; an empty result draws nothing,
        // as the title's scissor would have had it
        let scissor = RECT {
            left: title.left.max(left as i32),
            top: title.top.max(0),
            right: title.right.min((left + band) as i32),
            bottom: title.bottom.min(h as i32),
        };
        // a title rect wholly outside the band would come out inverted, which
        // d3d12 leaves undefined; collapse it to empty instead
        let scissor = RECT { right: scissor.right.max(scissor.left), bottom: scissor.bottom.max(scissor.top), ..scissor };
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(
                left,
                band,
                output = ?(w, h),
                title_scissor = ?[title.left, title.top, title.right, title.bottom],
                "the interface composite is drawn in the middle of the wide picture"
            )
        });
        Some((left, band, scissor))
    }

    /// Says once per pipeline (eight at most) that `interface_band` took it
    /// for the interface composite, by the title's hashes or the program they hold
    /// (`stock`, which includes pipelines from pieces) or by its
    /// shape: its shaders and state, the size and format of the target it
    /// draws into and the viewports and scissors in force. The target tells
    /// the draw into the presented texture from a layer drawn inside the
    /// interface's own target; the next wide run reads which draw was placed
    /// in the middle from this line.
    fn name_taken(&self, pipeline: &HostPipeline, stock: bool, w: u32, h: u32) {
        static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() >= 8 || seen.contains(&key) {
                return;
            }
            seen.push(key);
        }
        let target = self
            .targets
            .first()
            .and_then(|t| crate::resource::host_resource(*t as This))
            .map(|texture| {
                // SAFETY: a live host resource, kept by the title's target.
                let d = unsafe { texture.GetDesc() };
                (d.Width, d.Height, d.Format.0)
            });
        let viewports: Vec<_> = self.viewports.iter().map(|v| (v.TopLeftX, v.TopLeftY, v.Width, v.Height)).collect();
        tracing::info!(
            pipeline = %pipeline.name,
            state = %pipeline.state,
            by_hash = stock,
            target = ?target,
            output = ?(w, h),
            viewports = ?viewports,
            scissors = self.scissors.len(),
            "a one-triangle draw is taken for the interface composite (VICTORY_UI_LETTERBOX): by the title's hashes, or by its shape (premultiplied over, one output-sized target); target is width, height, format"
        );
    }

    /// The viewport (and, in the middle band, the scissor) for the title's
    /// one-triangle frontend draw: the legacy-canvas viewport of
    /// `native_frontend_viewport`, narrowed into the band of `interface_band`
    /// when that applies. The triangle spans its whole viewport in clip space
    /// and carries its own uv, so shrinking the viewport to the band puts the
    /// whole 16:9 interface in the band, whichever canvas (the legacy
    /// 3840x2160 one or the output) the projection used; for the canvas
    /// viewport the factor band / output width keeps the mapping, scaled into
    /// the band. The scissor keeps the oversized triangle out of the bars,
    /// which keep the world.
    fn frontend_place(&self) -> Option<(D3D12_VIEWPORT, Option<RECT>)> {
        let hacked = self.native_frontend_viewport();
        let Some((left, band, scissor)) = self.interface_band() else {
            return hacked.map(|v| (v, None));
        };
        let (w, _) = crate::dxgi::display_size();
        // interface_band saw exactly one viewport, so indexing is safe
        let (base, width) = match hacked {
            // the legacy projection clips everything past x = 3840, so on a
            // wider output the canvas viewport would show only the left part
            // of the interface; the plain viewport is used and the band
            // spans the triangle's whole clip range
            Some(_) if w > 3840 => {
                static WIDE: std::sync::Once = std::sync::Once::new();
                WIDE.call_once(|| tracing::info!(w, "the legacy 4K projection on a wider output: drawn without the canvas viewport"));
                (self.viewports[0], band as f32)
            }
            Some(canvas) => (canvas, canvas.Width * band as f32 / w as f32),
            None => (self.viewports[0], band as f32),
        };
        Some((D3D12_VIEWPORT { TopLeftX: left as f32, Width: width, ..base }, Some(scissor)))
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&mut self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let Some((from, vertex_len, scratch_len)) = rectangle_ranges(v.address, v.size, v.stride, first, count) else {
                once!(slot, id = "E-GPU-DRAW-RECTANGLE-VERTICES-OUTSIDE-THEIR", "rectangle vertices or expanded scratch outside their buffer");
                return false;
            };
            if crate::shadow::find(from, vertex_len).is_none() {
                once!(slot, id = "E-GPU-DRAW-RECTANGLE-VERTICES-OUTSIDE-THEIR", "rectangle vertices outside their buffer");
                return false;
            }
            let Some((gpu, to)) = list.scratch(u64::from(scratch_len)) else {
                return false;
            };
            // A piece's address is not memory: its system copy is read, and with no live piece nothing is drawn.
            let address = from;
            let from = crate::pieces::readable(from, vertex_len, crate::pieces::Reader::Rects);
            if crate::pieces::holds(from, 1) {
                once!(slot, id = "E-GPU-DRAW-RECTANGLE-VERTICES-OUTSIDE-THEIR", "rectangle vertices at a piece's address with no piece");
                return false;
            }
            let system_copy = from != address;
            let (from, to, stride) = (from as usize, to as usize, v.stride as usize);
            let (vertex_len, scratch_bytes) = (vertex_len as usize, scratch_len as usize);
            list.defer_host_read(from, vertex_len, move || {
                // The vertices are read through the kernel, at submission; in
                // place only if that fails, with no change of mapping under
                // the read (see `crate::watch::title_memory_reading`): while
                // the world streams a change is under way most of the time,
                // and this is the thread that submits.
                let mut read = vec![0u8; vertex_len];
                // A system copy may be given back by now: zeros then (triangles of no area), never a read in place.
                let whole = crate::host::read_into(from as *const u8, &mut read);
                if system_copy && !whole {
                    read.fill(0);
                    crate::pieces::rects_gone();
                }
                let held = (!whole && !system_copy).then(crate::watch::title_memory_reading);
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded) and the scratch memory is the list's.
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, vertex_len) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, scratch_bytes),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len,
                StrideInBytes: v.stride,
            };
            // (the host list has this slot's view from here on: the next draw sets its own)
            if let Some(d) = self.dedupe.as_mut() {
                d.input.forget_vertex(slot);
            }
            self.vertex_ready = None;
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, false);
        }
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!(id = "E-GPU-DRAW-INDEXED-RECTANGLES-DRAWN", "indexed rectangles not drawn");
        }
        #[cfg(feature = "diagnostics")]
        crate::prompts::collect(self, indices, first, base);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            // The title's UI meshes, with the button icons of the device in
            // use in place of the title's (`VICTORY_PROMPTS`).
            let remade = instances == 1
                && crate::prompts::active()
                && crate::prompts::redraw(self, list, indices, first, base, first_instance);
            if remade && let Some(d) = self.dedupe.as_mut() {
                // it set the first vertex buffer and the index buffer of its own
                d.input.forget_vertex(0);
                d.input.forget_index();
            }
            if remade {
                self.vertex_ready = None;
                self.index_ready = None;
            }
            if !remade {
                // SAFETY: an open list with everything set.
                if !null_gpu(true) {
                    unsafe {
                        list.list
                            .DrawIndexedInstanced(indices, instances, first, base, first_instance)
                    };
                }
            }
            #[cfg(feature = "diagnostics")]
            if self.ui_mesh().is_some() {
                use crate::prompts::STATS;
                STATS[0].fetch_add(1, Ordering::Relaxed);
                STATS[1].fetch_add(u64::from(indices), Ordering::Relaxed);
                STATS[2].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            }
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            dropped_for(DropReason::Indexed);
            self.note_unbuilt("indexed", [indices, instances, 1]);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    fn buffers_written(&mut self) {
        self.straight = None;
        self.proved_written();
        match &mut self.batch {
            Some(batch) if batches() == 2 => batch.wrote = true,
            batch => *batch = None,
        }
    }

    /// A draw with the pipeline `p` was recorded: it ends a batch from
    /// before dispatches, and its own buffer stores end the current one.
    fn drew(&mut self, p: Option<&HostPipeline>) {
        self.synced();
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.batch = None;
            self.straight = None;
            self.proved_written();
        }
    }

    /// A copy into title memory `[address, address + len)` was recorded: what
    /// was clamped of it ahead is clamped anew, and of the copies noted as
    /// made visible to indirect reads (`VICTORY_CLAMP_GONE`) only the one
    /// copied into is forgotten.
    pub(crate) fn copied_into(&mut self, address: u64, len: u64) {
        self.window = None;
        self.batch = None;
        self.straight = None;
        // A note by range ends where something is copied into it.
        let end = address.saturating_add(len.max(1));
        self.proved.retain(|&(from, to, _)| to <= address || end <= from);
        self.named_ranges.retain(|&(from, to)| to <= address || end <= from);
        if self.named.is_empty() {
            return;
        }
        match crate::shadow::find_any(address, len.max(1)) {
            Some(copy) if self.named.remove(&copy.id()) => {
                self.cleared.insert(copy.id());
            }
            Some(_) => {}
            // Not told which: all are forgotten.
            None => self.cleared.extend(self.named.drain()),
        }
    }

    /// A barrier of the title's on the copy `id` was recorded as a buffer
    /// barrier: it is now (`indirect`) or no longer visible to indirect reads
    /// without a barrier of ours (`VICTORY_CLAMP_GONE`).
    pub(crate) fn name_indirect(&mut self, list: &HostList, id: u64, indirect: bool) {
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.named_ranges.clear();
        }
        if indirect {
            self.named.insert(id);
            self.cleared.remove(&id);
            crate::indirect::straight::ever_named(id, true);
        } else if self.named.remove(&id) {
            self.cleared.insert(id);
        }
    }

    /// A barrier of the title's on the title buffer `[from, to)`, which no single host copy covers, was
    /// made one global barrier for the front end: it is now (`indirect`) or no longer visible to indirect
    /// reads for the records that lie in it (`VICTORY_CLAMP_RANGE`).
    pub(crate) fn name_range(&mut self, list: &HostList, from: u64, to: u64, indirect: bool) {
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.named_ranges.clear();
            self.global_named = false;
        }
        if indirect {
            if !self.named_ranges.iter().any(|&(f, t)| f <= from && to <= t) {
                self.named_ranges.push((from, to));
            }
            crate::indirect::straight::ever_range(from, to, true);
        } else {
            self.named_ranges.retain(|&(f, t)| t <= from || to <= f);
        }
    }

    /// Whether the copy `id` was made visible to indirect reads by a barrier
    /// of the title's earlier in this list ([`State::name_indirect`]), or
    /// the `len` bytes at the title address `at` lie in a range one made
    /// visible ([`State::name_range`]).
    /// If not, why (`indirect::straight::NEVER` and the others).
    fn indirect_named(&mut self, list: &HostList, id: u64, at: u64, len: u64) -> Option<usize> {
        use crate::indirect::straight::{CLEARED, NEVER, OTHER_LIST};
        if crate::indirect::straight::proved() {
            return self.proved_named(list, at, len);
        }
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.cleared.clear();
            self.named_ranges.clear();
            self.global_named = false;
        }
        if self.named.contains(&id) {
            None
        } else if crate::indirect::straight::range_on() && {
            let to = at.saturating_add(len.max(1));
            self.named_ranges.iter().any(|&(f, t)| f <= at && to <= t)
        } {
            crate::indirect::straight::ranged();
            None
        } else if self.cleared.contains(&id) {
            Some(CLEARED)
        } else if crate::indirect::straight::carry()
            && (crate::indirect::straight::ever_named(id, false)
                || (crate::indirect::straight::range_on()
                    && crate::indirect::straight::ever_range(at, at.saturating_add(len.max(1)), false)))
        {
            // The title names this copy for indirect reads somewhere (another
            // list, an earlier frame): where it wrote it by a shader, a barrier
            // of its own sits between the write and the read in the queue's
            // order, and was made a barrier that publishes (`list::gone_words`);
            // a write in an earlier submission was finished and flushed by
            // its ExecuteCommandLists (D3D12EnhancedBarriers.md: "D3D12
            // requires a full finish and flush of all GPU work at
            // ExecuteCommandLists completion"). Not for a list of the compute
            // queue, whose order with the direct queue's is by fences.
            if list.engine == crate::host::two_queues::Engine::Direct {
                crate::indirect::straight::carried();
                None
            } else {
                Some(OTHER_LIST)
            }
        } else {
            if self.global_named {
                crate::indirect::straight::after_global();
            }
            Some(NEVER)
        }
    }

    /// Called at every use of the notes of `VICTORY_CLAMP_PROVED`: a host list that is new (or reset) starts with none.
    fn proved_sync(&mut self, list: &HostList) {
        if list.first_use(usize::MAX - 0x7c) {
            self.proved.clear();
            self.proved_ended.clear();
        }
    }

    /// A barrier of the title's on the title buffer `[from, to)` (whole: the title's barriers have offset 0 and the
    /// size of all) was recorded. `how` is `Some(false)` if it publishes to the front end and leaves the buffer
    /// readable only, `Some(true)` if it publishes and leaves it writable too, `None` if it does not publish.
    /// Every barrier ends the notes it overlaps: leaving a state is how the title opens a write, and an overlap is
    /// how another buffer writes the same bytes. Then it makes its own.
    pub(crate) fn proved_barrier(&mut self, list: &HostList, from: u64, to: u64, how: Option<bool>) {
        self.proved_sync(list);
        self.proved.retain(|&(f, t, _)| t <= from || to <= f);
        self.proved_ended.retain(|&(f, t)| t <= from || to <= f);
        if let Some(volatile) = how {
            self.proved.push((from, to, volatile));
        }
    }

    /// Every note of this list ends (a barrier of the title's whose buffer is not known, or a call not read).
    pub(crate) fn proved_forget_all(&mut self, list: &HostList) {
        self.proved_sync(list);
        self.proved.clear();
        self.proved_ended.clear();
    }

    /// A shader may write buffers from here (a dispatch, a draw that stores, an indirect execution): the notes of
    /// buffers the title left writable end.
    fn proved_written(&mut self) {
        if self.proved.iter().any(|r| r.2) {
            for &(from, to, volatile) in &self.proved {
                if volatile && self.proved_ended.len() < 64 {
                    self.proved_ended.push((from, to));
                }
            }
            self.proved.retain(|r| !r.2);
        }
    }

    /// [`State::indirect_named`] with `VICTORY_CLAMP_PROVED`: the record `[at, at + len)` is read where it lies if a
    /// note of this list covers it.
    fn proved_named(&mut self, list: &HostList, at: u64, len: u64) -> Option<usize> {
        use crate::indirect::straight::{CLEARED, NEVER};
        self.proved_sync(list);
        let to = at.saturating_add(len.max(1));
        if let Some(&(_, _, volatile)) = self.proved.iter().find(|&&(f, t, _)| f <= at && to <= t) {
            crate::indirect::straight::proved_read(volatile);
            return None;
        }
        if self.proved_ended.iter().any(|&(f, t)| f <= at && to <= t) {
            return Some(CLEARED);
        }
        Some(NEVER)
    }

    /// A global group of the title's names indirect reads in this list (counted: [`crate::indirect::straight::after_global`]).
    pub(crate) fn name_global(&mut self, list: &HostList) {
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.named_ranges.clear();
        }
        self.global_named = true;
    }

    /// Earlier writes cross a wait or draw boundary: arguments from before
    /// those writes must not be reused after it.
    pub(crate) fn synced(&mut self) {
        if self.batch.as_ref().is_some_and(|b| b.wrote) {
            self.batch = None;
        }
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]): the scratch
    /// buffer, the offset, the step between records there (a slot), and
    /// whether the pass of a new batch was recorded for it. `None` if it
    /// cannot be clamped in one.
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
    ) -> Option<(ID3D12Resource, u64, u32, bool)> {
        const SLOT: u32 = crate::indirect::batch::SLOT;
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.batch = None;
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.synced();
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place(id, offset, kind)
        {
            return Some((b.scratch.clone(), at, SLOT, false));
        }
        self.batch = None;
        // What is held back runs before the new batch's pass.
        unsettle_indirect(list);
        let (mut table, scratch) = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args))?;
        self.host_pipeline = 0;
        self.forget_roots(Some(1));
        let at = table.place(id, offset, kind)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false });
        Some((scratch, at, SLOT, true))
    }

    /// Prepares the argument records an indirect execution will read,
    /// using the current batch, a window, or a clamp of this call's own.
    fn indirect_arguments(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        counter: Option<&(std::sync::Arc<crate::shadow::Shadow>, u64)>,
        stores: impl FnOnce() -> bool,
    ) -> Option<(ID3D12Resource, u64, u32, bool)> {
        const DISPATCH: u32 = 2;
        let len = u64::from(stride) * u64::from(max.max(1));
        // VICTORY_CLAMP_SKIP: the record is read where it lies (`indirect::straight`).
        if crate::indirect::straight::on() {
            let at = args.offset(arguments);
            let gone = crate::indirect::straight::gone();
            let mut unnamed = if gone { self.indirect_named(list, args.id(), arguments, len) } else { None };
            // A copy no shader can write holds what the title's CPU wrote: the
            // clamp guards nothing there, and nothing of a producer is to be
            // waited for (`Shadow::shaders_cannot_write`).
            let mut clean = false;
            if unnamed.is_some() {
                if args.shaders_cannot_write() && crate::host::copies_arrive_fenced() {
                    unnamed = None;
                    clean = true;
                } else if !args.shaders_cannot_write() {
                    crate::indirect::straight::writable(args.shaders_wrote());
                }
            }
            if crate::indirect::straight::take((kind, stride, max), at, counter.is_some(), args.carded(), unnamed) {
                if clean {
                    crate::indirect::straight::unwritable();
                }
                args.refresh(list, arguments, len);
                // What a batch or a window holds was copied before this call: left behind.
                self.batch = None;
                self.window = None;
                if gone {
                    // The title's own barrier made it visible: nothing of ours to record.
                    return Some((args.buffer.clone(), at, stride, false));
                }
                // Another list, or this one after its reset, knows nothing of what was waited for.
                if list.first_use(usize::MAX - 0x79) {
                    self.straight = None;
                }
                if self.straight != Some(args.id()) {
                    unsettle_indirect(list);
                    crate::indirect::straight::wait(list, &args.buffer);
                    self.straight = Some(args.id());
                }
                return Some((args.buffer.clone(), at, stride, false));
            }
        }
        // One record without a count: clamped in a batch (`batches`).
        let batch = if batches() > 0 && max == 1 && counter.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, args, arguments, kind)
        } else {
            None
        };
        if batch.is_some() {
            self.window = None;
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && kind != DISPATCH
            && max == 1
            && counter.is_none()
            && !stores();
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base).is_multiple_of(u64::from(w.step)) && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base, w.step, false));
        // The scratch buffer, the record's offset there, the step to the
        // next record there, and whether a clamp pass was recorded for it.
        let (bounded, at, step, clamped) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = counter {
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0. What is held back runs before it.
                // Its wait also ends a batch from before dispatch writes,
                // including calls with a count buffer or multiple records.
                self.synced();
                unsettle_indirect(list);
                let count_arg = counter.map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records))
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records))
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    return None;
                };
                self.host_pipeline = 0;
                self.forget_roots(Some(1));
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0, step, true)
            }
        };
        Some((bounded, at, step, clamped))
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            INDIRECT_WHY.with(|c| c.set("a stage of the ray-tracing structure builder, which is off"));
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // The reason of a drop is kept for the first line of the signature
        // (`list::execute_indirect`): a cell write on the failure path only.
        let why = |what: &'static str| {
            INDIRECT_WHY.with(|c| c.set(what));
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            why("the pipeline has no host pipeline (not made yet, or refused)");
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!(id = "E-GPU-DRAW-INDIRECT-RECTANGLES-WITHOUT-VERTEX", "indirect rectangles without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            // Once per pipeline: what tells an indexed rectangle draw whose
            // pipeline lost its geometry stage (the host refused it, see the
            // warning in `pipeline::host`) from a stale pipeline binding.
            // Indexed rectangles cannot be expanded here: their indices and
            // count are in the argument buffer, which only the card reads.
            // Failure path only, nothing is added to a draw that runs.
            static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
            if let Ok(mut seen) = SEEN.lock()
                && !seen.contains(&self.pipeline)
                && seen.len() < 32
            {
                seen.push(self.pipeline);
                tracing::info!(
                    pipeline = %p.name,
                    kind,
                    stride,
                    max,
                    counted = count.is_some(),
                    topology = self.topology,
                    rects_stage = p.rects,
                    vertex_buffers = p.inputs.iter().filter(|e| !e.per_instance).count(),
                    id = "E-GPU-DRAW-INDIRECT-DRAW-DROPPED-PIPELINE",
                    "indirect draw dropped: pipeline does not match the command"
                );
            }
            why("pipeline does not match the command's kind (compute, mesh or topology)");
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        #[cfg(feature = "diagnostics")]
        crate::origin::args(arguments as usize, len as usize);
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (VICTORY_MESH_TEST=skip)");
            return false;
        }
        let Some((bounded, at, step, clamped)) = self.indirect_arguments(
            list, (kind, stride, max), &args, arguments, counter.as_ref(),
            || p.stages.iter().any(|stage| stage.translated().stores),
        ) else {
            why("not bounded (no clamp, or arguments not 4-byte aligned)");
            return false;
        };
        // Joined to the run before it, or weighed for the frame line
        // (`crate::indirect::merge`).
        use crate::indirect::merge;
        let call = merge::Call {
            calls: list.title_calls(),
            rebinds: self.rebinds(),
            kind,
            pipeline: p.pso.as_raw() as usize,
            single: max == 1 && count.is_none(),
            alone: crate::pipeline::is_builder(self.pipeline as This) || kind == MESH && mesh_test() == 2,
            clamped,
            epoch: list.epoch(),
            buffer: bounded.as_raw() as usize,
            at,
            step,
        };
        #[cfg(feature = "diagnostics")]
        let mut trace = crate::indirect::trace::Request::new(
            list, p, (kind, stride, max), (&args.buffer, args.offset(arguments), arguments),
            counter.as_ref().map(|(s, address)| (&s.buffer, s.offset(*address), *address)),
            at, clamped,
        );
        let joining = merge::on();
        let verdict;
        let joined = {
            let mut run = list.indirect_run();
            verdict = merge::verdict(run.as_ref().map(|(r, _)| r), &call);
            // One record more for the execution held back, recorded with a
            // signature of the run's step; this one's binding would be the
            // same as the run's.
            let joined = verdict == merge::Verdict::Joins
                && joining
                && match run.as_mut() {
                    Some((r, Some(held))) => match host_signature(kind, r.step) {
                        Some(signature) => {
                            held.signature = signature;
                            r.join(&call, call.epoch);
                            #[cfg(feature = "diagnostics")]
                            if let Some(trace) = trace.take() {
                                list.hold_indirect_trace(trace);
                            }
                            true
                        }
                        None => false,
                    },
                    _ => false,
                };
            if !joined {
                // What is held back runs before this binding; a binding
                // that fails halfway leaves the list as no run's.
                list.record_held(&mut run);
                if let Some((r, _)) = run.as_mut() {
                    r.settled = false;
                }
            }
            joined
        };
        merge::count(verdict, joined);
        if !joined {
            // (After the clamp of the arguments, which has its own pipeline.)
            if kind == DISPATCH {
                self.march(list, p);
            }
            let ran = match kind {
                DRAW | INDEXED => self.prepare(list, kind == INDEXED),
                MESH => self.prepare_for(list, false, true),
                DISPATCH => self.bind(list, p, true),
                _ => false,
            };
            if !ran {
                #[cfg(feature = "diagnostics")]
                if let Some(trace) = trace.take() {
                    trace.not_executed("prepare_failed");
                }
                why("prepare failed");
                return false;
            }
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
            });
            let epoch = list.epoch();
            if joining && call.single && !call.alone {
                // Held back for the next ones to join.
                *list.indirect_run() = Some((
                    merge::Run::of(&call, epoch),
                    Some(merge::Held {
                        signature: signature.clone(), buffer: bounded.clone(),
                        #[cfg(feature = "diagnostics")]
                        stats: crate::indirect::stats::held(p, kind),
                    }),
                ));
                #[cfg(feature = "diagnostics")]
                if let Some(trace) = trace.take() {
                    list.hold_indirect_trace(trace);
                }
                list.hold_indirect();
            } else {
                if kind == MESH {
                    self.mesh_scissor(list, true);
                }
                #[cfg(feature = "diagnostics")]
                if let Some(trace) = trace.take() {
                    trace.record(list, &bounded, (at, stride, max));
                }
                #[cfg(feature = "diagnostics")]
                let stats = if kind == MESH {
                    crate::indirect::stats::begin(list, p, crate::indirect::stats::Operation::Indirect {
                        records: max, counted: counter.is_some(), merged: false,
                    })
                } else { None };
                // SAFETY: an open list with everything set; the scratch buffer and
                // host copies are kept alive by the list, and the signature is cached.
                if !null_gpu(true) {
                unsafe {
                    list.list.ExecuteIndirect(
                        &signature,
                        max,
                        &bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                };
                }
                #[cfg(feature = "diagnostics")]
                list.end_mesh_stats(stats);
                if kind == MESH {
                    self.mesh_scissor(list, false);
                }
                let mut run = list.indirect_run();
                match run.as_mut() {
                    Some((r, _)) if verdict == merge::Verdict::Joins => r.join(&call, epoch),
                    _ => *run = Some((merge::Run::of(&call, epoch), None)),
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == DISPATCH {
            self.buffers_written();
        } else {
            self.drew(Some(p));
        }
        // The stand-in for reflections after the program that gives rays
        // that found nothing the sky (`crate::ambient`, `Role::Miss`): the
        // execution held back is recorded first. (Not after one joined to
        // the run before: the tables noted are another program's.)
        if kind == DISPATCH
            && !joined
            && let Some(role @ crate::ambient::Role::Miss) = p.stages.first().and_then(|s| s.shader.role())
            && crate::ambient::on()
        {
            unsettle_indirect(list);
            if self.ambient(list, p, role) {
                self.host_pipeline = 0;
                self.forget_roots(Some(1));
            }
        }
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

/// whether `kind` (width, height, format, as `crate::resource::texture_kind` answers) is a
/// target of the `output` size. kept apart from `State::interface_composite` so it can be
/// tested without a device.
fn output_sized(kind: Option<(u64, u32, u32)>, output: (u32, u32)) -> bool {
    kind.is_some_and(|(w, h, _)| w == u64::from(output.0) && h == output.1)
}

#[cfg(test)]
mod interface_tests {
    use super::*;

    #[test]
    fn only_an_output_sized_target_is_taken_by_shape() {
        assert!(output_sized(Some((5120, 1440, 28)), (5120, 1440)));
        assert!(!output_sized(Some((3840, 2160, 28)), (5120, 1440)));
        assert!(!output_sized(Some((5120, 1080, 28)), (5120, 1440)));
        assert!(!output_sized(None, (5120, 1440)));
    }
}

/// Before something is recorded into `list` for an indirect execution (a
/// clamp pass, a binding): the execution held back is recorded first, and
/// the list's run is no longer one the next execution can join without
/// binding again ([`crate::indirect::merge`]).
fn unsettle_indirect(list: &HostList) {
    list.flush_indirect();
    if let Some((run, _)) = list.indirect_run().as_mut() {
        run.settled = false;
    }
}

/// `DispatchX`: the counts are threads (the console's dispatch initiator bit
/// "use thread dimensions"; DexNom/VIctory bc3cd4b0). Taken for groups, a
/// rehydration stage of the structure builder ran up to 64 times its threads
/// and stored over the structures after its own (runs light-1 to light-9).
const THREAD_DIMENSIONS: u32 = 0x20;

/// `VICTORY_THREAD_DIMENSIONS=0`: such counts are taken for groups, as before.
fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

/// The groups of `size` threads that hold `threads`.
fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

/// Where a compute pipeline's user data has a word the host computes: the
/// root parameter and the dword in it.
fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, id = "E-GPU-DRAW-HOST-COMMAND-SIGNATURE-REFUSED", "host command signature refused");
        return None;
    }
    let signature = signature?;
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// Gets what a shader reads or writes through a view ready: buffer data
/// copied, textures moved to the state they need.
pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
}

/// The host state a depth view needs of its texture: the read state if the
/// view writes no plane the format has (the title's read-only flags), else
/// the write state.
/// shortcut: whole textures have one state, so a view that writes one of
/// two planes counts as writing.
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// A few things, up to `N` of them without memory of the heap: what a draw's
/// tables are gone through with, some six lists a stage.
pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    /// All of them, if they are more.
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
struct FreshTable {
    first: u32,
    /// The slots made so far, a bit each (of the first 64).
    made: u64,
    /// The list's epoch ([`HostList::epoch`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target.
    epoch: u64,
    ready: Vec<((usize, usize, bool, usize), bool)>,
    /// The list's writes of title memory ([`HostList::writes_recorded`]) that
    /// its constant buffers' bytes are known to be as of.
    written: usize,
}

/// `VICTORY_CBV_SNAPSHOTS=0` (on by default; live with `VICTORY_AB`): as
/// before, a table made afresh in a list keeps the constant bytes of its first
/// use for the whole list, over the title's own copies between its readers and
/// over the cut of the list at a wait, where they lie in scratch memory of the
/// part before: that is given to another list once that part has run, which may
/// be before the part after it does (cbv_tests.rs shows both).
pub(crate) fn cbv_snapshots() -> bool {
    crate::toggled!("VICTORY_CBV_SNAPSHOTS")
}

/// Tables made again for a write of the list over their constant buffers, and
/// those let go at a cut of a list.
pub(crate) static CBV_SNAPSHOTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What a table made afresh in a list had in its slots but constant buffers
/// (`VICTORY_TABLE_REST`): the descriptors a thread made for them, as
/// [`crate::descriptor::host::HostHeap::listed_run_write`] takes them, and the
/// state of the list they were brought up to date in. Another table of the list that
/// holds the same records in those slots (its constant buffers are its own, and it lies
/// anywhere in the title's heap) takes them from there, when the list is at that epoch and
/// the same depth target is tested (the one thing readiness of a shader view depends on
/// besides the epoch).
struct Rest {
    recording: u64,
    views: u64,
    epoch: u64,
    /// The depth target the draws test, which what a slot's readiness means depends on.
    tested: usize,
    n: u32,
    wanted: u64,
    depth: bool,
    mask: u64,
    /// Its slots, in [`State::rest_slots`].
    first: u32,
    len: u32,
}

/// `VICTORY_TABLE_REST=1` (off by default; live with `VICTORY_AB`; needs
/// `VICTORY_LIST_HOLDS` and `VICTORY_LIST_VIEWS`, and does nothing without them): a table made
/// afresh whose slots but the constant buffers hold what an earlier table of the list held (in
/// this recording, on this thread, with nothing the list reads changed since) copies the
/// descriptors that table's slots were made from in one go (no look at each record, no
/// readiness check: the slot was brought up to date at this epoch) and goes on with the
/// slots that are not so, the constant buffers first of them. Shader views of buffers and of
/// textures: for a texture the title's slot of the new table is told and made in place for
/// each (`texture_slot_tabled`, `mirror_after`), as a slot made a first time does; the key
/// does not hold the table's address (the first version's did, and met no table twice). The
/// harvest keeps its slots in the list's own scratch, so a table that nothing takes from costs
/// a hash and a push for each slot.
fn table_rest() -> bool {
    crate::toggled_off!("VICTORY_TABLE_REST")
}

/// Tables made by [`table_rest`] from an earlier one, and their slots.
pub(crate) static REST_USED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Experiments (`ab` builds, off by default, live with `VICTORY_AB`): everything of ours is done for
/// a title command but the command itself, so what is left of a frame without the card's work.
/// `VICTORY_NULL_GPU=1`: no draw and no indirect execution; `VICTORY_NULL_GPU_CS=1`: no dispatch.
pub(crate) fn null_gpu(draw: bool) -> bool {
    #[cfg(feature = "ab")]
    return if draw { crate::toggled_off!("VICTORY_NULL_GPU") } else { crate::toggled_off!("VICTORY_NULL_GPU_CS") };
    #[cfg(not(feature = "ab"))]
    {
        let _ = draw;
        false
    }
}

/// An experiment (`ab` builds, with `VICTORY_NATIVE_DRAW`, live with `VICTORY_AB`): the tables of
/// draws that write nothing through them (`VICTORY_NULL_TABLES=1`), and of such dispatches
/// (`VICTORY_NULL_TABLES_CS=1`), are null ones nobody makes: the most that tables the card reads
/// by itself can give.
fn null_tables(compute: bool, plan: &TablePlan) -> bool {
    #[cfg(feature = "ab")]
    {
        let asked = if compute { crate::toggled_off!("VICTORY_NULL_TABLES_CS") } else { crate::toggled_off!("VICTORY_NULL_TABLES") };
        asked && plan.groups.iter().all(|g| !g.has_uav)
    }
    #[cfg(not(feature = "ab"))]
    {
        let _ = (compute, plan);
        false
    }
}

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`VICTORY_READY_ONCE=0`: every entry is gone
/// through again at every draw).
fn ready_once() -> bool {
    crate::toggled!("VICTORY_READY_ONCE")
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

/// What a thread remembers of views and table entries it brought up to date
/// in a list: the list, its epoch, the count of host copies of buffers made
/// or let go, and of host textures made. Anything that moves one of them
/// makes the memory old.
type ReadyStamp = (usize, u64, u64, u64);

fn ready_stamp(list: &HostList) -> ReadyStamp {
    (
        std::ptr::from_ref(list) as usize,
        list.epoch(),
        crate::shadow::copies_mark(),
        crate::resource::host_textures_made(),
    )
}

/// The most answers a thread keeps for one epoch of a list.
const READY_MOST: usize = 2048;

type ReadyMap<T> = std::collections::HashMap<u64, T, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

/// Whether `prepare_inner` skips redundant `shadow::find_any`, `shadow.refresh`,
/// and `IASetVertexBuffers`/`IASetIndexBuffer` calls for consecutive draws with
/// unchanged vertex/index bindings, `p.slots`, `list.epoch()`, and `copies_mark()`
/// (`VICTORY_INPUT_READY_CACHE=1`, off by default; live with `VICTORY_AB`).
fn input_ready_cache() -> bool {
    crate::toggled_off!("VICTORY_INPUT_READY_CACHE")
}

/// Whether `prepare_inner` skips redundant `ensure_state` and `twin_use` calls
/// for consecutive draws with unchanged targets, depth state, and list epoch
/// (`VICTORY_TARGETS_READY_CACHE=1`, off by default; live with `VICTORY_AB`).
fn targets_ready_cache() -> bool {
    crate::toggled_off!("VICTORY_TARGETS_READY_CACHE")
}

/// [`readable`]'s answers for shader views (`VICTORY_READY_VIEWS`): a view
/// (by a hash of its words) that was brought up to date in this list at
/// this epoch, and whether that read the depth target the draw tests.
#[derive(Default)]
struct ReadyViews {
    stamp: ReadyStamp,
    tested: usize,
    seen: ReadyMap<bool>,
}

/// A table entry brought up to date in a list at an epoch: (host heap, slot,
/// kind, record words, tested depth target). The map's key hashes it; the
/// value keeps it whole, so that a hash that agrees by chance is a miss.
type EntrySpot = (usize, u32, ResourceType, [u32; 3], usize);

/// [`State::table_entry`]'s answers (`VICTORY_TABLE_ENTRY_ONCE`): the spot,
/// and whether bringing it up to date read the tested depth target.
#[derive(Default)]
struct EntryOnce {
    stamp: ReadyStamp,
    seen: ReadyMap<(EntrySpot, bool)>,
}

fn entry_key(spot: &EntrySpot) -> u64 {
    let (heap, index, _, [a, b, c], tested) = *spot;
    let mut h = RecordHash((heap as u64) ^ (tested as u64).rotate_left(17));
    h.add([a, b, c ^ index.rotate_left(20)]);
    h.0
}

thread_local! {
    static READY_VIEWS: std::cell::RefCell<ReadyViews> = std::cell::RefCell::new(ReadyViews::default());
    static ENTRY_ONCE: std::cell::RefCell<EntryOnce> = std::cell::RefCell::new(EntryOnce::default());
}

/// Whether a shader view this thread brought up to date in this list, with
/// nothing changed in the list since, is left as it is (`VICTORY_READY_VIEWS`,
/// off; live). The rule a table's ([`ready_once`]) and a listed slot's
/// readings already follow, kept per view for the views the draws name
/// again and again outside such tables. Only shader views of resources and
/// of buffers the title placed: what a placed texture view finds by its
/// address (`placed_texture`) can change without anything in the list
/// changing, and unordered access views declare what shaders write at every
/// draw.
fn ready_views() -> bool {
    crate::toggled_off!("VICTORY_READY_VIEWS")
}

/// Whether a table entry is not gone through again in a list at the same
/// epoch from the same record (`VICTORY_TABLE_ENTRY_ONCE`, off; live): not
/// made again, not brought up to date again, not told to be tabled again
/// (that is once a slot and a frame, and the frame is not part of the
/// epoch, so a list that lives over a frame boundary reads the entry again
/// once the epoch moves). Only shader and constant buffer entries: a draw's
/// unordered access declares its writes every time.
fn entry_once() -> bool {
    crate::toggled_off!("VICTORY_TABLE_ENTRY_ONCE")
}

/// A hash of the words that name a shader view, `None` for the views
/// [`ready_views`] leaves out.
fn ready_view_key(view: &View) -> Option<u64> {
    const BUFFER: u32 = 1;
    let mut h = RecordHash::default();
    match view {
        View::Shader(resource, desc) => {
            h.add([*resource as u32, (*resource >> 32) as u32, u32::from(desc.is_some())]);
            if let Some(d) = desc {
                for w in d.chunks(3) {
                    h.add([w[0], w.get(1).copied().unwrap_or(0), w.get(2).copied().unwrap_or(0)]);
                }
            }
        }
        View::Placed(false, resource, desc) if resource[0] == BUFFER => {
            h.add([resource[4], resource[5], resource[0]]);
            for w in desc.chunks(3) {
                h.add([w[0], w.get(1).copied().unwrap_or(0), w.get(2).copied().unwrap_or(0)]);
            }
        }
        _ => return None,
    }
    Some(h.0)
}

/// Brings what a draw reads through `view` up to date in the list: a buffer's
/// range copied at submission, a texture's texels sent and its state set,
/// what a shader writes through unordered access declared. With
/// `VICTORY_READY_VIEWS` a shader view brought up to date at this epoch of
/// the list is not brought up to date again.
fn readable(list: &HostList, kind: ResourceType, view: &View) {
    if kind != ResourceType::Srv || !ready_views() {
        return readable_now(list, kind, view);
    }
    let Some(key) = ready_view_key(view) else {
        return readable_now(list, kind, view);
    };
    let tested = TESTED_DEPTH.get();
    let stamp = ready_stamp(list);
    let hit = READY_VIEWS.with(|m| {
        let m = m.borrow();
        (m.stamp == stamp && m.tested == tested.0).then(|| m.seen.get(&key).copied()).flatten()
    });
    if let Some(depth) = hit {
        if depth {
            TESTED_DEPTH.set((tested.0, true));
        }
        return;
    }
    // (A deferral the caller has not taken yet stays, and one this view's own
    // upload makes is told to the caller too: the view is not kept then.)
    let deferred_before = crate::residency::take_staging_deferred();
    TESTED_DEPTH.set((tested.0, false));
    readable_now(list, kind, view);
    let depth = TESTED_DEPTH.get().1;
    TESTED_DEPTH.set((tested.0, tested.1 || depth));
    let deferred = crate::residency::take_staging_deferred();
    if deferred_before || deferred {
        crate::residency::note_staging_deferred();
        return;
    }
    // (The stamp as it is now: what this changed itself it need not do again.)
    let stamp = ready_stamp(list);
    READY_VIEWS.with(|m| {
        let mut m = m.borrow_mut();
        if m.stamp != stamp || m.tested != tested.0 {
            m.stamp = stamp;
            m.tested = tested.0;
            m.seen.clear();
        }
        if m.seen.len() < READY_MOST {
            m.seen.insert(key, depth);
        }
    });
}

fn readable_now(list: &HostList, kind: ResourceType, view: &View) {
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        #[cfg(feature = "diagnostics")]
        {
            crate::census::view(kind, &shadow, len);
            crate::origin::bound(address as usize, len as usize, kind == ResourceType::Uav);
        }
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() || !write_skip() {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(address, len, 0);
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source));
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                crate::texture::upload_from(list, *resource as This, first);
            }
            // A depth texture shaders also write: what they wrote, first.
            list.twin_use(*resource as This, false, false);
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            crate::list::ensure_state(list, *resource as This, state);
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // the compute-written textures of the pass being logged (VICTORY_RR_TARGETS), kept ungated for the release build
            crate::streamline::targets::unordered(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            // Unordered access to a depth texture is its colour twin's.
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
            }
        }
        _ => {}
    }
}

/// The pixel shaders whose draws get their slots listed
/// ([`State::slots_text`]): `VICTORY_LIST_SLOTS`, hash prefixes separated
/// by commas. None by default.
#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("VICTORY_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

/// A fingerprint of the 4 KiB of title memory at `at` (FNV-1a, 64 bits; of
/// 4 KiB of zeros it is always the same value, which `slots.py` knows), or
/// "unreadable".
#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The `bytes` of title memory at `at`: how many are mapped, and the
/// fingerprints of the first and the last 4 KiB (a texture's smallest
/// levels lie first, its largest last).
#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

/// Title texture `this` for the frame listing: its size, whether it has a
/// host copy (not made here), its staging buffer's state, whether the host
/// copied into it, and its memory ([`memory_state`]).
#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    // SAFETY: 56 bytes in the description's layout.
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

/// A view of the title's heap for the frame listing: a texture with its
/// state ([`texture_state`]; a placed one that has no resource yet with
/// its memory alone), anything else in a few words.
#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            // (Last, so that readers of the older lines still find
            // theirs: the level the view starts at, and how many it shows.)
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // SAFETY: 16 committed bytes of title memory.
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// The expanded draw count must fit the host's u32 DrawInstanced argument,
/// even when the pipeline has no vertex inputs to expand.
fn expanded_rect_vertices(count: u32) -> Option<u32> {
    (count / 3).checked_mul(6)
}

/// Source address and bytes, followed by expanded scratch bytes. Check the
/// source range, address arithmetic and the host vertex view's u32 size
/// before asking for a buffer or constructing a slice of its memory.
fn rectangle_ranges(address: u64, size: u32, stride: u32, first: u32, count: u32) -> Option<(u64, u64, u32)> {
    if address == 0 || stride == 0 {
        return None;
    }
    let stride = u64::from(stride);
    let first = u64::from(first);
    if (first + u64::from(count)).checked_mul(stride)? > u64::from(size) {
        return None;
    }
    let from = address.checked_add(first * stride)?;
    let rects = u64::from(count / 3);
    let vertex_len = rects.checked_mul(3)?.checked_mul(stride)?;
    from.checked_add(vertex_len)?;
    let scratch_len = u32::try_from(rects.checked_mul(6)?.checked_mul(stride)?).ok()?;
    Some((from, vertex_len, scratch_len))
}

/// `VICTORY_FIXED_STATE_DEDUPE=1` (off by default): omit repeated scalar
/// state calls on the same recording. Reset clears the saved state; replay
/// after a cut or external work emits it unconditionally. Viewports and
/// scissors are left alone because our draws can temporarily override them.
fn fixed_state_dedupe() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FIXED_STATE_DEDUPE"))
}

fn same_fixed_floats<const N: usize>(previous: Option<[f32; N]>, next: Option<[f32; N]>) -> bool {
    // None is also the uninitialized state, so a null blend factor still emits.
    matches!((previous, next), (Some(a), Some(b)) if a.map(f32::to_bits) == b.map(f32::to_bits))
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        if fixed_state_dedupe() {
            if let Some(l1) = list.list.depth_bounds_list() {
                // SAFETY: an open list on a device that supports depth bounds.
                unsafe { l1.OMSetDepthBounds(min, max) };
            }
        } else if let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
            // SAFETY: an open list on a device that supports depth bounds.
            unsafe { l1.OMSetDepthBounds(min, max) };
        }
    }
}

/// Per-frame texture staging byte budget scaled from the adapter's local VRAM
/// budget (`None` keeps the 192 MiB 12 GiB baseline).
fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rectangle_expansion_refuses_wrapped_draws_and_scratch_views() {
        use super::{expanded_rect_vertices, rectangle_ranges};
        assert_eq!(expanded_rect_vertices(8), Some(12));
        assert_eq!(expanded_rect_vertices(u32::MAX), None);
        assert_eq!(rectangle_ranges(0x1000, 128, 16, 1, 6), Some((0x1010, 96, 192)));
        assert_eq!(rectangle_ranges(0x1000, u32::MAX, 2048, 0, 699_050 * 3), None);
        assert_eq!(rectangle_ranges(0x1000, u32::MAX, u32::MAX, 0, u32::MAX), None);
        assert_eq!(rectangle_ranges(0x1000, u32::MAX, 1, u32::MAX, 1), None);
        assert_eq!(rectangle_ranges(u64::MAX - 1, 32, 4, 1, 3), None);
        assert_eq!(rectangle_ranges(u64::MAX - 1, 32, 4, 0, 3), None);
        assert_eq!(rectangle_ranges(0x1000, 32, 4, 1, 8), None);
        assert_eq!(rectangle_ranges(0x1000, 32, 0, 0, 3), None);
    }

    #[test]
    fn fixed_state_emission_decisions_survive_changes_and_reset() {
        let mut state = super::State::default();
        assert!(state.cache_topology(4, true));
        assert!(!state.cache_topology(4, true));
        assert!(state.cache_topology(4, false));
        // The title's topology matters even when both map to host triangles.
        assert!(state.cache_topology(super::RECTANGLES, true));
        assert!(state.cache_stencil(7, true));
        assert!(!state.cache_stencil(7, true));
        assert!(state.cache_stencil(8, true));
        assert!(state.cache_blend(None, true));
        assert!(state.cache_blend(None, true));
        assert!(state.cache_blend(Some([1.0; 4]), true));
        assert!(!state.cache_blend(Some([1.0; 4]), true));
        assert!(state.cache_blend(None, true));
        assert!(state.cache_blend(Some([1.0; 4]), true));
        assert!(state.cache_depth_bounds([0.0, 1.0], true));
        assert!(!state.cache_depth_bounds([0.0, 1.0], true));
        assert!(state.cache_depth_bounds([-0.0, 1.0], true));
        let nan = f32::from_bits(0x7fc0_0001);
        assert!(state.cache_depth_bounds([nan, 1.0], true));
        assert!(!state.cache_depth_bounds([nan, 1.0], true));
        assert!(state.cache_depth_bounds([f32::from_bits(0x7fc0_0002), 1.0], true));
        state.reset(std::ptr::null());
        assert!(state.cache_topology(super::RECTANGLES, true));
        assert!(state.cache_stencil(8, true));
        assert!(state.cache_blend(Some([1.0; 4]), true));
        assert!(state.cache_depth_bounds([f32::from_bits(0x7fc0_0002), 1.0], true));
    }

    #[test]
    fn dropped_reason_census_keeps_all_seven_distinct_paths() {
        use super::{DROP_LABELS, DropReason};
        let reasons = [
            DropReason::DiagnosticsSkip,
            DropReason::BuilderDisabled,
            DropReason::PipelineMissing,
            DropReason::DispatchBind,
            DropReason::Mesh,
            DropReason::Draw,
            DropReason::Indexed,
        ];
        for (index, reason) in reasons.into_iter().enumerate() {
            assert_eq!(reason as usize, index);
            assert!(!DROP_LABELS[index].is_empty());
        }
        assert_eq!(reasons.len(), DROP_LABELS.len());
    }

    #[test]
    fn unbuilt_dispatch_warns_once_per_pipeline() {
        assert!(super::first_unbuilt_dispatch(0x7e57_0001));
        assert!(!super::first_unbuilt_dispatch(0x7e57_0001));
        assert!(super::first_unbuilt_dispatch(0x7e57_0002));
    }

    use super::staging_budget_per_frame;

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }

    /// The bake's decoration records: the range at byte 0x78 of its
    /// constants, only a plausible one.
    #[test]
    fn a_bakes_record_range_is_read_at_0x78() {
        use super::bake_record_range;
        let mut constants = vec![0u32; 0x80 / 4];
        assert_eq!(bake_record_range(&constants), None);
        constants[0x78 / 4] = 3;
        constants[0x7c / 4] = 7;
        assert_eq!(bake_record_range(&constants), Some((3, 7)));
        // Empty, reversed, implausibly long, or not there.
        constants[0x7c / 4] = 3;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 2;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 257;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 256;
        assert_eq!(bake_record_range(&constants), Some((3, 259)));
        assert_eq!(bake_record_range(&constants[..0x78 / 4 + 1]), None);
    }

    /// Slot numbers among a bake's words: each once in the order they come,
    /// not 0, only those that hold a texture view, at most 1,024.
    #[test]
    fn bake_candidates_are_texture_slots_once() {
        use super::bake_candidates;
        let words = vec![12, 0, 9, 12, 0x3f80_0000, 5, 9, 7];
        assert_eq!(bake_candidates(words, |w| w < 1000 && w != 7), vec![12, 9, 5]);
        let many: Vec<u32> = (1..3000).rev().collect();
        let got = bake_candidates(many, |_| true);
        assert_eq!(got.len(), 1024);
        assert_eq!(got.first(), Some(&2999));
        assert!(bake_candidates(vec![0, 0], |_| true).is_empty());
    }

    #[test]
    fn texture_frame_cap_parses_positive_milliseconds_only() {
        use super::parse_texture_frame_cap_ns;
        assert_eq!(parse_texture_frame_cap_ns(None), None);
        assert_eq!(parse_texture_frame_cap_ns(Some("")), None);
        assert_eq!(parse_texture_frame_cap_ns(Some("0")), None);
        assert_eq!(parse_texture_frame_cap_ns(Some("abc")), None);
        assert_eq!(parse_texture_frame_cap_ns(Some(" 4 ")), Some(4_000_000));
    }

    #[test]
    fn frame_texture_budget_bounds_and_resets_per_frame() {
        use super::FrameTextureBudget;
        let mut budget = FrameTextureBudget::new();
        assert_eq!(budget.try_enter(10, 4_000_000), Some(4_000_000));
        // A concurrent pass on the same frame is skipped cleanly.
        assert_eq!(budget.try_enter(10, 4_000_000), None);
        budget.exit(10, 2_500_000);
        assert_eq!(budget.try_enter(10, 4_000_000), Some(1_500_000));
        budget.exit(10, 2_000_000);
        assert_eq!(budget.try_enter(10, 4_000_000), None);
        // A new frame resets both spent time and active state even if the old
        // frame exits late.
        assert_eq!(budget.try_enter(11, 4_000_000), Some(4_000_000));
        budget.exit(10, 1_000_000);
        budget.exit(11, 500_000);
        assert_eq!(budget.try_enter(11, 4_000_000), Some(3_500_000));
    }
}

#[cfg(all(test, windows))]
mod batch_tests;

#[cfg(all(test, windows, feature = "ab"))]
mod cbv_tests;

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}
