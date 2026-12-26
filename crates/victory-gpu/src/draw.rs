//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.
//!
//! This file keeps `State` (what a list has set) and the setters that
//! replay it; the rest of `State` lives in the child modules, one
//! responsibility each: `tables`, `bind`, `marks`, `calls`, `interface`,
//! `dispatch`, `indirect`, `bake`, `heap_textures`, `heap_buffers`, `ready`
//! and `describe` (each file's head says what it holds).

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

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

mod tables;
mod bake;
mod heap_textures;
mod heap_buffers;
mod marks;
mod bind;
mod dispatch;
mod mesh_compute;
mod describe;
mod ready;
mod calls;
mod interface;
#[cfg(feature = "diagnostics")]
pub(crate) use interface::{exact_ui_probe_stages, ui_probe_enabled, ui_probe_present};
mod indirect;
pub(crate) use tables::*;
pub(crate) use bake::*;
pub(crate) use heap_textures::*;
pub(crate) use heap_buffers::*;
use bind::*;
#[cfg(test)]
use calls::*;
pub(crate) use dispatch::*;
use ready::*;
pub(crate) use indirect::*;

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

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    /// `VICTORY_MESH_COMPUTE`: what a converted draw's bind set, and the views a new list is given again.
    mesh: Option<Box<mesh_compute::Notes>>,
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
    named: std::collections::HashSet<u64, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The copies of `named` that a copy into them ended the note of, in this list.
    cleared: std::collections::HashSet<u64, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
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
    /// Exact available vertices/indices in the freshly prepared views of a sampled owner.
    packed_proof_bounds: [u64; 2],
    /// Cached `(list_ptr, host_heap_id, HEAP_STRUCTURES_GEN)` for heap RT.
    rt_heap_ok: (usize, u64, u64),
    /// Exact physical view heap bound to the native list (0: fallback).
    rt_heap_bound: u64,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// What the host list was given for its root arguments and its vertex
    /// and index buffers, to leave out the calls that set what is set
    /// (`VICTORY_ROOT_DEDUPE=1`, [`root_dedupe`]); made at the first use.
    dedupe: Option<Box<dedupe::Dedupe>>,
    /// Pure root-word payloads, bounded and owned by this recording.
    root_words: Option<Box<RootWordsMemo>>,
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
    /// Exact per-list producer identities of already observed fresh table keys.
    /// Holds no host slots, views, readiness or resource references.
    fresh_ring_keys: FreshRingKeys,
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
    /// address; 0 for none) → dynamic slot, the host copy the slot shows
    /// (later draws of the list bring that one up to date, whatever copy the
    /// address would find by then, `shadow.rs` `tails`) and the word the
    /// shader adds. Where one view serves a whole copy (`draw/bind.rs`
    /// `copy_view_word`), the copy has an entry of its own too, by its number.
    root_srv_slots: std::collections::HashMap<(usize, u64), SrvSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// Root UAVs bound as one-view tables in this list, likewise.
    root_uav_slots: std::collections::HashMap<(usize, u64), RootSlot, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The resources the dynamic slots of this recording's tables show
    /// (`VICTORY_LIST_HOLDS`): each distinct one once, in place of every slot
    /// owning it. Let go with the slots (`tables_done`, or when this goes).
    holds: crate::descriptor::host::Holds,
    /// This recording, for [`crate::descriptor::host::HostHeap::make_listed`]
    /// (0: it has none yet).
    recording: u64,
    // lifetime of a recording that may eventually use shared staged views;
    // retained with the state over cuts and detachment.
    stage_live: crate::descriptor::stage_lifetime::Live,
    /// `VICTORY_NATIVE_DRAW`: the tables' entries, views and slots of this recording.
    native: native::Native,
    /// See [`State::rebinds`].
    rebinds: [u64; 2],
}

impl Drop for State {
    fn drop(&mut self) {
        self.flush_dedupe();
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
        self.stage_completed();
        self.root_words = None;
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
        self.fresh_ring_keys.clear();
        self.rests.clear();
        self.rest_slots.clear();
        self.recording = 0;
        self.root_srv_slots.clear();
        self.root_uav_slots.clear();
        self.tables_gone = true;
    }

    pub(crate) fn stage_completed(&mut self) {
        self.stage_live.completed();
    }

