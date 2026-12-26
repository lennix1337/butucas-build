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
use super::psocache::PsoCache;
use super::rays;
use super::snap::read_sub;
use super::states::{
    self, COMMON, COPY_DEST, COPY_SOURCE, DEPTH_WRITE, RENDER_TARGET, RESOLVE_DEST, States,
    UNORDERED_ACCESS,
};
pub use super::wire::{exact_shader_hashes, find};
const _: () = assert!(
    super::wire::subobject::VS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS.0
        && super::wire::subobject::PS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS.0
        && super::wire::subobject::CS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0
        && super::wire::subobject::MS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS.0
);
use super::wire::{
    self, ALL, Barrier, Cmd, Content, Delta, EnhancedGroup, Frame, Loc, MISSING, NONE, Place,
    Slot, Va, ZERO, slot,
};

mod args_census;
mod bound;
mod clamp_up;
pub mod dispatch_census;
pub mod ei_census;
pub mod diverge;
mod late;
mod latefill;
pub mod look;
mod merge;
mod mul_count;
pub mod pixel;
pub mod resident;
mod root_flags;
mod shape;
mod times;
mod two_queues;
mod upcopies;

pub use super::{CLAMP, COMPARE};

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

/// Names the buffer of zeros `einull` gives executions for their arguments.
const ZEROS: u32 = u32::MAX - 77;

/// What an execution runs, by its place among the frame's: whether it is of mesh shaders, and each record's words.
type Direct = HashMap<usize, (bool, Vec<Vec<u32>>)>;

/// `VICTORY_REPLAY_DIRECT=<file>` (replay only): the indirect executions `--args-census` read the arguments of
/// (`VICTORY_REPLAY_ARGS_OUT`) as direct commands with the same arguments, nothing for a record that runs nothing: what the
/// card pays for reading arguments from memory at all. `VICTORY_REPLAY_DIRECT_NO=graphics|compute` leaves out those of one kind,
/// the arguments of the others as they were.
fn direct_cfg() -> Option<&'static Direct> {
    static CFG: std::sync::OnceLock<Option<Direct>> = std::sync::OnceLock::new();
    CFG.get_or_init(|| {
        let text = std::fs::read_to_string(std::env::var_os("VICTORY_REPLAY_DIRECT")?).ok()?;
        text.lines()
            .map(|l| {
                let mut it = l.split(' ');
                let place = it.next()?.parse().ok()?;
                let _ = it.next()?;
                let mesh = it.next()? == "mesh";
                Some((place, (mesh, it.map(|r| r.split(',').filter_map(|w| w.parse().ok()).collect()).collect())))
            })
            .collect()
    })
    .as_ref()
}

/// The commands a record of `words` stands for (none if it runs nothing).
fn direct(mesh: bool, words: &[u32]) -> Option<Cmd> {
    match *words {
        [x, y, z] if x != 0 && y != 0 && z != 0 => Some(if mesh { Cmd::DispatchMesh { groups: [x, y, z] } } else { Cmd::Dispatch { groups: [x, y, z] } }),
        [vertices, instances, first, first_instance] if vertices != 0 && instances != 0 => Some(Cmd::Draw { vertices, instances, first, first_instance }),
        [indices, instances, first, base, first_instance] if indices != 0 && instances != 0 => {
            Some(Cmd::DrawIndexed { indices, instances, first, base: base as i32, first_instance })
        }
        _ => None,
    }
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
/// and out of the indirect-argument state into enhanced buffer barriers with the same sync; `marks` leaves nothing out and
/// names each run of waits and of work ([`Player::wait_marks`]); `noalias` leaves out the layer's copies between two host
/// textures of one title memory, `aliascast` makes them straight ([`Player::alias_casts`]); `clampwait` leaves out
/// the wait for every shader write in front of an argument clamp.
/// `solo` puts a barrier after every compute dispatch, so that the stamps time each alone (its frame is the longer for it).
/// `omit=<file>` leaves out the commands the file names (the file's form is said where it is read).
fn xcut() -> Option<String> {
    std::env::var("VICTORY_REPLAY_X").ok()
}

/// Which neighbouring recorded lists of a submission are played as one host list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Join {
    /// All of the submission's.
    All,
    /// Neighbours that bind no pipeline (our preludes and copies, and the title's lists of barriers and copies alone).
    Ours,
    /// Each list that binds a pipeline with all that stand before it since the last such list.
    Into,
}

/// `VICTORY_REPLAY_JOIN=all|ours|into` ([`Join`]; unset: a list each), the state of a new list set where each recorded
/// one began. The second value: `VICTORY_REPLAY_JOIN_WAIT=1`, a full wait where a boundary was, to tell the boundary's
/// own price from the work that runs over it.
pub fn join_lists() -> Option<(Join, bool)> {
    let how = match std::env::var("VICTORY_REPLAY_JOIN").ok()?.as_str() {
        "all" => Join::All,
        "ours" => Join::Ours,
        "into" => Join::Into,
        _ => return None,
    };
    Some((how, std::env::var("VICTORY_REPLAY_JOIN_WAIT").is_ok_and(|v| v == "1")))
}

/// The lists of a submission cut into those that are played as one.
fn joined(lists: &[Vec<Cmd>], how: Option<Join>) -> Vec<&[Vec<Cmd>]> {
    let title = |l: &Vec<Cmd>| l.iter().any(|c| matches!(c, Cmd::Pipeline { .. }));
    let mut out = Vec::new();
    let mut from = 0;
    for i in 1..lists.len() {
        let cut = match how {
            None => true,
            Some(Join::All) => false,
            Some(Join::Ours) => title(&lists[i]) || title(&lists[i - 1]),
            Some(Join::Into) => title(&lists[i - 1]),
        };
        if cut {
            out.push(&lists[from..i]);
            from = i;
        }
    }
    if from < lists.len() {
        out.push(&lists[from..]);
    }
    out
}

