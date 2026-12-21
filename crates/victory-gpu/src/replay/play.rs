//! The replayer: makes a captured frame's objects again, puts their
//! contents back, and runs the frame as often as asked, with its time on
//! the card and experiments on it (`super::edit`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, D3D_PRIMITIVE_TOPOLOGY};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use super::edit::{self, Clamp, RESULTS};
use super::gpu::{self, Seen, Worker};
use super::snap::read_sub;
use super::states::{
    self, COMMON, COPY_DEST, COPY_SOURCE, DEPTH_WRITE, RENDER_TARGET, RESOLVE_DEST, States,
    UNORDERED_ACCESS,
};
use super::wire::{
    self, ALL, Barrier, Cmd, Content, Delta, EnhancedGroup, Frame, Loc, MISSING, NONE, Place,
    Slot, Va, ZERO, slot,
};

mod args_census;
mod bound;
pub mod dispatch_census;
pub mod ei_census;
pub mod diverge;
pub mod look;
mod merge;
pub mod pixel;
mod root_flags;
mod upcopies;

/// The name of the argument clamp's pipeline, by which its passes are
/// recognised.
pub const CLAMP: &str = "victory: argument clamp";
/// The name of the pipeline that compares and hashes card buffers.
pub const COMPARE: &str = "victory: card compare";

/// An upload buffer contents come back through.
const STAGING: u64 = 256 << 20;

/// Where buffers the CPU saw lie in a replay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Buffers {
    /// Where they lay.
    #[default]
    AsRecorded,
    /// All in the card's memory.
    Card,
    /// All in the PC's memory, the card's own buffers too.
    Pc,
    /// All in CPU-visible card memory (a `GPU_UPLOAD` heap): the card reads it at the
    /// speed of its own memory and the CPU may write it directly.
    GpuUpload,
}

/// `VICTORY_REPLAY_NATIVE=<width>:<from>:<to>` (replay only, an experiment for the native
/// memory design, read once): the title's CPU writes of the buffer of that width, in
/// `[from, to)`, land in the card's copy at once, as they would in memory the CPU maps on
/// the card; the layer's own copies from the PC side into that range are left out (counted
/// in the report). The picture must stay the same: what the CPU wrote before a submission
/// is there for that submission and not before.
fn native_cfg() -> Option<(u64, u64, u64)> {
    static CFG: std::sync::OnceLock<Option<(u64, u64, u64)>> = std::sync::OnceLock::new();
    *CFG.get_or_init(|| {
        let v = std::env::var("VICTORY_REPLAY_NATIVE").ok()?;
        let mut it = v.split(':').map(|x| x.trim().parse::<u64>().ok());
        Some((it.next()??, it.next()??, it.next()??))
    })
}

/// `VICTORY_REPLAY_SKIP_EMPTY=<file>[,bars]` (replay only): leaves out the indirect executions whose places
/// `--args-census` wrote to the file (`VICTORY_REPLAY_EMPTY_OUT`), those that ran nothing: what the card spends on
/// them, a bound no layer can pass. With `,bars` also the global barriers nothing stands between any more.
fn idle_cfg() -> Option<&'static (HashSet<usize>, bool)> {
    static CFG: std::sync::OnceLock<Option<(HashSet<usize>, bool)>> = std::sync::OnceLock::new();
    CFG.get_or_init(|| {
        let v = std::env::var("VICTORY_REPLAY_SKIP_EMPTY").ok()?;
        let (file, bars) = v.strip_suffix(",bars").map_or((v.as_str(), false), |f| (f, true));
        Some((std::fs::read_to_string(file).ok()?.lines().filter_map(|l| l.parse().ok()).collect(), bars))
    })
    .as_ref()
}

/// `VICTORY_REPLAY_COPY_CENSUS=<b1>,<b2>,..` (replay only): the layer's copies from PC memory
/// to the card, counted by destination (and, for a buffer of 100 MB or more, by region cut at
/// the given byte offsets), as a note of the report.
fn census_cuts() -> Option<Vec<u64>> {
    let v = std::env::var("VICTORY_REPLAY_COPY_CENSUS").ok()?;
    Some(v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
}

/// `VICTORY_REPLAY_X=<word>[+<word>..]` (replay only, bounds for what the card waits for; the picture can be
/// wrong): `census` counts what lists change between works; the others leave out `nobuf`, `bufcopy`, `bufind`,
/// `bufrest` (buffer transitions: all, copy states, indirect-argument state, the rest), `notex` (texture moves
/// between unordered access and shader read), `nouav`, `nocopy`, `noclear`, `nowrite`, `dupheaps` (a heap or root
/// signature set that repeats the one before) or cut dispatches to one group (`tiny`); `noind`, `nodisp`, `nodraw`
/// leave out the executions, plain dispatches, draws and mesh dispatches; `eitiny` makes each execution the cheapest
/// direct command of its kind; `eimerge` joins adjacent executions of one buffer and signature (the floor of the
/// command stream, claude/card-power); `duppso` and `dupconst` drop a pipeline or root constants set again;
/// `bufenh` turns the moves into
/// and out of the indirect-argument state into enhanced buffer barriers with the same sync.
fn xcut() -> Option<String> {
    std::env::var("VICTORY_REPLAY_X").ok()
}

impl Player {
    /// Counts what a list's commands change between works (`VICTORY_REPLAY_X=census`).
    fn x_census(&self, cmds: &[Cmd], compute: &HashSet<u32>, t: &mut BTreeMap<String, u32>) {
        let mut bound = NONE;
        let mut last_class = 0u8;
        let mut heaps: Option<Vec<u32>> = None;
        let mut sig = [NONE; 2];
        let mut last_ind: Option<(u32, u32, u64)> = None;
        let mut since: Vec<&str> = Vec::new();
        let is_buf = |res: u32| {
            self.objects
                .get(&res)
                .is_some_and(|o| self.frame.resources[o.index].desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0)
        };
        let mut add = |k: String| *t.entry(k).or_default() += 1;
        for c in cmds {
            since.push(match c {
                Cmd::Pipeline { .. } => "pipeline",
                Cmd::Constants { .. } => "constants",
                Cmd::Table { .. } => "table",
                Cmd::RootView { .. } => "view",
                Cmd::RootSignature { .. } => "rootsig",
                Cmd::Barriers { .. } | Cmd::EnhancedBarriers { .. } => "barrier",
                Cmd::Dispatch { .. } | Cmd::DispatchMesh { .. } | Cmd::Draw { .. } | Cmd::DrawIndexed { .. } => "work",
                Cmd::Targets { .. } => "targets",
                _ => "other",
            });
            match c {
                Cmd::Pipeline { pso } => {
                    if bound == *pso {
                        add("pipeline sets, same as before".into());
                    }
                    bound = *pso;
                    add("pipeline sets".into());
                }
                Cmd::Constants { .. } => add("root constant sets".into()),
                Cmd::Table { .. } => add("root table sets".into()),
                Cmd::RootView { .. } => add("root view sets".into()),
                Cmd::IndexBuffer { .. } | Cmd::VertexBuffers { .. } => add("index and vertex buffer sets".into()),
                Cmd::Indirect { signature, most, args, at, count, .. } => {
                    if let Some((s2, a2, end)) = last_ind
                        && s2 == *signature
                        && a2 == *args
                        && *count == NONE
                    {
                        let gap = (*at as i64 - end as i64).clamp(-1, 4096);
                        let mut kinds: Vec<&str> = since.clone();
                        kinds.sort_unstable();
                        kinds.dedup();
                        add(format!("same buffer and signature as the execution before, between them: {}", kinds.join(" ")));
                        add(format!("executions of one buffer and signature after the one before, gap {}", if gap < 0 { "back".to_string() } else if gap > 64 { "over 64".to_string() } else { gap.to_string() }));
                    }
                    if let Some((s2, a2, end)) = last_ind
                        && s2 == *signature
                        && a2 == *args
                        && end == *at
                        && *count == NONE
                    {
                        let mut kinds: Vec<&str> = since.clone();
                        kinds.sort_unstable();
                        kinds.dedup();
                        add(format!("executions that follow the one before in the buffer, between them: {}", kinds.join(" ")));
                    }
                    let stride = self.frame.signatures.iter().find(|s| s.id == *signature).map_or(0, |s| u64::from(s.stride));
                    last_ind = Some((*signature, *args, *at + u64::from(*most) * stride));
                    since.clear();
                    // What the signature of an execution changes besides the work itself: root constants,
                    // views and buffer views a record carries (the layer's own scratch records have none).
                    let (work, state) = self.frame.signatures.iter().find(|s| s.id == *signature).map_or((0, 0), |s| {
                        let w = s.args.iter().filter(|a| matches!(a[0], 0..=2 | 10)).count();
                        (w, s.args.len() - w)
                    });
                    add("indirect executions".into());
                    add(format!("indirect executions, signature with {state} state arguments besides {work} work"));
                    let class = if compute.contains(&bound) { 1 } else { 2 };
                    add(format!("work, class {class}"));
                    if last_class != 0 && last_class != class {
                        add("class switches".into());
                    }
                    last_class = class;
                }
                Cmd::Heaps { heaps: h } => {
                    add("heap sets".into());
                    if heaps.as_ref() == Some(h) {
                        add("heap sets, same as before".into());
                    }
                    heaps = Some(h.clone());
                }
                Cmd::RootSignature { graphics, root } => {
                    add("root signature sets".into());
                    if sig[usize::from(*graphics)] == *root {
                        add("root signature sets, same as before".into());
                    }
                    sig[usize::from(*graphics)] = *root;
                }
                Cmd::Targets { .. } => add("target sets".into()),
                Cmd::Barriers { all } => {
                    add("barrier calls".into());
                    for b in all {
                        match b {
                            Barrier::Transition { res, before, after, .. } => {
                                let kind = if is_buf(*res) { "buffer" } else { "texture" };
                                add(format!("transition {kind} {before:#x} -> {after:#x}"));
                                if before == after {
                                    add("transition with the same state".into());
                                }
                            }
                            Barrier::Uav { res, .. } => add(if *res == NONE { "uav global".into() } else { "uav resource".into() }),
                            Barrier::Alias { .. } => add("alias".into()),
                        }
                    }
                }
                Cmd::EnhancedBarriers { .. } => add("enhanced barrier calls".into()),
                c if c.runs_shaders() => {
                    let class = if matches!(c, Cmd::Dispatch { .. }) || (matches!(c, Cmd::Indirect { .. }) && compute.contains(&bound)) {
                        1
                    } else {
                        2
                    };
                    add(format!("work, class {class}"));
                    if last_class != 0 && last_class != class {
                        add("class switches".into());
                    }
                    last_class = class;
                }
                Cmd::CopyBuffer { .. } | Cmd::CopyTexture { .. } | Cmd::CopyResource { .. } => add("copies".into()),
                Cmd::ClearDepth { .. } | Cmd::ClearTarget { .. } | Cmd::ClearUav { .. } => add("clears".into()),
                _ => {}
            }
        }
    }

    /// Drops what `VICTORY_REPLAY_X` names (words joined by +: `nobuf`, `notex` (texture moves between
    /// the two shader states), `nocopy`, `noclear`, `nowrite`, `dupheaps`); how many commands or barriers.
    fn x_edit(&self, cmds: Vec<Cmd>, what: &str) -> (Vec<Cmd>, u32) {
        let has = |w: &str| what.split('+').any(|x| x == w);
        let is_buf = |res: u32| {
            self.objects
                .get(&res)
                .is_some_and(|o| self.frame.resources[o.index].desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0)
        };
        let mut n = 0;
        let mut heaps: Option<Vec<u32>> = None;
        let mut sig = [NONE; 2];
        let mut bound = NONE;
        let mut kept: HashMap<(u8, u32, u32, u8), Vec<u32>> = HashMap::new();
        let mut out = Vec::with_capacity(cmds.len());
        for c in cmds {
            match c {
                Cmd::Barriers { mut all } if what.split('+').any(|w| matches!(w, "nobuf" | "notex" | "nouav" | "bufcopy" | "bufind" | "bufrest" | "bufenh")) => {
                    let before = all.len();
                    let mut enhanced = Vec::new();
                    if has("bufenh") {
                        // The clamp scratch buffers' moves into and out of the indirect-argument state, as
                        // enhanced buffer barriers with the same sync (compute to indirect and back).
                        all.retain(|b| {
                            if let Barrier::Transition { res, before, after, .. } = b
                                && is_buf(*res)
                                && (*before == 0x200 || *after == 0x200)
                            {
                                let scopes = if *after == 0x200 {
                                    [0x80, 0x800, 0x10, 0x200]
                                } else {
                                    [0x800, 0x80, 0x200, 0x10]
                                };
                                let size = self.width_of(*res).unwrap_or(0);
                                enhanced.push(wire::BufferBarrier { scopes, res: *res, offset: 0, size });
                                false
                            } else {
                                true
                            }
                        });
                    }
                    all.retain(|b| match b {
                        Barrier::Transition { res, before, after, .. } => {
                            if is_buf(*res) {
                                let copy = |s: i32| matches!(s, 0x400 | 0x800 | 0x801 | 0x840);
                                let ind = *before == 0x200 || *after == 0x200;
                                let kc = copy(*before) || copy(*after);
                                !(has("nobuf")
                                    || (has("bufcopy") && kc)
                                    || (has("bufind") && ind && !kc)
                                    || (has("bufrest") && !ind && !kc))
                            } else {
                                !(has("notex") && matches!((*before, *after), (8, 192) | (192, 8)))
                            }
                        }
                        Barrier::Uav { .. } => !has("nouav"),
                        _ => true,
                    });
                    n += (before - all.len()) as u32;
                    if !all.is_empty() {
                        out.push(Cmd::Barriers { all });
                    }
                    if !enhanced.is_empty() {
                        out.push(Cmd::EnhancedBarriers { groups: vec![wire::EnhancedGroup::Buffers { all: enhanced }] });
                    }
                }
                Cmd::CopyBuffer { .. } | Cmd::CopyTexture { .. } | Cmd::CopyResource { .. } if has("nocopy") => n += 1,
                Cmd::ClearDepth { .. } | Cmd::ClearTarget { .. } | Cmd::ClearUav { .. } if has("noclear") => n += 1,
                Cmd::WriteImmediate { .. } if has("nowrite") => n += 1,
                // The floor of the command stream: an execution replaced by the cheapest direct command of its
                // kind (one group, zero instances), the pipeline and root state around it kept (`eitiny`), or
                // dropped (`noind`). Their difference to `tiny` is what the executions are worth.
                Cmd::Dispatch { .. } if has("nodisp") => n += 1,
                Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. } if has("nodraw") => n += 1,
                // Executions that follow each other with nothing between, of one signature, from one buffer, with
                // contiguous records and no count buffer, as one execution of `most` records (`eimerge`).
                Cmd::Indirect { signature, most, args, at, count, count_at }
                    if has("eimerge")
                        && count == NONE
                        && matches!(out.last(), Some(Cmd::Indirect { signature: s2, most: m2, args: a2, at: t2, count: c2, .. })
                            if *s2 == signature && *a2 == args && *c2 == NONE
                                && self.frame.signatures.iter().find(|s| s.id == signature).is_some_and(|s| *t2 + u64::from(*m2) * u64::from(s.stride) == at)) =>
                {
                    n += 1;
                    if let Some(Cmd::Indirect { most: m2, .. }) = out.last_mut() {
                        *m2 += most;
                    }
                    let _ = count_at;
                }
                Cmd::Indirect { signature, .. } if has("noind") => {
                    let _ = signature;
                    n += 1;
                }
                Cmd::Indirect { signature, .. } if has("eitiny") => {
                    n += 1;
                    let kinds: Vec<u32> = self.frame.signatures.iter().find(|s| s.id == signature).map_or(Vec::new(), |s| s.args.iter().map(|a| a[0]).collect());
                    let has_kind = |k: i32| kinds.contains(&(k as u32));
                    if has_kind(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0) {
                        out.push(Cmd::Dispatch { groups: [1, 1, 1] });
                    } else if has_kind(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH.0) {
                        out.push(Cmd::DispatchMesh { groups: [1, 1, 1] });
                    } else if has_kind(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED.0) {
                        out.push(Cmd::DrawIndexed { indices: 3, instances: 0, first: 0, base: 0, first_instance: 0 });
                    } else {
                        out.push(Cmd::Draw { vertices: 3, instances: 0, first: 0, first_instance: 0 });
                    }
                }
                // Root constants, tables and views set to what the slot holds already, with the root signature
                // not set again and no execution between (an execution may change them): a no-op for the card.
                Cmd::Constants { graphics, param, offset, values } if has("dupconst") => {
                    let key = (u8::from(graphics), param, offset, 0u8);
                    if kept.get(&key) == Some(&values) {
                        n += 1;
                        continue;
                    }
                    kept.insert(key, values.clone());
                    out.push(Cmd::Constants { graphics, param, offset, values });
                }
                Cmd::RootSignature { graphics, root } if has("dupconst") => {
                    kept.clear();
                    out.push(Cmd::RootSignature { graphics, root });
                }
                c @ Cmd::Indirect { .. } if has("dupconst") => {
                    kept.clear();
                    out.push(c);
                }
                Cmd::Pipeline { pso } if has("duppso") => {
                    if bound == pso {
                        n += 1;
                        continue;
                    }
                    bound = pso;
                    out.push(Cmd::Pipeline { pso });
                }
                Cmd::Dispatch { .. } if has("tiny") => {
                    n += 1;
                    out.push(Cmd::Dispatch { groups: [1, 1, 1] });
                }
                Cmd::DispatchMesh { .. } if has("tiny") => {
                    n += 1;
                    out.push(Cmd::DispatchMesh { groups: [1, 1, 1] });
                }
                Cmd::Heaps { heaps: h } if has("dupheaps") => {
                    if heaps.as_ref() == Some(&h) {
                        n += 1;
                        continue;
                    }
                    heaps = Some(h.clone());
                    out.push(Cmd::Heaps { heaps: h });
                }
                Cmd::RootSignature { graphics, root } if has("dupheaps") => {
                    if sig[usize::from(graphics)] == root {
                        n += 1;
                        continue;
                    }
                    sig[usize::from(graphics)] = root;
                    out.push(Cmd::RootSignature { graphics, root });
                }
                c => out.push(c),
            }
        }
        (out, n)
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub loops: u32,
    /// Put back, before each run, what the run before changed.
    pub restore: bool,
    /// Time every command, not only lists.
    pub detailed: bool,
    /// Shaders listed.
    pub top: usize,
    /// Where the picture goes (default: `replay.png` in the capture).
    pub image: Option<PathBuf>,
    pub buffers: Buffers,
    /// Of those, only the ones all of these match ([`chosen`]).
    pub only_buffers: Vec<String>,
    pub no_barriers: bool,
    pub merge_barriers: bool,
    pub skip_clamps: bool,
    /// The clamps in batches (`edit::batch_clamps`); 2: carefully.
    pub batch_clamps: u32,
    pub skip_hash_passes: bool,
    /// Only the one-group dispatches of the hash and compare passes left out:
    /// the share of those passes a table of runs could save at most.
    pub skip_small_compares: bool,
    /// Leave out all title draws and dispatches, keeping only the layer's own
    /// passes, copies, clears and barriers (measures the layer's card overhead).
    pub skip_title_work: bool,
    /// The compare's results of an earlier run (one dword a piece): the
    /// compare passes are cut to the pieces it found changed. An oracle for
    /// what a perfect predictor of shader writes could save; the replay only.
    pub compare_oracle: Option<std::sync::Arc<Vec<u32>>>,
    pub one_submit: bool,
    /// Not 0: every shader-visible view heap shows at this slot a raw buffer whose word `k` is
    /// `k`, for shaders translated with the tables' index buffer there
    /// (`victory_shader::emit::set_index_tables`): a table's address then reads the very heap
    /// index it named, so the frame must give the same picture and the difference in time is
    /// the card's price of reading the index.
    pub index_identity: u32,
    /// Copies of what the CPU wrote leave alone what the card wrote in this
    /// run (`merge`).
    pub merge: bool,
    /// A full wait after every command that works.
    pub wait_all: bool,
    /// Each list sent on its own, and waited for.
    pub wait_lists: bool,
    /// Milliseconds the sender waits after each submission, as a title does
    /// that prepares the next one meanwhile: the card stands idle.
    pub pace: f64,
    /// The card kept awake meanwhile (`crate::host::awake`).
    pub awake: bool,
    /// Run only these lists (by their place in the frame).
    pub only: Option<(u32, u32)>,
    /// The last command that runs (list, command); after it only barriers.
    pub until: Option<(u32, usize)>,
    /// Skip what runs a pipeline whose name or shader hash has one of
    /// these in it.
    pub skip_shaders: Vec<String>,
    /// Shaders taken from this folder where it has them: `<hash>.dxil`, by
    /// the hash the runtime names the title's shader by (ours: by their own).
    pub shaders: Option<PathBuf>,
    /// With `compare`: the folder the shaders of the second are from.
    pub shaders_b: Option<PathBuf>,
    /// Each named shader must be substituted, without falling back to the
    /// recorded PSO, in every pipeline that uses it in each supplied arm.
    pub require_shaders: Vec<String>,
    /// Run the frame unchanged first, and compare.
    pub compare: bool,
    /// The debug layer, if it is installed.
    pub debug: bool,
    /// The system's breadcrumbs after every command, as
    /// `VICTORY_D3D12_DRED=light` has them.
    pub breadcrumbs: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            loops: 5,
            restore: true,
            detailed: false,
            top: 20,
            image: None,
            buffers: Buffers::AsRecorded,
            only_buffers: Vec::new(),
            no_barriers: false,
            merge_barriers: false,
            skip_clamps: false,
            batch_clamps: 0,
            skip_hash_passes: false,
            skip_small_compares: false,
            skip_title_work: false,
            compare_oracle: None,
            one_submit: false,
            index_identity: 0,
            merge: true,
            wait_all: false,
            wait_lists: false,
            pace: 0.0,
            awake: false,
            only: None,
            until: None,
            skip_shaders: Vec::new(),
            shaders: None,
            shaders_b: None,
            require_shaders: Vec::new(),
            compare: false,
            debug: false,
            breadcrumbs: false,
        }
    }
}