    pub(crate) fn stage_abandoned(&mut self) {
        self.stage_live.abandon();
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
    let hash = &p.name.as_bytes()[at + 5..];
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

/// Draws recorded on the host GPU since the last frame line.
static DRAWN: crate::sharded::Counter = crate::sharded::Counter::new();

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
    crate::pipeline::dispatch_drop_line(frames);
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
static DEDUPE_CALLS: [crate::sharded::Counter; 4] = [const { crate::sharded::Counter::new() }; 4];

/// The periodic stats line of [`root_dedupe`], per frame (nothing with it
/// off).
pub(crate) fn dedupe_line(frames: f64) {
    if !root_dedupe() {
        return;
    }
    let [roots_skipped, roots_set, input_skipped, input_set] =
        [0, 1, 2, 3].map(|i| DEDUPE_CALLS[i].take() as f64 / frames);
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
/// A root UAV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);
/// A root SRV's: likewise, and the word its shader adds to offsets
/// (`victory_shader::emit::USER_VIEW_BIAS`; 0 for a view at the address).
type SrvSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>, u32);

mod heap_sweep;
#[cfg(test)]
mod heap_sweep_tests;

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
pub(crate) mod native_kept;
#[path = "draw/native_census.rs"]
pub(crate) mod native_census;
#[path = "draw/decal_capture.rs"]
pub(crate) mod decal_capture;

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
        if !compute {
            use crate::host::mesh_compute::Bound;
            self.mesh_note(param, || match kind {
                dedupe::TABLE => Bound::Table(value),
                dedupe::CBV => Bound::Cbv(value),
                dedupe::SRV => Bound::Srv(value),
                _ => Bound::Uav(value),
            });
        }
        #[cfg(feature = "diagnostics")]
        if !compute && let Some(probe) = interface::ui_probe_event() {
            tracing::info!(probe, param, kind, value, "Frame Warp UI probe: resolved host root argument");
        }
        if !self.dedupe_on() {
            return false;
        }
        let d = self.dedupe.get_or_insert_with(Default::default);
        let hit = d.roots[usize::from(compute)].value_hit(param, kind, value);
        d.count(0, hit)
    }

    /// As [`State::root_hit`], for the root constants of `param`.
    fn consts_hit(&mut self, compute: bool, param: u32, values: &[u32]) -> bool {
        if !compute {
            self.mesh_note(param, || crate::host::mesh_compute::Bound::Constants(values.to_vec()));
        }
        #[cfg(feature = "diagnostics")]
        if !compute && let Some(probe) = interface::ui_probe_event() {
            tracing::info!(probe, param, ?values, "Frame Warp UI probe: resolved host root constants");
        }
        if !self.dedupe_on() {
            return false;
        }
        let d = self.dedupe.get_or_insert_with(Default::default);
        let hit = d.roots[usize::from(compute)].consts_hit(param, values);
        d.count(0, hit)
    }

    /// The counts of [`root_dedupe`] into the stats, once a state (it kept them per draw:
    /// four shared adds a bind of every list thread).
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

