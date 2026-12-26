//! `VICTORY_REPLAY_X=clampup` (claude/ours-live; replay only): what `VICTORY_INDIRECT_BATCH_KEEP` does in the layer,
//! said of a recorded frame. A batched clamp whose list had, since the clamp before it, only draws that write no buffer,
//! barriers and state, and whose last draw read the title's own arguments, is not recorded apart: its dispatch stands
//! behind the clamp before it, and its two changes of state go. `clampupall` does so whatever the last draw read (the
//! ceiling). The wait for shader writes recorded with its first change of state stays: the title's own wait may have
//! been joined into it, and a frame does not say whose it is, so these two are the low bound. `clampupdrop` and
//! `clampupalldrop` take it too where it stands alone with that change: the high bound. The programs that write no buffer are those named in the files `VICTORY_REPLAY_MESHCS_PURE` and
//! `VICTORY_REPLAY_MESHCS_TEX`, as for `mcpure` with `mctex`. A frame recorded with the layer's change has no such clamp
//! left. Single and window clamps go by the same name as the batched ones and are left where they are: only a dispatch
//! whose own root views hold the batch's layout ([`batched`]) is moved.

use std::collections::HashSet;

use super::super::wire::{Barrier, Cmd, slot};

/// The pipelines and signatures the words are about.
pub(super) struct Known {
    pub(super) clamps: HashSet<u32>,
    pub(super) silent: HashSet<u32>,
    pub(super) dispatches: HashSet<u32>,
}

/// The places for clamped records a list's scratch uses in turn (`VICTORY_INDIRECT_BATCH_REUSE_SCRATCH`).
const PLACES: u32 = 8;

/// Whether `views`, the root views set for a clamp, are the batch's: its records' buffer is parameter 5, which the
/// layout of one execution's clamp and of a window's does not have.
fn batched(views: &[Cmd]) -> bool {
    views.iter().any(|v| matches!(v, Cmd::RootView { kind, param: 5, .. } if *kind == slot::UAV))
}

/// `cmds` with the clamps moved as above; how many went.
pub(super) fn clamps_up(cmds: Vec<Cmd>, known: &Known, any: bool, drop_wait: bool, moved: &mut u32) -> Vec<Cmd> {
    // The argument buffers our clamps write.
    let mut ours = HashSet::new();
    let (mut pipe, mut uav) = (0, 0);
    for c in &cmds {
        match c {
            Cmd::Pipeline { pso } => pipe = *pso,
            Cmd::RootView { graphics: false, kind, va: super::super::wire::Va::At { res, .. }, param: 5 } if *kind == slot::UAV => uav = *res,
            Cmd::Dispatch { .. } if known.clamps.contains(&pipe) => {
                ours.insert(uav);
            }
            _ => {}
        }
    }
    let dst_change = |b: &Barrier| matches!(b, Barrier::Transition { res, .. } if ours.contains(res));
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    // Behind the last clamp's dispatch in `out`; whether nothing since keeps the next one from joining it.
    let mut behind: Option<usize> = None;
    // How many stand behind it. The list's scratch has [`PLACES`] places for records, used in turn: a clamp moved
    // in front of draws that read a place that many batches back would write over what they read (seen: the distant
    // shadow atlas differed). The layer writes no further place: its jobs go into the open batch's own.
    let mut chain = 0;
    // Whether the last draw read the title's own arguments.
    let mut straight = false;
    // The clamp's own root views since its pipeline was set, and whether the current clamp was moved (its last change
    // of state still to be taken out).
    let mut views: Vec<Cmd> = Vec::new();
    let (mut graphics, mut compute) = (0, 0);
    let mut taken = false;
    for c in cmds {
        match &c {
            Cmd::Pipeline { pso } => {
                if known.clamps.contains(pso) {
                    compute = *pso;
                    views.clear();
                } else {
                    (graphics, compute) = (*pso, *pso);
                }
            }
            Cmd::RootView { graphics: false, .. } if known.clamps.contains(&compute) => views.push(c.clone()),
            Cmd::Dispatch { .. } if known.clamps.contains(&compute) && batched(&views) => {
                if let Some(at) = behind
                    && chain + 2 < PLACES
                    && (straight || any)
                {
                    // Its dispatch behind the clamp before it; here its views, its root signature and pipeline go.
                    let mut tail = views.clone();
                    tail.push(c.clone());
                    while matches!(out.last(), Some(Cmd::RootView { graphics: false, .. } | Cmd::RootSignature { graphics: false, .. }))
                        || matches!(out.last(), Some(Cmd::Pipeline { pso }) if known.clamps.contains(pso))
                    {
                        out.pop();
                    }
                    // Its first change of state; with `drop_wait`, also a wait that stands with nothing else than it.
                    if let Some(Cmd::Barriers { all }) = out.last_mut()
                        && all.iter().any(&dst_change)
                    {
                        let only = all.iter().all(|b| dst_change(b) || matches!(b, Barrier::Uav { res: 0, .. }));
                        all.retain(|b| !dst_change(b));
                        if all.is_empty() || (drop_wait && only) {
                            out.pop();
                        }
                    }
                    let n = tail.len();
                    out.splice(at..at, tail);
                    behind = Some(at + n);
                    chain += 1;
                    taken = true;
                    straight = false;
                    *moved += 1;
                    continue;
                }
                out.push(c);
                behind = Some(out.len());
                chain = 0;
                straight = false;
                continue;
            }
            Cmd::Barriers { all } if taken && all.iter().any(&dst_change) => {
                taken = false;
                let rest: Vec<Barrier> = all.iter().filter(|b| !dst_change(b)).cloned().collect();
                if !rest.is_empty() {
                    out.push(Cmd::Barriers { all: rest });
                }
                continue;
            }
            Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. } => {
                straight = false;
                if !known.silent.contains(&graphics) {
                    behind = None;
                }
            }
            Cmd::Indirect { signature, args, .. } => {
                if known.dispatches.contains(signature) || !known.silent.contains(&graphics) {
                    behind = None;
                } else {
                    straight = !ours.contains(args);
                }
            }
            Cmd::Dispatch { .. } => behind = None,
            c if c.works() => behind = None,
            _ => {}
        }
        out.push(c);
    }
    out
}