impl Options {
    fn edited(&self) -> bool {
        self.no_barriers
            || self.merge_barriers
            || xcut().is_some()
            || self.skip_clamps
            || self.batch_clamps > 0
            || self.skip_hash_passes
            || native_cfg().is_some()
            || census_cuts().is_some()
            || self.skip_small_compares
            || self.skip_title_work
            || self.compare_oracle.is_some()
            || self.one_submit
            || self.wait_all
            || self.wait_lists
            || self.only.is_some()
            || !self.skip_shaders.is_empty()
    }

    /// The same without the experiments.
    fn plain(&self) -> Options {
        Options {
            no_barriers: false,
            merge_barriers: false,
            skip_clamps: false,
            batch_clamps: 0,
            skip_hash_passes: false,
            skip_small_compares: false,
            skip_title_work: false,
            compare_oracle: None,
            one_submit: false,
            index_identity: 0,
            wait_all: false,
            wait_lists: false,
            awake: false,
            only: None,
            skip_shaders: Vec::new(),
            ..self.clone()
        }
    }
}

/// How a run went.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Per loop: from the first list's start to the last one's end, in ms.
    pub frame_ms: Vec<f64>,
    /// Per loop: how long the lists of submissions ran.
    pub busy_ms: Vec<f64>,
    /// Per loop: copies of ours that stand for what the CPU wrote.
    pub delta_ms: Vec<f64>,
    /// Of the last loop, by submission: lists, ms.
    pub submits: Vec<(usize, f64)>,
    /// With detailed timing: ms (median of the loops) and count by category.
    pub categories: Vec<(String, f64, u32)>,
    /// With detailed timing: ms, count and name of the costliest pipelines.
    pub shaders: Vec<(f64, u32, String)>,
    /// Against the presented picture: dB (infinite: the same), and whether
    /// its bytes are the same.
    pub picture: Option<(f64, bool)>,
    /// Of each loop's picture: dB against the presented one, and its hash.
    pub pictures: Vec<(f64, String)>,
    /// Count exact recorded-byte matches (including non-RGB components), not
    /// merely equal RGB hashes. A missing readback does not count as a match.
    pub exact_pictures: usize,
    // Retain the final readback of this arm, not the other arm's live image.
    last_picture: Option<Picture>,
    /// Things to know: from the capture and the replay.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
struct Picture {
    db: f64,
    exact: bool,
    hash: String,
    recorded_hash: String,
    rgb: Vec<u8>,
}

impl Report {
    pub fn median_ms(&self) -> f64 {
        median(&self.frame_ms)
    }

    /// The report as text.
    pub fn text(&self, what: &str) -> String {
        let mut t = String::new();
        let ms = |v: &[f64]| {
            v.iter()
                .map(|x| format!("{x:.2}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = writeln!(
            t,
            "{what}: {:.2} ms on the card (median of {})",
            self.median_ms(),
            self.frame_ms.len()
        );
        let _ = writeln!(t, "  loops, ms: {}", ms(&self.frame_ms));
        let (busy, delta) = (median(&self.busy_ms), median(&self.delta_ms));
        let idle = (self.median_ms() - busy - delta).max(0.0);
        let _ = writeln!(
            t,
            "  submissions busy {busy:.2} ms, copies standing for CPU writes {delta:.2} ms, between submissions {idle:.2} ms"
        );
        let _ = writeln!(t, "  by submission (lists: ms): {}", {
            self.submits
                .iter()
                .enumerate()
                .map(|(i, (n, ms))| format!("{i} ({n}): {ms:.2}"))
                .collect::<Vec<_>>()
                .join(", ")
        });
        if !self.categories.is_empty() {
            let _ = writeln!(t, "  by kind of command, ms (commands):");
            for (name, ms, n) in &self.categories {
                let _ = writeln!(t, "    {ms:8.2}  {n:6}  {name}");
            }
        }
        if !self.shaders.is_empty() {
            let _ = writeln!(t, "  costliest pipelines, ms (commands):");
            for (ms, n, name) in &self.shaders {
                let _ = writeln!(t, "    {ms:8.2}  {n:6}  {name}");
            }
        }
        match self.picture {
            Some((_, true)) => _ = writeln!(t, "  picture: the same bytes as presented"),
            Some((db, false)) => {
                _ = writeln!(
                    t,
                    "  picture: differs from the presented one, PSNR {db:.1} dB"
                )
            }
            None => {}
        }
        if self.pictures.len() > 1 {
            let all: Vec<String> = self
                .pictures
                .iter()
                .map(|(db, hash)| format!("{db:.1} dB {}", &hash[..8]))
                .collect();
            let kinds: HashSet<&String> = self.pictures.iter().map(|p| &p.1).collect();
            let _ = writeln!(
                t,
                "  pictures of the loops: {} different: {}",
                kinds.len(),
                all.join(", ")
            );
        }
        if !self.pictures.is_empty() {
            let _ = writeln!(t, "  exact recorded-byte pictures: {}/{} loops", self.exact_pictures, self.frame_ms.len());
        }
        for n in &self.notes {
            let _ = writeln!(t, "  note: {n}");
        }
        t
    }
}

/// Whether `--only-buffers` means a buffer: all of `only` match it.
/// `name=<text in its name>`, `min=<bytes>`, `max=<bytes>`,
/// `seen=<how the CPU saw it>`, `id=<a>..<b>`; with `!` in front: that does not.
fn chosen(r: &wire::Resource, only: &[String]) -> bool {
    only.iter().all(|f| {
        let (no, f) = match f.strip_prefix('!') {
            Some(f) => (true, f),
            None => (false, f.as_str()),
        };
        let (key, value) = f.split_once('=').unwrap_or(("name", f));
        let number = value.parse().unwrap_or(0u64);
        let is = match key {
            "min" => r.desc.width >= number,
            "max" => r.desc.width <= number,
            "seen" => {
                matches!(&r.place, Place::Committed { props, .. } if format!("{:?}", gpu::seen(props)).eq_ignore_ascii_case(value))
            }
            "id" => value.split_once("..").is_some_and(|(a, b)| {
                (a.parse().unwrap_or(0)..b.parse().unwrap_or(u32::MAX)).contains(&r.id)
            }),
            _ => r.name.contains(value),
        };
        is != no
    })
}

fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// The folder of a capture: `folder`, or the last `capture-<n>` in it that
/// is complete.
pub fn find(folder: &Path) -> Result<PathBuf> {
    if folder.join("frame.bin").exists() {
        return Ok(folder.to_owned());
    }
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in std::fs::read_dir(folder)
        .with_context(|| format!("{}", folder.display()))?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(n) = name.strip_prefix("capture-").and_then(|n| n.parse().ok()) else {
            continue;
        };
        if entry.path().join("frame.bin").exists() && best.as_ref().is_none_or(|b| b.0 < n) {
            best = Some((n, entry.path()));
        }
    }
    best.map(|b| b.1)
        .ok_or_else(|| anyhow!("no capture (frame.bin) in {}", folder.display()))
}

/// The stage and hash by which the runtime names each of the title's shaders
/// in a capture.
pub fn title_shaders(folder: &Path) -> Result<std::collections::BTreeSet<(String, String)>> {
    let frame = Frame::read(&find(folder)?.join("frame.bin"))?;
    let mut all = std::collections::BTreeSet::new();
    for p in &frame.pipelines {
        for part in &p.parts {
            if let wire::Part::Code { blob, .. } = part
                && let Some(hash) = title_hash(p, *blob)
            {
                let at = p.name.find(hash).unwrap_or(0);
                let stage = p.name[..at].trim_end().rsplit(['[', ' ']).next().unwrap_or("");
                all.insert((stage.to_owned(), hash.to_owned()));
            }
        }
    }
    Ok(all)
}

/// Exact runtime or recorded DXIL digest, never a substring match.
pub fn exact_shader_hashes(hashes: &[String]) -> Result<std::collections::BTreeSet<String>> {
    let mut out = std::collections::BTreeSet::new();
    for h in hashes {
        anyhow::ensure!(h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()), "expected a 16-hex shader hash, got {h:?}");
        out.insert(h.to_ascii_lowercase());
    }
    Ok(out)
}

/// The hash by which the runtime names the title's shader that code blob
/// `blob` of pipeline `p` is the translation of.
fn title_hash(p: &wire::Pipeline, blob: u32) -> Option<&str> {
    let kind = p.parts.iter().find_map(|part| match part {
        wire::Part::Code { kind, blob: b } if *b == blob => Some(*kind),
        _ => None,
    })?;
    let stage = match D3D12_PIPELINE_STATE_SUBOBJECT_TYPE(kind) {
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS => "vertex ",
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS => "pixel ",
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS => "mesh ",
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS => "compute ",
        _ => return None,
    };
    let at = p.name.find(stage)? + stage.len();
    p.name.get(at..at + 16)
}

fn shader_hash(frame: &Frame, p: &wire::Pipeline, blob: u32) -> Option<String> {
    title_hash(p, blob).map(str::to_owned).or_else(|| {
        frame.codes.get(blob as usize).map(|c| c.hash[..8].iter().map(|b| format!("{b:02x}")).collect())
    })
}

fn unchanged_image(folder: &Path, image: Option<&Path>) -> PathBuf {
    let Some(path) = image else { return folder.join("replay-unchanged.png") };
    let mut stem = path.file_stem().unwrap_or_default().to_os_string();
    stem.push("-unchanged.png");
    path.with_file_name(stem)
}

/// Writes the DXIL of the pipelines whose name has `text` in it to `shaders`
/// in the capture, and the pipelines' descriptions; what was written.
pub fn dump(folder: &Path, text: &str) -> Result<Vec<String>> {
    let folder = find(folder)?;
    let frame = Frame::read(&folder.join("frame.bin"))?;
    let file = File::open(folder.join("shaders.bin"))?;
    let to = folder.join("shaders");
    std::fs::create_dir_all(&to)?;
    let mut out = Vec::new();
    for p in frame.pipelines.iter().filter(|p| p.name.contains(text)) {
        let mut line = format!("pipeline {} {}:", p.id, p.name);
        for part in &p.parts {
            match part {
                wire::Part::Code { kind, blob } => {
                    let c = &frame.codes[*blob as usize];
                    let mut bytes = vec![0; c.len as usize];
                    read_at(&file, &mut bytes, c.at)?;
                    let name: String = c.hash[..8].iter().map(|b| format!("{b:02x}")).collect();
                    std::fs::write(to.join(format!("{name}.dxil")), bytes)?;
                    let _ = write!(line, " {kind}={name}.dxil");
                }
                wire::Part::Root { root } => {
                    if let Some((_, blob)) = frame.roots.iter().find(|r| r.0 == *root) {
                        std::fs::write(to.join(format!("root-{root}.bin")), &blob.0)?;
                    }
                    let _ = write!(line, " root-{root}.bin");
                }
                other => {
                    let _ = write!(line, " {other:?}");
                }
            }
        }
        out.push(line);
    }
    Ok(out)
}

/// Writes, one line each, the commands of lists (by their place in the
/// frame), and before them the frame's buffers: `--listing`.
pub fn listing(folder: &Path, lists: (u32, u32), line: &mut dyn FnMut(&str)) -> Result<()> {
    let frame = Frame::read(&find(folder)?.join("frame.bin"))?;
    let pipelines: HashMap<u32, &str> =
        frame.pipelines.iter().map(|p| (p.id, p.name.as_str())).collect();
    for r in &frame.resources {
        if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
            let place = match &r.place {
                Place::Committed { props, .. } => format!("{:?}", gpu::seen(props)),
                other => format!("{other:?}"),
            };
            line(&format!("buffer {} {} bytes, {place}: {}", r.id, r.desc.width, r.name));
        } else {
            let d = &r.desc;
            line(&format!(
                "texture {} {}x{}x{} mips {} f{}: {}",
                r.id, d.width, d.height, d.depth, d.mips, d.format, r.name
            ));
        }
    }
    let mut place = 0;
    for (i, s) in frame.submits.iter().enumerate() {
        for &l in s.lists.iter().filter(|&&l| l != MISSING) {
            let here = place;
            place += 1;
            if here < lists.0 || here > lists.1 {
                continue;
            }
            line(&format!("list {here} of submission {i}"));
            for (n, c) in Cmd::all(&frame.lists[l as usize].commands.0)?.iter().enumerate() {
                match c {
                    Cmd::Pipeline { pso } => {
                        line(&format!("{n} Pipeline {pso} {}", pipelines.get(pso).copied().unwrap_or_default()));
                    }
                    c => line(&format!("{n} {c:?}")),
                }
            }
        }
    }
    Ok(())
}

/// Loads a capture and runs it: the whole of `victory replay`. The reports,
/// with what each is of.
pub fn replay(folder: &Path, options: &Options) -> Result<Vec<(String, Report)>> {
    let mut player = Player::load(folder, options)?;
    let mut out = Vec::new();
    if options.compare && (options.edited() || options.shaders_b.is_some()) {
        // Turn by turn: what else the machine does falls on both.
        let image = Some(unchanged_image(&player.folder, options.image.as_deref()));
        let plain = Options {
            image,
            ..options.plain()
        };
        let mut a = player.prepare(&plain)?;
        // The lists of the first hold its pipelines by name alone: kept.
        let _pipelines = match &options.shaders_b {
            Some(folder) => {
                let kept = std::mem::take(&mut player.pipelines);
                player.make_pipelines(Some(folder), &options.require_shaders)?;
                kept
            }
            None => HashMap::new(),
        };
        let mut b = player.prepare(options)?;
        let (mut stamps_a, mut stamps_b) = (Vec::new(), Vec::new());
        for _ in 0..options.loops.max(1) {
            stamps_a.push(player.once(&plain, &mut a)?);
            stamps_b.push(player.once(options, &mut b)?);
        }
        out.push(("unchanged".into(), player.finish(&plain, a, &stamps_a, false)?));
        let mut report = player.finish(options, b, &stamps_b, false)?;
        // The merger and debug queue belong to the shared player, not either
        // arm. Do not attribute their accumulated counts to the first arm.
        if player.merging {
            report.notes.extend(player.merge_notes(options.loops.max(1).saturating_mul(2))?.into_iter().map(|n| format!("combined A/B: {n}")));
        }
        if let Some(q) = &player.info {
            report.notes.extend(debug_messages(q).into_iter().map(|n| format!("combined A/B: {n}")));
        }
        out.push(("with the experiments".into(), report));
        return Ok(out);
    }
    let what = if options.edited() {
        "with the experiments"
    } else {
        "unchanged"
    };
    out.push((what.into(), player.run(options)?));
    Ok(out)
}

struct Dma {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    value: u64,
    lists: Vec<(ID3D12CommandAllocator, ID3D12CommandList)>,
    _pc: ID3D12Resource,
}

struct Object {
    res: ID3D12Resource,
    va: u64,
    /// In the capture's `resources`.
    index: usize,
    subs: u32,
}

/// One version of a shader-visible descriptor heap.
struct Version {
    heap: ID3D12DescriptorHeap,
    gpu: u64,
}

pub struct Player {
    pub folder: PathBuf,
    frame: Frame,
    device: ID3D12Device,
    worker: Worker,
    info: Option<ID3D12InfoQueue>,
    frequency: f64,
    objects: HashMap<u32, Object>,
    _heaps: HashMap<u32, ID3D12Heap>,
    roots: HashMap<u32, ID3D12RootSignature>,
    pipelines: HashMap<u32, ID3D12PipelineState>,
    signatures: HashMap<u32, ID3D12CommandSignature>,
    queries: HashMap<u32, ID3D12QueryHeap>,
    /// Descriptor heaps by id, in their versions; each submission's version.
    descriptors: HashMap<u32, (Vec<Version>, u64)>,
    version_of: Vec<usize>,
    /// Render target, depth and CPU UAV-clear views by what they are of.
    targets: HashMap<Slot, D3D12_CPU_DESCRIPTOR_HANDLE>,
    _target_heaps: Vec<ID3D12DescriptorHeap>,
    /// The buffer of `Options::index_identity`, which the heaps' views show.
    _indices: Option<ID3D12Resource>,
    /// Copies of what the frame changes, as at its start.
    masters: Vec<(u32, ID3D12Resource)>,
    /// What the CPU wrote between submissions, and for each submission
    /// where in it.
    deltas: Option<ID3D12Resource>,
    delta_parts: Vec<Vec<(Delta, u64)>>,
    /// States at the start of the frame and after it.
    start: HashMap<u32, Vec<u32>>,
    end: HashMap<u32, Vec<u32>>,
    /// For `Options::merge`.
    merger: Option<merge::Merger>,
    merging: bool,
    /// Resources the card may write in the frame.
    card_writes: HashSet<u32>,
    /// The results of clamp passes ([`RESULTS`]).
    results: Option<ID3D12Resource>,
    /// Other buffers of ours that commands name.
    extra: HashMap<u32, ID3D12Resource>,
    commands: Vec<Vec<Cmd>>,
    /// `VICTORY_REPLAY_R2_DMA=<width>:<r2 bytes>:<bytes a frame>` (an experiment): the start of that
    /// buffer is also held in cached PC memory; before each submission a copy list on a copy
    /// queue moves that submission's share of the frame's bytes from there to the card's copy,
    /// and the drawing queue waits for it, as the live layer would.
    dma: Option<Dma>,
    /// Resources in the states of the start (not those of the end).
    fresh: bool,
    /// States as the last run left them (`diverge`).
    at: States,
    notes: Vec<String>,
}

