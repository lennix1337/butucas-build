//! The candidate bodies of a substituted program as the lowering meets them.
//!
//! The console runs a body for the one instance its wave is at; on the host every lane is at
//! a candidate of its own. So inside the query loop nothing is taken from another lane: a
//! first-lane read gives the lane's own value, every descriptor a body loads is indexed
//! non-uniformly, no branch is taken by the wave together and no wave intrinsic is emitted.

use std::collections::HashSet;

use crate::ir::{Inst, Program, Reg};
use crate::resource::Resources;

use super::{Kind, Synthetic};

/// The query loops of a program with substituted sites.
#[derive(Debug, Default)]
pub(crate) struct QueryLoops {
    /// Per block: of a candidate body, its commit aside.
    pub body: Vec<bool>,
    /// Per block: of a query loop (head, candidate edge, body, commit).
    pub all: Vec<bool>,
    /// The loop heads.
    pub heads: HashSet<usize>,
    /// The heads of loops whose walk caps its passes: the query loop's own count is that cap
    /// ([`super::Site::cap`]), not the guard of a loop that may never end.
    pub capped: HashSet<usize>,
}

impl QueryLoops {
    pub(crate) fn body(&self, b: usize) -> bool {
        self.body.get(b).copied().unwrap_or(false)
    }

    pub(crate) fn holds(&self, b: usize) -> bool {
        self.all.get(b).copied().unwrap_or(false)
    }
}

/// The query loops of `p` ([`Kind::Proceed`] at a head; from each [`Kind::Candidate`] the body
/// up to the block of its [`Kind::Commit`]).
pub(crate) fn query_loops(p: &Program) -> QueryLoops {
    let mut out = QueryLoops {
        body: vec![false; p.blocks.len()],
        all: vec![false; p.blocks.len()],
        heads: HashSet::new(),
        capped: HashSet::new(),
    };
    let kind = |b: usize, k: Kind| p.blocks[b].insts.iter().any(|i| Synthetic::of(&i.machine).is_some_and(|s| s.kind == k));
    for b in 0..p.blocks.len() {
        if kind(b, Kind::Proceed) {
            out.heads.insert(b);
            out.all[b] = true;
            let cap = p.blocks[b].insts.iter().filter_map(|i| Synthetic::of(&i.machine)).find_map(|s| super::site(s.site)).map(|s| s.cap);
            if cap.is_some_and(|c| c != super::Cap::None) {
                out.capped.insert(b);
            }
        }
        if kind(b, Kind::Commit) {
            out.all[b] = true;
        }
        if !kind(b, Kind::Candidate) {
            continue;
        }
        out.all[b] = true;
        let mut work = p.blocks[b].exit.successors();
        while let Some(x) = work.pop() {
            if out.body[x] || kind(x, Kind::Commit) || kind(x, Kind::Proceed) {
                continue;
            }
            out.body[x] = true;
            out.all[x] = true;
            work.extend(p.blocks[x].exit.successors());
        }
    }
    out
}

/// Takes the first-lane reads among `insts`, a candidate body's, as each lane's own in `res`:
/// the lanes there are at candidates of their own.
pub(super) fn own_first_lanes<'a>(res: &mut Resources, insts: impl Iterator<Item = &'a Inst>) {
    for inst in insts.filter(|i| i.name() == "v_readfirstlane_b32") {
        for &(r, v) in &inst.writes {
            if matches!(r, Reg::S(_)) && !res.waterfall.reads.contains(&v) {
                res.waterfall.reads.push(v);
            }
        }
    }
}

/// Adds to `res` what the candidate bodies of `p` need: their first-lane reads are each lane's
/// own, their scalar loads of descriptors each lane's own entry. (A branch there that the wave
/// takes together would need a wave intrinsic, which the lowering refuses in a query loop.)
pub(crate) fn mark(p: &Program, res: &mut Resources) {
    let loops = query_loops(p);
    for (b, block) in p.blocks.iter().enumerate().filter(|(b, _)| loops.body(*b)) {
        own_first_lanes(res, block.insts.iter());
        for (i, inst) in block.insts.iter().enumerate() {
            if inst.name().starts_with("s_load_dword") && !res.waterfall.loads.contains(&(b, i)) {
                res.waterfall.loads.push((b, i));
            }
        }
    }
}
