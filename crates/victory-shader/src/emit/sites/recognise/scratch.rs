//! A register the walk leaves that is its own scratch ([`super::super::Meaning::Keep`]):
//! the code after it reads no result of it there, only what a lane was left with.

use std::collections::{BTreeSet, HashSet};

use crate::ir::Value;

use super::Walked;
use super::flow::Def;

impl Walked<'_, '_> {
    /// Whether `v`, read after the walk, is a join that can also bring a value from outside
    /// it: a result of the walk is read as the walk left it, while what only the walk used
    /// (a node or instance pointer of its traversal) stays in a register the code after it
    /// takes again, and is seen there only by lanes a join brings past that write. Which
    /// lanes those are the analysis of lanes does not always tell apart (the lanes that gave
    /// up at the walk's cap, which a query does not have, among them).
    pub(super) fn joined_after(&self, v: Value) -> bool {
        let p = self.f.p;
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.f.def(v) {
                Def::Entry => return true,
                Def::Phi(b, k) if !self.inside(b) => work.extend(p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, _) if !self.inside(b) => return true,
                _ => {}
            }
        }
        false
    }

    /// Whether a register with no meaning of its own is scratch: the walk computes no result
    /// into what is read of it (`made`, empty: nothing it computes), and every read of it
    /// after the walk (`reads`) is of such a join.
    pub(super) fn scratch(&self, made: &BTreeSet<super::results::Made>, reads: &[Value]) -> bool {
        made.iter().all(|&m| m == super::results::Made::Other) && reads.iter().all(|&v| self.joined_after(v))
    }
}