/// What a command of a list is timed as.
type Stamp = (usize, &'static str, u32);

/// With a stamp of a copy to a texture: this bit and the texture's number
/// stand for the pipeline's.
const COPY_TO: u32 = 1 << 31;

/// A list made from commands, with what its timestamps are of.
struct Built {
    _allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// The query of its start; its end is the one before the next list's.
    first: u32,
    last: u32,
    stamps: Vec<Stamp>,
}

/// Known missing writes or synchronization cannot be repaired while replaying.
/// Inspection through the wire format remains available without a device.
fn required_commands(notes: &[String], commands: &[Vec<Cmd>]) -> Result<()> {
    let missing = [
        "command list method ClearUnorderedAccessViewUint is not recorded",
        "command list method ClearUnorderedAccessViewFloat is not recorded",
        "command list method Barrier is not recorded",
        "enhanced barrier group type ",
    ];
    if let Some(note) = notes
        .iter()
        .find(|n| missing.iter().any(|m| n.starts_with(*m)))
    {
        bail!(
            "cannot execute this incomplete capture: {note}. Record a new frame with those \
             methods supported; --listing or --flow can still inspect the old capture without \
             running it on the card"
        );
    }
    for c in commands.iter().flatten() {
        if let Cmd::EnhancedBarriers { groups } = c {
            for group in groups {
                if let EnhancedGroup::Unsupported { kind, .. } = group {
                    let what = if *kind == D3D12_BARRIER_TYPE_TEXTURE.0 {
                        "texture"
                    } else {
                        "unknown"
                    };
                    bail!("cannot execute an enhanced {what} barrier group (type {kind}): its layout changes were not recorded");
                }
            }
        }
    }
    Ok(())
}

/// The player does not track buffer promotions within a submission. A full
/// wait between lists cannot replace the decay at ExecuteCommandLists' end.
/// One recorded submission needs no such boundary removed; its initial CPU
/// deltas are uploaded before the frame runs.
fn required_options(submissions: usize, options: &Options) -> Result<()> {
    if options.one_submit && submissions != 1 {
        bail!(
            "--one-submit requires exactly one recorded submission; this capture has {submissions}. \
             Merging submissions can remove resource-state decay that the replay does not track. \
             Replay without --one-submit to preserve the recorded boundaries"
        );
    }
    Ok(())
}

impl Player {
    pub fn load(folder: &Path, options: &Options) -> Result<Player> {
        let folder = find(folder)?;
        let began = Instant::now();
        let frame = Frame::read(&folder.join("frame.bin"))?;
        let commands: Vec<Vec<Cmd>> = frame
            .lists
            .iter()
            .map(|l| Cmd::all(&l.commands.0))
            .collect::<std::result::Result<_, _>>()?;
        required_commands(&frame.notes, &commands)?;
        required_options(frame.submits.len(), options)?;
        let (device, info) = make_device(&frame, options.debug, options.breadcrumbs)?;
        if commands.iter().flatten().any(|c| matches!(c, Cmd::EnhancedBarriers { .. })) {
            let mut caps = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            // SAFETY: a feature structure of its size, on the new device.
            unsafe {
                device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&raw mut caps).cast(),
                    size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
                )
            }
            .context("the capture requires enhanced barrier support")?;
            if !caps.EnhancedBarriersSupported.as_bool() {
                bail!("the capture requires enhanced barriers, which this device does not support");
            }
        }
        // SAFETY: plain creation and queries.
        let (queue, frequency) = unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let frequency = queue.GetTimestampFrequency()? as f64;
            (queue, frequency)
        };
        let mut player = Player {
            folder,
            worker: Worker::new(&device, &queue)?,
            device,
            info,
            frequency,
            objects: HashMap::new(),
            _heaps: HashMap::new(),
            roots: HashMap::new(),
            pipelines: HashMap::new(),
            signatures: HashMap::new(),
            queries: HashMap::new(),
            descriptors: HashMap::new(),
            version_of: Vec::new(),
            targets: HashMap::new(),
            _target_heaps: Vec::new(),
            _indices: None,
            masters: Vec::new(),
            deltas: None,
            delta_parts: Vec::new(),
            start: HashMap::new(),
            end: HashMap::new(),
            merger: None,
            merging: false,
            card_writes: HashSet::new(),
            results: None,
            extra: HashMap::new(),
            dma: None,
            commands,
            fresh: true,
            at: States::default(),
            notes: frame
                .notes
                .iter()
                .map(|n| format!("recorder: {n}"))
                .collect(),
            frame,
        };
        player.check()?;
        let mut steps: Vec<(&str, std::time::Duration)> = Vec::new();
        let mut step = |what: &'static str, at: &mut Instant| {
            steps.push((what, at.elapsed()));
            *at = Instant::now();
        };
        let mut at = Instant::now();
        player.make_resources(options.buffers, &options.only_buffers)?;
        step("resources", &mut at);
        player.make_pipelines(options.shaders.as_deref(), &options.require_shaders)?;
        step("pipelines", &mut at);
        player.make_descriptors(options.index_identity)?;
        step("descriptors", &mut at);
        player.load_contents()?;
        step("contents", &mut at);
        player.make_masters(options.buffers, options.restore)?;
        step("copies to restore from", &mut at);
        let steps: Vec<String> = steps
            .iter()
            .map(|(w, d)| format!("{w} {:.1} s", d.as_secs_f64()))
            .collect();
        if let Some([budget, used, pc]) = player.memory() {
            let over = if used + 256 > budget {
                ": over the budget, so the system moves memory to the PC's and the times are not the card's"
            } else {
                ""
            };
            player.notes.push(format!(
                "{used} MB of the card's memory used, budget {budget} MB; {pc} MB of the PC's{over}"
            ));
        }
        player.notes.push(format!(
            "loaded in {:.1} s: {}",
            began.elapsed().as_secs_f64(),
            steps.join(", ")
        ));
        Ok(player)
    }

    fn note(&mut self, n: String) {
        tracing::warn!(id = "E-GPU-REPLAY-PLAY-EVENT", "{n}");
        self.notes.push(n);
    }

    /// Says what of the frame is not there.
    fn check(&mut self) -> Result<()> {
        let missing = self
            .frame
            .submits
            .iter()
            .flat_map(|s| &s.lists)
            .filter(|&&l| l == MISSING)
            .count();
        if missing > 0 {
            self.note(format!(
                "{missing} lists of the frame were not recorded: the frame is incomplete"
            ));
        }
        if self.frame.submits.is_empty() {
            bail!("the capture has no submission");
        }
        let buffers: HashSet<u32> = self.frame.resources.iter()
            .filter(|r| r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0)
            .map(|r| r.id)
            .collect();
        for c in self.commands.iter().flatten() {
            if let Cmd::EnhancedBarriers { groups } = c {
                for group in groups {
                    if let EnhancedGroup::Buffers { all } = group
                        && all.iter().any(|b| b.res == NONE || !buffers.contains(&b.res))
                    {
                        bail!("an enhanced buffer barrier names a missing or non-buffer resource");
                    }
                }
            }
        }
        let unknown = self
            .commands
            .iter()
            .flatten()
            .filter(|c| {
                matches!(
                    c,
                    Cmd::RootView {
                        va: Va::Unknown { .. },
                        ..
                    }
                )
            })
            .count();
        if unknown > 0 {
            self.note(format!(
                "{unknown} root views name memory in no known buffer: they are null in the replay"
            ));
        }
        Ok(())
    }

    fn resource(&self, id: u32) -> Option<&ID3D12Resource> {
        if id == RESULTS {
            return self.results.as_ref();
        }
        self.objects
            .get(&id)
            .map(|o| &o.res)
            .or_else(|| self.extra.get(&id))
    }

    /// `VICTORY_REPLAY_R2_PC=<width>:<bytes>` (an experiment, replay only): the buffer of that
    /// width is a reserved buffer whose first `bytes` lie in cached PC memory and the rest on
    /// the card, to time the card reading that part over the bus with the views unchanged.
    fn r2_pc(&self, width: u64, is_buffer: bool) -> Option<u64> {
        let v = std::env::var("VICTORY_REPLAY_R2_PC").ok()?;
        let (w, n) = v.split_once(':')?;
        (is_buffer && w.trim().parse::<u64>().ok()? == width).then(|| n.trim().parse().ok()).flatten()
    }

    fn r2_reserved(&self, desc: &D3D12_RESOURCE_DESC, pc: u64, made: &mut Option<ID3D12Resource>, keep: &mut Vec<ID3D12Heap>) -> windows::core::Result<()> {
        const TILE: u64 = 65536;
        let pc = pc.div_ceil(TILE) * TILE;
        let rest = desc.Width.div_ceil(TILE) * TILE - pc;
        let heap = |ty: D3D12_HEAP_TYPE, page, pool, size: u64| -> windows::core::Result<ID3D12Heap> {
            let d = D3D12_HEAP_DESC {
                SizeInBytes: size,
                Properties: D3D12_HEAP_PROPERTIES { Type: ty, CPUPageProperty: page, MemoryPoolPreference: pool, ..Default::default() },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            };
            let mut h: Option<ID3D12Heap> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateHeap(&d, &mut h) }?;
            h.ok_or_else(windows::core::Error::empty)
        };
        let near = heap(D3D12_HEAP_TYPE_CUSTOM, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_MEMORY_POOL_L0, pc)?;
        let far = heap(D3D12_HEAP_TYPE_DEFAULT, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_MEMORY_POOL_UNKNOWN, rest)?;
        // SAFETY: plain creation and mapping; the queue is idle after the wait.
        unsafe {
            self.device.CreateReservedResource(desc, D3D12_RESOURCE_STATE_COMMON, None, made)?;
            let res = made.as_ref().ok_or_else(windows::core::Error::empty)?;
            let tiles = |n: u64| (n / TILE) as u32;
            let starts = [
                D3D12_TILED_RESOURCE_COORDINATE::default(),
                D3D12_TILED_RESOURCE_COORDINATE { X: tiles(pc), ..Default::default() },
            ];
            let sizes = [
                D3D12_TILE_REGION_SIZE { NumTiles: tiles(pc), UseBox: false.into(), ..Default::default() },
                D3D12_TILE_REGION_SIZE { NumTiles: tiles(rest), UseBox: false.into(), ..Default::default() },
            ];
            let heaps = [near.clone(), far.clone()];
            let flags = [D3D12_TILE_RANGE_FLAG_NONE; 2];
            let offsets = [0u32; 2];
            let counts = [tiles(pc), tiles(rest)];
            let q = &self.worker.queue;
            for i in 0..2 {
                q.UpdateTileMappings(
                    res,
                    1,
                    Some(&starts[i]),
                    Some(&sizes[i]),
                    &heaps[i],
                    1,
                    Some(&flags[i]),
                    Some(&offsets[i]),
                    Some(&counts[i]),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            q.Signal(&fence, 1)?;
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        keep.push(near);
        keep.push(far);
        Ok(())
    }

    fn va(&self, va: &Va) -> u64 {
        match va {
            Va::At { res, offset } => self.objects.get(res).map_or(0, |o| o.va + offset),
            _ => 0,
        }
    }

    fn make_resources(&mut self, buffers: Buffers, only: &[String]) -> Result<()> {
        // A heap of memory the CPU sees becomes one the card may write too:
        // what the CPU wrote is put back by the card.
        let props = |p: &wire::HeapProps, buffer: bool| -> D3D12_HEAP_PROPERTIES {
            let pc = |page| D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: page,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let card = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let gpu_upload = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                ..Default::default()
            };
            match (gpu::seen(p), buffers) {
                (Seen::ReadBack, _) => gpu::to_props(p),
                (_, Buffers::GpuUpload) if buffer => gpu_upload,
                (_, Buffers::Card) if buffer => card,
                (Seen::No, Buffers::Pc) if buffer => pc(D3D12_CPU_PAGE_PROPERTY_WRITE_BACK),
                (Seen::Combined, _) if p.kind > D3D12_HEAP_TYPE_CUSTOM.0 => card,
                (Seen::Combined, _) => pc(D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE),
                _ => gpu::to_props(p),
            }
        };
        // Flags a replay has no use for: sharing, display, not zeroed.
        const DROP: i32 = 0x1 | 0x8 | 0x20 | 0x1000;
        let used_by_buffers_only: HashSet<u32> = {
            let mut textures = HashSet::new();
            for r in &self.frame.resources {
                if let Place::Placed { heap, .. } = r.place
                    && r.desc.dimension != D3D12_RESOURCE_DIMENSION_BUFFER.0
                {
                    textures.insert(heap);
                }
            }
            self.frame
                .heaps
                .iter()
                .map(|h| h.id)
                .filter(|id| !textures.contains(id))
                .collect()
        };
        for h in &self.frame.heaps {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: h.size,
                Properties: props(&h.props, only.is_empty() && used_by_buffers_only.contains(&h.id)),
                Alignment: h.alignment,
                Flags: D3D12_HEAP_FLAGS(h.flags & !DROP),
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateHeap(&desc, &mut heap) }
                .with_context(|| format!("heap {}", h.id))?;
            self._heaps.extend(heap.map(|heap| (h.id, heap)));
        }
        let mut keep_heaps: Vec<ID3D12Heap> = Vec::new();
        let mut failed = 0;
        let mut moves: BTreeMap<String, (u32, u64)> = BTreeMap::new();
        for (index, r) in self.frame.resources.iter().enumerate() {
            let is_buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
            let moved = is_buffer && chosen(r, only);
            if moved && let Place::Committed { props, .. } = &r.place {
                let seen = gpu::seen(props);
                let m = moves.entry(format!("{seen:?}")).or_insert((0u32, 0u64));
                *m = (m.0 + 1, m.1 + r.desc.width);
            }
            let desc = gpu::to_desc(&r.desc);
            let mut made: Option<ID3D12Resource> = None;
            let clear: Option<D3D12_CLEAR_VALUE> = r.clear.map(|c| {
                // SAFETY: 20 bytes that were a clear value.
                unsafe { std::mem::transmute::<[u32; 5], D3D12_CLEAR_VALUE>(c) }
            });
            let clear = clear.as_ref().map(|c| c as *const _);
            // SAFETY: plain creation from a description the host took.
            let result = unsafe {
                match &r.place {
                    Place::Placed { heap, offset } => match self._heaps.get(heap) {
                        Some(h) => self.device.CreatePlacedResource(
                            h,
                            *offset,
                            &desc,
                            D3D12_RESOURCE_STATE_COMMON,
                            clear,
                            &mut made,
                        ),
                        None => Err(windows::core::Error::empty()),
                    },
                    Place::Committed { .. } if self.r2_pc(r.desc.width, is_buffer).is_some() => {
                        self.r2_reserved(&desc, self.r2_pc(r.desc.width, is_buffer).unwrap_or(0), &mut made, &mut keep_heaps)
                    }
                    Place::Committed { props: p, flags } => {
                        let p = props(p, moved);
                        let state = if p.Type == D3D12_HEAP_TYPE_READBACK {
                            D3D12_RESOURCE_STATE_COPY_DEST
                        } else {
                            D3D12_RESOURCE_STATE_COMMON
                        };
                        self.device.CreateCommittedResource(
                            &p,
                            D3D12_HEAP_FLAGS(flags & !DROP),
                            &desc,
                            state,
                            clear,
                            &mut made,
                        )
                    }
                    Place::BackBuffer {} => {
                        let p = D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        };
                        self.device.CreateCommittedResource(
                            &p,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COMMON,
                            None,
                            &mut made,
                        )
                    }
                }
            };
            match (result, made) {
                (Ok(()), Some(res)) => {
                    // SAFETY: a live resource.
                    let va = if is_buffer {
                        unsafe { res.GetGPUVirtualAddress() }
                    } else {
                        0
                    };
                    self.objects.insert(
                        r.id,
                        Object {
                            res,
                            va,
                            index,
                            subs: gpu::subresources(&r.desc),
                        },
                    );
                }
                (e, _) => {
                    if failed == 0 {
                        tracing::warn!(id = "E-GPU-REPLAY-PLAY-RESOURCE-MADE", "resource {} not made: {e:?}: {r:?}", r.id);
                    }
                    failed += 1;
                }
            }
            if !is_buffer {
                self.start.insert(r.id, r.state.clone());
            }
        }
        if failed > 0 {
            self.note(format!("{failed} resources could not be made again"));
        }
        if !keep_heaps.is_empty() {
            self.note("the start of one buffer lies in cached PC memory, the rest on the card (VICTORY_REPLAY_R2_PC)".to_string());
            for (i, h) in keep_heaps.into_iter().enumerate() {
                self._heaps.insert(u32::MAX - i as u32, h);
            }
        }
        if buffers != Buffers::AsRecorded {
            self.notes.push(format!(
                "--buffers is of, by how the CPU saw them (buffers, bytes): {moves:?}"
            ));
        }
        Ok(())
    }

    fn make_pipelines(&mut self, shaders: Option<&Path>, required: &[String]) -> Result<()> {
        let required = exact_shader_hashes(required)?;
        let mut overrides = HashMap::new();
        if !required.is_empty() {
            let dir = shaders.context("--require-shader needs --shaders in every compared arm")?;
            for hash in &required {
                let bytes = std::fs::read(dir.join(format!("{hash}.dxil")))
                    .with_context(|| format!("required shader {hash} in {}", dir.display()))?;
                anyhow::ensure!(!bytes.is_empty(), "required shader {hash} is empty");
                let count = self.frame.pipelines.iter().filter(|p| p.parts.iter().any(|part| match part {
                    wire::Part::Code { blob, .. } => shader_hash(&self.frame, p, *blob).as_deref() == Some(hash.as_str()),
                    _ => false,
                })).count();
                anyhow::ensure!(count != 0, "required shader {hash} is not in a recorded pipeline");
                overrides.insert(hash.clone(), (bytes, count));
            }
        }
        for (id, blob) in &self.frame.roots {
            if self.roots.contains_key(id) {
                // (Made for another set of shaders: the root signatures are the same.)
                continue;
            }
            // `VICTORY_REPLAY_ROOT=<bits>` (replay.rs `root_flags`): the views' data declared static.
            let restyled = std::env::var("VICTORY_REPLAY_ROOT").ok().and_then(|v| v.trim().parse::<u32>().ok())
                .and_then(|bits| root_flags::restyle(&blob.0, bits));
            let bytes: &[u8] = restyled.as_deref().unwrap_or(&blob.0);
            // SAFETY: a blob the host took.
            let root = unsafe { self.device.CreateRootSignature(0, bytes) }
                .with_context(|| format!("root signature {id}"))?;
            self.roots.insert(*id, root);
        }
        for s in &self.frame.signatures {
            if self.signatures.contains_key(&s.id) {
                continue;
            }
            let desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: s.stride,
                NumArgumentDescs: s.args.len() as u32,
                pArgumentDescs: s.args.as_ptr().cast(),
                NodeMask: 0,
            };
            let mut made: Option<ID3D12CommandSignature> = None;
            // SAFETY: a description the host took.
            unsafe {
                self.device
                    .CreateCommandSignature(&desc, self.roots.get(&s.root), &mut made)?
            };
            self.signatures.extend(made.map(|m| (s.id, m)));
        }
        for q in &self.frame.query_heaps {
            if self.queries.contains_key(&q.id) {
                continue;
            }
            let desc = D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE(q.kind),
                Count: q.count,
                NodeMask: 0,
            };
            let mut made: Option<ID3D12QueryHeap> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateQueryHeap(&desc, &mut made)? };
            self.queries.extend(made.map(|m| (q.id, m)));
        }
        let file = File::open(self.folder.join("shaders.bin"))?;
        let device: ID3D12Device2 = self.device.cast()?;
        let next = AtomicUsize::new(0);
        type Made = std::result::Result<ID3D12PipelineState, String>;
        let made: std::sync::Mutex<Vec<(u32, Made)>> = std::sync::Mutex::default();
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get() / 2)
            .max(1);
        let (frame, roots) = (&self.frame, &self.roots);
        let (swapped, kept) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while let Some(p) = frame.pipelines.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let recorded = |i: u32| {
                            let c = frame.codes.get(i as usize)?;
                            let mut bytes = vec![0; c.len as usize];
                            read_at(&file, &mut bytes, c.at).ok()?;
                            Some(bytes)
                        };
                        let root = |id: u32| roots.get(&id).cloned();
                        let taken = std::cell::Cell::new(false);
                        let mut m = super::pso::make(&device, &p.parts, root, |i| {
                            let other = shaders.and_then(|dir| {
                                let hash = shader_hash(frame, p, i)?;
                                if let Some((bytes, _)) = overrides.get(&hash) {
                                    return Some(bytes.clone());
                                }
                                std::fs::read(dir.join(format!("{hash}.dxil"))).ok()
                            });
                            taken.set(taken.get() || other.is_some());
                            other.or_else(|| recorded(i))
                        });
                        let must = !required.is_empty() && p.parts.iter().any(|part| match part {
                            wire::Part::Code { blob, .. } => shader_hash(frame, p, *blob).is_some_and(|h| required.contains(&h)),
                            _ => false,
                        });
                        if taken.get() && m.is_err() && !must {
                            // Not for the root signature or the other stage recorded.
                            kept.fetch_add(1, Ordering::Relaxed);
                            m = super::pso::make(&device, &p.parts, root, recorded);
                        } else if taken.get() {
                            swapped.fetch_add(1, Ordering::Relaxed);
                        }
                        made.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((p.id, m));
                    }
                });
            }
        });
        let mut refused = Vec::new();
        for (id, m) in made.into_inner().unwrap_or_else(|e| e.into_inner()) {
            match m {
                Ok(p) => drop(self.pipelines.insert(id, p)),
                Err(e) => refused.push((id, e)),
            }
        }
        if shaders.is_some() {
            let n = format!(
                "{} of {} pipelines made with shaders of the folder given, {} refused with them (as recorded)",
                swapped.into_inner(),
                self.frame.pipelines.len(),
                kept.into_inner()
            );
            self.note(n);
        }
        if !required.is_empty() && !refused.is_empty() {
            let (id, e) = &refused[0];
            bail!("required shader replay: {} pipelines could not be made; first {}: {e}", refused.len(), self.pipeline_name(*id));
        }
        for hash in &required {
            let (bytes, count) = &overrides[hash];
            self.note(format!("required shader {hash}: {} pipelines admitted, override blake3 {}, folder {}", count, blake3::hash(bytes).to_hex(), shaders.expect("required folder checked").display()));
        }
        if let Some((id, e)) = refused.first() {
            let n = format!(
                "{} pipelines could not be made again, first {}: {e}",
                refused.len(),
                self.pipeline_name(*id)
            );
            self.note(n);
        }
        Ok(())
    }

    /// A pipeline's name for reports: what the host layer called it and the
    /// hashes of its shaders.
    fn pipeline_name(&self, id: u32) -> String {
        let Some(p) = self.frame.pipelines.iter().find(|p| p.id == id) else {
            return format!("pipeline {id}");
        };
        let code: Vec<String> = self.hashes(p);
        format!(
            "{} (DXIL {})",
            if p.name.is_empty() {
                "unnamed"
            } else {
                &p.name
            },
            code.join(" ")
        )
    }

    fn hashes(&self, p: &wire::Pipeline) -> Vec<String> {
        p.parts
            .iter()
            .filter_map(|part| match part {
                wire::Part::Code { blob, .. } => {
                    let c = self.frame.codes.get(*blob as usize)?;
                    Some(c.hash[..8].iter().map(|b| format!("{b:02x}")).collect())
                }
                _ => None,
            })
            .collect()
    }

    /// Makes a view; one of a resource that is not there is null.
    ///
    /// # Safety
    /// `at` is a slot of a heap of the view's type.
    unsafe fn view(&self, s: &Slot, at: D3D12_CPU_DESCRIPTOR_HANDLE, sampler: bool) {
        let gone = s.res != NONE && !self.objects.contains_key(&s.res);
        let res = self.objects.get(&s.res).map(|o| &o.res);
        let counter = self.objects.get(&s.counter).map(|o| &o.res);
        // The descriptions lie in the slot unaligned.
        // SAFETY: the slot's description is of its kind; the resources live.
        unsafe {
            match (s.kind, s.described != 0 && !gone) {
                (slot::CBV, described) => {
                    let mut d: D3D12_CONSTANT_BUFFER_VIEW_DESC = Default::default();
                    if described && let Some(o) = self.objects.get(&s.res) {
                        d = s
                            .desc
                            .as_ptr()
                            .cast::<D3D12_CONSTANT_BUFFER_VIEW_DESC>()
                            .read_unaligned();
                        d.BufferLocation = o.va + s.address();
                    }
                    self.device.CreateConstantBufferView(Some(&d), at);
                }
                (slot::SRV, true) => {
                    let d = s
                        .desc
                        .as_ptr()
                        .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
                        .read_unaligned();
                    self.device.CreateShaderResourceView(res, Some(&d), at);
                }
                (slot::SRV, false) if res.is_some() => {
                    self.device.CreateShaderResourceView(res, None, at)
                }
                (slot::UAV, true) => {
                    let d = s
                        .desc
                        .as_ptr()
                        .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
                        .read_unaligned();
                    self.device
                        .CreateUnorderedAccessView(res, counter, Some(&d), at);
                }
                (slot::UAV, false) if res.is_some() => {
                    self.device
                        .CreateUnorderedAccessView(res, None::<&ID3D12Resource>, None, at)
                }
                (slot::SAMPLER, true) => {
                    let mut d = s
                        .desc
                        .as_ptr()
                        .cast::<D3D12_SAMPLER_DESC>()
                        .read_unaligned();
                    // The quality switches (`sampler::tuned`) work in a replay
                    // as live: this is how their card cost is measured.
                    let (filter, bias, aniso) = crate::sampler::tuned(
                        d.Filter.0,
                        [d.AddressU.0, d.AddressV.0],
                        d.MaxLOD,
                        d.MipLODBias,
                        d.MaxAnisotropy,
                    );
                    d.Filter = D3D12_FILTER(filter);
                    d.MipLODBias = bias;
                    d.MaxAnisotropy = aniso;
                    self.device.CreateSampler(&d, at);
                }
                _ if sampler => {
                    let d = D3D12_SAMPLER_DESC {
                        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        ..Default::default()
                    };
                    self.device.CreateSampler(&d, at);
                }
                (slot::UAV, _) => {
                    let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT(41),
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        ..Default::default()
                    };
                    self.device.CreateUnorderedAccessView(
                        None::<&ID3D12Resource>,
                        None::<&ID3D12Resource>,
                        Some(&d),
                        at,
                    );
                }
                _ => {
                    let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT(41),
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        ..Default::default()
                    };
                    self.device
                        .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&d), at);
                }
            }
        }
    }

    /// The buffer of [`Options::index_identity`]: `entries` words, word `k` being `k`, in
    /// the card's memory.
    fn identity_indices(&mut self, entries: u32) -> Result<ID3D12Resource> {
        let bytes = u64::from(entries) * 4;
        let none = D3D12_RESOURCE_FLAG_NONE;
        let (from, data) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_UPLOAD, bytes, none)?;
        for k in 0..entries {
            // SAFETY: the mapping of `entries` words just made.
            unsafe { data.cast::<u32>().add(k as usize).write(k) };
        }
        let (to, _) = gpu::buffer(&self.device, D3D12_HEAP_TYPE_DEFAULT, bytes, none)?;
        // SAFETY: two buffers of ours of `bytes`; the run is waited for.
        self.worker.run(|list| unsafe { list.CopyBufferRegion(&to, 0, &from, 0, bytes) })?;
        Ok(to)
    }

    fn make_descriptors(&mut self, identity: u32) -> Result<()> {
        let mut indices: Option<ID3D12Resource> = None;
        if identity != 0 {
            let of_views = |h: &u32| {
                self.frame.descriptor_heaps.iter().any(|d| d.id == *h && d.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0)
            };
            let taken = |slot: u32| {
                self.frame.descriptor_heaps.iter().filter(|h| of_views(&h.id)).any(|h| {
                    h.runs.iter().any(|(first, n, s)| s.res != NONE && slot >= *first && slot - first < *n)
                }) || self.frame.submits.iter().flat_map(|s| &s.views).any(|v| v.1 == slot && of_views(&v.0))
            };
            if taken(identity) {
                let free = (1..identity).rev().find(|&slot| !taken(slot));
                bail!("the capture has a view at slot {identity}: the next free slot below is {free:?}");
            }
            let entries = self
                .frame
                .descriptor_heaps
                .iter()
                .filter(|h| of_views(&h.id) && h.count > identity)
                .map(|h| h.count)
                .max()
                .with_context(|| format!("no view heap reaches slot {identity}"))?;
            indices = Some(self.identity_indices(entries)?);
        }
        // A submission whose views replace ones that were in use gets a
        // version of the heaps of its own: lists are sent without waiting,
        // so a heap cannot be written between them.
        let mut now: HashMap<(u32, u32), Slot> = HashMap::new();
        let replaced: HashSet<(u32, u32)> = self
            .frame
            .submits
            .iter()
            .flat_map(|s| s.views.iter().map(|v| (v.0, v.1)))
            .collect();
        for h in &self.frame.descriptor_heaps {
            for (id, i) in replaced.iter().filter(|k| k.0 == h.id) {
                let k = h.runs.partition_point(|run| run.0 <= *i);
                if let Some((first, n, s)) = k.checked_sub(1).and_then(|k| h.runs.get(k))
                    && i - first < *n
                {
                    now.insert((*id, *i), *s);
                }
            }
        }
        // What each version changes against the one before.
        let mut versions: Vec<Vec<(u32, u32, Slot)>> = vec![Vec::new()];
        let mut touched: HashSet<(u32, u32)> = HashSet::new();
        for s in &self.frame.submits {
            let live =
                |old: Option<&Slot>| old.is_some_and(|o| o.kind == slot::SAMPLER || o.res != NONE);
            let news: Vec<&(u32, u32, Slot)> = s
                .views
                .iter()
                .filter(|(h, i, v)| now.get(&(*h, *i)) != Some(v))
                .collect();
            if news
                .iter()
                .any(|(h, i, _)| live(now.get(&(*h, *i))) || touched.contains(&(*h, *i)))
            {
                versions.push(Vec::new());
                touched.clear();
            }
            for (h, i, v) in news {
                now.insert((*h, *i), *v);
                touched.insert((*h, *i));
                if let Some(last) = versions.last_mut() {
                    last.push((*h, *i, *v));
                }
            }
            self.version_of.push(versions.len() - 1);
        }
        let mut made = HashMap::new();
        let mut full = 0;
        for h in &self.frame.descriptor_heaps {
            let sampler = h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER.0;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE(h.kind);
            let make = |flags| -> windows::core::Result<ID3D12DescriptorHeap> {
                let d = D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: h.count,
                    Flags: flags,
                    NodeMask: 0,
                };
                // SAFETY: plain creation.
                unsafe { self.device.CreateDescriptorHeap(&d) }
            };
            let cpu = make(D3D12_DESCRIPTOR_HEAP_FLAG_NONE)?;
            // SAFETY: slots of the heap just made; threads write other ones.
            unsafe {
                let step = self.device.GetDescriptorHandleIncrementSize(kind) as usize;
                let start = cpu.GetCPUDescriptorHandleForHeapStart();
                let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: start.ptr + i as usize * step,
                };
                self.view(&Slot::EMPTY, start, sampler);
                let mut filled = 1;
                while filled < h.count {
                    let n = filled.min(h.count - filled).min(1 << 16);
                    // Sources and destinations do not overlap.
                    self.device
                        .CopyDescriptorsSimple(n, at(filled), start, kind);
                    filled += n;
                }
                for (first, n, s) in &h.runs {
                    self.view(s, at(*first), sampler);
                    for i in 1..*n {
                        self.device
                            .CopyDescriptorsSimple(1, at(first + i), at(*first), kind);
                    }
                }
                if h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0
                    && identity < h.count
                    && let Some(indices) = &indices
                {
                    let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT(39), // R32_TYPELESS
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: 0,
                                NumElements: (indices.GetDesc().Width / 4) as u32,
                                StructureByteStride: 0,
                                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            },
                        },
                    };
                    self.device.CreateShaderResourceView(indices, Some(&d), at(identity));
                }
                let mut all = Vec::new();
                for changes in &versions {
                    let mine: Vec<&(u32, u32, Slot)> =
                        changes.iter().filter(|(id, _, _)| *id == h.id).collect();
                    for (_, i, s) in &mine {
                        if *i < h.count {
                            self.view(s, at(*i), sampler);
                        }
                    }
                    if mine.is_empty()
                        && let Some(Version { heap, gpu }) = all.last()
                    {
                        let same = Version {
                            heap: ID3D12DescriptorHeap::clone(heap),
                            gpu: *gpu,
                        };
                        all.push(same);
                        continue;
                    }
                    let heap = match make(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE) {
                        Ok(heap) => heap,
                        // Room for no more of them: the changes go into the
                        // last one, and lists before see them too.
                        Err(_) if !all.is_empty() => {
                            full += 1;
                            let Some(Version { heap, gpu }) = all.last() else {
                                break;
                            };
                            let same = Version {
                                heap: ID3D12DescriptorHeap::clone(heap),
                                gpu: *gpu,
                            };
                            self.device.CopyDescriptorsSimple(
                                h.count,
                                same.heap.GetCPUDescriptorHandleForHeapStart(),
                                start,
                                kind,
                            );
                            all.push(same);
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    self.device.CopyDescriptorsSimple(
                        h.count,
                        heap.GetCPUDescriptorHandleForHeapStart(),
                        start,
                        kind,
                    );
                    let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
                    all.push(Version { heap, gpu });
                }
                made.insert(h.id, (all, step as u64));
            }
        }
        self.descriptors = made;
        if let Some(indices) = indices {
            self.notes.push(format!("table index buffer (identity) at view slot {identity} of the heaps"));
            self._indices = Some(indices);
        }
        // Verdict on the capture: a buffer taken in as a swap chain buffer has no contents here.
        let bare: Vec<String> = self
            .frame
            .resources
            .iter()
            .filter(|r| matches!(r.place, Place::BackBuffer {}))
            .map(|r| match r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                true => format!("#{} ({} MB)", r.id, r.desc.width >> 20),
                false => format!("#{} ({}x{} f{})", r.id, r.desc.width, r.desc.height, r.desc.format),
            })
            .collect();
        self.notes.push(if bare.is_empty() {
            "verdict: no buffer without contents (a capture of before 19/12 may still lack the card's own native R2 heap)".to_owned()
        } else {
            format!("verdict: NOT FAITHFUL, resources seen only in use (no contents, no CPU writes; a swap chain makes up to three of its own): {}", bare.join(" "))
        });
        if versions.len() > 1 {
            self.notes.push(format!(
                "{} versions of the descriptor heaps (views replaced during the frame)",
                versions.len()
            ));
        }
        if full > 0 {
            self.note(format!(
                "{full} versions of descriptor heaps had no room: earlier lists see later views"
            ));
        }
        // UAV clears consume a CPU descriptor as well as the GPU slot in
        // the bound heap. Keep that CPU view without changing GPU bindings.
        let mut views: [HashSet<Slot>; 3] = Default::default();
        for c in self.commands.iter().flatten() {
            match c {
                Cmd::Targets { colors, depth } => {
                    views[0].extend(colors);
                    views[1].extend(depth);
                }
                Cmd::ClearTarget { view, .. } => _ = views[0].insert(*view),
                Cmd::ClearDepth { view, .. } => _ = views[1].insert(*view),
                Cmd::ClearUav {
                    view,
                    heap,
                    slot: index,
                    res,
                    ..
                } => {
                    let valid = view.kind == slot::UAV
                        && view.res == *res
                        && self.objects.contains_key(res)
                        && self.frame.descriptor_heaps.iter().any(|h| {
                            h.id == *heap
                                && h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0
                                && h.flags & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE.0 != 0
                                && *index < h.count
                        });
                    if !valid {
                        bail!(
                            "a UAV clear names an unavailable resource or descriptor; recapture the frame"
                        );
                    }
                    views[2].insert(*view);
                }
                _ => {}
            }
        }
        for (i, all) in views.iter().enumerate() {
            if all.is_empty() {
                continue;
            }
            let kind = [
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            ][i];
            let d = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: all.len() as u32,
                ..Default::default()
            };
            // SAFETY: plain creation; slots of the heap just made.
            unsafe {
                let heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&d)?;
                let step = self.device.GetDescriptorHandleIncrementSize(kind) as usize;
                let mut at = heap.GetCPUDescriptorHandleForHeapStart();
                for s in all {
                    let res = self.objects.get(&s.res).map(|o| &o.res);
                    if i == 2 {
                        self.view(s, at, false);
                    } else if i == 0 {
                        let d = s
                            .desc
                            .as_ptr()
                            .cast::<D3D12_RENDER_TARGET_VIEW_DESC>()
                            .read_unaligned();
                        // Without either there is nothing to make a view of.
                        let null = D3D12_RENDER_TARGET_VIEW_DESC {
                            Format: DXGI_FORMAT(28),
                            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                            ..Default::default()
                        };
                        let d = if s.described != 0 {
                            Some(&d as *const _)
                        } else if res.is_none() {
                            Some(&null as *const _)
                        } else {
                            None
                        };
                        self.device.CreateRenderTargetView(res, d, at);
                    } else {
                        let d = s
                            .desc
                            .as_ptr()
                            .cast::<D3D12_DEPTH_STENCIL_VIEW_DESC>()
                            .read_unaligned();
                        let null = D3D12_DEPTH_STENCIL_VIEW_DESC {
                            Format: DXGI_FORMAT(40),
                            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                            ..Default::default()
                        };
                        let d = if s.described != 0 {
                            Some(&d as *const _)
                        } else if res.is_none() {
                            Some(&null as *const _)
                        } else {
                            None
                        };
                        self.device.CreateDepthStencilView(res, d, at);
                    }
                    self.targets.insert(*s, at);
                    at.ptr += step;
                }
                self._target_heaps.push(heap);
            }
        }
        Ok(())
    }

    /// Reads parts of files into upload memory and has `copy` record what
    /// is done with each.
    fn upload<T: Sync>(
        &mut self,
        parts: &[(T, u64, u64)],
        file: &File,
        mut copy: impl FnMut(&Player, &ID3D12GraphicsCommandList, &[(&T, u64, u64)], &ID3D12Resource),
    ) -> Result<()> {
        // Batches of parts with their place in the buffer.
        let mut batches: Vec<Vec<(usize, u64)>> = vec![Vec::new()];
        let (mut at, mut most) = (0u64, 0u64);
        for (i, (_, len, _)) in parts.iter().enumerate() {
            at = at.next_multiple_of(512);
            if at + len > STAGING && at > 0 {
                batches.push(Vec::new());
                at = 0;
            }
            if let Some(b) = batches.last_mut() {
                b.push((i, at));
            }
            at += len;
            most = most.max(at);
        }
        if parts.is_empty() {
            return Ok(());
        }
        let mut stagings: Vec<(ID3D12Resource, usize, u64)> = Vec::new();
        for _ in 0..batches.len().min(2) {
            let (b, data) = gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_UPLOAD,
                most,
                D3D12_RESOURCE_FLAG_NONE,
            )?;
            stagings.push((b, data as usize, 0));
        }
        for (n, batch) in batches.iter().enumerate() {
            let k = n % stagings.len();
            self.worker.wait(stagings[k].2)?;
            let map = stagings[k].1;
            let next = AtomicUsize::new(0);
            let failed: std::sync::Mutex<Option<std::io::Error>> = std::sync::Mutex::default();
            std::thread::scope(|scope| {
                for _ in 0..8.min(batch.len()) {
                    scope.spawn(|| {
                        while let Some(&(i, at)) = batch.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let (_, len, from) = &parts[i];
                            // SAFETY: this part's own bytes of the mapping.
                            let to = unsafe {
                                std::slice::from_raw_parts_mut(
                                    (map + at as usize) as *mut u8,
                                    *len as usize,
                                )
                            };
                            if *from == ZERO {
                                to.fill(0);
                            } else if let Err(e) = read_at(file, to, *from) {
                                failed
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .get_or_insert(e);
                            }
                        }
                    });
                }
            });
            if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
                return Err(e).context("the capture's contents");
            }
            let list: Vec<(&T, u64, u64)> = batch
                .iter()
                .map(|&(i, at)| (&parts[i].0, parts[i].1, at))
                .collect();
            let buffer = stagings[k].0.clone();
            // The worker is another part of the player than `copy` uses.
            let other = Worker::new(&self.device, &self.worker.queue)?;
            let mut worker = std::mem::replace(&mut self.worker, other);
            let sent = worker.send(|l| copy(self, l, &list, &buffer));
            self.worker = worker;
            stagings[k].2 = sent?;
        }
        self.worker.idle()?;
        Ok(())
    }

    fn load_contents(&mut self) -> Result<()> {
        // Idle aliases first: a change of their state may write memory the
        // one in use holds.
        let known: HashSet<u32> = self.frame.contents.iter().map(|c| c.res).collect();
        let mut early = Vec::new();
        let mut into = Vec::new();
        for r in &self.frame.resources {
            let (Some(o), Some(state)) = (self.objects.get(&r.id), self.start.get(&r.id)) else {
                continue;
            };
            let loaded = !r.idle && known.contains(&r.id);
            gpu::moves(
                &o.res,
                &[COMMON],
                if loaded { &[COPY_DEST] } else { state },
                if loaded { &mut into } else { &mut early },
            );
        }
        let textures: Vec<(Content, u64, u64)> = self
            .frame
            .contents
            .iter()
            .filter(|c| self.objects.contains_key(&c.res))
            .map(|c| (c.clone(), c.len, c.file))
            .collect();
        let missing = self.frame.contents.len() - textures.len();
        self.worker.run(|list| {
            // SAFETY: an open list; live resources.
            unsafe {
                for all in early.chunks(1000) {
                    list.ResourceBarrier(all);
                }
                list.ResourceBarrier(&[alias()]);
                for all in into.chunks(1000) {
                    list.ResourceBarrier(all);
                }
            }
        })?;
        let file = File::open(self.folder.join("contents.bin"))?;
        self.upload(&textures, &file, |player, list, parts, staging| {
            for (c, len, at) in parts {
                let Some(o) = player.objects.get(&c.res) else {
                    continue;
                };
                let r = &player.frame.resources[o.index];
                // SAFETY: an open list; live resources.
                unsafe {
                    if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                        list.CopyBufferRegion(&o.res, c.first, staging, *at, *len);
                        continue;
                    }
                    let (all, _) = gpu::footprints(
                        &player.device,
                        &gpu::to_desc(&r.desc),
                        c.first as u32,
                        c.count,
                    );
                    for (i, mut f) in all.into_iter().enumerate() {
                        f.Offset += at;
                        let to = gpu::sub_location(&o.res, c.first as u32 + i as u32);
                        list.CopyTextureRegion(
                            &to,
                            0,
                            0,
                            0,
                            &gpu::placed_location(staging, f),
                            None,
                        );
                    }
                }
            }
        })?;
        // To the states of the frame's start.
        let mut back = Vec::new();
        for r in &self.frame.resources {
            let (Some(o), Some(state)) = (self.objects.get(&r.id), self.start.get(&r.id)) else {
                continue;
            };
            if !r.idle && known.contains(&r.id) {
                gpu::moves(&o.res, &[COPY_DEST], state, &mut back);
            }
        }
        self.worker.run(|list| {
            for all in back.chunks(1000) {
                // SAFETY: an open list; live resources.
                unsafe { list.ResourceBarrier(all) };
            }
        })?;
        if missing > 0 {
            self.note(format!(
                "contents of {missing} parts of resources that could not be made are left out"
            ));
        }
        // What the CPU had put into the memory both see by the first
        // submission: part of the start of the frame.
        let file = File::open(self.folder.join("deltas.bin"))?;
        let named = self.named_buffers();
        let of = |s: &wire::Submit| {
            s.deltas
                .iter()
                .filter(|d| named.contains(&d.res))
                .cloned()
                .collect::<Vec<Delta>>()
        };
        // In memory the card cannot write, bytes looked at first when a
        // later submission read them can stand there from the start.
        let upload: HashSet<u32> = self
            .frame
            .resources
            .iter()
            .filter(|r| matches!(&r.place, Place::Committed { props, .. } if props.kind == D3D12_HEAP_TYPE_UPLOAD.0))
            .map(|r| r.id)
            .collect();
        let mut first = of(&self.frame.submits[0]);
        let mut seen: HashSet<(u32, u64)> = HashSet::new();
        let pages = |d: &Delta| {
            (d.at / 4096..(d.at + d.len).div_ceil(4096))
                .map(|p| (d.res, p))
                .collect::<Vec<_>>()
        };
        first.iter().for_each(|d| seen.extend(pages(d)));
        let mut rest: Vec<Vec<Delta>> = vec![Vec::new()];
        for s in self.frame.submits.iter().skip(1) {
            let (early, late): (Vec<Delta>, Vec<Delta>) = of(s).into_iter().partition(|d| {
                upload.contains(&d.res) && pages(d).iter().all(|p| !seen.contains(p))
            });
            early.iter().for_each(|d| seen.extend(pages(d)));
            first.extend(early);
            rest.push(late);
        }
        let first: Vec<(Delta, u64, u64)> = first
            .into_iter()
            .map(|d| (d.clone(), d.len, d.file))
            .collect();
        self.upload(&first, &file, |player, list, parts, staging| {
            for (d, len, at) in parts {
                if let Some(o) = player.objects.get(&d.res) {
                    // SAFETY: an open list; live buffers.
                    unsafe { list.CopyBufferRegion(&o.res, d.at, staging, *at, *len) };
                }
            }
        })?;
        // The later ones wait in a buffer of their own.
        let mut later: Vec<((u64, Delta), u64, u64)> = Vec::new();
        let mut total = 0u64;
        self.delta_parts = vec![Vec::new(); self.frame.submits.len()];
        for (i, all) in rest.into_iter().enumerate() {
            for d in all {
                later.push(((total, d.clone()), d.len, d.file));
                total += d.len;
                self.delta_parts[i].push((d, total - later.last().map_or(0, |l| l.1)));
            }
        }
        if total > 0 {
            let (buffer, _) = gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_DEFAULT,
                total,
                D3D12_RESOURCE_FLAG_NONE,
            )?;
            self.deltas = Some(buffer.clone());
            self.upload(&later, &file, |_, list, parts, staging| {
                for ((to, _), len, at) in parts {
                    // SAFETY: an open list; live buffers.
                    unsafe { list.CopyBufferRegion(&buffer, *to, staging, *at, *len) };
                }
            })?;
        }
        Ok(())
    }

    /// The buffers the frame names, in commands or descriptors: what the CPU
    /// writes to others (buffers it has results fetched to) is of no use.
    fn named_buffers(&self) -> HashSet<u32> {
        let mut named = HashSet::new();
        let mut va = |va: &Va| {
            if let Va::At { res, .. } = va {
                named.insert(*res);
            }
        };
        for c in self.commands.iter().flatten() {
            match c {
                Cmd::RootView { va: v, .. } => va(v),
                Cmd::IndexBuffer {
                    view: Some((v, _, _)),
                } => va(v),
                Cmd::VertexBuffers {
                    views: Some(all), ..
                } => all.iter().for_each(|(v, _, _)| va(v)),
                Cmd::WriteImmediate { all } => all.iter().for_each(|(v, _, _)| va(v)),
                _ => {}
            }
        }
        for c in self.commands.iter().flatten() {
            match c {
                Cmd::CopyBuffer { dst, src, .. } | Cmd::CopyResource { dst, src } => {
                    named.extend([*dst, *src])
                }
                Cmd::CopyTexture { dst, src, .. } => {
                    for Loc::Sub { res, .. } | Loc::Placed { res, .. } in [dst, src] {
                        named.insert(*res);
                    }
                }
                Cmd::Indirect { args, count, .. } => named.extend([*args, *count]),
                Cmd::ResolveQuery { dst, .. } => _ = named.insert(*dst),
                Cmd::ClearUav { res, .. } => _ = named.insert(*res),
                Cmd::EnhancedBarriers { groups } => {
                    for group in groups {
                        if let EnhancedGroup::Buffers { all } = group {
                            named.extend(all.iter().map(|b| b.res));
                        }
                    }
                }
                _ => {}
            }
        }
        for h in &self.frame.descriptor_heaps {
            named.extend(h.runs.iter().flat_map(|(_, _, s)| [s.res, s.counter]));
        }
        for s in &self.frame.submits {
            named.extend(s.views.iter().flat_map(|(_, _, s)| [s.res, s.counter]));
        }
        named
    }

    /// Copies of what the frame changes; and the states it leaves.
    fn make_masters(&mut self, buffers: Buffers, wanted: bool) -> Result<()> {
        let mut states = States::default();
        for r in &self.frame.resources {
            if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                continue;
            }
            let subs = gpu::subresources(&r.desc);
            let decays = r.desc.flags & D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS.0 != 0;
            states.add(r.id, subs, r.state[0], decays);
            if r.state.len() > 1 {
                for (i, s) in r.state.iter().enumerate() {
                    states.change(&states::Change {
                        res: r.id,
                        sub: i as u32,
                        after: *s,
                        promoted: false,
                        alias: false,
                    });
                }
            }
        }
        // Resources in a state they are written in at some time, or written
        // some other way.
        const WRITE: u32 =
            RENDER_TARGET | UNORDERED_ACCESS | DEPTH_WRITE | COPY_DEST | RESOLVE_DEST;
        let mut written: HashSet<u32> = self
            .frame
            .resources
            .iter()
            .filter(|r| r.state.iter().any(|s| s & WRITE != 0))
            .map(|r| r.id)
            .collect();
        let mut by_cpu: HashSet<u32> = HashSet::new();
        for (i, s) in self.frame.submits.iter().enumerate() {
            for &l in s.lists.iter().filter(|&&l| l != MISSING) {
                for c in &self.commands[l as usize] {
                    let mut changes = Vec::new();
                    states::changes(c, &mut changes);
                    for ch in &changes {
                        states.change(ch);
                    }
                    match c {
                        Cmd::Barriers { all } => {
                            for b in all {
                                if let Barrier::Transition {
                                    res, before, after, ..
                                } = b
                                    && (*before | *after) as u32 & WRITE != 0
                                {
                                    written.insert(*res);
                                }
                            }
                        }
                        Cmd::CopyBuffer { dst, .. }
                        | Cmd::CopyResource { dst, .. }
                        | Cmd::ResolveQuery { dst, .. }
                        | Cmd::ClearUav { res: dst, .. } => _ = written.insert(*dst),
                        Cmd::CopyTexture {
                            dst: Loc::Sub { res, .. } | Loc::Placed { res, .. },
                            ..
                        } => _ = written.insert(*res),
                        Cmd::Resolve { dst, .. } | Cmd::ResolveRegion { dst, .. } => {
                            _ = written.insert(*dst)
                        }
                        Cmd::RootView {
                            kind: slot::UAV,
                            va: Va::At { res, .. },
                            ..
                        } => _ = written.insert(*res),
                        Cmd::WriteImmediate { all } => {
                            written.extend(all.iter().filter_map(|(va, _, _)| {
                                if let Va::At { res, .. } = va {
                                    Some(*res)
                                } else {
                                    None
                                }
                            }));
                        }
                        _ => {}
                    }
                }
            }
            states.decay();
            if i > 0 {
                by_cpu.extend(self.delta_parts[i].iter().map(|(d, _)| d.res));
            }
        }
        // Buffers any unordered-access view names.
        let is_buffer = |id: u32| {
            self.objects.get(&id).is_some_and(|o| {
                self.frame.resources[o.index].desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0
            })
        };
        let simultaneous = |id: u32| {
            self.objects.get(&id).is_some_and(|o| {
                self.frame.resources[o.index].desc.flags
                    & D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS.0
                    != 0
            })
        };
        let views = self
            .frame
            .descriptor_heaps
            .iter()
            .flat_map(|h| h.runs.iter().map(|(_, _, s)| s));
        let late = self
            .frame
            .submits
            .iter()
            .flat_map(|s| s.views.iter().map(|(_, _, s)| s));
        for s in views.chain(late).filter(|s| s.kind == slot::UAV) {
            for id in [s.res, s.counter] {
                if is_buffer(id) || simultaneous(id) {
                    written.insert(id);
                }
            }
        }
        self.card_writes = written.clone();
        written.extend(by_cpu);
        for id in self.start.keys() {
            self.end
                .insert(*id, states.get(*id).unwrap_or(vec![COMMON]));
        }
        let mut ids: Vec<u32> = written
            .into_iter()
            .filter(|id| {
                self.objects.get(id).is_some_and(|o| {
                    let r = &self.frame.resources[o.index];
                    let back = matches!(&r.place, Place::Committed { props, .. } if gpu::seen(props) == Seen::ReadBack);
                    !r.idle && !back && !matches!(r.place, Place::BackBuffer {})
                })
            })
            .collect();
        ids.sort_unstable();
        // Without restoring they are of no use, and their room may be what
        // the frame itself lacks.
        if !wanted {
            ids.clear();
        }
        let mut total = 0u64;
        let mut in_pc = 0u64;
        for id in ids {
            let o = &self.objects[&id];
            let r = &self.frame.resources[o.index];
            let mut desc = gpu::to_desc(&r.desc);
            desc.Alignment = 0;
            // Copies are only copied to and from; a depth format needs its
            // flag.
            if r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0 {
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
            }
            // SAFETY: a plain query.
            let size = unsafe { self.device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
            let room = self.room();
            let buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
            // With all buffers in the card's memory there is no room for
            // their copies as well.
            let pc = buffer
                && (matches!(buffers, Buffers::Card | Buffers::GpuUpload) || room.is_some_and(|room| room < size + (1 << 30)));
            let props = if pc {
                D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_CUSTOM,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                    ..Default::default()
                }
            } else {
                D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                }
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            let result = unsafe {
                self.device.CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut made,
                )
            };
            match (result, made) {
                (Ok(()), Some(m)) => {
                    total += size;
                    in_pc += if pc { size } else { 0 };
                    self.masters.push((id, m));
                }
                (e, _) => self.note(format!(
                    "no copy of resource {id} to restore it from ({e:?})"
                )),
            }
        }
        tracing::info!(
            resources = self.masters.len(),
            mb = total >> 20,
            in_pc_memory_mb = in_pc >> 20,
            "copies of what the frame changes"
        );
        // Filled now: the resources are as at the frame's start. Masters
        // stay in the copy-source state (buffers decay).
        let (masters, objects, start) = (&self.masters, &self.objects, &self.start);
        for some in masters.chunks(256) {
            let (mut before, mut after) = (Vec::new(), Vec::new());
            for (id, m) in some {
                let Some(state) = start.get(id) else { continue };
                let o = &objects[id];
                let to: Vec<u32> = state
                    .iter()
                    .map(|&s| if s & COPY_SOURCE != 0 { s } else { COPY_SOURCE })
                    .collect();
                gpu::moves(&o.res, state, &to, &mut before);
                gpu::moves(&o.res, &to, state, &mut after);
                before.push(gpu::transition(m, ALL, COMMON, COPY_DEST));
                after.push(gpu::transition(m, ALL, COPY_DEST, COPY_SOURCE));
            }
            self.worker.run(|list| {
                // SAFETY: an open list; live resources of one size.
                unsafe {
                    barriers(list, &before);
                    for (id, m) in some {
                        list.CopyResource(m, &objects[id].res);
                    }
                    barriers(list, &after);
                }
            })?;
        }
        Ok(())
    }

    /// The card's memory budget and use, and the use of the PC's memory, in
    /// MB.
    fn memory(&self) -> Option<[u64; 3]> {
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut pc = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter3 = factory
                .EnumAdapterByLuid(self.device.GetAdapterLuid())
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut pc)
                .ok()?;
        }
        Some([
            own.Budget >> 20,
            own.CurrentUsage >> 20,
            pc.CurrentUsage >> 20,
        ])
    }

    /// What is free of the card's memory budget.
    fn room(&self) -> Option<u64> {
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter3 = factory
                .EnumAdapterByLuid(self.device.GetAdapterLuid())
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
        }
        Some(own.Budget.saturating_sub(own.CurrentUsage))
    }

    /// Puts back what a run changed.
    fn restore(&mut self, contents: bool) -> Result<()> {
        if self.fresh {
            return Ok(());
        }
        let restored: HashMap<u32, &ID3D12Resource> = if contents {
            self.masters.iter().map(|(id, m)| (*id, m)).collect()
        } else {
            HashMap::new()
        };
        let (mut idle, mut into, mut back, mut plain) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (id, start) in &self.start {
            let Some(o) = self.objects.get(id) else {
                continue;
            };
            let end = self.end.get(id).unwrap_or(start);
            if restored.contains_key(id) {
                gpu::moves(&o.res, end, &[COPY_DEST], &mut into);
                gpu::moves(&o.res, &[COPY_DEST], start, &mut back);
            } else if self.frame.resources[o.index].idle {
                gpu::moves(&o.res, end, start, &mut idle);
            } else {
                gpu::moves(&o.res, end, start, &mut plain);
            }
        }
        let objects = &self.objects;
        self.worker.run(|list| {
            // SAFETY: an open list; live resources, each copied from one of
            // its own description.
            unsafe {
                barriers(list, &idle);
                barriers(list, &[alias()]);
                barriers(list, &plain);
                barriers(list, &into);
                for (id, m) in &restored {
                    list.CopyResource(&objects[id].res, *m);
                }
                if let Some(merger) = &self.merger {
                    for (id, base) in &merger.bases {
                        if let Some((_, m)) = self.masters.iter().find(|m| m.0 == *id) {
                            list.CopyResource(base, m);
                        }
                    }
                }
                barriers(list, &back);
            }
        })?;
        self.fresh = true;
        Ok(())
    }

    fn pipelines_named(&self, name: &str) -> HashSet<u32> {
        self.frame
            .pipelines
            .iter()
            .filter(|p| p.name == name)
            .map(|p| p.id)
            .collect()
    }

    /// The frame's lists, edited: for each submission, its lists' commands.
    fn edited(
        &mut self,
        o: &Options,
        report: &mut Report,
        clamps: &[Vec<Clamp>],
    ) -> Vec<Vec<Vec<Cmd>>> {
        let skip: HashSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| {
                let hashes = self.hashes(p);
                o.skip_shaders.iter().any(|s| {
                    !s.is_empty()
                        && (p.name.contains(s.as_str())
                            || hashes.iter().any(|h| h.contains(s.as_str())))
                })
            })
            .map(|p| p.id)
            .collect();
        if !o.skip_shaders.is_empty() {
            report
                .notes
                .push(format!("{} pipelines match --skip-shader", skip.len()));
        }
        let hash = self.pipelines_named(COMPARE);
        let clamp = self.pipelines_named(CLAMP);
        let ours: HashSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| p.name.starts_with("victory:"))
            .map(|p| p.id)
            .collect();
        let compute: HashSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| p.parts.iter().any(|part| matches!(part, wire::Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0)))
            .map(|p| p.id)
            .collect();
        let mut batched = edit::Batched::default();
        let mut jobs = Vec::new();
        let mut scratches = Vec::new();
        let (mut skipped, mut title_skipped, mut hashed, mut small, mut oracle, mut uavs, mut merged) = (0, 0, 0, 0, 0, 0, 0);
        let mut bar_counts = [0u32; 5];
        let mut dropped = (0u32, 0u64);
        let (mut indirects, mut idled) = (0usize, (0u32, 0u32));
        let census = census_cuts();
        let mut xtable: BTreeMap<String, u32> = BTreeMap::new();
        let mut xdone = 0u32;
        let mut table: BTreeMap<String, (u32, u64)> = BTreeMap::new();
        // Executions of a clamp's scratch buffer: sent to the kept results, and left reading it.
        let mut clamp_reads = (0u32, 0u32);
        let mut place = 0;
        let mut out = Vec::new();
        for s in &self.frame.submits {
            let mut lists = Vec::new();
            for &l in s.lists.iter().filter(|&&l| l != MISSING) {
                let mut cmds = self.commands[l as usize].clone();
                let here = place;
                place += 1;
                if o.only.is_some_and(|(from, to)| here < from || here > to) {
                    lists.push(edit::barriers_only(cmds));
                    continue;
                }
                if let Some((list, command)) = o.until
                    && here >= list
                {
                    let from = if here > list { 0 } else { (command + 1).min(cmds.len()) };
                    let rest = cmds.split_off(from);
                    cmds.extend(edit::barriers_only(rest));
                }
                if o.skip_clamps
                    && let Some(c) = clamps.get(here as usize)
                {
                    let (edited, redirected, missed) = edit::skip_clamps(cmds, c);
                    cmds = edited;
                    clamp_reads.0 += redirected;
                    clamp_reads.1 += missed;
                }
                if o.batch_clamps > 0 {
                    let scratch = edit::BATCH_SCRATCH - here;
                    let done;
                    (cmds, done) = edit::batch_clamps(
                        cmds,
                        &clamp,
                        &compute,
                        scratch,
                        o.batch_clamps > 1,
                        &mut jobs,
                    );
                    batched.clamps += done.clamps;
                    batched.batches += done.batches;
                    batched.jobs += done.jobs;
                    if done.scratch > 0 {
                        scratches.push((scratch, done.scratch));
                    }
                }
                let mut n;
                if o.no_barriers || o.skip_title_work {
                    let bc = edit::count_barriers(&cmds);
                    for i in 0..5 {
                        bar_counts[i] += bc[i];
                    }
                }
                if o.skip_title_work {
                    (cmds, n) = edit::skip_other_pipelines(cmds, &ours);
                    title_skipped += n;
                }
                if !skip.is_empty() {
                    (cmds, n) = edit::skip_pipelines(cmds, &skip);
                    skipped += n;
                }
                if o.skip_hash_passes {
                    (cmds, n) = edit::skip_pipelines(cmds, &hash);
                    hashed += n;
                }
                if o.skip_small_compares {
                    (cmds, n) = edit::skip_small_dispatches(cmds, &hash);
                    small += n;
                }
                if let Some(flags) = &o.compare_oracle {
                    (cmds, n) = edit::narrow_compares(cmds, &hash, flags);
                    oracle += n;
                }
                if o.no_barriers {
                    (cmds, n) = edit::no_uav_barriers(cmds);
                    uavs += n;
                }
                if o.merge_barriers {
                    (cmds, n) = edit::merge_barriers(cmds);
                    merged += n;
                }
                if let Some(x) = xcut() {
                    if x == "census" {
                        self.x_census(&cmds, &compute, &mut xtable);
                    } else {
                        (cmds, n) = self.x_edit(cmds, &x);
                        xdone += n;
                    }
                }
                if let Some(cuts) = &census {
                    self.copy_census(&cmds, cuts, &mut table);
                }
                if let Some((w, lo, hi)) = native_cfg() {
                    cmds = self.native_drop(cmds, w, lo, hi, &mut dropped);
                }
                if let Some((idle, bars)) = idle_cfg() {
                    // (A barrier that says again what the last one said, with nothing that works between, goes too.)
                    let mut last: Option<Cmd> = None;
                    cmds.retain(|c| {
                        if matches!(c, Cmd::Indirect { .. }) {
                            indirects += 1;
                            if idle.contains(&(indirects - 1)) {
                                idled.0 += 1;
                                return false;
                            }
                        }
                        if !bars {
                            return true;
                        }
                        match c {
                            c if c.is_barrier() && last.as_ref() == Some(c) => {
                                idled.1 += 1;
                                return false;
                            }
                            c if c.is_barrier() => last = Some(c.clone()),
                            c if !c.works() => {}
                            _ => last = None,
                        }
                        true
                    });
                }
                lists.push(cmds);
            }
            out.push(lists);
        }
        if idle_cfg().is_some() {
            report.notes.push(format!("VICTORY_REPLAY_SKIP_EMPTY: {} of {indirects} indirect executions and {} barriers left out", idled.0, idled.1));
        }
        if let Some((w, lo, hi)) = native_cfg() {
            report.notes.push(format!(
                "VICTORY_REPLAY_NATIVE: {} copies from PC memory ({} bytes) into [{lo}, {hi}) of the buffer of {w} bytes left out; CPU writes go to the card's copy at once",
                dropped.0, dropped.1
            ));
        }
        for (k, v) in &xtable {
            report.notes.push(format!("census {v:>6}  {k}"));
        }
        if xcut().is_some_and(|x| x != "census") {
            report.notes.push(format!("VICTORY_REPLAY_X left out {xdone}"));
        }
        if census.is_some() {
            let mut rows: Vec<_> = table.into_iter().collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1.1));
            let all: (u32, u64) = rows.iter().fold((0, 0), |a, r| (a.0 + r.1.0, a.1 + r.1.1));
            report.notes.push(format!("copies from PC memory to the card: {} commands, {} bytes", all.0, all.1));
            for (k, (n, b)) in rows.into_iter().take(25) {
                report.notes.push(format!("  {b:>12} bytes {n:>5} commands  {k}"));
            }
        }
        if o.batch_clamps > 0 {
            report.notes.push(format!(
                "--batch-clamps: {} clamp passes became {}, of {} records",
                batched.clamps, batched.batches, batched.jobs
            ));
            if let Err(e) = self.make_batches(&jobs, &scratches) {
                report.notes.push(format!("--batch-clamps failed: {e:#}"));
            }
        }
        if o.skip_clamps {
            report.notes.push(format!(
                "--skip-clamps: {} indirect executions read the kept results, {} still read their scratch buffer",
                clamp_reads.0, clamp_reads.1
            ));
        }
        if !skip.is_empty() {
            report
                .notes
                .push(format!("--skip-shader left out {skipped} commands"));
        }
        if o.skip_hash_passes {
            report
                .notes
                .push(format!("--skip-hash-passes left out {hashed} dispatches"));
        }
        if o.skip_small_compares {
            report
                .notes
                .push(format!("--skip-small-compares left out {small} dispatches"));
        }
        if o.compare_oracle.is_some() {
            report
                .notes
                .push(format!("--compare-oracle took {oracle} pieces out of the compare passes"));
        }
        if o.skip_title_work {
            report.notes.push(format!(
                "--skip-title-work left out {title_skipped} title commands (kept {} victory: pipelines)",
                ours.len()
            ));
        }
        if o.no_barriers || o.skip_title_work {
            report.notes.push(format!(
                "barriers before edit: {} global UAV, {} per-resource UAV, {} transitions, {} aliases, {} enhanced calls",
                bar_counts[0], bar_counts[1], bar_counts[2], bar_counts[3], bar_counts[4]
            ));
        }
        if o.no_barriers {
            report.notes.push(format!(
                "--no-barriers left out {uavs} unordered-access barriers"
            ));
        }
        if o.merge_barriers {
            report.notes.push(format!(
                "--merge-barriers joined {merged} barrier calls to ones before them"
            ));
        }
        out
    }

    fn width_of(&self, id: u32) -> Option<u64> {
        self.objects.get(&id).map(|o| self.frame.resources[o.index].desc.width)
    }

    /// The layer's own copies from PC memory into `[lo, hi)` of the buffer of `w` bytes,
    /// taken out (`VICTORY_REPLAY_NATIVE`).
    fn native_drop(&self, cmds: Vec<Cmd>, w: u64, lo: u64, hi: u64, out: &mut (u32, u64)) -> Vec<Cmd> {
        cmds.into_iter()
            .filter(|c| {
                if let Cmd::CopyBuffer { dst, dst_at, len, .. } = c
                    && self.width_of(*dst) == Some(w)
                    && (lo..hi).contains(dst_at)
                    && self.copy_kind(c) == "copies of buffers, PC to card"
                {
                    out.0 += 1;
                    out.1 += len;
                    return false;
                }
                true
            })
            .collect()
    }

    /// For each PC-side buffer that the layer copies into a card buffer of `w` bytes: that
    /// card buffer and the offset of the PC side from it (`VICTORY_REPLAY_NATIVE`).
    fn native_pairs(&self, w: u64) -> HashMap<u32, (u32, i64)> {
        let mut m: HashMap<u32, (u32, i64)> = HashMap::new();
        let mut odd = 0;
        for c in self.commands.iter().flatten() {
            if let Cmd::CopyBuffer { dst, dst_at, src, src_at, .. } = c
                && self.width_of(*dst) == Some(w)
                && self.copy_kind(c) == "copies of buffers, PC to card"
            {
                let off = *src_at as i64 - *dst_at as i64;
                if *m.entry(*src).or_insert((*dst, off)) != (*dst, off) {
                    odd += 1;
                }
            }
        }
        if odd > 0 {
            tracing::info!(odd, "VICTORY_REPLAY_NATIVE: copies whose PC side or offset differs from the first seen");
        }
        m
    }

    fn copy_census(&self, cmds: &[Cmd], cuts: &[u64], table: &mut BTreeMap<String, (u32, u64)>) {
        for c in cmds {
            if let Cmd::CopyBuffer { dst, dst_at, len, .. } = c
                && self.copy_kind(c) == "copies of buffers, PC to card"
            {
                let w = self.width_of(*dst).unwrap_or(0);
                let name = self.objects.get(dst).map(|o| self.frame.resources[o.index].name.clone()).unwrap_or_default();
                let key = if w >= 100 << 20 {
                    format!("{name} ({w} B) region {}", cuts.iter().filter(|&&x| *dst_at >= x).count())
                } else {
                    format!("{name} ({w} B)")
                };
                let e = table.entry(key).or_insert((0, 0));
                e.0 += 1;
                e.1 += len;
            }
        }
    }

    /// What lists edited by [`edit::batch_clamps`] name: the pass, its
    /// tables and scratch buffers.
    fn make_batches(&mut self, jobs: &[u8], scratches: &[(u32, u64)]) -> Result<()> {
        let (root, pso) = crate::indirect::batch_for(&self.device)?;
        self.roots.insert(edit::BATCH_ROOT, root);
        self.pipelines.insert(edit::BATCH, pso);
        let (table, data) = gpu::buffer(
            &self.device,
            D3D12_HEAP_TYPE_UPLOAD,
            jobs.len().max(4) as u64,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        // SAFETY: a mapping of as many bytes.
        unsafe { std::ptr::copy_nonoverlapping(jobs.as_ptr(), data.cast(), jobs.len()) };
        let mut all = vec![(edit::BATCH_JOBS, table)];
        for &(id, bytes) in scratches {
            let (scratch, _) = gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_DEFAULT,
                bytes.next_multiple_of(64 << 10),
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )?;
            all.push((id, scratch));
        }
        for (id, res) in all {
            // SAFETY: a live buffer.
            let va = unsafe { res.GetGPUVirtualAddress() };
            let object = Object {
                res,
                va,
                index: 0,
                subs: 1,
            };
            self.objects.insert(id, object);
        }
        Ok(())
    }

    /// The clamp passes of each list of the frame, in order, and their
    /// results in [`RESULTS`] (by a run that keeps them).
    fn clamp_results(&mut self, report: &mut Report) -> Result<Vec<Vec<Clamp>>> {
        let psos = self.pipelines_named(CLAMP);
        let mut next = 0;
        let mut clamps = Vec::new();
        let mut submits = Vec::new();
        for s in &self.frame.submits {
            let mut lists = Vec::new();
            for &l in s.lists.iter().filter(|&&l| l != MISSING) {
                let cmds = self.commands[l as usize].clone();
                let found = edit::find_clamps(&cmds, &psos, &mut next);
                lists.push(edit::keep_clamped(cmds, &found));
                clamps.push(found);
            }
            submits.push(lists);
        }
        let n: usize = clamps.iter().map(Vec::len).sum();
        report.notes.push(format!(
            "--skip-clamps: {n} clamp passes, {} KB of arguments kept from a first run",
            next >> 10
        ));
        if n == 0 {
            return Ok(clamps);
        }
        self.results = Some(
            gpu::buffer(
                &self.device,
                D3D12_HEAP_TYPE_DEFAULT,
                next,
                D3D12_RESOURCE_FLAG_NONE,
            )?
            .0,
        );
        let built = self.build(&submits, &Options::default())?;
        self.restore(true)?;
        self.send(&built, &Options::default())?;
        self.fresh = false;
        Ok(clamps)
    }

    /// Makes the lists of all submissions, and before each one's the copies
    /// of what the CPU wrote.
    fn build(&self, submits: &[Vec<Vec<Cmd>>], o: &Options) -> Result<Sends> {
        // Room for the timestamps of every command that has one.
        let count: usize = submits
            .iter()
            .flatten()
            .map(|c| {
                2 + if o.detailed {
                    c.iter()
                        .filter(|c| c.works() || c.is_barrier())
                        .count()
                } else {
                    0
                }
            })
            .sum::<usize>()
            + 2 * submits.len();
        let mut heap: Option<ID3D12QueryHeap> = None;
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: count.max(1) as u32,
            NodeMask: 0,
        };
        // SAFETY: plain creation.
        unsafe { self.device.CreateQueryHeap(&desc, &mut heap)? };
        let heap = heap.context("no timestamps")?;
        let (back, data) = gpu::buffer(
            &self.device,
            D3D12_HEAP_TYPE_READBACK,
            count.max(1) as u64 * 8,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        let mut next = 0u32;
        let mut steps = Vec::new();
        let (mirror, nlo, nhi) = match native_cfg() {
            Some((w, lo, hi)) => (self.native_pairs(w), lo, hi),
            None => (HashMap::new(), 0, 0),
        };
        for (i, lists) in submits.iter().enumerate() {
            let parts = self.delta_parts.get(i).filter(|p| !p.is_empty());
            let delta = match (parts, &self.deltas) {
                (Some(parts), Some(from)) => {
                    let open = self.open(&heap, &mut next)?;
                    // SAFETY: an open list; live buffers.
                    unsafe {
                        let mut seen = HashSet::new();
                        let mut after = Vec::new();
                        let mut merges = Vec::new();
                        for (d, at) in parts {
                            let Some(ob) = self.objects.get(&d.res) else {
                                continue;
                            };
                            // The native memory experiment: the CPU's write lands in the card's copy
                            // as well, at the same moment.
                            if let Some(&(card, off)) = mirror.get(&d.res)
                                && d.at >= nlo
                                && d.at < nhi
                                && let Some(cb) = self.objects.get(&card)
                            {
                                open.1.CopyBufferRegion(&cb.res, (d.at as i64 - off) as u64, from, *at, d.len);
                                if seen.insert(card) {
                                    after.push(gpu::transition(&cb.res, ALL, COPY_DEST, COMMON));
                                }
                            }
                            if self.merging && self.card_writes.contains(&d.res) {
                                merges.push((d.res, d.at, *at, d.len));
                                continue;
                            }
                            open.1.CopyBufferRegion(&ob.res, d.at, from, *at, d.len);
                            if seen.insert(d.res) {
                                // Back to the common state by itself, for
                                // lists in the same submission.
                                after.push(gpu::transition(&ob.res, ALL, COPY_DEST, COMMON));
                            }
                        }
                        barriers(&open.1, &after);
                        if !merges.is_empty() {
                            self.wait_for_all(&open.1);
                            self.merge_all(&open.1, from.GetGPUVirtualAddress(), &merges);
                            self.wait_for_all(&open.1);
                        }
                    }
                    Some(self.close(open, &heap, &mut next, Vec::new())?)
                }
                _ => None,
            };
            let mut built = Vec::new();
            for cmds in lists {
                let open = self.open(&heap, &mut next)?;
                let stamps = self.translate(
                    &open.1,
                    cmds,
                    i,
                    o.detailed.then_some((&heap, &mut next)),
                    o.wait_all,
                )?;
                built.push(self.close(open, &heap, &mut next, stamps)?);
            }
            steps.push((delta, built));
        }
        // Between submissions that are sent as one: everything waits. A list
        // each: one cannot stand twice in a submission.
        let mut joints = Vec::new();
        if o.one_submit {
            for _ in 0..2 * submits.len() {
                let open = self.plain_list()?;
                // SAFETY: an open list.
                unsafe {
                    self.wait_for_all(&open.1);
                    open.1.Close()?;
                }
                joints.push(open);
            }
        }
        let resolve = {
            let open = self.plain_list()?;
            // SAFETY: an open list; `next` queries were written.
            unsafe {
                open.1.ResolveQueryData(
                    &heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    next.max(1),
                    &back,
                    0,
                );
                open.1.Close()?;
            }
            open
        };
        Ok(Sends {
            steps,
            joints,
            resolve,
            _heap: heap,
            _back: back,
            data: data as usize,
            count: next,
        })
    }

    /// Records a wait for everything before, with all caches written out.
    ///
    /// # Safety
    /// An open list.
    unsafe fn wait_for_all(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: the caller's; a feature structure of its size.
        unsafe {
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            let size = size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32;
            let known = self
                .device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut o).cast(), size)
                .is_ok();
            if known
                && o.EnhancedBarriersSupported.as_bool()
                && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>()
            {
                let all = [D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_ALL,
                    SyncAfter: D3D12_BARRIER_SYNC_ALL,
                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                }];
                list.Barrier(&[D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 {
                        pGlobalBarriers: all.as_ptr(),
                    },
                }]);
            } else {
                list.ResourceBarrier(&[alias(), uav_barrier(None)]);
            }
        }
    }

    fn plain_list(&self) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
        // SAFETY: plain creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list = self.device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None,
            )?;
            Ok((allocator, list))
        }
    }

    fn open(
        &self,
        heap: &ID3D12QueryHeap,
        next: &mut u32,
    ) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u32)> {
        let (allocator, list) = self.plain_list()?;
        // SAFETY: an open list; a query of the heap.
        unsafe { list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, *next) };
        *next += 1;
        Ok((allocator, list, *next - 1))
    }

    fn close(
        &self,
        (allocator, list, first): (ID3D12CommandAllocator, ID3D12GraphicsCommandList, u32),
        heap: &ID3D12QueryHeap,
        next: &mut u32,
        stamps: Vec<Stamp>,
    ) -> Result<Built> {
        // SAFETY: as above.
        unsafe {
            list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, *next);
            list.Close()
                .context("a list of the frame could not be recorded again")?;
        }
        *next += 1;
        Ok(Built {
            _allocator: allocator,
            list,
            first,
            last: *next - 1,
            stamps,
        })
    }

    /// Records commands into a list, in submission `submit`.
    fn translate(
        &self,
        list: &ID3D12GraphicsCommandList,
        cmds: &[Cmd],
        submit: usize,
        mut stamp: Option<(&ID3D12QueryHeap, &mut u32)>,
        wait: bool,
    ) -> Result<Vec<Stamp>> {
        let version = self.version_of.get(submit).copied().unwrap_or(0);
        let mut clamps = self.pipelines_named(CLAMP);
        clamps.insert(edit::BATCH);
        let compares = self.pipelines_named(COMPARE);
        let mesh: HashSet<u32> = self
            .frame
            .pipelines
            .iter()
            .filter(|p| p.parts.iter().any(|part| matches!(part, wire::Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS.0)))
            .map(|p| p.id)
            .collect();
        let dispatches: HashSet<u32> = self
            .frame
            .signatures
            .iter()
            .filter(|s| {
                s.args
                    .iter()
                    .any(|a| a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32)
            })
            .map(|s| s.id)
            .collect();
        let mut stamps = Vec::new();
        let mut bound = NONE;
        // What the compute side has bound.
        let mut compute: Vec<Cmd> = Vec::new();
        for c in cmds {
            if let Cmd::Pipeline { pso } = c {
                bound = *pso;
            }
            let merged = self.merged_copy(c);
            if let Some((from, what)) = merged {
                // SAFETY: an open list; live buffers; what the compute side
                // of it had bound is bound again.
                unsafe {
                    self.wait_for_all(list);
                    self.merge_all(list, from, &[what]);
                    self.wait_for_all(list);
                    for c in &compute {
                        self.command(list, c, version)?;
                    }
                }
            } else {
                // SAFETY: an open list; the objects are the frame's, alive
                // with the player; commands the host recorded the same way.
                unsafe { self.command(list, c, version)? };
            }
            match c {
                Cmd::RootSignature {
                    graphics: false, ..
                } => {
                    compute.retain(|c| matches!(c, Cmd::Pipeline { .. }));
                    compute.push(c.clone());
                }
                Cmd::Pipeline { .. } => {
                    compute.retain(|c| !matches!(c, Cmd::Pipeline { .. }));
                    compute.push(c.clone());
                }
                Cmd::Table {
                    graphics: false, ..
                }
                | Cmd::Constants {
                    graphics: false, ..
                }
                | Cmd::RootView {
                    graphics: false, ..
                } => compute.push(c.clone()),
                _ => {}
            }
            if wait && c.works() {
                // SAFETY: an open list.
                unsafe { self.wait_for_all(list) };
            }
            let timed = c.works() || c.is_barrier();
            if timed && let Some((heap, next)) = &mut stamp {
                // SAFETY: as above.
                unsafe { list.EndQuery(*heap, D3D12_QUERY_TYPE_TIMESTAMP, **next) };
                let category = match c {
                    c if c.is_barrier() => "barriers",
                    Cmd::Dispatch { .. } if clamps.contains(&bound) => "argument clamps (ours)",
                    Cmd::Dispatch { .. } if compares.contains(&bound) => {
                        "hash and compare passes (ours)"
                    }
                    Cmd::Dispatch { .. } => "dispatches",
                    Cmd::Indirect { signature, .. } if dispatches.contains(signature) => {
                        "indirect dispatches"
                    }
                    Cmd::Indirect { .. } if mesh.contains(&bound) => "indirect mesh draws",
                    Cmd::Indirect { .. } => "indirect draws",
                    Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. } => {
                        "draws"
                    }
                    Cmd::ClearDepth { .. }
                    | Cmd::ClearTarget { .. }
                    | Cmd::ClearUav { .. }
                    | Cmd::Discard { .. } => "clears",
                    Cmd::Resolve { .. } | Cmd::ResolveRegion { .. } => "resolves",
                    _ => self.copy_kind(c),
                };
                let runs = match c {
                    c if c.runs_shaders() => bound,
                    // Copies to textures by what they go to.
                    Cmd::CopyResource { dst, .. }
                    | Cmd::CopyBuffer { dst, .. }
                    | Cmd::CopyTexture {
                        dst: Loc::Sub { res: dst, .. } | Loc::Placed { res: dst, .. },
                        ..
                    } => COPY_TO | dst,
                    _ => NONE,
                };
                stamps.push((**next as usize, category, runs));
                **next += 1;
            }
        }
        Ok(stamps)
    }

    /// Which copies a copy is counted with: by the memory it crosses.
    fn copy_kind(&self, c: &Cmd) -> &'static str {
        let pc = |id: u32| {
            self.objects.get(&id).is_some_and(|o| {
                matches!(&self.frame.resources[o.index].place,
                    Place::Committed { props, .. } if gpu::seen(props) != Seen::No)
            })
        };
        let res = |l: &Loc| match l {
            Loc::Sub { res, .. } | Loc::Placed { res, .. } => *res,
        };
        match c {
            Cmd::CopyBuffer { dst, src, .. } => match (pc(*dst), pc(*src)) {
                (false, true) => "copies of buffers, PC to card",
                (true, false) => "copies of buffers, card to PC",
                (true, true) => "copies of buffers, PC to PC",
                (false, false) => "copies of buffers, card to card",
            },
            Cmd::CopyTexture { dst, src, .. } => match (pc(res(dst)), pc(res(src))) {
                (false, true) => "copies of textures, PC to card",
                (true, _) => "copies of textures, to the PC",
                (false, false) => "copies of textures, card to card",
            },
            Cmd::CopyResource { .. } => "copies of whole resources",
            _ => "copies",
        }
    }

    unsafe fn command(&self, l: &ID3D12GraphicsCommandList, c: &Cmd, version: usize) -> Result<()> {
        let res = |id: u32| self.resource(id);
        let view = |s: &Slot| self.targets.get(s).copied().unwrap_or_default();
        // SAFETY: the caller's.
        unsafe {
            match c {
                Cmd::Draw {
                    vertices,
                    instances,
                    first,
                    first_instance,
                } => l.DrawInstanced(*vertices, *instances, *first, *first_instance),
                Cmd::DrawIndexed {
                    indices,
                    instances,
                    first,
                    base,
                    first_instance,
                } => {
                    l.DrawIndexedInstanced(*indices, *instances, *first, *base, *first_instance);
                }
                Cmd::Dispatch { groups } => l.Dispatch(groups[0], groups[1], groups[2]),
                Cmd::DispatchMesh { groups } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList6>() {
                        l.DispatchMesh(groups[0], groups[1], groups[2]);
                    }
                }
                Cmd::CopyBuffer {
                    dst,
                    dst_at,
                    src,
                    src_at,
                    len,
                } => {
                    if let (Some(dst), Some(src)) = (res(*dst), res(*src)) {
                        l.CopyBufferRegion(dst, *dst_at, src, *src_at, *len);
                    }
                }
                Cmd::CopyTexture { dst, at, src, part } => {
                    let side = |loc: &Loc| match loc {
                        Loc::Sub { res: id, sub } => Some(gpu::sub_location(res(*id)?, *sub)),
                        Loc::Placed {
                            res: id,
                            offset,
                            format,
                            size,
                            pitch,
                        } => {
                            let f = D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT(*format),
                                Width: size[0],
                                Height: size[1],
                                Depth: size[2],
                                RowPitch: *pitch,
                            };
                            Some(gpu::placed_location(
                                res(*id)?,
                                D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: *offset,
                                    Footprint: f,
                                },
                            ))
                        }
                    };
                    if let (Some(dst), Some(src)) = (side(dst), side(src)) {
                        let part = part.map(|p| D3D12_BOX {
                            left: p[0],
                            top: p[1],
                            front: p[2],
                            right: p[3],
                            bottom: p[4],
                            back: p[5],
                        });
                        l.CopyTextureRegion(
                            &dst,
                            at[0],
                            at[1],
                            at[2],
                            &src,
                            part.as_ref().map(|p| p as *const _),
                        );
                    }
                }
                Cmd::CopyResource { dst, src } => {
                    if let (Some(dst), Some(src)) = (res(*dst), res(*src)) {
                        l.CopyResource(dst, src);
                    }
                }
                Cmd::Resolve {
                    dst,
                    dst_sub,
                    src,
                    src_sub,
                    format,
                } => {
                    if let (Some(dst), Some(src)) = (res(*dst), res(*src)) {
                        l.ResolveSubresource(dst, *dst_sub, src, *src_sub, DXGI_FORMAT(*format));
                    }
                }
                Cmd::ResolveRegion {
                    dst,
                    dst_sub,
                    at,
                    src,
                    src_sub,
                    part,
                    format,
                    mode,
                } => {
                    if let (Some(dst), Some(src), Ok(l)) =
                        (res(*dst), res(*src), l.cast::<ID3D12GraphicsCommandList1>())
                    {
                        let part = part.map(to_rect);
                        let part = part.as_ref().map(|r| r as *const _);
                        l.ResolveSubresourceRegion(
                            dst,
                            *dst_sub,
                            at[0],
                            at[1],
                            src,
                            *src_sub,
                            part,
                            DXGI_FORMAT(*format),
                            D3D12_RESOLVE_MODE(*mode),
                        );
                    }
                }
                Cmd::Topology { kind } => l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(*kind)),
                Cmd::Viewports { all } => {
                    let all: Vec<D3D12_VIEWPORT> = all
                        .iter()
                        .map(|v| D3D12_VIEWPORT {
                            TopLeftX: v[0],
                            TopLeftY: v[1],
                            Width: v[2],
                            Height: v[3],
                            MinDepth: v[4],
                            MaxDepth: v[5],
                        })
                        .collect();
                    l.RSSetViewports(&all);
                }
                Cmd::Scissors { all } => {
                    l.RSSetScissorRects(&all.iter().map(|r| to_rect(*r)).collect::<Vec<_>>())
                }
                Cmd::BlendFactor { factor } => l.OMSetBlendFactor(factor.as_ref()),
                Cmd::StencilRef { value } => l.OMSetStencilRef(*value),
                Cmd::DepthBounds { min, max } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList1>() {
                        l.OMSetDepthBounds(*min, *max);
                    }
                }
                Cmd::Pipeline { pso } => {
                    if let Some(p) = self.pipelines.get(pso) {
                        l.SetPipelineState(p);
                    }
                }
                Cmd::Barriers { all } => {
                    let all: Vec<D3D12_RESOURCE_BARRIER> =
                        all.iter().filter_map(|b| self.barrier(b)).collect();
                    barriers(l, &all);
                }
                Cmd::EnhancedBarriers { groups } => self.enhanced_barriers(l, groups)?,
                Cmd::Heaps { heaps } => {
                    let all: Vec<Option<ID3D12DescriptorHeap>> = heaps
                        .iter()
                        .filter_map(|id| {
                            Some(Some(self.descriptors.get(id)?.0.get(version)?.heap.clone()))
                        })
                        .collect();
                    l.SetDescriptorHeaps(&all);
                }
                Cmd::RootSignature { graphics, root } => {
                    let root = self.roots.get(root);
                    if *graphics {
                        l.SetGraphicsRootSignature(root)
                    } else {
                        l.SetComputeRootSignature(root)
                    }
                }
                Cmd::Table {
                    graphics,
                    param,
                    heap,
                    slot,
                } => {
                    if let Some((versions, step)) = self.descriptors.get(heap)
                        && let Some(v) = versions.get(version)
                    {
                        let at = D3D12_GPU_DESCRIPTOR_HANDLE {
                            ptr: v.gpu + u64::from(*slot) * step,
                        };
                        if *graphics {
                            l.SetGraphicsRootDescriptorTable(*param, at)
                        } else {
                            l.SetComputeRootDescriptorTable(*param, at)
                        }
                    }
                }
                Cmd::Constants {
                    graphics,
                    param,
                    offset,
                    values,
                } => {
                    let (n, data) = (values.len() as u32, values.as_ptr().cast());
                    if *graphics {
                        l.SetGraphicsRoot32BitConstants(*param, n, data, *offset);
                    } else {
                        l.SetComputeRoot32BitConstants(*param, n, data, *offset);
                    }
                }
                Cmd::RootView {
                    graphics,
                    kind,
                    param,
                    va,
                } => {
                    let va = self.va(va);
                    match (*kind, *graphics) {
                        (slot::CBV, true) => l.SetGraphicsRootConstantBufferView(*param, va),
                        (slot::CBV, false) => l.SetComputeRootConstantBufferView(*param, va),
                        (slot::SRV, true) => l.SetGraphicsRootShaderResourceView(*param, va),
                        (slot::SRV, false) => l.SetComputeRootShaderResourceView(*param, va),
                        (_, true) => l.SetGraphicsRootUnorderedAccessView(*param, va),
                        (_, false) => l.SetComputeRootUnorderedAccessView(*param, va),
                    }
                }
                Cmd::IndexBuffer { view } => {
                    let v = view
                        .as_ref()
                        .map(|(va, size, format)| D3D12_INDEX_BUFFER_VIEW {
                            BufferLocation: self.va(va),
                            SizeInBytes: *size,
                            Format: DXGI_FORMAT(*format),
                        });
                    l.IASetIndexBuffer(v.as_ref().map(|v| v as *const _));
                }
                Cmd::VertexBuffers {
                    start,
                    views,
                    count,
                } => match views {
                    Some(views) => {
                        let all: Vec<D3D12_VERTEX_BUFFER_VIEW> = views
                            .iter()
                            .map(|(va, size, stride)| D3D12_VERTEX_BUFFER_VIEW {
                                BufferLocation: self.va(va),
                                SizeInBytes: *size,
                                StrideInBytes: *stride,
                            })
                            .collect();
                        l.IASetVertexBuffers(*start, Some(&all));
                    }
                    None => l.IASetVertexBuffers(
                        *start,
                        Some(&vec![D3D12_VERTEX_BUFFER_VIEW::default(); *count as usize]),
                    ),
                },
                Cmd::Targets { colors, depth } => {
                    let colors: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> =
                        colors.iter().map(view).collect();
                    let depth = depth.as_ref().map(view);
                    l.OMSetRenderTargets(
                        colors.len() as u32,
                        (!colors.is_empty()).then_some(colors.as_ptr()),
                        false,
                        depth.as_ref().map(|d| d as *const _),
                    );
                }
                Cmd::ClearDepth {
                    view: v,
                    flags,
                    depth,
                    stencil,
                    rects,
                } => {
                    let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                    let rects = (!rects.is_empty()).then_some(&rects[..]);
                    if self.objects.contains_key(&v.res) {
                        l.ClearDepthStencilView(
                            view(v),
                            D3D12_CLEAR_FLAGS(*flags),
                            *depth,
                            *stencil,
                            rects,
                        );
                    }
                }
                Cmd::ClearTarget {
                    view: v,
                    color,
                    rects,
                } => {
                    let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                    let rects = (!rects.is_empty()).then_some(&rects[..]);
                    if self.objects.contains_key(&v.res) {
                        l.ClearRenderTargetView(view(v), color, rects);
                    }
                }
                Cmd::ClearUav {
                    view: v,
                    heap,
                    slot,
                    res: id,
                    values,
                    float,
                    rects,
                } => {
                    if let Some(r) = res(*id)
                        && let Some((versions, step)) = self.descriptors.get(heap)
                        && let Some(version) = versions.get(version)
                    {
                        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                            ptr: version.gpu + u64::from(*slot) * step,
                        };
                        let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                        if *float {
                            let values = values.map(f32::from_bits);
                            l.ClearUnorderedAccessViewFloat(gpu, view(v), r, &values, &rects);
                        } else {
                            l.ClearUnorderedAccessViewUint(gpu, view(v), r, values, &rects);
                        }
                    }
                }
                Cmd::Discard {
                    res: id,
                    rects,
                    subs,
                } => {
                    if let Some(r) = res(*id) {
                        let rects: Vec<RECT> = rects.iter().map(|r| to_rect(*r)).collect();
                        let region = subs.map(|s| D3D12_DISCARD_REGION {
                            NumRects: rects.len() as u32,
                            pRects: if rects.is_empty() {
                                std::ptr::null()
                            } else {
                                rects.as_ptr()
                            },
                            FirstSubresource: s[0],
                            NumSubresources: s[1],
                        });
                        l.DiscardResource(r, region.as_ref().map(|r| r as *const _));
                    }
                }
                Cmd::BeginQuery { heap, kind, index } => {
                    if let Some(h) = self.queries.get(heap) {
                        l.BeginQuery(h, D3D12_QUERY_TYPE(*kind), *index);
                    }
                }
                Cmd::EndQuery { heap, kind, index } => {
                    if let Some(h) = self.queries.get(heap) {
                        l.EndQuery(h, D3D12_QUERY_TYPE(*kind), *index);
                    }
                }
                Cmd::ResolveQuery {
                    heap,
                    kind,
                    first,
                    count,
                    dst,
                    at,
                } => {
                    if let (Some(h), Some(dst)) = (self.queries.get(heap), res(*dst)) {
                        l.ResolveQueryData(h, D3D12_QUERY_TYPE(*kind), *first, *count, dst, *at);
                    }
                }
                Cmd::Indirect {
                    signature,
                    most,
                    args,
                    at,
                    count,
                    count_at,
                } => {
                    if let (Some(s), Some(a)) = (self.signatures.get(signature), res(*args)) {
                        l.ExecuteIndirect(s, *most, a, *at, res(*count), *count_at);
                    }
                }
                Cmd::WriteImmediate { all } => {
                    if let Ok(l) = l.cast::<ID3D12GraphicsCommandList2>() {
                        let all: Vec<&(Va, u32, i32)> =
                            all.iter().filter(|(va, _, _)| self.va(va) != 0).collect();
                        let params: Vec<D3D12_WRITEBUFFERIMMEDIATE_PARAMETER> = all
                            .iter()
                            .map(|(va, v, _)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
                                Dest: self.va(va),
                                Value: *v,
                            })
                            .collect();
                        let modes: Vec<D3D12_WRITEBUFFERIMMEDIATE_MODE> = all
                            .iter()
                            .map(|(_, _, m)| D3D12_WRITEBUFFERIMMEDIATE_MODE(*m))
                            .collect();
                        if !params.is_empty() {
                            l.WriteBufferImmediate(
                                params.len() as u32,
                                params.as_ptr(),
                                Some(modes.as_ptr()),
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Rebuilds the original groups; every resource is borrowed from the player.
    unsafe fn enhanced_barriers(
        &self,
        list: &ID3D12GraphicsCommandList,
        groups: &[EnhancedGroup],
    ) -> Result<()> {
        enum Native {
            Global(Vec<D3D12_GLOBAL_BARRIER>),
            Buffers(Vec<D3D12_BUFFER_BARRIER>),
        }
        let list: ID3D12GraphicsCommandList7 = list
            .cast()
            .context("a list cannot replay enhanced barriers")?;
        let mut kept = Vec::with_capacity(groups.len());
        // SAFETY: resources are owned by the player until replay finishes. The
        // temporary ManuallyDrop handles borrow those references without AddRef.
        unsafe {
            for group in groups {
                kept.push(match group {
                    EnhancedGroup::Global { all } => Native::Global(all.iter().map(|&[sb, sa, ab, aa]| D3D12_GLOBAL_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC(sb),
                        SyncAfter: D3D12_BARRIER_SYNC(sa),
                        AccessBefore: D3D12_BARRIER_ACCESS(ab),
                        AccessAfter: D3D12_BARRIER_ACCESS(aa),
                    }).collect()),
                    EnhancedGroup::Buffers { all } => {
                        let mut barriers = Vec::with_capacity(all.len());
                        for b in all {
                            let resource = self.resource(b.res)
                                .context("an enhanced buffer barrier lost its resource")?;
                            let [sb, sa, ab, aa] = b.scopes;
                            barriers.push(D3D12_BUFFER_BARRIER {
                                SyncBefore: D3D12_BARRIER_SYNC(sb),
                                SyncAfter: D3D12_BARRIER_SYNC(sa),
                                AccessBefore: D3D12_BARRIER_ACCESS(ab),
                                AccessAfter: D3D12_BARRIER_ACCESS(aa),
                                pResource: std::mem::ManuallyDrop::new(Some(
                                    ID3D12Resource::from_raw(resource.as_raw()),
                                )),
                                Offset: b.offset,
                                Size: b.size,
                            });
                        }
                        Native::Buffers(barriers)
                    }
                    EnhancedGroup::Unsupported { kind, .. } => bail!("unsupported enhanced barrier group type {kind}"),
                });
            }
            let native: Vec<D3D12_BARRIER_GROUP> = kept.iter().map(|group| match group {
                Native::Global(all) => D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: all.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
                },
                Native::Buffers(all) => D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_BUFFER,
                    NumBarriers: all.len() as u32,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: all.as_ptr() },
                },
            }).collect();
            list.Barrier(&native);
        }
        Ok(())
    }

    fn barrier(&self, b: &Barrier) -> Option<D3D12_RESOURCE_BARRIER> {
        Some(match b {
            Barrier::Transition {
                flags,
                res,
                sub,
                before,
                after,
            } => {
                let mut t =
                    gpu::transition(self.resource(*res)?, *sub, *before as u32, *after as u32);
                t.Flags = D3D12_RESOURCE_BARRIER_FLAGS(*flags);
                t
            }
            Barrier::Uav { flags, res } => {
                let mut u = uav_barrier(if *res == NONE {
                    None
                } else {
                    Some(self.resource(*res)?)
                });
                u.Flags = D3D12_RESOURCE_BARRIER_FLAGS(*flags);
                u
            }
            Barrier::Alias {
                flags,
                before,
                after,
            } => {
                let side = |id: &u32| -> std::mem::ManuallyDrop<Option<ID3D12Resource>> {
                    // SAFETY: a borrowed pointer (or none) never released.
                    self.resource(*id)
                        .map_or(std::mem::ManuallyDrop::new(None), |r| unsafe {
                            std::mem::transmute_copy(r)
                        })
                };
                D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAGS(*flags),
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: side(before),
                            pResourceAfter: side(after),
                        }),
                    },
                }
            }
        })
    }

    /// Makes the experiment's copy queue and lists for `n` submissions, if asked for.
    fn dma_make(&mut self, n: usize) -> Result<()> {
        if self.dma.is_some() {
            return Ok(());
        }
        let Ok(v) = std::env::var("VICTORY_REPLAY_R2_DMA") else {
            return Ok(());
        };
        let p: Vec<u64> = v.split(':').filter_map(|x| x.trim().parse().ok()).collect();
        let [width, r2, frame] = p[..] else {
            bail!("VICTORY_REPLAY_R2_DMA is <width>:<r2 bytes>:<bytes a frame>");
        };
        let Some(buf) = self
            .frame
            .resources
            .iter()
            .find(|r| r.desc.width == width && r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0)
            .and_then(|r| self.objects.get(&r.id))
            .map(|o| o.res.clone())
        else {
            bail!("no buffer of that width");
        };
        // SAFETY: plain creation; closed lists run once the previous run has finished.
        unsafe {
            let queue: ID3D12CommandQueue = self.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: r2,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut pc: Option<ID3D12Resource> = None;
            self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut pc)?;
            let pc = pc.ok_or_else(|| anyhow!("no PC buffer"))?;
            let mk = |from: &ID3D12Resource, to: &ID3D12Resource, at: u64, len: u64| -> Result<(ID3D12CommandAllocator, ID3D12CommandList)> {
                let a: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                let l: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None::<&ID3D12PipelineState>)?;
                l.CopyBufferRegion(to, at, from, at, len);
                l.Close()?;
                Ok((a, l.cast()?))
            };
            // The PC copy starts as the card's.
            let init = mk(&buf, &pc, 0, r2)?;
            queue.ExecuteCommandLists(&[Some(init.1.clone())]);
            queue.Signal(&fence, 1)?;
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let share = (frame / n as u64) & !255;
            let mut lists = Vec::new();
            for i in 0..n as u64 {
                let at = ((i * share) % r2.saturating_sub(share).max(1)) & !255;
                lists.push(mk(&pc, &buf, at, share)?);
            }
            // The copy queue alone, all lists in one go, three times.
            let all: Vec<Option<ID3D12CommandList>> = lists.iter().map(|l| Some(l.1.clone())).collect();
            let mut value = 1;
            for _ in 0..3 {
                let began = Instant::now();
                queue.ExecuteCommandLists(&all);
                value += 1;
                queue.Signal(&fence, value)?;
                while fence.GetCompletedValue() < value {
                    std::hint::spin_loop();
                }
                tracing::warn!(id = "E-GPU-REPLAY-PLAY-EVENT", "copy queue alone: {} lists, {} bytes each, {:.3} ms", n, share, began.elapsed().as_secs_f64() * 1e3);
            }
            self.dma = Some(Dma { queue, fence, value, lists, _pc: pc });
        }
        Ok(())
    }

    /// Sends the frame, waits for it, and reads the timestamps.
    fn send(&mut self, s: &Sends, o: &Options) -> Result<Vec<u64>> {
        let cast = |l: &ID3D12GraphicsCommandList| l.cast::<ID3D12CommandList>().map(Some);
        let mut submissions: Vec<Vec<Option<ID3D12CommandList>>> = Vec::new();
        for (delta, lists) in &s.steps {
            if let Some(d) = delta {
                submissions.push(vec![cast(&d.list)?]);
            }
            let mut all = Vec::new();
            for l in lists {
                all.push(cast(&l.list)?);
            }
            if !all.is_empty() {
                submissions.push(all);
            }
        }
        if o.one_submit {
            let mut all = Vec::new();
            for (i, lists) in submissions.into_iter().enumerate() {
                if i > 0
                    && let Some(joint) = s.joints.get(i)
                {
                    all.push(cast(&joint.1)?);
                }
                all.extend(lists);
            }
            submissions = vec![all];
        }
        self.dma_make(submissions.len())?;
        // SAFETY: closed lists whose last run has finished.
        unsafe {
            for (i, all) in submissions.iter().enumerate() {
                if let Some(d) = &mut self.dma
                    && let Some(l) = d.lists.get(i)
                {
                    d.queue.ExecuteCommandLists(&[Some(l.1.clone())]);
                    d.value += 1;
                    d.queue.Signal(&d.fence, d.value)?;
                    self.worker.queue.Wait(&d.fence, d.value)?;
                }
                if !o.wait_lists {
                    self.worker.queue.ExecuteCommandLists(all);
                    if o.pace > 0.0 {
                        let until = Instant::now() + std::time::Duration::from_secs_f64(o.pace / 1e3);
                        while Instant::now() < until {
                            std::thread::yield_now();
                        }
                    }
                    continue;
                }
                for l in all {
                    self.worker.queue.ExecuteCommandLists(std::slice::from_ref(l));
                    self.worker.idle()?;
                }
            }
            self.worker
                .queue
                .ExecuteCommandLists(&[cast(&s.resolve.1)?]);
        }
        self.worker
            .idle()
            .context("the card was lost running the frame")?;
        // SAFETY: the mapping of `count` resolved timestamps.
        Ok(unsafe { std::slice::from_raw_parts(s.data as *const u64, s.count as usize) }.to_vec())
    }

    /// Runs the frame as the options say.
    pub fn run(&mut self, o: &Options) -> Result<Report> {
        let mut made = self.prepare(o)?;
        let _awake = if o.awake { crate::host::awake::start(&self.device, || true) } else { None };
        let mut stamps = Vec::new();
        for _ in 0..o.loops.max(1) {
            stamps.push(self.once(o, &mut made)?);
        }
        self.finish(o, made, &stamps, true)
    }

    /// The lists for a run as the options say.
    fn prepare(&mut self, o: &Options) -> Result<(Sends, Report)> {
        required_options(self.frame.submits.len(), o)?;
        let mut report = Report {
            notes: self.notes.clone(),
            ..Default::default()
        };
        self.set_merging(o.merge)?;
        let clamps = if o.skip_clamps {
            self.clamp_results(&mut report)?
        } else {
            Vec::new()
        };
        let submits = self.edited(o, &mut report, &clamps);
        Ok((self.build(&submits, o)?, report))
    }

    /// One run of the frame, noted in the report; its timestamps.
    fn once(&mut self, o: &Options, (built, report): &mut (Sends, Report)) -> Result<Vec<u64>> {
        self.restore(o.restore)?;
        self.fresh = false;
        let stamps = self.send(built, o)?;
        report.last_picture = self.picture_snapshot()?;
        if let Some(picture) = &report.last_picture {
            report.pictures.push((picture.db, picture.hash.clone()));
            report.exact_pictures += usize::from(picture.exact);
        }
        let ms = |a: u32, b: u32| {
            stamps[b as usize].saturating_sub(stamps[a as usize]) as f64 * 1e3 / self.frequency
        };
        let lists: Vec<&Built> = built.steps.iter().flat_map(|(_, l)| l).collect();
        let (Some(first), Some(last)) = (lists.first(), lists.last()) else {
            bail!("no lists to run");
        };
        let delta = built.steps.iter().filter_map(|(d, _)| d.as_ref());
        report.delta_ms.push(
            delta
                .filter(|d| d.first > first.first)
                .map(|d| ms(d.first, d.last))
                .sum(),
        );
        report.frame_ms.push(ms(first.first, last.last));
        let each = |l: &[Built]| match (l.first(), l.last()) {
            (Some(a), Some(b)) => ms(a.first, b.last),
            _ => 0.0,
        };
        report.submits = built
            .steps
            .iter()
            .map(|(_, l)| (l.len(), each(l)))
            .collect();
        report
            .busy_ms
            .push(report.submits.iter().map(|s| s.1).sum());
        Ok(stamps)
    }

    /// The report after the last run.
    fn finish(&mut self, o: &Options, (built, mut report): (Sends, Report), stamps: &[Vec<u64>], own_notes: bool) -> Result<Report> {
        if o.detailed {
            self.detail(&built, stamps, o, &mut report);
        }
        if own_notes && self.merging {
            let notes = self.merge_notes(o.loops)?;
            report.notes.extend(notes);
        }
        self.picture(o, &mut report)?;
        if own_notes && let Some(q) = &self.info {
            report.notes.extend(debug_messages(q));
        }
        Ok(report)
    }

    /// The time by command: the median of the loops, without the first (which
    /// is slower) where there are others.
    fn detail(&self, built: &Sends, stamps: &[Vec<u64>], o: &Options, report: &mut Report) {
        let mut kinds: BTreeMap<&str, (Vec<f64>, u32)> = BTreeMap::new();
        let mut shaders: HashMap<u32, (Vec<f64>, u32)> = HashMap::new();
        let loops = if stamps.len() > 2 { &stamps[1..] } else { stamps };
        for stamps in loops {
            let mut of_kind: BTreeMap<&str, (f64, u32)> = BTreeMap::new();
            let mut of_shader: HashMap<u32, (f64, u32)> = HashMap::new();
            for l in built.steps.iter().flat_map(|(_, l)| l) {
                let mut before = stamps[l.first as usize];
                for &(at, kind, pso) in &l.stamps {
                    let ms = stamps[at].saturating_sub(before) as f64 * 1e3 / self.frequency;
                    before = before.max(stamps[at]);
                    let k = of_kind.entry(kind).or_default();
                    *k = (k.0 + ms, k.1 + 1);
                    if pso != NONE {
                        let s = of_shader.entry(pso).or_default();
                        *s = (s.0 + ms, s.1 + 1);
                    }
                }
            }
            for (k, (ms, n)) in of_kind {
                let all = kinds.entry(k).or_default();
                all.0.push(ms);
                all.1 = n;
            }
            for (k, (ms, n)) in of_shader {
                let all = shaders.entry(k).or_default();
                all.0.push(ms);
                all.1 = n;
            }
        }
        let kinds = kinds.into_iter().map(|(k, (ms, n))| (k, (median(&ms), n)));
        let shaders = shaders.into_iter().map(|(k, (ms, n))| (k, (median(&ms), n)));
        report.categories = kinds
            .into_iter()
            .map(|(k, (ms, n))| (k.to_owned(), ms, n))
            .collect();
        report.categories.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut all: Vec<(f64, u32, u32)> = shaders
            .into_iter()
            .map(|(pso, (ms, n))| (ms, n, pso))
            .collect();
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.truncate(o.top);
        report.shaders = all
            .into_iter()
            .map(|(ms, n, pso)| {
                let name = match self.objects.get(&(pso & !COPY_TO)).filter(|_| pso & COPY_TO != 0) {
                    Some(o) => {
                        let r = &self.frame.resources[o.index];
                        format!("copies to #{} {}", pso & !COPY_TO, r.name)
                    }
                    None => self.pipeline_name(pso),
                };
                (ms, n, name)
            })
            .collect();
    }

    /// The presented picture as it is now: dB against the recorded one,
    /// whether its bytes are the same, its hash, and its pixels.
    fn picture_now(&mut self) -> Result<Option<(f64, bool, String, Vec<u8>)>> {
        Ok(self.picture_snapshot()?.map(|p| (p.db, p.exact, p.hash, p.rgb)))
    }

    fn picture_snapshot(&mut self) -> Result<Option<Picture>> {
        let Some(p) = self.frame.presents.last().cloned() else {
            return Ok(None);
        };
        let Some(bytes) = self.contents(p.res)? else {
            return Ok(None);
        };
        let Some(rgb) = gpu::rgb(p.width, p.height, p.pitch, p.format, &bytes) else {
            return Ok(None);
        };
        let mut recorded = vec![0; bytes.len()];
        read_at(
            &File::open(self.folder.join("present.bin"))?,
            &mut recorded,
            p.file,
        )?;
        let was = gpu::rgb(p.width, p.height, p.pitch, p.format, &recorded).context("recorded picture layout is invalid")?;
        let hash = blake3::hash(&rgb).to_hex().to_string();
        Ok(Some(Picture {
            db: gpu::psnr(&rgb, &was),
            exact: rows_equal(&p, &bytes, &recorded),
            hash,
            recorded_hash: blake3::hash(&was).to_hex().to_string(),
            rgb,
        }))
    }

    /// Saves the presented picture and compares it with the recorded one.
    fn picture(&mut self, o: &Options, report: &mut Report) -> Result<()> {
        let Some(p) = self.frame.presents.last().cloned() else {
            report.notes.push("no picture was presented".into());
            return Ok(());
        };
        let Some(picture) = report.last_picture.take() else {
            report.notes.push("the presented texture or format is not available".into());
            return Ok(());
        };
        let path = o
            .image
            .clone()
            .unwrap_or_else(|| self.folder.join("replay.png"));
        std::fs::write(&path, crate::capture::png(p.width, p.height, &picture.rgb))?;
        report.picture = Some((picture.db, picture.exact));
        report.notes.push(format!(
            "picture {} (blake3 {}; recorded {})",
            path.display(),
            &picture.hash[..16],
            &picture.recorded_hash[..16]
        ));
        Ok(())
    }

    /// What a resource holds now (after a run): a buffer's bytes, or a
    /// texture's first subresource in its copyable layout.
    pub fn contents(&mut self, id: u32) -> Result<Option<Vec<u8>>> {
        self.contents_of(id, 0)
    }

    /// As [`Player::contents`], of a texture's subresource `sub`.
    pub fn contents_of(&mut self, id: u32, sub: u32) -> Result<Option<Vec<u8>>> {
        let Some(o) = self.objects.get(&id) else {
            return Ok(None);
        };
        let (res, r, subs) = (o.res.clone(), &self.frame.resources[o.index], o.subs);
        let desc = gpu::to_desc(&r.desc);
        let is_buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
        let states = if self.fresh { &self.start } else { &self.end };
        let state = states.get(&id).cloned().unwrap_or(vec![COMMON]);
        let (f, total) = if is_buffer {
            (Vec::new(), r.desc.width)
        } else {
            gpu::footprints(&self.device, &desc, sub, 1)
        };
        let (back, data) = gpu::buffer(
            &self.device,
            D3D12_HEAP_TYPE_READBACK,
            total,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        self.worker.run(|list| {
            if is_buffer {
                // SAFETY: an open list; live buffers.
                unsafe { list.CopyBufferRegion(&back, 0, &res, 0, total) };
            } else if state.len() == 1 || subs == 1 {
                read_sub(list, &res, sub, state[0], &back, f[0]);
            } else {
                let (mut before, mut after) = (Vec::new(), Vec::new());
                gpu::moves(&res, &state, &[COPY_SOURCE], &mut before);
                gpu::moves(&res, &[COPY_SOURCE], &state, &mut after);
                // SAFETY: an open list; live resources.
                unsafe { barriers(list, &before) };
                read_sub(list, &res, sub, COPY_SOURCE, &back, f[0]);
                // SAFETY: as above.
                unsafe { barriers(list, &after) };
            }
        })?;
        // SAFETY: the buffer's mapping; the copy into it has run.
        Ok(Some(
            unsafe { std::slice::from_raw_parts(data, total as usize) }.to_vec(),
        ))
    }

    /// The id of the resource of a name (tests).
    pub fn named(&self, name: &str) -> Option<u32> {
        self.frame
            .resources
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.id)
    }
}