/// `VICTORY_REPLAY_SAMPLERS=point`: a sampler recorded as anisotropic with an anisotropy of 1 is drawn as a point
/// sampler. A capture made before 22/12/2026 holds the title's point samplers of the heap in that form
/// (`crate::sampler`), so this shows such a frame as the layer draws it now. The mip filter the title asked for is not
/// in the capture; the linear one recorded is kept.
fn old_point_samplers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_REPLAY_SAMPLERS").is_ok_and(|v| v == "point"))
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
        let mut cmds = cmds;
        // `clampwait`: the wait for every shader write in front of an argument clamp is left out. A bound: the list does
        // not say whether the layer or the title asked for it.
        if has("clampwait") {
            let mut clamps = self.pipelines_named(CLAMP);
            clamps.insert(edit::BATCH);
            let mut pipe = NONE;
            for at in 0..cmds.len() {
                if let Cmd::Pipeline { pso } = &cmds[at] {
                    pipe = *pso;
                }
                if !(matches!(cmds[at], Cmd::Dispatch { .. }) && clamps.contains(&pipe)) {
                    continue;
                }
                for c in cmds[..at].iter_mut().rev() {
                    if c.works() {
                        break;
                    }
                    if let Cmd::Barriers { all } = c {
                        let before = all.len();
                        all.retain(|b| !matches!(b, Barrier::Uav { res, .. } if *res == NONE));
                        n += (before - all.len()) as u32;
                    }
                }
            }
            cmds.retain(|c| !matches!(c, Cmd::Barriers { all } if all.is_empty()));
        }
        // `twice=<hash>,..`: each work command of the pipelines with one of these in their names (the runtime's) runs twice, back to
        // back (claude/shape-long). Where the pass is no longer for it, the card had room beside the work.
        if let Some(list) = what.split('+').find_map(|w| w.strip_prefix("twice=")) {
            let of: Vec<&str> = list.split(',').filter(|s| !s.is_empty()).collect();
            let named: HashSet<u32> = self.frame.pipelines.iter().filter(|p| {
                let name = self.pipeline_name(p.id);
                of.iter().any(|x| name.contains(x))
            }).map(|p| p.id).collect();
            let mut pipe = NONE;
            let mut out = Vec::with_capacity(cmds.len());
            for c in cmds {
                if let Cmd::Pipeline { pso } = &c {
                    pipe = *pso;
                }
                if c.runs_shaders() && named.contains(&pipe) {
                    n += 1;
                    out.push(c.clone());
                }
                out.push(c);
            }
            cmds = out;
        }
        let mut heaps: Option<Vec<u32>> = None;
        let mut sig = [NONE; 2];
        let mut bound = NONE;
        let mut kept: HashMap<(u8, u32, u32, u8), Vec<u32>> = HashMap::new();
        let mut out = Vec::with_capacity(cmds.len());
        // `noalias`: the layer's copies between two host textures of one title memory, which go through a buffer of ours, and
        // that buffer's moves. A bound: the texture read keeps the frame's first contents (add `--merge-barriers`).
        let through: HashSet<u32> = if has("noalias") || has("aliascast") { self.alias_buffers() } else { HashSet::new() };
        // `aliascast`: the level that was copied into the buffer at a place goes straight into the texture filled from there.
        let mut levels: HashMap<(u32, u64), Loc> = HashMap::new();
        let placed = |l: &Loc| matches!(l, Loc::Placed { res, .. } if through.contains(res));
        for c in cmds {
            if !through.is_empty() {
                match &c {
                    Cmd::CopyTexture { dst, src, part, .. } if placed(dst) || placed(src) => {
                        n += 1;
                        if has("aliascast") {
                            match (dst, src) {
                                (Loc::Placed { res, offset, .. }, from) => {
                                    levels.insert((*res, *offset), from.clone());
                                }
                                (to, Loc::Placed { res, offset, .. }) => {
                                    if let Some(from) = levels.get(&(*res, *offset)) {
                                        out.push(Cmd::CopyTexture { dst: to.clone(), at: [0; 3], src: from.clone(), part: *part });
                                    }
                                }
                                _ => {}
                            }
                        }
                        continue;
                    }
                    Cmd::Barriers { all } if all.iter().any(|b| matches!(b, Barrier::Transition { res, .. } if through.contains(res))) => {
                        let all: Vec<Barrier> = all.iter().filter(|b| !matches!(b, Barrier::Transition { res, .. } if through.contains(res))).cloned().collect();
                        n += 1;
                        if !all.is_empty() {
                            out.push(Cmd::Barriers { all });
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            match c {
                // Every compute command waits for itself (`solo`): the stamps then time each dispatch alone, where the
                // card would run it beside its neighbours. A frame's sum is larger than what it takes.
                c @ (Cmd::Dispatch { .. } | Cmd::Indirect { .. })
                    if has("solo")
                        && match &c {
                            Cmd::Indirect { signature, .. } => self.frame.signatures.iter().find(|s| s.id == *signature).is_some_and(|s| s.args.iter().any(|a| a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32)),
                            _ => true,
                        } =>
                {
                    n += 1;
                    out.push(c);
                    out.push(Cmd::Barriers { all: vec![Barrier::Uav { flags: 0, res: NONE }] });
                }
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
                // Executions that read zeros (`einull`): every state they need is brought up and nothing runs.
                // `einullc` and `einullg`: only those of compute, only those of graphics.
                Cmd::Indirect { signature, most, .. }
                    if has("einull") || {
                        let compute = self.frame.signatures.iter().find(|s| s.id == signature).is_some_and(|s| s.args.iter().any(|a| a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32));
                        has(if compute { "einullc" } else { "einullg" })
                    } =>
                {
                    n += 1;
                    out.push(Cmd::Indirect { signature, most, args: ZEROS, at: 0, count: NONE, count_at: 0 });
                }
                // State set between commands, one kind each (`stconst`, `stview`, `sttable`, `stpso`, `stroot`, `stfixed`,
                // `sttarget`): with nothing drawn, what the kind costs. The first pipeline and root signature of a list stay.
                Cmd::Pipeline { pso } if has("stpso") => {
                    // (Only where the one before is of its kind and root signature: another cannot stand in for it.)
                    let key = |id: u32| {
                        self.frame.pipelines.iter().find(|p| p.id == id).map(|p| {
                            let root = p.parts.iter().find_map(|x| if let wire::Part::Root { root } = x { Some(*root) } else { None });
                            let first = p.parts.iter().find_map(|x| match x {
                                wire::Part::Code { kind, .. } if *kind != D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS.0 => Some(*kind),
                                _ => None,
                            });
                            (root, first)
                        })
                    };
                    if bound != NONE && key(bound) == key(pso) {
                        n += 1;
                        continue;
                    }
                    bound = pso;
                    out.push(Cmd::Pipeline { pso });
                }
                Cmd::Constants { .. } if has("stconst") => n += 1,
                Cmd::RootView { .. } if has("stview") => n += 1,
                Cmd::Table { .. } if has("sttable") => n += 1,
                Cmd::Viewports { .. } | Cmd::Scissors { .. } | Cmd::BlendFactor { .. } | Cmd::StencilRef { .. } | Cmd::DepthBounds { .. } | Cmd::Topology { .. }
                    if has("stfixed") =>
                {
                    n += 1;
                }
                Cmd::Targets { .. } if has("sttarget") => n += 1,
                // Nothing passes the scissor (`clip`): the geometry work of every draw without its pixels. The culling
                // that reads the depth goes wrong with it, so give the executions known arguments (`VICTORY_REPLAY_DIRECT`).
                Cmd::Scissors { all } if has("clip") => {
                    n += 1;
                    out.push(Cmd::Scissors { all: vec![[0; 4]; all.len()] });
                }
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
    /// The lists the title meant for its compute queue (`queues.txt`) run only their barriers: a ceiling of what that
    /// queue could hide.
    pub skip_compute_queue: bool,
    /// The title's compute lists run on a compute queue, with the title's own waits for memory values between the
    /// queues (`deps.txt`); the state changes a compute queue cannot do go to the drawing queue (`play/two_queues.rs`).
    pub two_queues: bool,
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
    /// Neighbouring lists of a submission played as one, and whether with a full wait where one began
    /// (`VICTORY_REPLAY_JOIN`, [`join_lists`]).
    pub join: Option<(Join, bool)>,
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
            skip_compute_queue: false,
            two_queues: false,
            merge_barriers: false,
            skip_clamps: false,
            batch_clamps: 0,
            skip_hash_passes: false,
            skip_small_compares: false,
            skip_title_work: false,
            compare_oracle: None,
            one_submit: false,
            join: join_lists(),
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
            || self.skip_compute_queue
            || self.two_queues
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
            || self.join.is_some()
            || self.wait_all
            || self.wait_lists
            || self.only.is_some()
            || !self.skip_shaders.is_empty()
    }

    /// The same without the experiments.
    fn plain(&self) -> Options {
        Options {
            no_barriers: false,
            skip_compute_queue: false,
            two_queues: false,
            merge_barriers: false,
            skip_clamps: false,
            batch_clamps: 0,
            skip_hash_passes: false,
            skip_small_compares: false,
            skip_title_work: false,
            compare_oracle: None,
            one_submit: false,
            join: None,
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
    /// Of the last loop, in a capture with `queues.txt`: the lists of the title's compute queue, their ms, and the ms
    /// of all lists.
    pub queue_ms: Option<(u32, f64, f64)>,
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
        if let Some((n, compute, all)) = self.queue_ms {
            let _ = writeln!(t, "  lists of the title's compute queue: {n} lists, {compute:.2} ms of {all:.2} ms of all lists");
        }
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

fn shader_hash(frame: &Frame, p: &wire::Pipeline, blob: u32) -> Option<String> {
    p.title_hash(blob).map(str::to_owned).or_else(|| {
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

/// `VICTORY_REPLAY_SETS=<folder>[|<words of VICTORY_REPLAY_X>];..` (replay only): the frame with the shaders of each folder in turn, all
/// from one load, the order turned each loop. With `VICTORY_REPLAY_STAMPS=<file>` the stamps of set k go to `<file>.<k>.<loop>`.
fn replay_sets(player: &mut Player, options: &Options, sets: &str) -> Result<Vec<(String, Report)>> {
    let mut arms = Vec::new();
    // (An arm's lists hold its pipelines by name alone: kept to the end.)
    let mut kept = Vec::new();
    for set in sets.split(';').filter(|s| !s.is_empty()) {
        let (folder, words) = set.split_once('|').unwrap_or((set, ""));
        player.words = Some(words.to_owned());
        kept.push(std::mem::take(&mut player.pipelines));
        player.make_pipelines(Some(Path::new(folder)), &options.require_shaders)?;
        let image = Some(player.folder.join(format!("replay-set-{}.png", arms.len())));
        let own = Options { image, ..options.clone() };
        let sends = player.prepare(&own)?;
        arms.push((set.to_owned(), own, sends, Vec::new()));
    }
    let n = arms.len();
    for turn in 0..options.loops.max(1) as usize {
        for k in 0..n {
            let (_, own, sends, stamps) = &mut arms[if turn % 2 == 0 { k } else { n - 1 - k }];
            stamps.push(player.once(own, sends)?);
        }
    }
    let file = std::env::var("VICTORY_REPLAY_STAMPS").ok();
    let mut out = Vec::new();
    for (k, (name, own, sends, stamps)) in arms.into_iter().enumerate() {
        if let Some(file) = &file {
            for (turn, one) in stamps.iter().enumerate() {
                player.write_stamps(&sends.0, one, Path::new(&format!("{file}.{k}.{turn}")))?;
            }
        }
        out.push((format!("set {k} {name}"), player.finish(&own, sends, &stamps, false)?));
    }
    drop(kept);
    Ok(out)
}

/// `VICTORY_REPLAY_ARMS=<file>` (replay only): many sets of shaders from one load, each held against the others by all
/// it writes. A line of the file is `<name> <folder>[|<words of VICTORY_REPLAY_X>][ keep=<id>,..]`; the bytes of the resources
/// `keep` names go to `<file>.<name>.<id>.<sub>.raw`, to be measured where the digests differ. Each in turn: its pipelines and
/// lists, `--loops` runs, the stamps of each to `<file>.<name>.<loop>`, and to `<file>.<name>.out` a digest of every
/// level of every texture and of every buffer the frame's shaders write, as they stand after the last run.
fn replay_arms(player: &mut Player, options: &Options, file: &str) -> Result<Vec<(String, Report)>> {
    let mut out = Vec::new();
    let mut kept = Vec::new();
    let text = std::fs::read_to_string(file).with_context(|| file.to_owned())?;
    let mut arms = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (name, set) = line.trim().split_once(' ').with_context(|| format!("an arm without a folder: {line}"))?;
        let (set, keep) = set.split_once(" keep=").unwrap_or((set, ""));
        let (folder, words) = set.split_once('|').unwrap_or((set, ""));
        let keep: HashSet<u32> = keep.split(',').filter_map(|k| k.trim().parse().ok()).collect();
        arms.push((name, folder, words, keep));
    }
    // Every arm's pipelines before any list: the driver is then waited for once, not once an arm.
    for (_, folder, words, _) in &arms {
        player.words = Some((*words).to_owned());
        kept.push(std::mem::take(&mut player.pipelines));
        player.make_pipelines(Some(Path::new(folder)), &[])?;
    }
    for (name, folder, words, keep) in arms {
        player.words = Some(words.to_owned());
        kept.push(std::mem::take(&mut player.pipelines));
        let swapped = player.make_pipelines(Some(Path::new(folder)), &[])?;
        player.settle_driver(&|| true)?;
        let mut sends = player.prepare(options)?;
        let mut stamps = Vec::new();
        for _ in 0..options.loops.max(1) {
            stamps.push(player.once(options, &mut sends)?);
        }
        for (turn, one) in stamps.iter().enumerate() {
            player.write_stamps(&sends.0, one, Path::new(&format!("{file}.{name}.{turn}")))?;
        }
        std::fs::write(format!("{file}.{name}.out"), player.written(&keep, &format!("{file}.{name}"))?)?;
        let report = player.finish(options, sends, &stamps, false)?;
        out.push((format!("arm {name} swapped {} refused {}", swapped.swapped, swapped.refused), report));
    }
    drop(kept);
    Ok(out)
}

/// What a warming process did.
#[derive(Debug, Default)]
pub struct Warmed {
    /// Pipelines no store on disk had.
    pub compiled: usize,
    /// Seconds waited for the driver after the last was made, and the processor time it took meanwhile: a few
    /// seconds for pipelines it had finished before.
    pub waited: f64,
    pub processor: f64,
    /// The most memory the process had committed, bytes.
    pub peak: u64,
}

/// `victory replay --warm <folder> .. <capture>` (docs/replay.md "Warmed outside the card's line"): the frame's
/// pipelines as recorded and as each folder of shaders changes them, made with nothing of the frame on the card; the
/// driver's better code of them waited for, then kept. A process of the same path starts with that code, so that a
/// resident replay does not compile it while it holds the card.
pub fn warm(folder: &Path, options: &Options, sets: &[PathBuf]) -> Result<Warmed> {
    let mut player = Player::read(folder, options)?;
    let mut compiled = player.make_pipelines(None, &[])?.compiled;
    for set in sets {
        compiled += player.make_pipelines(Some(set), &[])?.compiled;
    }
    let began = Instant::now();
    // (Also with nothing compiled: a path the driver has not seen does work of its own for what it loads.)
    // Quiet counts only if a processor was idle meanwhile: below normal priority on a full machine the driver's threads
    // get no time at all, which reads as finished.
    let mut processor = 0.0;
    loop {
        let (at, idle) = (Instant::now(), system_idle());
        let mut spent = 0.0;
        let quiet = crate::host::wait_driver_quiet(std::time::Duration::from_secs(10), |seconds| spent = seconds);
        processor += spent;
        if quiet && system_idle() - idle >= at.elapsed().as_secs_f64() {
            break;
        }
        // (Nothing is kept on this way out: a library takes the code a pipeline has when it is stored, and this one is
        // the first. The driver's own cache has what was compiled.)
        anyhow::ensure!(
            began.elapsed().as_secs() < 900,
            "the driver's better code of the new pipelines was not finished in 15 minutes: no processor of this PC stood idle long enough"
        );
    }
    let waited = began.elapsed().as_secs_f64();
    if let Some(kept) = &mut player.kept_pipelines {
        kept.flush();
    }
    Ok(Warmed { compiled, waited, processor, peak: peak_commit() })
}

/// Seconds all processors together have stood idle.
fn system_idle() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let mut idle = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: one place to write; the others are not asked for.
    if unsafe { GetSystemTimes(&mut idle, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return f64::MAX;
    }
    (u64::from(idle.dwHighDateTime) << 32 | u64::from(idle.dwLowDateTime)) as f64 / 1e7
}

fn peak_commit() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } == 0 {
        return 0;
    }
    c.PeakPagefileUsage as u64
}

/// Loads a capture and runs it: the whole of `victory replay`. The reports,
/// with what each is of.
pub fn replay(folder: &Path, options: &Options) -> Result<Vec<(String, Report)>> {
    if let Ok(spec) = std::env::var("VICTORY_REPLAY_LATE") {
        return late::run(folder, options, &spec);
    }
    let mut player = Player::load(folder, options)?;
    let mut out = Vec::new();
    if let Ok(sets) = std::env::var("VICTORY_REPLAY_SETS") {
        return replay_sets(&mut player, options, &sets);
    }
    if let Ok(file) = std::env::var("VICTORY_REPLAY_ARMS") {
        return replay_arms(&mut player, options, &file);
    }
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
    /// Zeros on the card ([`ZEROS`]).
    zeros: Option<ID3D12Resource>,
    roots: HashMap<u32, ID3D12RootSignature>,
    pipelines: HashMap<u32, ID3D12PipelineState>,
    /// Compiled pipelines of earlier processes, and where this one keeps its own.
    kept_pipelines: Option<PsoCache>,
    /// Every pipeline made, by its description and code ([`super::pso::key`]): another set of shaders makes only what differs
    /// from those made before, and the lists recorded with one of those keep it alive. One that could not be made is not
    /// held: it is asked for again, since a driver or memory failure of the moment would otherwise stand for as long as a
    /// resident replay lives.
    made: HashMap<[u8; 32], ID3D12PipelineState>,
    /// `VICTORY_REPLAY_LATE` (`play/late.rs`): root signatures under another name, so that what is made with a set's
    /// shaders is new to the driver.
    nonce: Option<(u32, HashMap<u32, ID3D12RootSignature>)>,
    /// Of the last `make_pipelines`: the key of each pipeline of the frame.
    keys: BTreeMap<u32, [u8; 32]>,
    /// Pipelines were compiled or loaded since the driver was last waited for ([`Player::settle_driver`]).
    unsettled: bool,
    /// `VICTORY_REPLAY_X` (`xcut`) for what is made next: each of several sets of shaders has its own words.
    words: Option<String>,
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
    /// `VICTORY_REPLAY_MULCOUNT` ([`mul_count`]).
    counts: Option<mul_count::Counts>,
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
    /// The capture's ray tracing (`rays.bin`), `None` for one without.
    rays: Option<wire::Rays>,
    /// Its structure buffers: where they were recorded and where they are now.
    moved: rays::Moved,
    /// Puts the structures of the frame's start back.
    structures: Option<rays::Restore>,
    /// The words of [`times`]: each work command issued more than once, and the card's statistics.
    times: Option<times::Times>,
    stats: Option<times::Stats>,
    /// `VICTORY_REPLAY_R2_DMA=<width>:<r2 bytes>:<bytes a frame>` (an experiment): the start of that
    /// buffer is also held in cached PC memory; before each submission a copy list on a copy
    /// queue moves that submission's share of the frame's bytes from there to the card's copy,
    /// and the drawing queue waits for it, as the live layer would.
    dma: Option<Dma>,
    /// For `Options::two_queues`: a worker on a compute queue, and that queue's timestamp frequency.
    compute: Option<Worker>,
    compute_frequency: f64,
    /// Resources in the states of the start (not those of the end).
    fresh: bool,
    /// States as the last run left them (`diverge`).
    at: States,
    notes: Vec<String>,
}

/// What making a set's pipelines did.
#[derive(Clone, Copy, Debug, Default)]
struct Swapped {
    /// Pipelines with shaders of the folder given.
    swapped: usize,
    /// Those that could not be made with them, and are as recorded.
    refused: usize,
    /// Pipelines the driver was asked for: the others were made before.
    compiled: usize,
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
    if let Some(note) = notes.iter().find(|n| n.starts_with(rays::LOST)) {
        bail!("cannot execute this incomplete capture: {note}; --listing or --flow can still inspect it");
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
    if options.two_queues && (options.one_submit || options.wait_lists || options.pace > 0.0) {
        bail!("--two-queues sends the frame by its own plan: not with --one-submit, --wait-lists or --pace");
    }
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
        let mut player = Player::read(folder, options)?;
        player.fill(options)?;
        Ok(player)
    }

    /// The capture read and the device made: nothing of the frame on the card yet.
    fn read(folder: &Path, options: &Options) -> Result<Player> {
        let folder = find(folder)?;
        let frame = Frame::read(&folder.join("frame.bin"))?;
        let commands: Vec<Vec<Cmd>> = frame
            .lists
            .iter()
            .map(|l| Cmd::all(&l.commands.0))
            .collect::<std::result::Result<_, _>>()?;
        required_commands(&frame.notes, &commands)?;
        let rays = wire::Rays::read(&folder)?;
        if rays.is_none() && commands.iter().flatten().any(|c| matches!(c, Cmd::BuildRays { .. } | Cmd::CopyRays { .. })) {
            bail!("the capture builds ray tracing structures and has no rays.bin: record the frame again");
        }
        required_options(frame.submits.len(), options)?;
        let (device, info) = make_device(&frame, options.debug, options.breadcrumbs)?;
        // (`VICTORY_CARD_PASSES` in a replay: the live stamps' own, to hold against `VICTORY_REPLAY_STAMPS`.)
        #[cfg(feature = "ab")]
        super::passes::from_env(&device);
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
        #[cfg(feature = "ab")]
        super::passes::queue(&queue, 'd');
        let mut player = Player {
            folder,
            worker: Worker::new(&device, &queue)?,
            device,
            info,
            frequency,
            objects: HashMap::new(),
            _heaps: HashMap::new(),
            zeros: None,
            roots: HashMap::new(),
            pipelines: HashMap::new(),
            // (The debug layer's card checks change what is compiled.)
            kept_pipelines: None,
            made: HashMap::new(),
            keys: BTreeMap::new(),
            unsettled: false,
            nonce: None,
            words: xcut(),
            signatures: HashMap::new(),
            queries: HashMap::new(),
            descriptors: HashMap::new(),
            version_of: Vec::new(),
            targets: HashMap::new(),
            _target_heaps: Vec::new(),
            _indices: None,
            counts: None,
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
            times: None,
            stats: None,
            dma: None,
            commands,
            rays,
            moved: rays::Moved::default(),
            structures: None,
            compute: None,
            compute_frequency: 0.0,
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
        if !options.debug {
            player.kept_pipelines = PsoCache::open(&player.device);
        }
        Ok(player)
    }

    /// The frame's objects made, its contents put there, and the copies to restore from.
    fn fill(&mut self, options: &Options) -> Result<()> {
        let began = Instant::now();
        let player = self;
        let mut steps: Vec<(&str, std::time::Duration)> = Vec::new();
        let mut step = |what: &'static str, at: &mut Instant| {
            steps.push((what, at.elapsed()));
            *at = Instant::now();
        };
        let mut at = Instant::now();
        player.make_resources(options.buffers, &options.only_buffers)?;
        if options.debug {
            player.name_resources();
        }
        step("resources", &mut at);
        player.make_pipelines(options.shaders.as_deref(), &options.require_shaders)?;
        step("pipelines", &mut at);
        player.make_counts()?;
        player.make_descriptors(options.index_identity)?;
        step("descriptors", &mut at);
        player.load_contents()?;
        step("contents", &mut at);
        player.load_structures()?;
        step("ray tracing structures", &mut at);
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
        Ok(())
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

    /// The capture's number and name on each resource, so that a message of the debug layer says which one it means.
    fn name_resources(&self) {
        for r in &self.frame.resources {
            if let Some(object) = self.resource(r.id) {
                let text: Vec<u16> = format!("#{} {}", r.id, r.name).encode_utf16().chain([0]).collect();
                // SAFETY: a live resource; the name ends in a zero and is copied by the call. A refused name is no name.
                let _ = unsafe { object.SetName(windows::core::PCWSTR(text.as_ptr())) };
            }
        }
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

    /// The capture's buffers of structures: id, address as recorded and size.
    fn structure_buffers(&self) -> HashMap<u32, (u64, u64)> {
        self.rays.iter().flat_map(|r| &r.buffers).map(|b| (b.res, (b.va, b.size))).collect()
    }

    /// The structures of the frame's start put into their buffers. A capture the replay cannot put all of back is
    /// refused: its times would be another frame's.
    fn load_structures(&mut self) -> Result<()> {
        let Some(all) = &self.rays else {
            return Ok(());
        };
        let unmade = all.buffers.iter().filter(|b| !self.objects.contains_key(&b.res)).count();
        if unmade > 0 {
            bail!("cannot replay the capture's ray tracing: {unmade} of its {} structure buffers could not be made", all.buffers.len());
        }
        if all.structures.is_empty() {
            return Ok(());
        }
        let placed: Vec<(wire::RayStructure, u64)> = all
            .structures
            .iter()
            .map(|s| {
                let buffer = self.objects.get(&s.res).context("a structure lies in no buffer of the capture")?;
                Ok((s.clone(), buffer.va + s.offset))
            })
            .collect::<Result<_>>()?;
        let (restore, holes) = rays::Restore::load(&self.device, &mut self.worker, &self.folder, &placed, &self.moved)?;
        for note in self.holes(&placed, &holes)? {
            self.note(note);
        }
        restore.run(&mut self.worker).context("the card was lost deserializing the structures")?;
        self.notes.push(format!(
            "ray tracing: {} structures of the frame's start put back ({} MB serialized)",
            placed.len(),
            restore.bytes >> 20
        ));
        self.structures = Some(restore);
        Ok(())
    }

    /// What to say of the standing top levels that name bottom levels the capture has not (`holes`: place in `placed`
    /// and how many names). One the frame can trace as it stood (a view names it, and the frame does not build it
    /// again) refuses the capture. One no view names cannot be traced: a program reaches a structure through a view.
    fn holes(&self, placed: &[(wire::RayStructure, u64)], holes: &[(usize, u64)]) -> Result<Vec<String>> {
        let at = |va: &Va| match va {
            Va::At { res, offset } => Some((*res, *offset)),
            _ => None,
        };
        let commands = || self.commands.iter().flatten();
        let built: HashSet<(u32, u64)> = commands()
            .filter_map(|c| match c {
                Cmd::BuildRays { build } => at(&build.dest),
                Cmd::CopyRays { dest, .. } => at(dest),
                _ => None,
            })
            .collect();
        let viewed: HashSet<(u32, u64)> = self
            .frame
            .descriptor_heaps
            .iter()
            .flat_map(|h| h.runs.iter().map(|run| &run.2))
            .chain(self.frame.submits.iter().flat_map(|s| s.views.iter().map(|v| &v.2)))
            .filter_map(|slot| Some((slot.res, slot.structure()?)))
            .chain(commands().filter_map(|c| match c {
                Cmd::RootView { va, .. } => at(va),
                _ => None,
            }))
            .collect();
        // (top levels, names) of those the frame builds again and of those no view names.
        let (mut again, mut unseen) = ((0, 0), (0, 0));
        for &(i, names) in holes {
            let top = (placed[i].0.res, placed[i].0.offset);
            let of = if built.contains(&top) {
                &mut again
            } else if viewed.contains(&top) {
                bail!(
                    "cannot replay the capture's ray tracing: a top level the frame can trace and does not build again \
                     names {names} bottom levels that are not in the capture"
                );
            } else {
                &mut unseen
            };
            *of = (of.0 + 1, of.1 + names);
        }
        let mut notes = Vec::new();
        if again.0 > 0 {
            notes.push(format!(
                "ray tracing: {} standing top levels name {} bottom levels that are not in the capture; the frame builds \
                 them again, and what traces one before that build does not meet those instances",
                again.0, again.1
            ));
        }
        if unseen.0 > 0 {
            notes.push(format!(
                "ray tracing: {} standing top levels that no view names have {} names of bottom levels that are gone \
                 (old ones: nothing traces them)",
                unseen.0, unseen.1
            ));
        }
        Ok(notes)
    }

    fn va(&self, va: &Va) -> u64 {
        match va {
            Va::At { res, offset } if shape::Ring::is(*res) => self.extra.get(res).map_or(0, |r| {
                // SAFETY: a buffer of ours.
                unsafe { r.GetGPUVirtualAddress() + offset }
            }),
            Va::At { res, offset } => self.objects.get(res).map_or(0, |o| o.va + offset),
            _ => 0,
        }
    }

    /// `VICTORY_REPLAY_X=aliascast`: the textures the layer's alias copies fill (`crate::texture::alias`), which are made here
    /// as `crate::resource::cast_texture` makes them now, for captures taken before it.
    fn alias_casts(&self) -> HashSet<u32> {
        if !self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == "aliascast")) {
            return HashSet::new();
        }
        let through = self.alias_buffers();
        self.commands
            .iter()
            .flatten()
            .filter_map(|c| match c {
                Cmd::CopyTexture { dst: Loc::Sub { res: to, .. }, src: Loc::Placed { res, .. }, .. } if through.contains(res) => Some(*to),
                _ => None,
            })
            .collect()
    }

    fn alias_buffers(&self) -> HashSet<u32> {
        self.frame.resources.iter().filter(|r| r.name.starts_with("alias copy") && r.name.ends_with("f42 to f67")).map(|r| r.id).collect()
    }

    /// # Safety
    /// `desc` describes a texture.
    unsafe fn castable(&self, d: &D3D12_RESOURCE_DESC, made: &mut Option<ID3D12Resource>) -> windows::core::Result<()> {
        let device: ID3D12Device10 = self.device.cast()?;
        let d1 = D3D12_RESOURCE_DESC1 {
            Dimension: d.Dimension,
            Alignment: d.Alignment,
            Width: d.Width,
            Height: d.Height,
            DepthOrArraySize: d.DepthOrArraySize,
            MipLevels: d.MipLevels,
            Format: d.Format,
            SampleDesc: d.SampleDesc,
            Layout: d.Layout,
            Flags: d.Flags,
            SamplerFeedbackMipRegion: Default::default(),
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        // SAFETY: plain creation.
        unsafe {
            device.CreateCommittedResource3(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &d1,
                D3D12_BARRIER_LAYOUT_COMMON,
                None,
                None::<&ID3D12ProtectedResourceSession>,
                Some(&[DXGI_FORMAT(42), DXGI_FORMAT(67)]), // (R32_UINT, R9G9B9E5_SHAREDEXP)
                made,
            )
        }
    }

    /// The zeros [`ZEROS`] names, if the words ask for them and they are not there.
    fn make_zeros(&mut self) -> Result<()> {
        if self.zeros.is_some() || !self.words.as_deref().is_some_and(|x| x.contains("einull")) {
            return Ok(());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 1 << 20,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        // SAFETY: plain creation; new memory reads zeros.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut self.zeros)? };
        Ok(())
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
        self.make_zeros()?;
        // (`aliascast`: those textures are R32_UINT from here on, for their contents and the copies they are restored from too.)
        let cast = self.alias_casts();
        for r in &mut self.frame.resources {
            if cast.contains(&r.id) {
                r.desc.format = 42;
            }
        }
        let mut failed = 0;
        let mut moves: BTreeMap<String, (u32, u64)> = BTreeMap::new();
        // Buffers of structures are made in their state, which they never leave, and on the card whatever `--buffers` says.
        let structures = self.structure_buffers();
        for (index, r) in self.frame.resources.iter().enumerate() {
            let is_buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
            let holds = structures.contains_key(&r.id);
            let moved = is_buffer && !holds && chosen(r, only);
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
                    _ if cast.contains(&r.id) => self.castable(&desc, &mut made),
                    Place::Placed { heap, offset } => match self._heaps.get(heap) {
                        Some(h) => self.device.CreatePlacedResource(
                            h,
                            *offset,
                            &desc,
                            if holds { D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE } else { D3D12_RESOURCE_STATE_COMMON },
                            clear,
                            &mut made,
                        ),
                        None => Err(windows::core::Error::empty()),
                    },
                    Place::Committed { .. } if self.r2_pc(r.desc.width, is_buffer).is_some() => {
                        self.r2_reserved(&desc, self.r2_pc(r.desc.width, is_buffer).unwrap_or(0), &mut made, &mut keep_heaps)
                    }
                    Place::Committed { props: p, flags } => {
                        let p = if holds { gpu::to_props(p) } else { props(p, moved) };
                        let state = if holds {
                            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
                        } else if p.Type == D3D12_HEAP_TYPE_READBACK {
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
                    let va = if is_buffer {
                        // SAFETY: `res` is a live buffer resource.
                        unsafe { res.GetGPUVirtualAddress() }
                    } else {
                        0
                    };
                    if let Some(&(old, size)) = structures.get(&r.id) {
                        self.moved.add(old, size, va);
                    }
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

    fn make_pipelines(&mut self, shaders: Option<&Path>, required: &[String]) -> Result<Swapped> {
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
            // (claude/shape-long) the root signatures of the mesh programs run as compute carry one more root UAV.
            let augmented = shape::augmented_root(&self.frame, self.lab_targets().as_ref(), *id, bytes, false);
            let bytes: &[u8] = augmented.as_ref().map_or(bytes, |a| &a.0);
            // SAFETY: a blob the host took.
            let root = unsafe { self.device.CreateRootSignature(0, bytes) }
                .with_context(|| format!("root signature {id}"))?;
            if let Some(kept) = &mut self.kept_pipelines {
                kept.root(*id, bytes);
            }
            self.roots.insert(*id, root);
        }
        self.lab_compute_roots()?;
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
        if let Some(kept) = &mut self.kept_pipelines {
            kept.refresh();
        }
        let file = File::open(self.folder.join("shaders.bin"))?;
        let device: ID3D12Device2 = self.device.cast()?;
        // The files of the folder given, so that the thousands of shaders it does not have are not asked for.
        let given: HashSet<std::ffi::OsString> = match shaders {
            Some(dir) => std::fs::read_dir(dir)
                .with_context(|| format!("{}", dir.display()))?
                .filter_map(|e| e.ok().map(|e| e.file_name()))
                .collect(),
            None => HashSet::new(),
        };
        let next = AtomicUsize::new(0);
        type Made = std::result::Result<ID3D12PipelineState, String>;
        let made: std::sync::Mutex<Vec<(u32, Made, [u8; 32])>> = std::sync::Mutex::default();
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get() / 2)
            .max(1);
        let held = self.made.len();
        let cache = std::sync::Mutex::new(std::mem::take(&mut self.made));
        let (frame, roots) = (&self.frame, &self.roots);
        let nonce = self.nonce.as_ref();
        let (swapped, kept, compiled) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let on_disk = self.kept_pipelines.as_ref();
        let made_before = on_disk.map(|k| k.made.load(Ordering::Relaxed));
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
                        // The code this set gives in place of the recorded one, by its blob.
                        let mut other: HashMap<u32, Vec<u8>> = HashMap::new();
                        for part in &p.parts {
                            let (Some(dir), wire::Part::Code { blob, .. }) = (shaders, part) else { continue };
                            let Some(hash) = shader_hash(frame, p, *blob) else { continue };
                            let file = format!("{hash}.dxil");
                            let bytes = match overrides.get(&hash) {
                                Some((bytes, _)) => Some(bytes.clone()),
                                None if given.contains(std::ffi::OsStr::new(&file)) => std::fs::read(dir.join(&file)).ok(),
                                None => None,
                            };
                            other.extend(bytes.map(|b| (*blob, b)));
                        }
                        let one = |other: &HashMap<u32, Vec<u8>>| {
                            let nonce = nonce.filter(|_| !other.is_empty());
                            let root = |id: u32| nonce.and_then(|n| n.1.get(&id).cloned()).or_else(|| root(id));
                            let on_disk = on_disk.filter(|_| nonce.is_none());
                            let key = super::pso::key(&p.parts, |i| match other.get(&i) {
                                Some(bytes) => *blake3::hash(bytes).as_bytes(),
                                None => frame.codes.get(i as usize).map_or([0; 32], |c| c.hash),
                            });
                            let key = match nonce {
                                Some((n, _)) => *blake3::keyed_hash(&key, &n.to_le_bytes()).as_bytes(),
                                None => key,
                            };
                            let known = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
                            let m = known.map(Ok).unwrap_or_else(|| {
                                compiled.fetch_add(1, Ordering::Relaxed);
                                let m = super::pso::make(&device, &p.parts, root, |i| other.get(&i).cloned().or_else(|| recorded(i)), on_disk);
                                if let Ok(pipeline) = &m {
                                    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, pipeline.clone());
                                }
                                m
                            });
                            (m, key)
                        };
                        let (mut m, mut key) = one(&other);
                        let must = !required.is_empty() && p.parts.iter().any(|part| match part {
                            wire::Part::Code { blob, .. } => shader_hash(frame, p, *blob).is_some_and(|h| required.contains(&h)),
                            _ => false,
                        });
                        if !other.is_empty() && m.is_err() && !must {
                            // Not for the root signature or the other stage recorded.
                            kept.fetch_add(1, Ordering::Relaxed);
                            let stages: Vec<String> = p.parts.iter().filter_map(|part| match part {
                                wire::Part::Code { blob, .. } => shader_hash(frame, p, *blob),
                                _ => None,
                            }).collect();
                            tracing::warn!(pipeline = p.id, shaders = stages.join(" "), error = m.as_ref().err().map(ToString::to_string), id = "E-GPU-REPLAY-PLAY-SHADER-REFUSED", "a pipeline is not made with the given shaders: the recorded ones are kept");
                            (m, key) = one(&HashMap::new());
                        } else if !other.is_empty() {
                            swapped.fetch_add(1, Ordering::Relaxed);
                        }
                        made.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((p.id, m, key));
                    }
                });
            }
        });
        self.made = cache.into_inner().unwrap_or_else(|e| e.into_inner());
        // (One that could not be made is not held, and is asked for at every call: it does not count.)
        if self.made.len() > held {
            self.unsettled = true;
        }
        let mut refused = Vec::new();
        self.keys.clear();
        for (id, m, key) in made.into_inner().unwrap_or_else(|e| e.into_inner()) {
            self.keys.insert(id, key);
            match m {
                Ok(p) => drop(self.pipelines.insert(id, p)),
                Err(e) => refused.push((id, e)),
            }
        }
        if let Some(kept) = &self.kept_pipelines {
            let n = format!(
                "pipelines so far: {} loaded from those kept on disk, {} compiled and kept",
                kept.loaded.load(Ordering::Relaxed),
                kept.made.load(Ordering::Relaxed)
            );
            self.notes.push(n);
        }
        // (One taken from those kept on disk was not compiled.)
        let compiled = match (&self.kept_pipelines, made_before) {
            (Some(kept), Some(before)) => kept.made.load(Ordering::Relaxed) - before,
            _ => compiled.into_inner(),
        };
        self.lab_compute_pipelines(shaders)?;
        let counts = Swapped { swapped: swapped.into_inner(), refused: kept.into_inner(), compiled };
        if shaders.is_some() {
            let n = format!(
                "{} of {} pipelines made with shaders of the folder given, {} refused with them (as recorded)",
                counts.swapped,
                self.frame.pipelines.len(),
                counts.refused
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
        Ok(counts)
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
        if let Some(offset) = s.structure() {
            // SAFETY: the slot's description is of a structure view, which names no resource but an address.
            unsafe {
                let mut d = s.desc.as_ptr().cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>().read_unaligned();
                d.Anonymous.RaytracingAccelerationStructure.Location = self.objects.get(&s.res).map_or(0, |o| o.va + offset);
                self.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&d), at);
            }
            return;
        }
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
                    if old_point_samplers() && d.Filter == D3D12_FILTER_ANISOTROPIC && d.MaxAnisotropy <= 1 {
                        d.Filter = D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR;
                        static MADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        let n = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        if n.is_power_of_two() {
                            eprintln!("VICTORY_REPLAY_SAMPLERS=point: {n} samplers so far made point");
                        }
                    }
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
            // (the counters' view needs its slot in every view heap)
            let slots = match &self.counts {
                Some(c) if h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0 => h.count.max(c.slot + 1),
                _ => h.count,
            };
            let make = |flags| -> windows::core::Result<ID3D12DescriptorHeap> {
                let d = D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: slots,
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
                while filled < slots {
                    let n = filled.min(slots - filled).min(1 << 16);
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
                    && identity < slots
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
                if h.kind == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0
                    && let Some(c) = &self.counts
                {
                    self.count_view(at(c.slot));
                }
                let mut all = Vec::new();
                for changes in &versions {
                    let mine: Vec<&(u32, u32, Slot)> =
                        changes.iter().filter(|(id, _, _)| *id == h.id).collect();
                    for (_, i, s) in &mine {
                        if *i < slots {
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
                                slots,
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
                        slots,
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
        fix: &(dyn Fn(&T, &mut [u8]) + Sync),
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
                            let (part, len, from) = &parts[i];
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
                            fix(part, to);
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
        self.upload(&textures, &file, &|_, _| {}, |player, list, parts, staging| {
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
        // Card addresses of structures the CPU wrote there are the replay's.
        let words = rays::address_words(&self.commands);
        let moved = std::mem::take(&mut self.moved);
        let patch = |d: &Delta, bytes: &mut [u8]| {
            if let Some(words) = words.get(&d.res) {
                rays::patch(words, &moved, d.at, bytes);
            }
        };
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
        self.upload(&first, &file, &patch, |player, list, parts, staging| {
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
            let patch_later = |d: &(u64, Delta), bytes: &mut [u8]| patch(&d.1, bytes);
            self.upload(&later, &file, &patch_later, |_, list, parts, staging| {
                for ((to, _), len, at) in parts {
                    // SAFETY: an open list; live buffers.
                    unsafe { list.CopyBufferRegion(&buffer, *to, staging, *at, *len) };
                }
            })?;
        }
        self.moved = moved;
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
                Cmd::BuildRays { build } => {
                    va(&build.instances);
                    for g in &build.geometries {
                        [&g.transform, &g.index, &g.vertex].into_iter().for_each(&mut va);
                    }
                }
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
                        Cmd::BuildRays { build } => {
                            written.extend(build.post.iter().filter_map(|(_, va)| match va {
                                Va::At { res, .. } => Some(*res),
                                _ => None,
                            }));
                        }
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
        // (Structures are not copied: `structures` puts them back.)
        for id in self.structure_buffers().into_keys() {
            written.remove(&id);
        }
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
        if contents && let Some(structures) = &self.structures {
            structures.run(&mut self.worker)?;
        }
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
        let mut lab_ring = shape::Ring::default();
        let clamps_known = self.lab_clamps_known();
        let mut clamps_moved = 0u32;
        let census = census_cuts();
        let mut xtable: BTreeMap<String, u32> = BTreeMap::new();
        let mut xdone = 0u32;
        let mut table: BTreeMap<String, (u32, u64)> = BTreeMap::new();
        // Executions of a clamp's scratch buffer: sent to the kept results, and left reading it.
        let mut clamp_reads = (0u32, 0u32);
        let mut place = 0;
        // `VICTORY_REPLAY_X=omit=<file>`: the commands the file names are left out, a line "<list> <command>" each:
        // the list's place among the frame's lists in the order they run, the command's place in the list as recorded.
        // What a pass is worth and whether anybody misses it; the picture can be wrong.
        let omit: HashSet<(usize, usize)> = self
            .words
            .as_deref()
            .and_then(|x| x.split('+').find_map(|w| w.strip_prefix("omit=")))
            .and_then(|file| std::fs::read_to_string(file).ok())
            .map(|t| t.lines().filter_map(|l| l.split_once(' ')).filter_map(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).collect())
            .unwrap_or_default();
        let mut omitted = 0u32;
        // `VICTORY_REPLAY_X=latefill` (`play/latefill.rs`).
        let (mut latefill, latefilled) = if self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == "latefill")) {
            let order: Vec<usize> =
                self.frame.submits.iter().flat_map(|s| &s.lists).filter(|&&l| l != MISSING).map(|&l| l as usize).collect();
            let scratch = self.frame.resources.iter().filter(|r| r.name == "list card scratch").map(|r| r.id).collect();
            latefill::moved(&self.commands, &order, &scratch)
        } else {
            Default::default()
        };
        let mut out = Vec::new();
        let tags = if o.skip_compute_queue { self.queue_tags() } else { Vec::new() };
        let mut left_out = 0;
        for (si, s) in self.frame.submits.iter().enumerate() {
            let mut lists = Vec::new();
            for &l in s.lists.iter().filter(|&&l| l != MISSING) {
                let mut cmds = latefill.remove(&(l as usize)).unwrap_or_else(|| self.commands[l as usize].clone());
                let here = place;
                place += 1;
                if !omit.is_empty() {
                    let mut at = 0;
                    cmds.retain(|_| {
                        let out = omit.contains(&(here as usize, at));
                        at += 1;
                        omitted += u32::from(out);
                        !out
                    });
                }
                if tags.get(si).and_then(|t| t.get(lists.len())) == Some(&'c') {
                    left_out += 1;
                    lists.push(edit::barriers_only(cmds));
                    continue;
                }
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
                if let Some(x) = self.words.clone() {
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
                if let Some(known) = direct_cfg() {
                    let no = std::env::var("VICTORY_REPLAY_DIRECT_NO").ok();
                    let mut out = Vec::with_capacity(cmds.len());
                    for c in cmds {
                        if !matches!(c, Cmd::Indirect { .. }) {
                            out.push(c);
                            continue;
                        }
                        match known.get(&indirects) {
                            Some((mesh, records)) => {
                                idled.0 += 1;
                                out.extend(records.iter().filter_map(|r| direct(*mesh, r)).filter(|c| {
                                    no.as_deref() != Some(if matches!(c, Cmd::Dispatch { .. }) { "compute" } else { "graphics" })
                                }));
                            }
                            None => out.push(c),
                        }
                        indirects += 1;
                    }
                    cmds = out;
                }
                let word = |name: &str| self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == name));
                if word("clampup") || word("clampupall") || word("clampupdrop") || word("clampupalldrop") {
                    let (any, drop) = (word("clampupall") || word("clampupalldrop"), word("clampupdrop") || word("clampupalldrop"));
                    cmds = clamp_up::clamps_up(cmds, &clamps_known, any, drop, &mut clamps_moved);
                }
                if word("meshcs") {
                    cmds = self.lab_meshcs(cmds, &mut lab_ring, word("mcdraw"), word("mcmerge"), word("mcfall"), word("mccut"));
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
                if self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == "mccut")) {
                    lists.extend(shape::lab_cut(cmds));
                } else {
                    lists.push(cmds);
                }
            }
            out.push(lists);
        }
        if lab_ring.made + lab_ring.left_out > 0 {
            report.notes.push(format!(
                "meshcs: {} draws through a compute pass, {} left as they were, {} blocks, {} clamps moved in front",
                lab_ring.made, lab_ring.left_out, lab_ring.blocks, lab_ring.hoisted
            ));
            if !lab_ring.ended.is_empty() {
                report.notes.push(format!("meshcs: runs ended by {:?}", lab_ring.ended));
            }
        }
        if clamps_moved > 0 {
            report.notes.push(format!("clampup: {clamps_moved} batched clamps joined the one before them"));
        }
        if direct_cfg().is_some() {
            report.notes.push(format!("VICTORY_REPLAY_DIRECT: {} of {indirects} indirect executions made direct", idled.0));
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
        if latefilled != 0 {
            report.notes.push(format!("latefill: {latefilled} copies of constants moved behind the write of their source"));
        }
        if !omit.is_empty() {
            report.notes.push(format!("omit: {omitted} of {} commands named were left out", omit.len()));
        }
        if self.words.as_deref().is_some_and(|x| x != "census") {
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
        if o.skip_compute_queue {
            report.notes.push(format!("--skip-compute-queue: {left_out} lists of the title's compute queue run only their barriers"));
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
            + 2 * submits.len()
            // (The drawing queue's lists before and after a compute list, at most one each.)
            + if o.two_queues { 4 * submits.iter().map(Vec::len).sum::<usize>() } else { 0 };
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
        let tags = self.queue_tags();
        let mut handoffs = two_queues::Handoffs::default();
        let join = o.join;
        let (mut recorded, mut host) = (0usize, 0usize);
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
            let mut at = 0;
            for chunk in joined(lists, join.filter(|_| !o.two_queues).map(|j| j.0)) {
                // (The first list's place in the submission: both queues have a list each, so there it is the list's.)
                let k = at;
                at += chunk.len();
                let compute = o.two_queues && tags.get(i).and_then(|t| t.get(k)) == Some(&'c');
                let converted;
                let mut handoff = None;
                let chunk = if compute {
                    let (c, h) = edit::compute_legal(chunk[0].clone());
                    converted = [c];
                    handoff = Some(h);
                    &converted[..]
                } else {
                    chunk
                };
                let kind = if compute { D3D12_COMMAND_LIST_TYPE_COMPUTE } else { D3D12_COMMAND_LIST_TYPE_DIRECT };
                let open = self.open_of(kind, &heap, &mut next)?;
                let mut stamps = Vec::new();
                for (j, cmds) in chunk.iter().enumerate() {
                    if j > 0 {
                        // Where a recorded list ended and the next began: the same two stamps as two lists have, and
                        // the state of a new list. Only the boundary itself is gone.
                        // SAFETY: an open list; queries of the heap, counted above (two a recorded list).
                        unsafe {
                            open.1.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, next);
                            next += 1;
                            open.1.ClearState(None::<&ID3D12PipelineState>);
                            if join.is_some_and(|j| j.1) {
                                self.wait_for_all(&open.1);
                            }
                            open.1.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, next);
                            next += 1;
                        }
                    }
                    stamps.extend(self.translate(
                        &open.1,
                        cmds,
                        i,
                        o.detailed.then_some((&heap, &mut next)),
                        o.wait_all,
                    )?);
                }
                recorded += chunk.len();
                host += 1;
                built.push(self.close(open, &heap, &mut next, stamps).with_context(|| {
                    format!("list {k} of submission {i}{}", if compute { ", on the compute queue" } else { "" })
                })?);
                if let Some(h) = handoff {
                    self.make_handoff((i, k), &h, &heap, &mut next, &mut handoffs)?;
                }
            }
            steps.push((delta, built));
        }
        if join.is_some() {
            tracing::warn!(id = "E-GPU-REPLAY-PLAY-EVENT", "recorded lists joined: {recorded} of them in {host} host lists");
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
        let plan = if o.two_queues { Some(self.make_plan(&steps, &tags, handoffs)?) } else { None };
        Ok(Sends {
            plan,
            tags,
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
        self.plain_list_of(D3D12_COMMAND_LIST_TYPE_DIRECT)
    }

    fn plain_list_of(&self, kind: D3D12_COMMAND_LIST_TYPE) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
        // SAFETY: plain creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind)?;
            let list = self.device.CreateCommandList(0, kind, &allocator, None)?;
            Ok((allocator, list))
        }
    }

    fn open(
        &self,
        heap: &ID3D12QueryHeap,
        next: &mut u32,
    ) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u32)> {
        self.open_of(D3D12_COMMAND_LIST_TYPE_DIRECT, heap, next)
    }

    fn open_of(
        &self,
        kind: D3D12_COMMAND_LIST_TYPE,
        heap: &ID3D12QueryHeap,
        next: &mut u32,
    ) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u32)> {
        let (allocator, list) = self.plain_list_of(kind)?;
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
            if let Err(error) = list.Close() {
                // (`--debug-layer`: the message that says which command of the list was refused.)
                let why = self.info.as_ref().map(debug_messages).unwrap_or_default().join("; ");
                return Err(error).context(format!("a list of the frame could not be recorded again {why}"));
            }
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

    /// `VICTORY_REPLAY_X=marks`: where a named event begins and what it is called, for a GPU trace of the replay that tells
    /// what the card waits for from what it works at. `S` is a run of barriers with no work between, `W` the work up to the
    /// next one: shader commands, copies and clears, and the first pipeline of it.
    fn wait_marks(&self, cmds: &[Cmd], submit: usize) -> HashMap<usize, String> {
        static LISTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let mut out = HashMap::new();
        if !self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == "marks")) {
            return out;
        }
        let list = LISTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut bound = NONE;
        // (Where the run began, whether it is one of barriers, shader commands and other work, its first command.)
        let mut run: Option<(usize, bool, [u32; 2], String)> = None;
        let mut flush = |run: Option<(usize, bool, [u32; 2], String)>| {
            if let Some((at, waits, n, what)) = run {
                let kind = if waits { 'S' } else { 'W' };
                out.insert(at, format!("{kind} s{submit} l{list}:{at} n={} c={} {what}", n[0], n[1]));
            }
        };
        for (at, c) in cmds.iter().enumerate() {
            if let Cmd::Pipeline { pso } = c {
                bound = *pso;
            }
            let waits = c.is_barrier();
            if !waits && !c.works() {
                continue;
            }
            if run.as_ref().is_none_or(|r| r.1 != waits) {
                flush(run.take());
                let what = if waits {
                    String::new()
                } else {
                    let kind = format!("{c:?}");
                    let kind = kind.split([' ', '{']).next().unwrap_or_default().to_owned();
                    let name = if c.runs_shaders() { self.pipeline_name(bound) } else { String::new() };
                    format!("{kind} {}", name.split(" (DXIL").next().unwrap_or_default())
                };
                run = Some((at, waits, [0; 2], what));
            }
            if let Some(r) = run.as_mut() {
                match c {
                    Cmd::Barriers { all } => {
                        r.2[0] += 1;
                        r.2[1] += all.len() as u32;
                        if !r.3.contains("uav") && all.iter().any(|b| matches!(b, Barrier::Uav { .. })) {
                            r.3.push_str("uav ");
                        }
                        if !r.3.contains("move") && all.iter().any(|b| matches!(b, Barrier::Transition { .. })) {
                            r.3.push_str("move ");
                        }
                    }
                    Cmd::EnhancedBarriers { .. } => {
                        r.2[0] += 1;
                        if !r.3.contains("enh") {
                            r.3.push_str("enh ");
                        }
                    }
                    c if c.runs_shaders() => r.2[0] += 1,
                    _ => r.2[1] += 1,
                }
            }
        }
        flush(run.take());
        out
    }

    fn dispatch_signatures(&self) -> HashSet<u32> {
        self.frame
            .signatures
            .iter()
            .filter(|s| s.args.iter().any(|a| a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32))
            .map(|s| s.id)
            .collect()
    }

    fn compute_pipelines(&self) -> HashSet<u32> {
        self.frame
            .pipelines
            .iter()
            .filter(|p| p.parts.iter().any(|part| matches!(part, wire::Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0)))
            .map(|p| p.id)
            .collect()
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
        let dispatches = self.dispatch_signatures();
        // SAFETY: an open list, a direct one where the words ask for statistics.
        let query = self.stats.as_ref().and_then(|s| unsafe { s.begin(list) });
        let mut stamps = Vec::new();
        let mut bound = NONE;
        // What the compute side has bound.
        let mut compute: Vec<Cmd> = Vec::new();
        let marks = self.wait_marks(cmds, submit);
        let mut marked = false;
        for (at, c) in cmds.iter().enumerate() {
            if let Some(name) = marks.get(&at) {
                let text: Vec<u16> = name.encode_utf16().chain([0]).collect();
                // SAFETY: an open list; the text is copied as it is recorded.
                unsafe {
                    if marked {
                        list.EndEvent();
                    }
                    list.BeginEvent(0, Some(text.as_ptr().cast()), 2 * text.len() as u32);
                }
                marked = true;
            }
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
                if let Some(t) = self.times.filter(|t| t.takes(c, &dispatches)) {
                    for _ in 1..t.n {
                        // SAFETY: as above; the same command again, its state still set.
                        unsafe { self.command(list, c, version)? };
                    }
                }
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
                    Cmd::BuildRays { build } if build.top => "ray tracing top levels",
                    Cmd::BuildRays { build } if build.flags & rays::UPDATE != 0 => "ray tracing updates",
                    Cmd::BuildRays { .. } => "ray tracing builds",
                    Cmd::CopyRays { .. } => "ray tracing structure copies",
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
        if marked {
            // SAFETY: an open list with an event open.
            unsafe { list.EndEvent() };
        }
        if let (Some(s), Some(at)) = (&self.stats, query) {
            // SAFETY: the list the query was begun on.
            unsafe { s.end(list, at) };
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
                Cmd::BuildRays { build } => rays::issue_build(l, build, |va| self.va(va))?,
                Cmd::CopyRays { dest, source, mode } => {
                    l.cast::<ID3D12GraphicsCommandList4>()?.CopyRaytracingAccelerationStructure(
                        self.va(dest),
                        self.va(source),
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE(*mode),
                    );
                }
                Cmd::Addresses { .. } => {}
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
                Cmd::Indirect { signature, most, args: ZEROS, at, .. } => {
                    if let (Some(s), Some(zeros)) = (self.signatures.get(signature), &self.zeros) {
                        l.ExecuteIndirect(s, *most, zeros, *at, None, 0);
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
        if let Some(plan) = &s.plan {
            self.send_plan(plan)?;
            // SAFETY: closed list; both queues are idle.
            unsafe { self.worker.queue.ExecuteCommandLists(&[cast(&s.resolve.1)?]) };
            self.worker.idle().context("the card was lost resolving the timestamps")?;
            // SAFETY: the mapping of `count` resolved timestamps.
            return Ok(unsafe { std::slice::from_raw_parts(s.data as *const u64, s.count as usize) }.to_vec());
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
        let ran = self.worker.idle();
        if ran.is_err()
            && let Some(q) = &self.info
        {
            for m in debug_messages(q).iter().take(30) {
                tracing::warn!("debug layer: {m}");
            }
        }
        ran.context("the card was lost running the frame")?;
        // SAFETY: the mapping of `count` resolved timestamps.
        Ok(unsafe { std::slice::from_raw_parts(s.data as *const u64, s.count as usize) }.to_vec())
    }

    /// Runs the frame as the options say.
    pub fn run(&mut self, o: &Options) -> Result<Report> {
        let mut made = self.prepare(o)?;
        #[cfg(feature = "ab")]
        if super::passes::on() {
            for (&id, pipeline) in &self.pipelines {
                super::passes::named(pipeline.as_raw(), &self.pipeline_name(id));
            }
        }
        let _awake = if o.awake { crate::host::awake::start(&self.device, || true) } else { None };
        let mut stamps = Vec::new();
        for _ in 0..o.loops.max(1) {
            stamps.push(self.once(o, &mut made)?);
        }
        #[cfg(feature = "ab")]
        super::passes::settle();
        self.finish(o, made, &stamps, true)
    }

    /// Waits for the driver's better code of the pipelines compiled or loaded since the last wait, then keeps what was
    /// compiled. A list keeps the code its pipelines had when it was recorded, and the driver can put better code in a
    /// pipeline minutes after it was made, also in one only loaded from disk (a path it has not finished them for): the
    /// dearest mesh pass of the recorded frame took 1.9 ms recorded meanwhile and 1.47 after. So no list is recorded
    /// before this. `wanted`: whether to go on waiting.
    fn settle_driver(&mut self, wanted: &dyn Fn() -> bool) -> Result<()> {
        if !self.unsettled {
            return Ok(());
        }
        let began = Instant::now();
        loop {
            if crate::host::wait_driver_quiet(std::time::Duration::from_secs(10), |_| {}) {
                break;
            }
            anyhow::ensure!(wanted(), "who asked is gone");
            anyhow::ensure!(
                began.elapsed().as_secs() < 600,
                "the driver had not finished its code of the new pipelines in ten minutes: lists recorded now would keep its first"
            );
        }
        if began.elapsed().as_secs_f64() > 4.0 {
            self.note(format!("the driver's better code of new pipelines waited for: {:.0} s", began.elapsed().as_secs_f64()));
        }
        // (After the wait: what is kept is the driver's better code.)
        if let Some(kept) = &mut self.kept_pipelines {
            kept.flush();
        }
        self.unsettled = false;
        Ok(())
    }

    /// The lists for a run as the options say.
    fn prepare(&mut self, o: &Options) -> Result<(Sends, Report)> {
        required_options(self.frame.submits.len(), o)?;
        self.settle_driver(&|| true)?;
        let mut report = Report {
            notes: self.notes.clone(),
            ..Default::default()
        };
        // (`lab\pass\pass.py` looks for this line: without it, an older build, its figures answer nobody later.)
        report.notes.push("the driver's code of the pipelines was finished before the lists were recorded".to_owned());
        self.make_zeros()?;
        self.set_merging(o.merge)?;
        let clamps = if o.skip_clamps {
            self.clamp_results(&mut report)?
        } else {
            Vec::new()
        };
        if o.two_queues || o.skip_compute_queue {
            self.queue_files()?;
        }
        if o.two_queues {
            self.make_compute_queue()?;
            report.notes.push(format!(
                "--two-queues: timestamps of the compute queue {} Hz, of the drawing queue {} Hz{}",
                self.compute_frequency,
                self.frequency,
                if self.compute_frequency == self.frequency { "" } else { " (not the same: the frame time is not valid)" }
            ));
        }
        let mut submits = self.edited(o, &mut report, &clamps);
        // (Built without them first: the run `fixargs` keeps the arguments of is the frame as it is.)
        (self.times, self.stats) = (None, None);
        let words = self.words.clone();
        let asked = times::Times::of(words.as_deref());
        if times::has(words.as_deref(), "fixargs") || asked.is_some_and(|t| t.later) {
            report.notes.push(self.fix_args(o, &mut submits)?);
        }
        if let Some(t) = asked {
            if t.later {
                let (dispatches, compute) = (self.dispatch_signatures(), self.compute_pipelines());
                let state_args = self.frame.signatures.iter().filter(|s| s.args.len() > 1).map(|s| s.id).collect();
                let done = times::later(t, &mut submits, &dispatches, &compute, &state_args);
                report.notes.push(format!(
                    "later: {} issues put a run of work further on; {} changes between compute and graphics work, {} before",
                    done.moved, done.switches[1], done.switches[0]
                ));
            } else {
                self.times = Some(t);
            }
            report.notes.push(format!("each work command issued {} times: {t:?}", t.n));
        }
        if times::has(words.as_deref(), "stats") {
            self.stats = Some(times::Stats::new(&self.device)?);
        }
        let built = self.build(&submits, o)?;
        if let Some(plan) = &built.plan {
            report.notes.push(plan.note());
        }
        Ok((built, report))
    }

    /// One run of the frame, noted in the report; its timestamps.
    fn once(&mut self, o: &Options, (built, report): &mut (Sends, Report)) -> Result<Vec<u64>> {
        self.restore(o.restore)?;
        self.fresh = false;
        let stamps = self.send(built, o)?;
        self.dump_counts()?;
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
        match &built.plan {
            // Both queues: from the first start to the last end, of whichever list.
            Some(plan) => {
                let all = || lists.iter().copied().chain(plan.moves());
                let from = all().map(|b| stamps[b.first as usize]).min().unwrap_or(0);
                let to = all().map(|b| stamps[b.last as usize]).max().unwrap_or(0);
                report.frame_ms.push(to.saturating_sub(from) as f64 * 1e3 / self.frequency);
            }
            None => report.frame_ms.push(ms(first.first, last.last)),
        }
        // How long the lists the title meant for its compute queue ran, of all lists.
        if !built.tags.is_empty() {
            let (mut n, mut compute, mut all) = (0u32, 0.0, 0.0);
            for ((_, l), tags) in built.steps.iter().zip(&built.tags) {
                for (b, tag) in l.iter().zip(tags) {
                    let t = ms(b.first, b.last);
                    all += t;
                    if *tag == 'c' {
                        n += 1;
                        compute += t;
                    }
                }
            }
            report.queue_ms = Some((n, compute, all));
        }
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
        let said = self.statistics()?;
        if !said.is_empty() {
            report.notes.push(said);
        }
        self.picture(o, &mut report)?;
        if own_notes && let Some(q) = &self.info {
            report.notes.extend(debug_messages(q));
        }
        Ok(report)
    }

    /// The time by command: the median of the loops, without the first (which
    /// is slower) where there are others.
    /// See `VICTORY_REPLAY_STAMPS` in [`Self::detail`].
    fn write_stamps(&self, built: &Sends, stamps: &[u64], file: &Path) -> Result<()> {
        let zero = built.steps.iter().flat_map(|(_, l)| l).map(|l| stamps[l.first as usize]).min().unwrap_or(0);
        let ms = |at: usize| stamps[at].saturating_sub(zero) as f64 * 1e3 / self.frequency;
        let mut out = String::new();
        // (A name is searched for among all pipelines and formatted: once each, not once a command.)
        let mut names: HashMap<u32, String> = HashMap::new();
        for (n, l) in built.steps.iter().flat_map(|(_, l)| l).enumerate() {
            out += &format!("{n} {:.5} start\n", ms(l.first as usize));
            for &(at, kind, pso) in &l.stamps {
                let name = if pso == NONE || pso & COPY_TO != 0 { "" } else { names.entry(pso).or_insert_with(|| self.pipeline_name(pso)) };
                out += &format!("{n} {:.5} {kind} {name}\n", ms(at));
            }
        }
        Ok(std::fs::write(file, out)?)
    }

    fn detail(&self, built: &Sends, stamps: &[Vec<u64>], o: &Options, report: &mut Report) {
        let mut kinds: BTreeMap<&str, (Vec<f64>, u32)> = BTreeMap::new();
        let mut shaders: HashMap<u32, (Vec<f64>, u32)> = HashMap::new();
        let loops = if stamps.len() > 2 { &stamps[1..] } else { stamps };
        // `VICTORY_REPLAY_STAMPS=<file>`: the last loop's commands and barriers in order: list, when each was over (ms from the
        // first list's start), its kind and pipeline. For the time of a pass, from its first command to its last.
        if let (Some(file), Some(stamps)) = (std::env::var_os("VICTORY_REPLAY_STAMPS"), loops.last())
            && std::env::var_os("VICTORY_REPLAY_SETS").is_none()
            && let Err(error) = self.write_stamps(built, stamps, Path::new(&file))
        {
            report.notes.push(format!("VICTORY_REPLAY_STAMPS not written: {error}"));
        }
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

    /// A line `<id> <subresource> <digest> <name>` for each level of a texture, and each buffer, that the frame's
    /// shaders write, of what it holds now ([`replay_arms`]), and the bytes of those in `keep` in files of their own.
    /// Multisampled textures are not read.
    fn written(&mut self, keep: &HashSet<u32>, stem: &str) -> Result<String> {
        let written: Vec<(u32, u32)> = self
            .frame
            .resources
            .iter()
            .filter(|r| self.card_writes.contains(&r.id) && self.objects.contains_key(&r.id) && r.desc.samples[0] <= 1)
            .map(|r| {
                let buffer = r.desc.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0;
                (r.id, if buffer { 1 } else { gpu::subresources(&r.desc) })
            })
            .collect();
        let mut out = String::new();
        for (id, subs) in written {
            for sub in 0..subs {
                let Some(all) = self.contents_of(id, sub)? else { continue };
                let _ = writeln!(out, "{id} {sub} {} {}", &blake3::hash(&all).to_hex()[..16], self.called(id));
                if keep.contains(&id) {
                    std::fs::write(format!("{stem}.{id}.{sub}.raw"), &all)?;
                }
            }
        }
        Ok(out)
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
    /// For a two-queue run: what goes to which queue.
    plan: Option<two_queues::Plan>,
    /// Per submission, the queue the title meant for each of its lists (empty: the capture does not say).
    tags: Vec<Vec<char>>,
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
    let mut seen: BTreeMap<(i32, String), (u32, String)> = BTreeMap::new();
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
                let text = String::from_utf8_lossy(text).trim_end_matches('\0').to_owned();
                // (One line each resource for a resource used by two queues at once: each is a hazard of its own.)
                let what = if m.ID == D3D12_MESSAGE_ID_OBJECT_ACCESSED_WHILE_STILL_IN_USE {
                    text.split('\'').nth(1).unwrap_or_default().to_owned()
                } else {
                    String::new()
                };
                seen.entry((m.ID.0, what)).or_insert_with(|| (0, text)).0 += 1;
            }
        }
        q.ClearStoredMessages();
    }
    seen.into_iter()
        .map(|((id, _), (n, text))| format!("debug layer: {n} errors {id}, first: {text}"))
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