    fn root_words_changed(&mut self, compute: bool, slot: u32, changed: bool) {
        if changed && let Some(memo) = self.root_words.as_mut() {
            memo.invalidate(compute, slot);
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let changed = set(self.roots(compute), slot, Root::Table(handle));
        self.root_words_changed(compute, slot, changed);
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        let changed = set(self.roots(compute), slot, Root::View(address));
        self.root_words_changed(compute, slot, changed);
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
        self.root_words_changed(compute, slot, changed);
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
        self.mesh_note_targets(&views, dsv.as_ref().map(|(texture, record)| (*texture, record.depth_desc())));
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
        self.fresh_ring_keys.clear();
        self.root_words = None;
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

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }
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

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// A remapped packed rectangle must use the VS-output geometry stage. The
/// CPU expansion copies/quantizes input attributes and runs the VS again
/// with different vertex IDs. Neither operation preserves its outputs.
fn packed_rectangle_compatible(packed: bool, rectangle: bool, stage: bool) -> bool {
    !packed || rectangle == stage
}

/// `VICTORY_FIXED_STATE_DEDUPE=1` (off by default): omit repeated scalar
/// state calls on the same recording. Reset clears the saved state; replay
/// after a cut or external work emits it unconditionally. Viewports and
/// scissors are left alone because our draws can temporarily override them.
fn fixed_state_dedupe() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FIXED_STATE_DEDUPE"))
}

/// `VICTORY_DRAW_BIND_LEAN=1` (off by default): use the recorded shadow
/// offset, avoid table scans for non-table words, and reuse the indirect
/// draw's already checked pipeline. Cache common signature references in
/// fixed global slots; a held indirect run still owns its signature.
/// No change to refreshes or list holds.
fn draw_bind_lean() -> bool {
    crate::asked_for!("VICTORY_DRAW_BIND_LEAN")
}

fn draw_buffer_offset(s: &crate::shadow::Shadow, address: u64) -> u64 {
    draw_buffer_offset_with(s, address, draw_bind_lean())
}

fn draw_buffer_offset_with(s: &crate::shadow::Shadow, address: u64, lean: bool) -> u64 {
    // Shadow::new records the buffer's GPU base; exact copies add `bias`,
    // and all Placed producers add the same bias stored by Shadow::placed.
    // Pieces use the base directly. Shadow::offset includes both biases.
    if lean && s.gpu(s.span().0) != 0 {
        return s.offset(address);
    }
    // SAFETY: a live buffer; keep the old query for a copy without a recorded GPU address.
    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
    s.gpu(address) - base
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
    fn fast_signature_slots_are_bounded_and_disjoint() {
        let mut seen = std::collections::HashSet::new();
        for kind in [0, 1, 2, 10] {
            for stride in (4..=256).step_by(4) {
                let (k, s) = super::fast_signature_slot(kind, stride).unwrap();
                assert!(k < 4 && s < 64 && seen.insert((k, s)));
            }
        }
        assert_eq!(seen.len(), 256);
        for (kind, stride) in [(3, 16), (2, 0), (2, 13), (2, 260), (u32::MAX, 12)] {
            assert_eq!(super::fast_signature_slot(kind, stride), None);
        }
    }

    #[test]
    fn signature_cache_keeps_the_same_signature_across_threads_and_modes() {
        use std::borrow::Cow;
        use windows::core::Interface;
        if crate::host::host().is_none() {
            return;
        }
        let old = super::host_signature_with(2, 12, false).unwrap();
        let fast = super::host_signature_with(2, 12, true).unwrap();
        assert!(matches!(&old, Cow::Owned(_)));
        assert!(matches!(&fast, Cow::Borrowed(_)));
        assert_eq!(old.as_raw(), fast.as_raw());
        let repeat = super::host_signature_with(2, 12, true).unwrap();
        assert!(std::ptr::eq(fast.as_ref(), repeat.as_ref()));
        let other = super::host_signature_with(2, 16, true).unwrap();
        assert_ne!(fast.as_raw(), other.as_raw());
        let uncommon = super::host_signature_with(2, 260, true).unwrap();
        assert!(matches!(&uncommon, Cow::Owned(_)));
        assert_eq!(uncommon.as_raw(), super::host_signature_with(2, 260, false).unwrap().as_raw());
        let cross_thread = std::thread::spawn(|| {
            super::host_signature_with(2, 12, true).unwrap().as_raw() as usize
        }).join().unwrap();
        assert_eq!(cross_thread, fast.as_raw() as usize);
        // A merged run must keep an owned signature past the recording call.
        let held = fast.into_owned();
        drop(old);
        assert_eq!(held.as_raw(), repeat.as_raw());
    }

    #[test]
    fn packed_rectangles_require_the_output_stage_only_for_rectangle_draws() {
        use super::packed_rectangle_compatible as accepts;
        assert!(accepts(true, true, true));
        assert!(accepts(true, false, false));
        assert!(!accepts(true, true, false));
        assert!(!accepts(true, false, true));
        // Ordinary pipelines retain the existing rectangle fallback.
        for rectangle in [false, true] {
            for stage in [false, true] {
                assert!(accepts(false, rectangle, stage));
            }
        }
    }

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
    fn synthetic_user_zero_does_not_read_title_root_arguments() {
        use victory_shader::{emit::USER_ZERO, native::RootType};
        let state = super::State::default();
        for compute in [false, true] {
            assert_eq!(state.host_word(compute, USER_ZERO, 255, u32::MAX, None), 0);
            assert_eq!(state.user_value(compute, 255, RootType::Other(USER_ZERO), u32::MAX), 0);
        }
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

#[cfg(all(test, windows))]
mod tables_bench;