/// Everything to send for a frame.
struct Sends {
    /// For each submission: the copies of what the CPU wrote, its lists.
    steps: Vec<(Option<Built>, Vec<Built>)>,
    joints: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)>,
    resolve: (ID3D12CommandAllocator, ID3D12GraphicsCommandList),
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    data: usize,
    count: u32,
}

fn rows_equal(p: &wire::Present, a: &[u8], b: &[u8]) -> bool {
    let texel = match p.format {
        9..=14 => 8,
        23..=25 | 27..=32 | 87 | 88 | 90..=93 => 4,
        _ => return false,
    };
    let Some(row) = (p.width as usize).checked_mul(texel) else { return false };
    let pitch = p.pitch as usize;
    if row == 0 || p.height == 0 || row > pitch { return false; }
    (0..p.height as usize).all(|y| {
        let Some(from) = y.checked_mul(pitch) else { return false };
        let Some(to) = from.checked_add(row) else { return false };
        matches!((a.get(from..to), b.get(from..to)), (Some(a), Some(b)) if a == b)
    })
}

fn to_rect(r: [i32; 4]) -> RECT {
    RECT {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    }
}

/// # Safety
/// An open list; barriers of live resources.
unsafe fn barriers(list: &ID3D12GraphicsCommandList, all: &[D3D12_RESOURCE_BARRIER]) {
    for some in all.chunks(1000) {
        // SAFETY: the caller's.
        unsafe { list.ResourceBarrier(some) };
    }
}

fn uav_barrier(res: Option<&ID3D12Resource>) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer (or none) never released.
                pResource: res.map_or(std::mem::ManuallyDrop::new(None), |r| unsafe {
                    std::mem::transmute_copy(r)
                }),
            }),
        },
    }
}

/// Any placed resource to any other: waits for all writes.
fn alias() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: std::mem::ManuallyDrop::new(None),
                pResourceAfter: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

fn read_at(file: &File, mut to: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !to.is_empty() {
        let n = file.seek_read(to, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        to = &mut to[n..];
        at += n as u64;
    }
    Ok(())
}

fn make_device(frame: &Frame, debug: bool, breadcrumbs: bool) -> Result<(ID3D12Device, Option<ID3D12InfoQueue>)> {
    // SAFETY: plain creation and queries.
    unsafe {
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| {
                    l.EnableDebugLayer();
                    // Every shader access checked on the card: very slow.
                    if std::env::var_os("VICTORY_REPLAY_GBV").is_some()
                        && let Ok(l) = l.cast::<ID3D12Debug1>()
                    {
                        l.SetEnableGPUBasedValidation(true);
                    }
                }),
                Err(e) => tracing::warn!(id = "E-GPU-REPLAY-PLAY-DEBUG-LAYER", "no debug layer: {e}"),
            }
        }
        if breadcrumbs {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            D3D12GetDebugInterface(&mut dred)?;
            if let Some(dred) = dred {
                dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
            }
        }
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut adapter = None;
        for i in 0.. {
            let Ok(a) = factory.EnumAdapters1(i) else {
                break;
            };
            let d = a.GetDesc1()?;
            if (d.VendorId, d.DeviceId) == (frame.vendor, frame.device) {
                adapter = Some(a);
                break;
            }
        }
        if adapter.is_none() {
            tracing::warn!(
                id = "E-GPU-REPLAY-PLAY-ADAPTER-RECORDED-HERE-DEFAULT",
                "the adapter recorded on ({}) is not here: the default one is used",
                frame.adapter
            );
        }
        let mut device: Option<ID3D12Device> = None;
        match &adapter {
            Some(a) => D3D12CreateDevice(a, D3D_FEATURE_LEVEL_12_0, &mut device)?,
            None => D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?,
        }
        let device = device.context("no device")?;
        let info = device.cast::<ID3D12InfoQueue>().ok();
        Ok((device, info))
    }
}

/// The debug layer's errors: how many of each kind, and its first text.
fn debug_messages(q: &ID3D12InfoQueue) -> Vec<String> {
    let mut seen: BTreeMap<i32, (u32, String)> = BTreeMap::new();
    // SAFETY: messages read into buffers of the size asked for.
    unsafe {
        for i in 0..q.GetNumStoredMessages() {
            let mut size = 0;
            if q.GetMessage(i, None, &mut size).is_err() {
                continue;
            }
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if q.GetMessage(i, Some(message), &mut size).is_err() {
                continue;
            }
            let m = &*message;
            if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                let text = || {
                    String::from_utf8_lossy(text)
                        .trim_end_matches('\0')
                        .to_owned()
                };
                seen.entry(m.ID.0).or_insert_with(|| (0, text())).0 += 1;
            }
        }
        q.ClearStoredMessages();
    }
    seen.into_iter()
        .map(|(id, (n, text))| format!("debug layer: {n} errors {id}, first: {text}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_missing_writes_or_barriers_are_not_executed() {
        for method in [
            "ClearUnorderedAccessViewUint",
            "ClearUnorderedAccessViewFloat",
            "Barrier",
        ] {
            let notes = vec![format!(
                "command list method {method} is not recorded, and was called (1 times)"
            )];
            let error = required_commands(&notes, &[]).unwrap_err().to_string();
            assert!(error.contains(method) && error.contains("Record a new frame"));
            assert!(error.contains("--listing") && error.contains("--flow"));
        }
        required_commands(&[
            "waits of the drawing queue (the swap chain makes some) are not replayed (2 times)"
                .into(),
            "lists sent to a queue other than the drawing one are not in the capture (1 times)"
                .into(),
        ], &[])
        .unwrap();
        required_commands(&[], &[]).unwrap();
    }

    #[test]
    fn unsupported_enhanced_barriers_are_refused_before_device_creation() {
        for kind in [D3D12_BARRIER_TYPE_TEXTURE.0, 12345] {
            let commands = vec![vec![Cmd::EnhancedBarriers {
                groups: vec![EnhancedGroup::Unsupported { kind, count: 1 }],
            }]];
            assert!(required_commands(&[], &commands).unwrap_err().to_string().contains(&format!("type {kind}")));
        }
        // A layout change before arming is absent from commands but still
        // makes the snapshot's initial texture state unknowable.
        assert!(required_commands(&["enhanced barrier group type 1 is not recorded".into()], &[]).is_err());
        required_commands(&[], &[vec![Cmd::EnhancedBarriers {
            groups: vec![
                EnhancedGroup::Global { all: vec![[1, 1, 0, 0]] },
                EnhancedGroup::Buffers { all: vec![wire::BufferBarrier {
                    scopes: [1, 1, 0, 0], res: 1, offset: 0, size: u64::MAX,
                }] },
            ],
        }]]).unwrap();
    }

    #[test]
    fn one_submit_rejects_lost_decay_before_device_creation() {
        let one = Options { one_submit: true, ..Default::default() };
        required_options(1, &one).unwrap();
        required_options(2, &Options::default()).unwrap();
        assert!(required_options(0, &one).is_err());
        let frame = Frame {
            adapter: "preflight only".into(),
            vendor: 0,
            device: 0,
            notes: Vec::new(),
            heaps: Vec::new(),
            resources: Vec::new(),
            roots: Vec::new(),
            codes: Vec::new(),
            pipelines: Vec::new(),
            signatures: Vec::new(),
            descriptor_heaps: Vec::new(),
            query_heaps: Vec::new(),
            lists: Vec::new(),
            submits: vec![wire::Submit {
                frame: 0, lists: Vec::new(), deltas: Vec::new(), views: Vec::new(),
            }; 2],
            contents: Vec::new(),
            presents: Vec::new(),
        };
        let dir = tempfile::tempdir().unwrap();
        frame.write(&dir.path().join("frame.bin")).unwrap();
        // No device or data files are needed to refuse the unsafe option.
        let error = Player::load(dir.path(), &one).err().expect("preflight refusal").to_string();
        assert!(error.contains("--one-submit") && error.contains("2"), "{error}");
        assert!(error.contains("resource-state decay"), "{error}");
        assert!(error.contains("Replay without --one-submit"), "{error}");
    }

    #[test]
    fn captures_are_found() {
        let dir = tempfile::tempdir().unwrap();
        assert!(find(dir.path()).is_err());
        for n in [1, 2, 10, 11] {
            std::fs::create_dir(dir.path().join(format!("capture-{n}"))).unwrap();
        }
        for n in [1, 2, 10] {
            std::fs::write(dir.path().join(format!("capture-{n}/frame.bin")), "").unwrap();
        }
        // The last complete one; itself when named.
        assert_eq!(find(dir.path()).unwrap(), dir.path().join("capture-10"));
        assert_eq!(
            find(&dir.path().join("capture-2")).unwrap(),
            dir.path().join("capture-2")
        );
    }

    #[test]
    fn reports() {
        assert_eq!(median(&[]), 0.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        let r = Report {
            frame_ms: vec![10.0, 12.0, 11.0],
            busy_ms: vec![9.0; 3],
            delta_ms: vec![0.5; 3],
            submits: vec![(2, 9.0)],
            picture: Some((40.0, false)),
            pictures: vec![(f64::INFINITY, format!("{:016x}", 42)); 2],
            exact_pictures: 1,
            ..Default::default()
        };
        let t = r.text("a frame");
        assert!(t.contains("a frame: 11.00 ms"), "{t}");
        assert!(t.contains("between submissions 1.50 ms"), "{t}");
        assert!(t.contains("PSNR 40.0 dB"), "{t}");
        assert!(t.contains("exact recorded-byte pictures: 1/3 loops"), "{t}");
        let o = Options {
            skip_clamps: true,
            buffers: Buffers::Card,
            ..Default::default()
        };
        assert!(o.edited() && !o.plain().edited() && o.plain().buffers == Buffers::Card);
    }

    #[test]
    fn exact_override_hashes_and_distinct_image_paths() {
        let lower = format!("{:016x}", 0x0123_4567_89ab_cdefu64);
        let hashes = exact_shader_hashes(&[lower.to_ascii_uppercase(), lower.clone()]).unwrap();
        assert_eq!(hashes.into_iter().collect::<Vec<_>>(), [lower]);
        assert!(exact_shader_hashes(&["01234567".into()]).is_err());
        assert!(exact_shader_hashes(&["0123456789abcdeg".into()]).is_err());
        let folder = Path::new("capture");
        assert_eq!(unchanged_image(folder, None), folder.join("replay-unchanged.png"));
        let b = Path::new("out/ab.png");
        assert_eq!(unchanged_image(folder, Some(b)), Path::new("out/ab-unchanged.png"));
    }

    #[test]
    fn exact_picture_rows_reject_truncation_and_include_alpha() {
        let p = wire::Present { submits: 0, res: 0, width: 1, height: 2, format: 28, pitch: 8, file: 0 };
        let a = [1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8];
        let mut b = a;
        b[4] = 9; // Padding does not belong to the image.
        assert!(rows_equal(&p, &a, &b));
        b[11] = 9; // Alpha does belong to the image.
        assert!(!rows_equal(&p, &a, &b));
        assert!(!rows_equal(&p, &a[..8], &b[..8]));
        assert!(!rows_equal(&wire::Present { pitch: 3, ..p.clone() }, &a, &a));
        assert!(!rows_equal(&wire::Present { format: -1, ..p }, &a, &a));
    }
}
