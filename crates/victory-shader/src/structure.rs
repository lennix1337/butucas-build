//! Control-flow structurisation (decision 0003): the program as one lane
//! runs it, without EXEC.
//!
//! Lane masks (EXEC, compare and carry results, the SGPRs they are saved
//! in) become per-lane booleans ([`Bools`]). A branch on a wave-wide test of
//! a mask (`s_cbranch_execz`, `vccz`, SCC of a mask operation) becomes a
//! branch on the lane's own bit: compiled code only skips work that lanes
//! outside the mask would not change, or tests a value that is the same in
//! every lane, so either way each lane can decide alone. A path-sensitive
//! pass then proves, for each vector instruction, that EXEC holds in every
//! lane that reaches it; what it cannot prove stays as the instruction's
//! guard, a per-lane `if` around it.
//!
//! The control-flow graph keeps its shape and must be reducible (DXIL's
//! only requirement). Helper lanes of a pixel shader count as live: on PC
//! their side effects are dropped too, and what they compute is only read
//! through derivatives.

use std::collections::{HashMap, HashSet};

use crate::ShaderError;
use crate::fast::Map;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, VCC, Value};

mod mask_restrict;

/// A per-lane boolean: a node of [`Bools`]. Equal functions are equal nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bool(u32);

impl Bool {
    pub const FALSE: Bool = Bool(0);
    pub const TRUE: Bool = Bool(1);
}

/// What a variable of [`Bools`] stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Atom {
    /// The lane's bit of the compare or carry result in this VALU-written
    /// value, before EXEC masking.
    Lane(Value),
    /// An SCC value, the same in every lane.
    Uniform(Value),
    /// A lane mask joined at a block entry, by its low dword's phi.
    Phi(Value),
    /// `s_wqm` result: some lane of the quad is in the source mask.
    Quad(Value),
    /// A mask the pass cannot see into (loaded, built from scalars, an
    /// EXEC write it does not follow): the lane's bit of the register pair
    /// this value is a dword of.
    Opaque(Value),
    /// A constant mask other than all lanes or none.
    Constant(u64),
}

/// Reduced ordered binary decision diagrams over [`Atom`]s.
#[derive(Debug, Clone)]
pub struct Bools {
    /// (variable, low, high); nodes 0 and 1 are the constants.
    nodes: Vec<(u32, Bool, Bool)>,
    /// The nodes by what they hold: node numbers with high hash bits above
    /// them, each at the place of its hash or after it (0: none). A power of two.
    unique: Vec<u32>,
    /// What [`Self::ite`] gave last for the arguments that fall on each place
    /// (the arguments, the result; an argument 0: nothing yet). A result lost
    /// to another is made of the same nodes again. A power of two.
    memo: Vec<[Bool; 4]>,
    atoms: Vec<Atom>,
    /// Reverse-postorder index of the block that defines each atom.
    born: Vec<usize>,
    ids: Map<Atom, u32>,
    overflow: bool,
}

const TERMINAL: u32 = u32::MAX;
const MAX_NODES: usize = 1 << 21;
const NODE_BITS: u32 = MAX_NODES.trailing_zeros();
const NODE_MASK: u32 = (1 << NODE_BITS) - 1;
const _: () = assert!(MAX_NODES.is_power_of_two() && NODE_BITS < 32);
/// Results [`Bools::ite`] keeps, at most.
const MAX_MEMO: usize = 1 << 18;

/// A place for three numbers in a table of a power of two places.
fn mix(a: u32, b: u32, c: u32) -> usize {
    let n = (u64::from(a) << 32 | u64::from(b)).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(c);
    (n.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> 32) as usize
}

/// The same hash still selects the same slot; its high bits avoid loading
/// a node on most collisions. A matching tag always needs the full tuple.
fn unique_tag(hash: usize) -> u32 {
    (hash as u32) & !NODE_MASK
}

/// Case splits [`Bools::meet`] makes before it gives up.
const MAX_MEET: usize = 1 << 16;
/// Conditions [`Meets`] keeps; past that, they are searched anew.
const MAX_MEETS: usize = 1 << 18;

thread_local! {
    /// See [`with_free_memo`].
    static FREE_MEMO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with the conditions already found impossible costing nothing of a search's budget
/// when met again (on this thread). The answers stay exact, and a search gets further before it
/// gives up. For the checks of `emit::sites`, whose sites were read with such a search: the
/// translation itself is not changed by it.
pub(crate) fn with_free_memo<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FREE_MEMO.set(self.0);
        }
    }
    let _restore = Restore(FREE_MEMO.replace(true));
    f()
}

/// Variables taken for true, and what that made of the conditions asked so far.
pub(crate) struct Assumption {
    /// By variable.
    of: Vec<bool>,
    memo: Map<Bool, Bool>,
}

/// What [`Bools::meet`] found out about one [`Bools`], for its later calls:
/// the conditions no lane satisfies, and the case splits it took to find
/// that out of each.
#[derive(Debug, Default)]
pub struct Meets {
    none: Map<Box<[u32]>, usize>,
}

impl Bools {
    fn new() -> Self {
        Bools {
            nodes: vec![
                (TERMINAL, Bool::FALSE, Bool::FALSE),
                (TERMINAL, Bool::TRUE, Bool::TRUE),
            ],
            unique: vec![0; 64],
            memo: vec![[Bool::FALSE; 4]; 64],
            atoms: Vec::new(),
            born: Vec::new(),
            ids: Map::default(),
            overflow: false,
        }
    }

    /// The atom tested at the top of `b` and the results when it is false
    /// and true; `None` for the constants.
    pub fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        (v != TERMINAL).then(|| (self.atoms[v as usize], lo, hi))
    }

    /// Whether every lane that satisfies `b` has `atom` true (a condition no lane meets
    /// counts).
    pub fn requires(&self, b: Bool, atom: Atom) -> bool {
        fn go(bs: &Bools, b: Bool, atom: Atom, seen: &mut Map<Bool, bool>) -> bool {
            if b == Bool::FALSE {
                return true;
            }
            let Some((a, lo, hi)) = bs.node(b) else {
                return false;
            };
            if a == atom {
                // (reduced: a function nobody satisfies is `FALSE`)
                return lo == Bool::FALSE;
            }
            if let Some(&known) = seen.get(&b) {
                return known;
            }
            let r = go(bs, lo, atom, seen) && go(bs, hi, atom, seen);
            seen.insert(b, r);
            r
        }
        go(self, b, atom, &mut Map::default())
    }

    /// The atoms `b` depends on, in variable order.
    pub fn support(&self, b: Bool) -> Vec<Atom> {
        let mut vars = self.vars(b);
        vars.sort_unstable();
        vars.into_iter().map(|v| self.atoms[v as usize]).collect()
    }

    fn vars(&self, b: Bool) -> Vec<u32> {
        let (mut seen, mut vars, mut stack) = (Map::default(), Vec::new(), vec![b]);
        while let Some(b) = stack.pop() {
            let (v, lo, hi) = self.nodes[b.0 as usize];
            if v == TERMINAL || seen.insert(b, ()).is_some() {
                continue;
            }
            if !vars.contains(&v) {
                vars.push(v);
            }
            stack.extend([lo, hi]);
        }
        vars
    }

    fn atom(&mut self, atom: Atom, born: usize) -> Bool {
        let v = *self.ids.entry(atom).or_insert_with(|| {
            self.atoms.push(atom);
            self.born.push(born);
            (self.atoms.len() - 1) as u32
        });
        self.mk(v, Bool::FALSE, Bool::TRUE)
    }

    fn mk(&mut self, v: u32, lo: Bool, hi: Bool) -> Bool {
        if lo == hi {
            return lo;
        }
        let mask = self.unique.len() - 1;
        let hash = mix(v, lo.0, hi.0);
        let tag = unique_tag(hash);
        let mut at = hash & mask;
        while let slot @ 1.. = self.unique[at] {
            let n = slot & NODE_MASK;
            if slot & !NODE_MASK == tag && self.nodes[n as usize] == (v, lo, hi) {
                return Bool(n);
            }
            at = (at + 1) & mask;
        }
        if self.nodes.len() >= MAX_NODES {
            // The caller fails once it sees `overflow`.
            self.overflow = true;
            return Bool::FALSE;
        }
        let b = Bool(self.nodes.len() as u32);
        self.nodes.push((v, lo, hi));
        self.unique[at] = tag | b.0;
        if self.nodes.len() * 2 > self.unique.len() {
            self.grow();
        }
        b
    }

    /// Four times the places, for twice the nodes and more; the results kept
    /// for the old ones are let go.
    #[cold]
    fn grow(&mut self) {
        self.index(self.unique.len() * 4);
    }

    /// Makes the table of places anew with `places` of them and forgets the results kept.
    fn index(&mut self, places: usize) {
        self.unique = vec![0; places];
        for n in 2..self.nodes.len() {
            let (v, lo, hi) = self.nodes[n];
            let hash = mix(v, lo.0, hi.0);
            let mut at = hash & (places - 1);
            while self.unique[at] != 0 {
                at = (at + 1) & (places - 1);
            }
            self.unique[at] = unique_tag(hash) | n as u32;
        }
        self.memo = vec![[Bool::FALSE; 4]; places.min(MAX_MEMO)];
    }

    /// The nodes there are, for [`Self::release`].
    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Lets go the nodes made since there were `mark` that no root uses, so that a long
    /// fixed point does not fill the table with conditions it has left behind. Every handle
    /// below `mark` stays as it was; the roots are numbered anew; any other handle made
    /// since `mark` is dead. The functions stay the same ones: a table holds one node for
    /// each.
    pub(crate) fn release<'a>(&mut self, mark: usize, roots: impl Iterator<Item = &'a mut Bool>) {
        fn keep(s: &mut Bools, b: Bool, mark: usize, made: &[(u32, Bool, Bool)], kept: &mut [Option<Bool>]) -> Bool {
            let Some(i) = (b.0 as usize).checked_sub(mark) else {
                return b;
            };
            if let Some(n) = kept[i] {
                return n;
            }
            let (v, lo, hi) = made[i];
            let lo = keep(s, lo, mark, made, kept);
            let hi = keep(s, hi, mark, made, kept);
            let n = s.mk(v, lo, hi);
            kept[i] = Some(n);
            n
        }
        let made = self.nodes.split_off(mark);
        self.index(self.unique.len());
        let mut kept = vec![None; made.len()];
        for root in roots {
            *root = keep(self, *root, mark, &made, &mut kept);
        }
    }

    /// Whether the nodes made since there were `mark` take half the places left then.
    pub(crate) fn crowded(&self, mark: usize) -> bool {
        self.nodes.len() - mark > (MAX_NODES - mark) / 2
    }

    /// Cofactors of `b` for `v`, which is `b`'s top variable or above it.
    fn split(&self, b: Bool, v: u32) -> (Bool, Bool) {
        match self.nodes[b.0 as usize] {
            (bv, lo, hi) if bv == v => (lo, hi),
            _ => (b, b),
        }
    }

    fn ite(&mut self, f: Bool, g: Bool, h: Bool) -> Bool {
        if f == Bool::TRUE || g == h {
            return g;
        }
        if f == Bool::FALSE {
            return h;
        }
        if (g, h) == (Bool::TRUE, Bool::FALSE) {
            return f;
        }
        let [mf, mg, mh, r] = self.memo[mix(f.0, g.0, h.0) & (self.memo.len() - 1)];
        if (mf, mg, mh) == (f, g, h) {
            return r;
        }
        let top = |b: Bool| self.nodes[b.0 as usize].0;
        let v = top(f).min(top(g)).min(top(h));
        let ((f0, f1), (g0, g1), (h0, h1)) = (self.split(f, v), self.split(g, v), self.split(h, v));
        let lo = self.ite(f0, g0, h0);
        let hi = self.ite(f1, g1, h1);
        let r = self.mk(v, lo, hi);
        // (Asked for again: the table may have grown meanwhile.)
        let at = mix(f.0, g.0, h.0) & (self.memo.len() - 1);
        self.memo[at] = [f, g, h, r];
        r
    }

    pub(crate) fn and(&mut self, a: Bool, b: Bool) -> Bool {
        self.ite(a, b, Bool::FALSE)
    }

    pub(crate) fn or(&mut self, a: Bool, b: Bool) -> Bool {
        self.ite(a, Bool::TRUE, b)
    }

    pub(crate) fn not(&mut self, a: Bool) -> Bool {
        self.ite(a, Bool::FALSE, Bool::TRUE)
    }

    pub(crate) fn xor(&mut self, a: Bool, b: Bool) -> Bool {
        let nb = self.not(b);
        self.ite(a, nb, b)
    }

    /// Whether some lane can satisfy every `(b, holds)` of `all` at once:
    /// `b` where `holds`, its negation where not. Yes when the search grows
    /// too large to finish.
    pub fn meet(&self, all: &[(Bool, bool)]) -> bool {
        self.meet_seen(all, &mut Meets::default())
    }

    /// [`Self::meet`], which looks up in `seen` what earlier calls on these
    /// `Bools` found out and adds what it finds. The answer is the one
    /// `meet` gives.
    pub fn meet_seen(&self, all: &[(Bool, bool)], seen: &mut Meets) -> bool {
        self.meet_within(all, MAX_MEET, seen)
    }

    /// [`Self::meet_seen`] with `budget` case splits.
    fn meet_within(&self, all: &[(Bool, bool)], mut budget: usize, seen: &mut Meets) -> bool {
        let mut work = all
            .iter()
            .map(|&(b, holds)| b.0 << 1 | u32::from(holds))
            .collect();
        self.meet_in(0, &mut work, &mut budget, seen)
    }

    /// The search of [`Self::meet`] for the conditions `work[at..]` (a node
    /// doubled, plus one where it must hold), which it takes off `work`.
    ///
    /// The search is a case split on the top variable, and the cofactors of
    /// a few large functions come down to the same conditions over and over
    /// (a block's reach under a mask and under its negation share most of
    /// their nodes), so splitting each anew is exponential where the
    /// distinct conditions are few. `seen` keeps the conditions that no lane
    /// satisfies with the case splits it took to find that out: meeting
    /// them again takes those splits off the budget at once. A search
    /// therefore gives up exactly where one that split everything anew
    /// would (nothing below such conditions ends it early, so it either
    /// makes all those splits or runs out among them), and gives the same
    /// answer.
    fn meet_in(
        &self,
        at: usize,
        work: &mut Vec<u32>,
        budget: &mut usize,
        seen: &mut Meets,
    ) -> bool {
        // Constants either fail or say nothing.
        let mut kept = at;
        for i in at..work.len() {
            let (b, holds) = (work[i] >> 1, work[i] & 1 != 0);
            if b > Bool::TRUE.0 {
                work[kept] = work[i];
                kept += 1;
            } else if (b == Bool::TRUE.0) != holds {
                work.truncate(at);
                return false;
            }
        }
        work.truncate(kept);
        if kept == at || *budget == 0 {
            work.truncate(at);
            return true;
        }
        // As a set: neither order nor repeats change the search.
        work[at..].sort_unstable();
        let mut end = at + 1;
        for i in at + 1..kept {
            if work[i] != work[end - 1] {
                work[end] = work[i];
                end += 1;
            }
        }
        work.truncate(end);
        if let Some(&splits) = seen.none.get(&work[at..]) {
            let splits = if FREE_MEMO.get() { 0 } else { splits };
            let within = splits <= *budget;
            *budget = budget.saturating_sub(splits);
            work.truncate(at);
            return !within;
        }
        let before = *budget;
        *budget -= 1;
        let top = |code: u32| self.nodes[(code >> 1) as usize].0;
        let v = work[at..].iter().map(|&c| top(c)).min().expect("not empty");
        let mut found = false;
        for value in [false, true] {
            for i in at..end {
                let (lo, hi) = self.split(Bool(work[i] >> 1), v);
                work.push((if value { hi } else { lo }).0 << 1 | work[i] & 1);
            }
            if self.meet_in(end, work, budget, seen) {
                found = true;
                break;
            }
        }
        if !found && seen.none.len() < MAX_MEETS {
            seen.none.insert(work[at..end].into(), before - *budget);
        }
        work.truncate(at);
        found
    }

    pub(crate) fn implies(&mut self, a: Bool, b: Bool) -> bool {
        // VICTORY_BDD_READONLY_IMPLIES=1 (off): test implication without
        // creating nodes. Keep the original path if the bounded search gives up.
        static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
        if *ON.get(|| crate::asked::is_one("VICTORY_BDD_READONLY_IMPLIES"))
            && !self.overflow
            && let Some(result) = self.implies_readonly(a, b, 1 << 16)
        {
            return result;
        }
        self.implies_build(a, b)
    }

    fn implies_build(&mut self, a: Bool, b: Bool) -> bool {
        let nb = self.not(b);
        self.and(a, nb) == Bool::FALSE
    }

    /// Whether `a => b`, without constructing `!b` or `a && !b`.
    /// Reduced nonterminals have both a satisfying and a falsifying assignment.
    /// For other pairs, implication holds iff it holds under both cofactors of
    /// their least variable. A skipped variable has two identical cofactors.
    /// A full or collided memo only repeats work; a budget exhaustion has no answer.
    fn implies_readonly(&self, a: Bool, b: Bool, mut budget: usize) -> Option<bool> {
        fn terminal(a: Bool, b: Bool) -> Option<bool> {
            if a == Bool::FALSE || b == Bool::TRUE || a == b {
                Some(true)
            } else if a == Bool::TRUE || b == Bool::FALSE {
                Some(false)
            } else {
                None
            }
        }

        const MEMO: usize = 256;
        type Entry = Option<(Bool, Bool, bool)>;
        fn go(bs: &Bools, a: Bool, b: Bool, budget: &mut usize, memo: &mut [Entry; MEMO]) -> Option<bool> {
            if let Some(result) = terminal(a, b) {
                return Some(result);
            }
            let at = mix(a.0, b.0, 0) & (MEMO - 1);
            if let Some((ma, mb, result)) = memo[at]
                && (ma, mb) == (a, b)
            {
                return Some(result);
            }
            *budget = budget.checked_sub(1)?;
            let v = bs.nodes[a.0 as usize].0.min(bs.nodes[b.0 as usize].0);
            let (a0, a1) = bs.split(a, v);
            let (b0, b1) = bs.split(b, v);
            let result = go(bs, a0, b0, budget, memo)? && go(bs, a1, b1, budget, memo)?;
            memo[at] = Some((a, b, result));
            Some(result)
        }

        if let Some(result) = terminal(a, b) {
            return Some(result);
        }
        go(self, a, b, &mut budget, &mut [None; MEMO])
    }

    /// `b` with every atom born at reverse-postorder index `from` or later
    /// existentially quantified: what still holds once those are redefined.
    fn forget(&mut self, b: Bool, from: usize, memo: &mut Map<Bool, Bool>) -> Bool {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        if v == TERMINAL {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let lo = self.forget(lo, from, memo);
        let hi = self.forget(hi, from, memo);
        let r = if self.born[v as usize] >= from {
            self.or(lo, hi)
        } else {
            self.mk(v, lo, hi)
        };
        memo.insert(b, r);
        r
    }

    fn restrict(&mut self, b: Bool, v: u32, value: bool, memo: &mut Map<Bool, Bool>) -> Bool {
        let (bv, lo, hi) = self.nodes[b.0 as usize];
        if bv == TERMINAL || bv > v {
            return b;
        }
        if bv == v {
            return if value { hi } else { lo };
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let l = self.restrict(lo, v, value, memo);
        let h = self.restrict(hi, v, value, memo);
        let r = self.mk(bv, l, h);
        memo.insert(b, r);
        r
    }

    /// The variables `vars` (each a [`Self::var`]) as ones to take for true ([`Self::taken`]).
    pub(crate) fn assumption(&self, vars: &[Bool]) -> Assumption {
        let mut of = vec![false; self.atoms.len()];
        for var in vars {
            let v = self.nodes[var.0 as usize].0;
            if v != TERMINAL {
                of[v as usize] = true;
            }
        }
        Assumption { of, memo: Map::default() }
    }

    /// `b` with every variable of `a` true, in one pass for all of them: composing them one
    /// at a time makes a result for each on the way, and a table's worth of nodes for a
    /// program with hundreds.
    pub(crate) fn taken(&mut self, b: Bool, a: &mut Assumption) -> Bool {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        if v == TERMINAL {
            return b;
        }
        if let Some(&r) = a.memo.get(&b) {
            return r;
        }
        let r = if a.of[v as usize] {
            self.taken(hi, a)
        } else {
            let (l, h) = (self.taken(lo, a), self.taken(hi, a));
            self.mk(v, l, h)
        };
        a.memo.insert(b, r);
        r
    }

    /// Whether more nodes were asked for than the table holds: every result since is wrong.
    pub(crate) fn overflowed(&self) -> bool {
        self.overflow
    }

    /// The variable of `atom` as a boolean, if any function so far depends on it.
    pub(crate) fn var(&mut self, atom: Atom) -> Option<Bool> {
        let v = *self.ids.get(&atom)?;
        Some(self.mk(v, Bool::FALSE, Bool::TRUE))
    }

    /// `b` with the variable `var` (a [`Self::var`]) replaced by the function `f`.
    pub(crate) fn compose(&mut self, b: Bool, var: Bool, f: Bool) -> Bool {
        let v = self.nodes[var.0 as usize].0;
        if v == TERMINAL {
            return b;
        }
        let hi = self.restrict(b, v, true, &mut Map::default());
        let lo = self.restrict(b, v, false, &mut Map::default());
        self.ite(f, hi, lo)
    }

    /// `b` with every atom born at a reverse-postorder index for which `gone` holds
    /// existentially quantified: what still holds for some value of those atoms.
    pub(crate) fn forget_where(&mut self, b: Bool, gone: &dyn Fn(usize) -> bool) -> Bool {
        fn go(s: &mut Bools, b: Bool, gone: &dyn Fn(usize) -> bool, memo: &mut Map<Bool, Bool>) -> Bool {
            let (v, lo, hi) = s.nodes[b.0 as usize];
            if v == TERMINAL {
                return b;
            }
            if let Some(&r) = memo.get(&b) {
                return r;
            }
            let lo = go(s, lo, gone, memo);
            let hi = go(s, hi, gone, memo);
            let r = if gone(s.born[v as usize]) { s.or(lo, hi) } else { s.mk(v, lo, hi) };
            memo.insert(b, r);
            r
        }
        go(self, b, gone, &mut Map::default())
    }

    /// `b` with each atom that `known` decides replaced by its value.
    fn given(&mut self, b: Bool, known: Bool) -> Bool {
        // VICTORY_BDD_BATCH_GIVEN=1 (off): find forced literals in one walk
        // and restrict them together. Fall back before changing nodes if the walk is too large.
        static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
        if *ON.get(|| crate::asked::is_one("VICTORY_BDD_BATCH_GIVEN"))
            && !self.overflow
            && let Some(result) = self.given_batch(b, known)
        {
            return result;
        }
        self.given_each(b, known)
    }

    fn given_each(&mut self, mut b: Bool, known: Bool) -> Bool {
        for v in self.vars(b) {
            let x = self.mk(v, Bool::FALSE, Bool::TRUE);
            let nx = self.not(x);
            if self.implies(known, x) {
                b = self.restrict(b, v, true, &mut Map::default());
            } else if self.implies(known, nx) {
                b = self.restrict(b, v, false, &mut Map::default());
            }
        }
        b
    }

    /// A variable is forced iff every satisfying path tests it and takes
    /// the same edge. Each reachable non-false child can reach TRUE because
    /// the diagram is reduced. A skipped variable is free on that path;
    /// account for all gaps (including the prefix and the suffix) by intervals.
    fn forced_literals(&self, known: Bool, limit: usize) -> Option<Vec<u8>> {
        let n = self.atoms.len();
        if n > limit || known == Bool::FALSE {
            return None;
        }
        if known == Bool::TRUE {
            return Some(Vec::new());
        }
        let root = self.nodes[known.0 as usize].0 as usize;
        if root >= n {
            return None;
        }
        let mut branches = vec![0u8; n];
        let mut gaps = vec![0i32; n + 1];
        gaps[0] += 1;
        gaps[root] -= 1;
        let mut seen = HashSet::new();
        let mut todo = vec![known];
        while let Some(node) = todo.pop() {
            if !seen.insert(node) {
                continue;
            }
            if seen.len() > limit {
                return None;
            }
            let (v, lo, hi) = self.nodes[node.0 as usize];
            let v = v as usize;
            for (bit, child) in [(1, lo), (2, hi)] {
                if child == Bool::FALSE {
                    continue;
                }
                let next = if child == Bool::TRUE { n } else { self.nodes[child.0 as usize].0 as usize };
                if v >= n || next <= v || next > n {
                    return None;
                }
                branches[v] |= bit;
                gaps[v + 1] += 1;
                gaps[next] -= 1;
                if child != Bool::TRUE {
                    todo.push(child);
                }
            }
        }
        let mut skipped = 0;
        for (branch, gap) in branches.iter_mut().zip(gaps) {
            skipped += gap;
            if skipped != 0 || *branch == 3 {
                *branch = 0;
            }
        }
        // Trailing unrestricted variables cannot change any subtree.
        branches.truncate(branches.iter().rposition(|&v| v != 0).map_or(0, |v| v + 1));
        Some(branches)
    }

    fn restrict_many(&mut self, b: Bool, forced: &[u8], memo: &mut Map<Bool, Bool>) -> Bool {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        if v as usize >= forced.len() {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let r = match forced[v as usize] {
            1 => self.restrict_many(lo, forced, memo),
            2 => self.restrict_many(hi, forced, memo),
            _ => {
                let lo = self.restrict_many(lo, forced, memo);
                let hi = self.restrict_many(hi, forced, memo);
                self.mk(v, lo, hi)
            }
        };
        memo.insert(b, r);
        r
    }

    fn given_batch(&mut self, mut b: Bool, known: Bool) -> Option<Bool> {
        if b == Bool::FALSE || b == Bool::TRUE || known == Bool::TRUE {
            return Some(b);
        }
        if known == Bool::FALSE {
            // Every literal is implied by FALSE; given_each tests true first.
            while b != Bool::FALSE && b != Bool::TRUE {
                b = self.nodes[b.0 as usize].2;
            }
            return Some(b);
        }
        let forced = self.forced_literals(known, 1 << 16)?;
        Some(self.restrict_many(b, &forced, &mut Map::default()))
    }
}

/// How a lane leaves a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneExit {
    Jump(usize),
    /// To `taken` in lanes where `when` holds. A condition over
    /// [`Atom::Uniform`]s only is a uniform branch.
    Branch {
        when: Bool,
        taken: usize,
        not_taken: usize,
    },
    End,
    Indirect,
}

/// A [`Program`] as one lane runs it: same blocks, per-lane branches.
#[derive(Debug, Clone)]
pub struct Structured {
    pub bools: Bools,
    /// Per block.
    pub exits: Vec<LaneExit>,
    /// Per block and instruction: the condition, beyond reaching it, under
    /// which a lane runs a vector instruction; `None` when reaching it is
    /// enough (lanes outside EXEC then never get there, so a VGPR write
    /// needs no old value). Always `None` for scalar instructions.
    pub guards: Vec<Vec<Option<Bool>>>,
    /// Per block: what holds in every lane that enters it (over forward
    /// edges; a loop header forgets what its loop redefines).
    pub reach: Vec<Bool>,
    /// The lane's bit of each lane-mask value, by its low dword's value.
    pub masks: HashMap<Value, Bool>,
    /// Exact Wave64 pairs for checking masks at their uses.
    paired_masks: Map<Key, Bool>,
    mask_at: Option<mask_restrict::MaskAt>,
    /// Wave64 masks: low dword's value by the high dword's.
    pub highs: HashMap<Value, Value>,
    /// Masks (low dwords) set only in lanes whose EXEC bit is set where
    /// they are written: every such lane reaches the writing block, so a
    /// ballot there gives the mask as data. No split low dword, as in
    /// `masks`.
    pub active: HashSet<Value>,
    /// Incoming lane boolean per predecessor edge (in block predecessor order)
    /// for each [`Atom::Phi`] id.
    pub phi_masks: HashMap<Value, Vec<Bool>>,
    /// Blocks whose closing branch the whole wave takes together ([`structure_wide`]): its
    /// `when` is still the lane's own bit; the wave goes by all of them.
    pub wide: HashSet<usize>,
    /// Certified scalar constant-load skips taken together by each host wave.
    /// Kept separate from guest-wide branches: these need no cross-half exchange.
    pub(crate) load_skips: HashSet<usize>,
    /// Scalar mask SCC branches emitted wave-wide (`VICTORY_SCC_WAVE=1`; empty without it).
    /// Their edges give no facts about a lane's own bit. Kept apart from supplied `wide`
    /// branches so the lowerer's existing convergence checks for exchanges stay conservative.
    pub wave_scc: HashSet<usize>,
    /// Per block closed by a branch on a lane mask: whether the console takes it when some
    /// lane's `when` holds (`true`) or when every lane's does (`false`).
    pub wave_any: Vec<Option<bool>>,
    /// SCC values a mask operation sets when some lane's bit of its result is set, with that
    /// lane bit: as data such an SCC is "some lane of the wave has it".
    pub scc_some: HashMap<Value, Bool>,
    /// SCC values of [`Self::scc_some`] whose mask is the same in every lane that runs where it
    /// is made (the result of `s_and` and the like on EXEC and on compares whose operands are
    /// all scalar), with each lane's own bit: "some lane has it" is then that bit, with no
    /// ballot (a host wave of any size gives the console's answer).
    pub scc_uniform: HashMap<Value, Bool>,
}

impl Structured {
    /// Whether every lane that reaches block `n` and goes the way of its branch `when` (to the taken edge if `taken`,
    /// else the other) has `live` set. Asked on a copy of the diagrams, which a lowering holds only by reference.
    pub(crate) fn edge_implies(&self, n: usize, when: Bool, taken: bool, live: Bool) -> bool {
        let mut b = self.bools.clone();
        if self.load_skips.contains(&n) {
            return b.implies(self.reach[n], live);
        }
        let w = if taken { when } else { b.not(when) };
        let at = b.and(self.reach[n], w);
        b.implies(at, live)
    }

    pub(crate) fn mask_bits(&self, low: Value, high: Option<Value>) -> Option<Bool> {
        match high {
            Some(high) => self.paired_masks.get(&(low, high)),
            None => self.masks.get(&low),
        }
        .copied()
    }
}

thread_local! {
    /// Set by [`with_per_lane`]: no branch is taken wave-wide of its own accord.
    static PER_LANE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // Exact certified branches are tied to their original immutable SSA
    // instruction identity, not their byte offsets or another cloned IR.
    static EXACT_SCC_SPLIT: std::cell::Cell<[*const Inst; 2]> =
        const { std::cell::Cell::new([std::ptr::null(); 2]) };
    /// A test's choice for [`scc_wave_on`], for its thread only.
    #[cfg(test)]
    pub(crate) static TEST_SCC_WAVE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `VICTORY_SCC_WAVE=1`: a console wave64 `s_cbranch_scc0/1` on the SCC of a mask operation
/// that does not write EXEC (some lane's bit, `scc_some`) is the whole wave's decision, taken
/// wave-wide ([`Structured::wave_scc`]), instead of each lane by its own bit; a program none
/// of whose forms can take such a branch is translated once more with them split per lane
/// ([`with_per_lane`], `emit::emit`) rather than dropped. Off by default: it changes the DXIL of
/// every program with such a branch, and has not run in the game. Read once; part of the
/// shader cache key. Ported from DoubleGhosty 9a4aa8d3, bd8b4f52 and d2f23973.
pub(crate) fn scc_wave_on() -> bool {
    // The retry must expose the exact wave-wide votes to the certificates,
    // even when a diagnostic profile has SCC_WAVE disabled.
    if crate::emit::graphics_recovery_active() { return true; }
    #[cfg(test)]
    if let Some(on) = TEST_SCC_WAVE.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_SCC_WAVE"))
}

/// `VICTORY_SHADER_MASK_SELECT=1`: `s_cselect_b32/b64` between -1 and 0 (`s_cselect_b64 vcc,
/// -1, 0` after a scalar compare, a uniform flag held as a lane mask) is a lane mask like any
/// other: every lane's bit is the SCC (or its complement), so `v_cndmask_b32` and the mask
/// operations that read it find a tracked mask instead of stopping with "a select on an
/// untracked mask". Exact (SCC is one bit for the whole wave), but it changes which values are
/// masks, hence the switch. Vertex and pixel programs only: a compute program reads its masks
/// as numbers of the console's lanes, which a tracked mask would refuse where the plain
/// value is exact. Read once; part of the shader cache key.
pub(crate) fn mask_select_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_SHADER_MASK_SELECT"))
        && !NO_MASK_SELECT.get()
}

thread_local! {
    /// Set while `emit::emit` retries a refused program without mask tracking of the select:
    /// a stock pixel program that translates with its select untracked (the value is only
    /// carried, never branched on per lane) can be refused once the select is a mask, so the
    /// switch may only add translations.
    pub(crate) static NO_MASK_SELECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// VICTORY_EXECZ_MASK_PHI=1: drop a lane-mask phi's unused incoming
/// value on an EXECZ edge, only when its sole consumer masks it with the
/// very same EXEC. ORN2/NAND are true and AND is false irrespective
/// of the old SGPR contents. Graphics Wave64 only; cache-keyed, default off.
fn execz_mask_phi_on() -> bool {
    if crate::emit::graphics_recovery_active() { return true; }
    #[cfg(test)]
    if let Some(on) = TEST_EXECZ_MASK_PHI.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_EXECZ_MASK_PHI"))
}

// The adjacent-clipping extension has a local synthetic proof, but has
// not yet admitted its real target. Keep it independent of the qualified
// EXECZ phi cases until the remaining refusal is resolved.
fn execz_adjacent_clip_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_EXECZ_ADJACENT_CLIP.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_EXECZ_ADJACENT_CLIP"))
}

#[cfg(test)]
thread_local! {
    static TEST_EXECZ_MASK_PHI: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static TEST_EXECZ_ADJACENT_CLIP: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a [`with_per_lane`] translation is running on this thread.
pub(crate) fn per_lane() -> bool {
    PER_LANE.get()
}

/// Only the two previously certified raw branch instructions may use
/// their lane projection. Cloned/rebuilt programs receive no permission.
pub(crate) fn per_lane_scc(i: &Inst) -> bool {
    per_lane() || EXACT_SCC_SPLIT.get().contains(&(i as *const Inst))
}

pub(crate) fn with_exact_scc_split<T>(branches: [&Inst; 2], f: impl FnOnce() -> T) -> T {
    struct Restore([*const Inst; 2]);
    impl Drop for Restore {
        fn drop(&mut self) { EXACT_SCC_SPLIT.set(self.0); }
    }
    let _restore = Restore(EXACT_SCC_SPLIT.replace(branches.map(|i| i as *const Inst)));
    f()
}

/// Runs `f` with the branches on a mask operation's SCC split per lane, each lane by its own
/// bit ([`Structured::wave_scc`] left empty): inexact where an arm runs lanes whose own bit
/// went the other way, but a program whose wave-wide form does not translate is drawn
/// instead of dropped (`emit::emit`).
pub fn with_per_lane<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PER_LANE.set(self.0);
        }
    }
    let _restore = Restore(PER_LANE.replace(true));
    f()
}

/// Builds the per-lane form of `program`.
pub fn structure(program: &Program) -> Result<Structured, ShaderError> {
    structure_wide(program, &HashSet::new())
}

/// [`structure`], with the branches that close the blocks of `wide` kept as the console has
/// them: one decision for the whole wave (`s_cbranch_execz` and `vccz`: taken when no lane's
/// bit is set; `execnz` and `vccnz`: when some lane's is; SCC of a mask operation likewise,
/// [`Structured::wave_any`]), which every lane follows. A lane
/// then learns nothing about its own bit from the way it went, so past such a branch EXEC
/// stays a guard on every vector instruction, as it is on the console. For a console wave
/// run as two host waves, which exchange that decision and can then meet (a group barrier)
/// inside the branch.
pub fn structure_wide(program: &Program, wide: &HashSet<usize>) -> Result<Structured, ShaderError> {
    structure_with_branches(program, wide, &HashSet::new())
}

/// The certified constant-load skips retain their CFG edges, but reaching
/// their body no longer proves that this lane has its own EXEC bit set.
pub(crate) fn structure_load_skips(
    program: &Program,
    skips: &HashSet<usize>,
) -> Result<Structured, ShaderError> {
    structure_with_branches(program, &HashSet::new(), skips)
}

fn structure_with_branches(
    program: &Program,
    wide: &HashSet<usize>,
    load_skips: &HashSet<usize>,
) -> Result<Structured, ShaderError> {
    let mut l = Lanes::new(program)?;
    l.wide = wide.clone();
    l.load_skips = load_skips.clone();
    loop {
        let execs = l.masks_in_order();
        let cond = l.paths()?;
        let (wrong, new_derived) = l.check_joins(&cond);
        if l.b.overflow {
            return Err(TOO_LARGE);
        }
        if wrong.is_empty() && new_derived.is_empty() {
            return l.finish(&execs, &cond);
        }
        l.unresolved.extend(wrong);
        l.derived_phis.extend(new_derived);
        l.reset();
    }
}

/// A lane mask by the values of its low and high dword (both the low one in
/// wave32).
type Key = (Value, Value);

struct Lanes<'a> {
    p: &'a Program,
    order: Vec<usize>,
    /// Reverse-postorder index per block.
    index: Vec<usize>,
    /// Per block, in predecessor order: (block, over its taken edge).
    incoming: Vec<Vec<(usize, bool)>>,
    /// Block and instruction index writing each value.
    defs: Map<Value, (usize, usize)>,
    /// Block and index of each phi value.
    phis: Map<Value, (usize, usize)>,
    /// Mask joins found wrong when resolved to a constant: atoms instead.
    unresolved: HashSet<Value>,
    /// Phi ids whose joins depend on EXEC or VALU results (including along
    /// back edges), carried across resets so their joins stay in `masks`.
    derived_phis: HashSet<Value>,
    b: Bools,
    /// Masks derived from EXEC and VALU results.
    masks: Map<Key, Bool>,
    /// Other values read as masks: constants, uniform selects, opaque ones.
    other: Map<Key, Bool>,
    /// Pairs read as masks that `mask` does not see: carry-ins, and pairs
    /// joins take over back edges.
    seen: Vec<Key>,
    /// For branches: SCC of a mask operation ("some lane is set") as the
    /// lane's own bit.
    scc_lane: Map<Value, Bool>,
    /// Joins resolved to a constant, to check once all edges are known.
    joins: Vec<Join>,
    /// [`Atom::Phi`] joins created in the current pass, resolved in
    /// `check_joins` and exported in `finish`.
    phi_joins: Vec<PhiJoin>,
    phi_join_ids: HashSet<Value>,
    /// Per block: what a lane knows on entry, over forward edges only.
    first: Vec<Bool>,
    /// Per block ending in a branch: when a lane takes it.
    when: Vec<Option<Bool>>,
    /// See [`Structured::active`].
    active: HashSet<Value>,
    /// See [`Structured::wide`].
    wide: HashSet<usize>,
    load_skips: HashSet<usize>,
    /// See [`Structured::wave_scc`].
    wave_scc: HashSet<usize>,
    /// SCC values of [`Self::scc_lane`] that are set when EVERY lane's bit is (`s_cmp_eq` of
    /// two masks: "no lane differs"); the others are set when some lane's is.
    scc_every: HashSet<Value>,
    /// See [`Structured::wave_any`].
    wave_any: Vec<Option<bool>>,
    /// Masks (low dwords) of compares whose operands are all scalar: the same in every lane.
    uniform_masks: HashSet<Value>,
    /// See [`Structured::scc_uniform`].
    scc_uniform: Map<Value, Bool>,
}

/// A mask join taken as `value` in every lane that reaches `block`: each
/// incoming mask held (or failed) on its edge.
struct Join {
    block: usize,
    /// The phi value naming the join.
    id: Value,
    value: bool,
    derived: bool,
    args: Vec<Key>,
}

/// A mask join represented as [`Atom::Phi`], whose incoming edge masks are
/// resolved once every block (including loop back edges) has been visited.
struct PhiJoin {
    block: usize,
    id: Value,
    derived: bool,
    args: Vec<Key>,
}

struct SopMasks {
    dst: Option<(Key, Bool)>,
    exec: Option<(Key, Bool)>,
    /// Some operand derives from EXEC or a VALU result.
    derived: bool,
    /// For branches: SCC ("result is not zero") per lane.
    scc: Option<Bool>,
}

const MAX_ROUNDS: usize = 256;

impl<'a> Lanes<'a> {
    fn new(p: &'a Program) -> Result<Self, ShaderError> {
        let blocks = &p.blocks;
        let order = crate::ir::reverse_postorder(blocks);
        let mut index = vec![usize::MAX; blocks.len()];
        for (i, &b) in order.iter().enumerate() {
            index[b] = i;
        }
        check_reducible(p, &order, &index)?;
        let mut incoming = vec![Vec::new(); blocks.len()];
        let (mut defs, mut phis) = (Map::default(), Map::default());
        for (b, block) in blocks.iter().enumerate() {
            for (k, s) in block.exit.successors().into_iter().enumerate() {
                incoming[s].push((b, k == 0));
            }
            for (i, phi) in block.phis.iter().enumerate() {
                phis.insert(phi.value, (b, i));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, (b, i));
                }
            }
        }
        Ok(Lanes {
            p,
            order,
            index,
            incoming,
            defs,
            phis,
            unresolved: HashSet::new(),
            derived_phis: HashSet::new(),
            b: Bools::new(),
            masks: Map::default(),
            other: Map::default(),
            seen: Vec::new(),
            scc_lane: Map::default(),
            joins: Vec::new(),
            phi_joins: Vec::new(),
            phi_join_ids: HashSet::new(),
            first: vec![Bool::FALSE; blocks.len()],
            when: vec![None; blocks.len()],
            active: HashSet::new(),
            wide: HashSet::new(),
            load_skips: HashSet::new(),
            wave_scc: HashSet::new(),
            scc_every: HashSet::new(),
            wave_any: vec![None; blocks.len()],
            uniform_masks: HashSet::new(),
            scc_uniform: Map::default(),
        })
    }

    fn reset(&mut self) {
        self.b = Bools::new();
        self.masks.clear();
        self.other.clear();
        self.seen.clear();
        self.scc_lane.clear();
        self.scc_every.clear();
        self.uniform_masks.clear();
        self.scc_uniform.clear();
        self.wave_scc.clear();
        self.wave_any.fill(None);
        self.joins.clear();
        self.phi_joins.clear();
        self.phi_join_ids.clear();
        self.first.fill(Bool::FALSE);
        self.when.fill(None);
        self.active.clear();
    }

    /// Lane masks, branch conditions and forward-edge knowledge, block by
    /// block in reverse postorder; returns EXEC at each instruction reading it.
    fn masks_in_order(&mut self) -> Vec<Vec<Option<Bool>>> {
        let p = self.p;
        let input = |reg| p.inputs.iter().find(|i| i.0 == reg).map(|i| i.1);
        if let Some(lo) = input(Reg::S(EXEC)) {
            let hi = if p.wave64 {
                input(Reg::S(EXEC + 1)).unwrap_or(lo)
            } else {
                lo
            };
            self.masks.insert((lo, hi), Bool::TRUE);
            self.active.insert(lo);
        }
        let mut execs: Vec<Vec<Option<Bool>>> =
            p.blocks.iter().map(|b| vec![None; b.insts.len()]).collect();
        for n in 0..self.order.len() {
            let b = self.order[n];
            let mut c = if n == 0 { Bool::TRUE } else { Bool::FALSE };
            for k in 0..self.incoming[b].len() {
                let (q, taken) = self.incoming[b][k];
                if self.index[q] < n {
                    let e = self.edge(self.first[q], q, taken);
                    c = self.b.or(c, e);
                }
            }
            self.first[b] = c;
            // EXEC joined at the block's entry holds the lanes that arrive.
            for phi in &p.blocks[b].phis {
                if phi.reg == Reg::S(EXEC) {
                    self.active.insert(phi.value);
                }
            }
            // EXEC where known in this block (read or written so far).
            let mut now = None;
            for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                if inst.read(Reg::S(EXEC)).is_some() {
                    let e = self.exec(inst);
                    execs[b][i] = Some(e);
                    now = Some(e);
                }
                self.step(inst, now);
                if let Some(k) = self.key(|r| inst.write(r), EXEC) {
                    now = self.masks.get(&k).or(self.other.get(&k)).copied();
                }
            }
            if let Exit::Branch { .. } = p.blocks[b].exit
                && let Some(last) = p.blocks[b].insts.last()
            {
                self.when[b] = Some(self.branch(last));
                self.wave_any[b] = self.wave_kind(last);
                if scc_wave_on()
                    && !per_lane_scc(last)
                    && matches!(last.name(), "s_cbranch_scc0" | "s_cbranch_scc1")
                    && let Some(scc) = last.read(Reg::Scc)
                    && self.scc_lane.contains_key(&scc)
                    && !self.scc_every.contains(&scc)
                    && let Some(&(writer, index)) = self.defs.get(&scc)
                    && p.blocks[writer].insts[index].write(Reg::S(EXEC)).is_none()
                {
                    self.wave_scc.insert(b);
                }
            }
        }
        execs
    }

    /// `c` narrowed by the branch at the end of `q` towards one successor.
    fn edge(&mut self, c: Bool, q: usize, taken: bool) -> Bool {
        if self.wide.contains(&q) || self.wave_scc.contains(&q) || self.load_skips.contains(&q) {
            // the wave's decision: it says nothing about this lane's own bit
            return c;
        }
        match self.when[q] {
            Some(w) if taken => self.b.and(c, w),
            Some(w) => {
                let nw = self.b.not(w);
                self.b.and(c, nw)
            }
            None => c,
        }
    }

    /// Joins whose constant fails on some edge, and joins that need another
    /// pass because a later edge turned out to derive from EXEC or VALU.
    fn check_joins(&mut self, cond: &[Bool]) -> (Vec<Value>, Vec<Value>) {
        let mut wrong = Vec::new();
        let mut new_derived = Vec::new();
        let mut seen_derived = HashSet::new();
        let mut j = 0;
        let mut p = 0;
        // Checking an argument can resolve another join; it is checked too.
        while j < self.joins.len() || p < self.phi_joins.len() {
            while j < self.joins.len() {
                let (block, id, value, was_derived) = (
                    self.joins[j].block,
                    self.joins[j].id,
                    self.joins[j].value,
                    self.joins[j].derived,
                );
                let mut failed = false;
                for (n, a) in self.joins[j].args.clone().into_iter().enumerate() {
                    let (q, taken) = self.incoming[block][n];
                    let e = self.edge(cond[q], q, taken);
                    let (mut m, d) = self.mask(a);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&id)
                        && seen_derived.insert(id)
                    {
                        new_derived.push(id);
                    }
                    if !value {
                        m = self.b.not(m);
                    }
                    if !failed && !self.b.implies(e, m) {
                        wrong.push(id);
                        failed = true;
                    }
                }
                j += 1;
            }
            while p < self.phi_joins.len() {
                let (id, was_derived) = (self.phi_joins[p].id, self.phi_joins[p].derived);
                for a in self.phi_joins[p].args.clone() {
                    let (_, d) = self.mask(a);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&id)
                        && seen_derived.insert(id)
                    {
                        new_derived.push(id);
                    }
                }
                p += 1;
            }
        }
        (wrong, new_derived)
    }

    /// Prove that a pair is the same raw value through bit-exact copies
    /// and phis whose every incoming pair is identical. Do not use
    /// edge-conditioned BDD equality: a host lane may skip a body that
    /// a native wave executes, and a restored EXEC could re-enable it.
    fn execz_same_pair(&self, value: Key, target: Key, fuel: &mut usize) -> bool {
        if value == target {
            return true;
        }
        if *fuel == 0 {
            return false;
        }
        *fuel -= 1;
        let lo = self.phis.get(&value.0).copied();
        let hi = self.phis.get(&value.1).copied();
        let block = match (lo, hi) {
            (Some((a, _)), Some((b, _))) if a != b => return false,
            (Some((b, _)), _) | (_, Some((b, _))) => Some(b),
            _ => None,
        };
        if let Some(b) = block {
            let block = &self.p.blocks[b];
            let arg = |phi: Option<(usize, usize)>, own: Value, n: usize| {
                phi.map_or(own, |(_, i)| block.phis[i].args[n])
            };
            // Refuse loop-carried equality: an identical SSA name can refer
            // to a different dynamic iteration on a back edge.
            return !block.preds.is_empty()
                && block.preds.iter().all(|&q| self.index[q] < self.index[b])
                && (0..block.preds.len()).all(|n| {
                self.execz_same_pair(
                    (arg(lo, value.0, n), arg(hi, value.1, n)), target, fuel)
            });
        }
        let Some(&(b, i)) = self.defs.get(&value.0) else { return false; };
        if self.defs.get(&value.1) != Some(&(b, i)) {
            return false;
        }
        let inst = &self.p.blocks[b].insts[i];
        let Fields::Sop { dst: Some(Operand::Scalar { code: dst, .. }), src, .. }
            = &inst.fields else { return false; };
        if self.key(|r| inst.write(r), *dst) != Some(value) {
            return false;
        }
        let source = match (inst.name(), src.as_slice()) {
            ("s_mov_b64", [Operand::Scalar { code, .. }]) if *code != NULL => {
                self.key(|r| inst.read(r), *code)
            }
            // Only the saved SGPR destination, not the new EXEC result.
            ("s_and_saveexec_b64", [_]) if *dst != EXEC && *dst != NULL => {
                self.key(|r| inst.read(r), EXEC)
            }
            _ => None,
        };
        source.is_some_and(|k| self.execz_same_pair(k, target, fuel))
    }

    /// The raw paired phi is used only by ORN2(M, EXEC), AND(M, EXEC),
    /// or NAND(M, EXEC)
    /// in the join, optionally after independent scalar loads and waits.
    /// A direct taken EXECZ edge tests that exact EXEC pair; its result is
    /// therefore independent of M, even when M is ordinary scalar data.
    /// The phi itself is not a numeric value we are free to change elsewhere.
    fn execz_dead_mask_edge(&self, pj: &PhiJoin) -> Option<usize> {
        if !self.p.graphics || !self.p.wave64 || !execz_mask_phi_on() {
            return None;
        }
        let join = &self.p.blocks[pj.block];
        let (use_i, use_inst) = join.insts.iter().enumerate()
            .find(|(_, inst)| inst.reads.iter().any(|&(_, v)| v == pj.id))?;
        // A preceding scalar AND may clip another saved mask at this same
        // join. It neither changes EXEC nor observes the phi being proved
        // (the complete raw-use check below excludes that). Its SCC and
        // result are left to ordinary lowering.
        if join.insts[..use_i].iter().any(|inst| {
            let prior_clip = execz_adjacent_clip_on() && inst.name() == "s_and_b64"
                && matches!(&inst.fields, Fields::Sop {
                    dst: Some(Operand::Scalar { code, dwords: 2 }), src, ..
                } if *code < 105
                    && matches!(src.as_slice(),
                        [Operand::Scalar { code: EXEC, dwords: 2 }, Operand::Scalar { .. }]
                        | [Operand::Scalar { .. }, Operand::Scalar { code: EXEC, dwords: 2 }]));
            inst.write(Reg::S(EXEC)).is_some()
                || inst.write(Reg::S(EXEC + 1)).is_some()
                || !(matches!(&inst.fields, Fields::Smem { .. })
                    && inst.name().starts_with("s_load_dword")
                    || matches!(inst.name(), "s_clause" | "s_waitcnt" | "s_nop")
                    || prior_clip)
        }) {
            return None;
        }
        let Fields::Sop { src, .. } = &use_inst.fields else {
            return None;
        };
        let [Operand::Scalar { code: a, .. }, Operand::Scalar { code: b, .. }] = src.as_slice() else {
            return None;
        };
        let code = match (use_inst.name(), *a, *b) {
            ("s_orn2_b64" | "s_and_b64" | "s_nand_b64", _, EXEC) => a,
            ("s_and_b64" | "s_nand_b64", EXEC, _) => b,
            _ => return None,
        };
        if *code == EXEC || *code == NULL {
            return None;
        }
        let pair = self.key(|r| use_inst.read(r), *code)?;
        let exec = self.key(|r| use_inst.read(r), EXEC)?;
        if pair.0 != pj.id || pair.0 == pair.1 {
            return None;
        }
        let &(lb, li) = self.phis.get(&pair.0)?;
        let &(hb, hi) = self.phis.get(&pair.1)?;
        if lb != pj.block || hb != pj.block {
            return None;
        }
        let (lo, hi) = (&join.phis[li], &join.phis[hi]);
        if lo.reg != Reg::S(*code) || hi.reg != Reg::S(code.checked_add(1)?) {
            return None;
        }
        if lo.args.len() != pj.args.len() || hi.args.len() != pj.args.len()
            || lo.args.iter().zip(&hi.args).zip(&pj.args).any(|((&l, &h), &a)| (l, h) != a)
        {
            return None;
        }
        // Use raw SSA identity, including preservation reads and both words.
        // No phi, other instruction, or numeric use can observe the substitution.
        for (b, block) in self.p.blocks.iter().enumerate() {
            if block.phis.iter().any(|phi| phi.args.iter().any(|v| *v == pair.0 || *v == pair.1)) {
                return None;
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if (b, i) != (pj.block, use_i)
                    && inst.reads.iter().any(|&(_, v)| v == pair.0 || v == pair.1)
                {
                    return None;
                }
            }
        }
        let mut edge = None;
        for (n, &(q, taken)) in self.incoming[pj.block].iter().enumerate() {
            if !taken || self.index[q] >= self.index[pj.block] || self.wide.contains(&q)
                || self.wave_scc.contains(&q) || self.load_skips.contains(&q)
            {
                continue;
            }
            let from = &self.p.blocks[q];
            let last = from.insts.last()?;
            if matches!(from.exit, Exit::Branch { taken, .. } if taken == pj.block)
                && last.name() == "s_cbranch_execz"
                && self.key(|r| last.read(r), EXEC).is_some_and(|tested| {
                    self.execz_same_pair(exec, tested, &mut 128)
                })
            {
                // Keep the rule single-edge. Other incoming paths are left intact.
                if edge.replace(n).is_some() {
                    return None;
                }
            }
        }
        edge
    }

    fn finish(
        mut self,
        execs: &[Vec<Option<Bool>>],
        cond: &[Bool],
    ) -> Result<Structured, ShaderError> {
        let phi_joins = std::mem::take(&mut self.phi_joins);
        let mut phi_masks = HashMap::with_capacity(phi_joins.len());
        for pj in phi_joins {
            let dead = self.execz_dead_mask_edge(&pj);
            let incoming: Vec<Bool> = pj
                .args
                .iter()
                .copied()
                .enumerate()
                .map(|(n, a)| {
                    let (q, taken) = self.incoming[pj.block][n];
                    let e = self.edge(cond[q], q, taken);
                    let m = self.mask(a).0;
                    if dead == Some(n)
                        && self.b.support(m).iter().any(|a| matches!(a, Atom::Opaque(_)))
                    {
                        // ORN2, NAND or AND uses the same EXEC, so choosing false for this
                        // otherwise unmaterializable incoming bit changes no
                        // result, including in a lane-local host EXECZ split.
                        Bool::FALSE
                    } else {
                        self.b.given(m, e)
                    }
                })
                .collect();
            phi_masks.insert(pj.id, incoming);
        }
        let blocks = &self.p.blocks;
        let b = &mut self.b;
        let guards = blocks
            .iter()
            .enumerate()
            .map(|(n, block)| {
                // Reachability is fixed within the block. Vector instructions
                // with the same EXEC therefore need the same guard.
                let mut last_guard = None;
                block
                    .insts
                    .iter()
                    .zip(&execs[n])
                    .map(|(inst, exec)| match (exec, &inst.fields) {
                        (None, _)
                        | (_, Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }) => {
                            None
                        }
                        (&Some(e), _) => {
                            if let Some((prev, guard)) = last_guard
                                && prev == e
                            {
                                return guard;
                            }
                            let guard = (!b.implies(cond[n], e)).then(|| b.given(e, cond[n]));
                            last_guard = Some((e, guard));
                            guard
                        }
                    })
                    .collect()
            })
            .collect();
        let exits = blocks
            .iter()
            .enumerate()
            .map(|(n, block)| match block.exit {
                Exit::Jump(t) => LaneExit::Jump(t),
                Exit::End => LaneExit::End,
                Exit::Indirect => LaneExit::Indirect,
                Exit::Branch { taken, not_taken } => LaneExit::Branch {
                    when: b.given(self.when[n].unwrap_or(Bool::FALSE), cond[n]),
                    taken,
                    not_taken,
                },
            })
            .collect();
        if self.b.overflow {
            return Err(TOO_LARGE);
        }
        // Exports go by low dword. A low dword read with two high dwords
        // (one rewritten alone) names no one mask: it is left out, so
        // lowering refuses what reads it instead of taking the other
        // pair's lanes 32-63. Not where the low dword holds a number: see
        // the shortcut in `mask`.
        let (mut high, mut split) = (Map::default(), HashSet::new());
        let keys = self.masks.keys().chain(self.other.keys());
        for &(lo, hi) in keys.chain(&self.seen) {
            if *high.entry(lo).or_insert(hi) != hi {
                split.insert(lo);
            }
        }
        self.masks.retain(|k, _| !split.contains(&k.0));
        self.active.retain(|lo| !split.contains(lo));
        let mask_at = mask_restrict::collect(self.p, cond, &self.masks, &mut self.b);
        Ok(Structured {
            masks: self.masks.iter().map(|(&(lo, _), &m)| (lo, m)).collect(),
            highs: self
                .masks
                .keys()
                .filter(|(lo, hi)| lo != hi)
                .map(|&(lo, hi)| (hi, lo))
                .collect(),
            paired_masks: if self.p.wave64 { self.masks } else { Map::default() },
            mask_at,
            active: self.active,
            wide: self.wide,
            load_skips: self.load_skips,
            wave_scc: self.wave_scc,
            wave_any: self.wave_any,
            scc_some: self
                .scc_lane
                .iter()
                .filter(|(scc, _)| !self.scc_every.contains(scc))
                .map(|(&scc, &m)| (scc, m))
                .collect(),
            scc_uniform: self.scc_uniform.iter().map(|(&scc, &m)| (scc, m)).collect(),
            phi_masks,
            bools: self.b,
            exits,
            guards,
            reach: cond.to_vec(),
        })
    }

    fn key(&self, value: impl Fn(Reg) -> Option<Value>, code: u8) -> Option<Key> {
        let lo = value(Reg::S(code))?;
        let hi = if self.p.wave64 {
            value(Reg::S(code + 1))?
        } else {
            lo
        };
        Some((lo, hi))
    }

    fn born(&self, v: Value) -> usize {
        match (self.defs.get(&v), self.phis.get(&v)) {
            (Some(&(b, _)), _) | (_, Some(&(b, _))) => self.index[b],
            _ => 0,
        }
    }

    fn exec(&mut self, inst: &Inst) -> Bool {
        match self.key(|r| inst.read(r), EXEC) {
            Some(k) => self.mask(k).0,
            None => Bool::TRUE,
        }
    }

    /// The mask a value pair holds, and whether it derives from EXEC or a
    /// VALU result.
    fn mask(&mut self, k: Key) -> (Bool, bool) {
        if let Some(&m) = self.masks.get(&k) {
            return (m, true);
        }
        if let Some(&m) = self.other.get(&k) {
            return (m, false);
        }
        // A scalar pair can be parked in two VGPR lanes and restored one
        // dword at a time. The spill pass turns these into scalar moves.
        // Recover the original lane predicate only when the two words
        // still come from the same known mask, in their original order.
        if self.p.wave64 {
            let source = (self.move_source(k.0), self.move_source(k.1));
            if source != k && let Some(&m) = self.masks.get(&source) {
                self.masks.insert(k, m);
                return (m, true);
            }
        }
        let p = self.p;
        let (m, derived) = match self.join(k) {
            Some(join) => join,
            None => {
                let (lo, hi) = (self.defs.get(&k.0).copied(), self.defs.get(&k.1).copied());
                let def = |d: Option<(usize, usize)>| d.map(|(b, i)| &p.blocks[b].insts[i]);
                // What an EXEC write the pass does not follow leaves there.
                let exec_write = |d: Option<(usize, usize)>, v: Value| {
                    def(d).is_some_and(|i| {
                        i.write(Reg::S(EXEC)) == Some(v) || i.write(Reg::S(EXEC + 1)) == Some(v)
                    })
                };
                let (m, derived) = match (lo, hi) {
                    (Some(at), Some(hi)) if at == hi => {
                        let m = def(lo)
                            .and_then(|i| self.sop(i))
                            .and_then(|r| r.dst)
                            .map(|d| d.1);
                        (m, exec_write(lo, k.0) || exec_write(Some(hi), k.1))
                    }
                    // `VICTORY_WAVE_RECOVER=1`: the halves written apart by two adjacent
                    // dword moves are the mask of the pair they copy, if that is known
                    // (and not an opaque value, which would only name the low dword).
                    _ if crate::ir::wave_recover() => {
                        let copied = self.moved_pair(k).and_then(|source| {
                            let (m, derived) = self.mask(source);
                            self.b
                                .support(m)
                                .iter()
                                .all(|a| !matches!(a, Atom::Opaque(_)))
                                .then_some((m, derived))
                        });
                        copied.map_or_else(
                            || (None, exec_write(lo, k.0) || exec_write(hi, k.1)),
                            |(m, derived)| (Some(m), derived),
                        )
                    }
                    _ => (None, exec_write(lo, k.0) || exec_write(hi, k.1)),
                };
                // shortcut: the atom names the pair by its low dword, and
                // lowering takes the high dword written beside it. For halves
                // written apart (two `s_mov_b32`) lanes 32-63 are wrong unless
                // lowering has no value for the low dword (EXEC, compares)
                // and refuses. Give the atom both dwords when such code
                // turns up.
                let m = m.unwrap_or_else(|| {
                    let born = self.born(k.0);
                    self.b.atom(Atom::Opaque(k.0), born)
                });
                (m, derived)
            }
        };
        let cache = if derived {
            &mut self.masks
        } else {
            &mut self.other
        };
        cache.insert(k, m);
        (m, derived)
    }

    /// The source pair of two adjacent dword moves in one block.
    fn moved_pair(&self, k: Key) -> Option<Key> {
        let moved = |v| {
            let &(b, i) = self.defs.get(&v)?;
            let inst = &self.p.blocks[b].insts[i];
            if inst.name() != "s_mov_b32" {
                return None;
            }
            let Fields::Sop {
                dst: Some(Operand::Scalar { code: dst, .. }),
                src,
                ..
            } = &inst.fields
            else {
                return None;
            };
            let [Operand::Scalar { code: src, .. }] = src.as_slice() else {
                return None;
            };
            if inst.write(Reg::S(*dst)) != Some(v) {
                return None;
            }
            Some((b, *dst, *src, inst.read(Reg::S(*src))?))
        };
        let (lb, ld, ls, lv) = moved(k.0)?;
        let (hb, hd, hs, hv) = moved(k.1)?;
        (lb == hb && ld.checked_add(1) == Some(hd) && ls.checked_add(1) == Some(hs))
            .then_some((lv, hv))
    }

    fn move_source(&self, mut value: Value) -> Value {
        while let Some(&(b, i)) = self.defs.get(&value) {
            let inst = &self.p.blocks[b].insts[i];
            let [(Reg::S(_), source)] = inst.reads.as_slice() else {
                break;
            };
            if inst.name() != "s_mov_b32" {
                break;
            }
            value = *source;
        }
        value
    }

    /// A mask joined by phis at a block entry, and whether a mask coming in
    /// on a forward edge derives from EXEC or a VALU result. Where every
    /// lane arriving so far has the incoming mask set (or clear), the join
    /// is that constant, for a lane can only read it after arriving.
    fn join(&mut self, k: Key) -> Option<(Bool, bool)> {
        let p = self.p;
        let (lo, hi) = (self.phis.get(&k.0).copied(), self.phis.get(&k.1).copied());
        let block = match (lo, hi) {
            (Some((a, _)), Some((b, _))) if a != b => return None,
            (Some((b, _)), _) | (_, Some((b, _))) => b,
            _ => return None,
        };
        let target = &p.blocks[block];
        let arg = |phi: Option<(usize, usize)>, own: Value, n: usize| {
            phi.map_or(own, |(_, i)| target.phis[i].args[n])
        };
        let args: Vec<Key> = (0..target.preds.len())
            .map(|n| (arg(lo, k.0, n), arg(hi, k.1, n)))
            .collect();
        let id = lo.map_or(k.1, |_| k.0);
        let mut derived = self.derived_phis.contains(&id);
        // (edge condition, mask) per forward edge; back edges come later.
        let mut forward = Vec::new();
        for (n, &a) in args.iter().enumerate() {
            let (q, taken) = self.incoming[block][n];
            if self.index[q] < self.index[block] {
                let (m, d) = self.mask(a);
                derived |= d;
                let e = self.edge(self.first[q], q, taken);
                forward.push((e, m));
            } else {
                self.seen.push(a);
            }
        }
        if forward.len() == args.len()
            && let Some(&(_, m)) = forward.first()
            && forward.iter().all(|f| f.1 == m)
        {
            return Some((m, derived));
        }
        if !self.unresolved.contains(&id) {
            for value in [true, false] {
                let b = &mut self.b;
                let holds = forward.iter().all(|&(e, m)| {
                    let m = if value { m } else { b.not(m) };
                    b.implies(e, m)
                });
                if holds {
                    self.joins.push(Join {
                        block,
                        id,
                        value,
                        derived,
                        args,
                    });
                    let m = if value { Bool::TRUE } else { Bool::FALSE };
                    return Some((m, derived));
                }
            }
        }
        if self.phi_join_ids.insert(id) {
            self.phi_joins.push(PhiJoin {
                block,
                id,
                derived,
                args,
            });
        }
        let born = self.index[block];
        Some((self.b.atom(Atom::Phi(id), born), derived))
    }

    fn operand(&mut self, inst: &Inst, op: &Operand) -> Option<(Bool, bool)> {
        let wave64 = self.p.wave64;
        let constant = |b: &mut Bools, v: u64| {
            let v = if wave64 { v } else { v & 0xFFFF_FFFF };
            match v {
                0 => Bool::FALSE,
                _ if v == u64::MAX >> (32 * u8::from(!wave64)) => Bool::TRUE,
                _ => b.atom(Atom::Constant(v), 0),
            }
        };
        Some(match *op {
            Operand::Scalar { code, .. } if code != NULL => {
                let k = self.key(|r| inst.read(r), code)?;
                self.mask(k)
            }
            Operand::Const(c @ 128..=208) => {
                let v = if c <= 192 {
                    i64::from(c) - 128
                } else {
                    192 - i64::from(c)
                };
                (constant(&mut self.b, v as u64), false)
            }
            Operand::Literal(x) => (constant(&mut self.b, u64::from(x)), false),
            _ => return None,
        })
    }

    /// Whether the scalar operand `op` of `inst` may hold what `s_bfe` read out of a number: that
    /// register, or a join of it with something else. A skip over the read (`s_cbranch_execz`)
    /// joins it with what the register held before, often a saved EXEC; the join is still a
    /// number where it was read, and a compare of it with 0 asks the number, for every lane
    /// alike. Taken as a mask it asked for the lane's own bit, which only lane 0 has of a flag.
    fn may_hold_bit_field(&self, inst: &Inst, op: &Operand) -> bool {
        let Operand::Scalar { code, .. } = *op else {
            return false;
        };
        let Some(value) = inst.read(Reg::S(code)) else {
            return false;
        };
        let (mut seen, mut work) = (HashSet::new(), vec![value]);
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            if let Some(&(b, i)) = self.phis.get(&v) {
                work.extend(self.p.blocks[b].phis[i].args.iter().copied());
            } else if self.defs.get(&v).is_some_and(|&(b, i)| self.p.blocks[b].insts[i].name().starts_with("s_bfe_")) {
                return true;
            }
        }
        false
    }

    /// Lane-mask meaning of a lane-width scalar operation.
    fn sop(&mut self, inst: &Inst) -> Option<SopMasks> {
        let Fields::Sop { dst, src, .. } = &inst.fields else {
            return None;
        };
        let width = if self.p.wave64 { "_b64" } else { "_b32" };
        let op = inst.name().strip_prefix("s_")?.strip_suffix(width)?;
        let dst = match dst {
            Some(Operand::Scalar { code, .. }) if *code != NULL => {
                self.key(|r| inst.write(r), *code)
            }
            _ => None,
        };
        let exec_out = self.key(|r| inst.write(r), EXEC);
        let (save, f) = match (op.strip_suffix("_saveexec"), op.strip_suffix("_wrexec")) {
            (Some(f), _) => (Some(true), f),
            (_, Some(f)) => (Some(false), f),
            _ => (None, op),
        };
        let mut derived = exec_out.is_some() || save.is_some();
        let mut arg = |n: usize, l: &mut Self| {
            let (m, d) = l.operand(inst, src.get(n)?)?;
            derived |= d;
            Some(m)
        };
        if let Some(saveexec) = save {
            let s = arg(0, self)?;
            let exec = self.exec(inst);
            let new = self.combine(f, s, exec)?;
            let saved = if saveexec { exec } else { new };
            return Some(SopMasks {
                dst: dst.map(|d| (d, saved)),
                exec: exec_out.map(|e| (e, new)),
                derived,
                scc: Some(new),
            });
        }
        let (result, scc) = match op {
            "mov" => (arg(0, self)?, None),
            "not" => {
                let a = arg(0, self)?;
                let r = self.b.not(a);
                (r, Some(r))
            }
            "wqm" => {
                let a = arg(0, self)?;
                let lo = dst.or(exec_out)?.0;
                let born = self.born(lo);
                let q = self.b.atom(Atom::Quad(lo), born);
                let r = self.b.or(a, q);
                (r, Some(r))
            }
            "cselect" => {
                let (a, c) = (arg(0, self)?, arg(1, self)?);
                let scc = inst.read(Reg::Scc)?;
                if self.clear_after_loop(scc) {
                    (c, None)
                } else {
                    let born = self.born(scc);
                    let u = self.b.atom(Atom::Uniform(scc), born);
                    (self.b.ite(u, a, c), None)
                }
            }
            _ => {
                let (a, c) = (arg(0, self)?, arg(1, self)?);
                let r = self.combine(op, a, c)?;
                (r, Some(r))
            }
        };
        Some(SopMasks {
            dst: dst.map(|d| (d, result)),
            exec: exec_out.map(|e| (e, result)),
            derived,
            scc,
        })
    }

    /// Whether SCC value `scc` is clear wherever it is read: the instruction before an
    /// `s_cbranch_execnz` that closes a loop wrote it as "the EXEC it leaves is not
    /// empty" (`s_andn2_wrexec`, say), and the wave leaves `do { .. } while (EXEC)`
    /// with EXEC empty. A read inside the loop or behind another way out of it sees a
    /// join of this value, not the value itself.
    fn clear_after_loop(&self, scc: Value) -> bool {
        let Some(&(b, i)) = self.defs.get(&scc) else {
            return false;
        };
        let block = &self.p.blocks[b];
        let (Some(writer), Some(last)) = (block.insts.get(i), block.insts.last()) else {
            return false;
        };
        let exec = writer.write(Reg::S(EXEC));
        let back = match block.exit {
            Exit::Branch { taken, .. } => self.index[taken] <= self.index[b],
            _ => false,
        };
        back && i + 2 == block.insts.len()
            && exec.is_some()
            && last.name() == "s_cbranch_execnz"
            && last.read(Reg::S(EXEC)) == exec
            && (!self.p.wave64 || last.read(Reg::S(EXEC + 1)) == writer.write(Reg::S(EXEC + 1)))
    }

    fn combine(&mut self, f: &str, a: Bool, c: Bool) -> Option<Bool> {
        let b = &mut self.b;
        Some(match f {
            "and" => b.and(a, c),
            "or" => b.or(a, c),
            "xor" => b.xor(a, c),
            "andn2" => {
                let nc = b.not(c);
                b.and(a, nc)
            }
            "orn2" => {
                let nc = b.not(c);
                b.or(a, nc)
            }
            "andn1" => {
                let na = b.not(a);
                b.and(na, c)
            }
            "orn1" => {
                let na = b.not(a);
                b.or(na, c)
            }
            "nand" => {
                let r = b.and(a, c);
                b.not(r)
            }
            "nor" => {
                let r = b.or(a, c);
                b.not(r)
            }
            "xnor" => {
                let r = b.xor(a, c);
                b.not(r)
            }
            _ => return None,
        })
    }

    /// Records the masks `inst` defines; `exec` is EXEC there, if known.
    fn step(&mut self, inst: &Inst, exec: Option<Bool>) {
        let name = inst.name();
        match &inst.fields {
            Fields::Sop { src, .. } => {
                let mut takes_mask = false;
                for s in src {
                    if let Operand::Scalar { code, .. } = *s
                        && code != NULL
                        && let Some(k) = self.key(|r| inst.read(r), code)
                    {
                        let phi = self.phis.contains_key(&k.0) || self.phis.contains_key(&k.1);
                        takes_mask |= self.masks.contains_key(&k) || phi && self.mask(k).1;
                    }
                }
                let touches_exec =
                    inst.write(Reg::S(EXEC)).is_some() || inst.read(Reg::S(EXEC)).is_some();
                // `VICTORY_SHADER_MASK_SELECT=1`: a select between two constants on SCC.
                let width = if self.p.wave64 { "_b64" } else { "_b32" };
                let flag = mask_select_on()
                    && self.p.graphics
                    && name.strip_prefix("s_cselect").is_some_and(|w| w == width)
                    && src.iter().all(|s| matches!(s, Operand::Const(128 | 193)));
                if (takes_mask || touches_exec || flag)
                    && let Some(r) = self.sop(inst).filter(|r| r.derived || flag)
                {
                    for (k, m) in r.dst.into_iter().chain(r.exec) {
                        self.masks.insert(k, m);
                        // EXEC itself holds the lanes that run here.
                        if r.exec.is_some_and(|e| e.0 == k)
                            || exec.is_some_and(|e| self.b.implies(m, e))
                        {
                            self.active.insert(k.0);
                        }
                    }
                    if let (Some(scc), Some(m)) = (inst.write(Reg::Scc), r.scc) {
                        self.scc_lane.insert(scc, m);
                        // a result of EXEC and of scalar-operand compares alone: no lane
                        // that runs here differs from another
                        let alike = src.iter().all(|s| match *s {
                            Operand::Scalar { code, .. } if code == EXEC => true,
                            Operand::Scalar { code, .. } => {
                                code != NULL
                                    && self.key(|r| inst.read(r), code).is_some_and(|k| self.uniform_masks.contains(&k.0))
                            }
                            _ => false,
                        });
                        let e = exec.unwrap_or(Bool::TRUE);
                        if alike && self.b.implies(m, e) {
                            let own = self.b.given(m, e);
                            self.scc_uniform.insert(scc, own);
                        }
                    }
                }
                // `s_cmp_eq/lg` of a mask: "no lane differs" per lane.
                let width = if self.p.wave64 { "64" } else { "32" };
                if takes_mask
                    && !src.iter().any(|s| self.may_hold_bit_field(inst, s))
                    && let (Some(rest), Some(scc)) =
                        (name.strip_prefix("s_cmp_"), inst.write(Reg::Scc))
                    && rest
                        .strip_suffix(width)
                        .is_some_and(|r| r == "eq_u" || r == "lg_u")
                    && let [a, c] = &src[..]
                    && let (Some((a, _)), Some((c, _))) =
                        (self.operand(inst, a), self.operand(inst, c))
                {
                    let ne = self.b.xor(a, c);
                    let m = if rest.starts_with("eq") {
                        self.b.not(ne)
                    } else {
                        ne
                    };
                    self.scc_lane.insert(scc, m);
                    if rest.starts_with("eq") {
                        self.scc_every.insert(scc);
                    }
                }
                // `s_bcnt1` of a mask every running lane sees alike (EXEC under a scalar
                // condition, or EXEC itself): its SCC, "some lane is set", is each lane's own
                // bit. A branch on it then reads no ballot.
                if takes_mask
                    && name.starts_with("s_bcnt1_i32_b")
                    && let Some(scc) = inst.write(Reg::Scc)
                    && let [a] = &src[..]
                    && let Some((m, true)) = self.operand(inst, a)
                {
                    let e = exec.unwrap_or(Bool::TRUE);
                    let own = self.b.given(m, e);
                    if self.b.implies(m, e)
                        && self.b.support(own).iter().all(|a| matches!(a, Atom::Uniform(_)))
                    {
                        self.scc_lane.insert(scc, own);
                    }
                }
            }
            Fields::Valu(v) => {
                let exec = self.exec(inst);
                let lane = |l: &mut Self, k: Key| {
                    let born = l.born(k.0);
                    let a = l.b.atom(Atom::Lane(k.0), born);
                    let m = l.b.and(exec, a);
                    l.masks.insert(k, m);
                    l.active.insert(k.0);
                };
                // A select reads a mask nothing else may: a join of compare
                // results is resolved here, as for EXEC. A carry-in is only
                // recorded for `finish`: resolving its join would turn a
                // refusal into a per-lane phi, wrong after a divergent branch.
                if (name == "v_cndmask_b32" || name.contains("_co_ci_"))
                    && let Some(&Operand::Scalar { code, .. }) = v.src.get(2)
                    && code != NULL
                    && let Some(k) = self.key(|r| inst.read(r), code)
                {
                    if name == "v_cndmask_b32" {
                        self.mask(k);
                    } else {
                        self.seen.push(k);
                    }
                }
                if matches!(name, "v_div_fmas_f32" | "v_div_fmas_f64")
                    && let Some(k) = self.key(|r| inst.read(r), VCC)
                {
                    self.mask(k);
                }
                if name.starts_with("v_cmpx") {
                    if let Some(k) = self.key(|r| inst.write(r), EXEC) {
                        lane(self, k);
                    }
                } else {
                    let compare = v.dst.filter(|_| name.starts_with("v_cmp"));
                    for op in compare.iter().chain(&v.carry) {
                        if let Operand::Scalar { code, .. } = *op
                            && let Some(k) = self.key(|r| inst.write(r), code)
                        {
                            lane(self, k);
                            if compare.is_some() && !v.src.iter().any(|s| matches!(s, Operand::Vector { .. })) && v.dpp.is_none() {
                                self.uniform_masks.insert(k.0);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The per-lane condition under which a block's closing branch is taken.
    /// How the console decides the branch `inst` on a lane mask, in terms of the lanes' own
    /// `when` ([`Self::branch`]): taken when some lane's holds (`true`) or when every lane's
    /// does (`false`). `execnz`/`vccnz` ask for some set bit, `execz`/`vccz` for none; SCC
    /// of a mask operation is "some lane's bit is set", SCC of `s_cmp_eq` of two masks is
    /// "every lane's is" ([`Self::scc_every`]), and `scc0` branches on the opposite. None
    /// for a branch on a scalar condition.
    fn wave_kind(&self, inst: &Inst) -> Option<bool> {
        match inst.name() {
            "s_cbranch_execnz" | "s_cbranch_vccnz" => Some(true),
            "s_cbranch_execz" | "s_cbranch_vccz" => Some(false),
            n @ ("s_cbranch_scc0" | "s_cbranch_scc1") => {
                let scc = inst.read(Reg::Scc)?;
                self.scc_lane.get(&scc)?;
                // set: SCC is 1 when some lane's bit is set (every lane's, for a compare)
                let every = self.scc_every.contains(&scc);
                Some((n == "s_cbranch_scc1") != every)
            }
            _ => None,
        }
    }

    fn branch(&mut self, inst: &Inst) -> Bool {
        let exec = self.exec(inst);
        match inst.name() {
            "s_cbranch_execz" => self.b.not(exec),
            "s_cbranch_execnz" => exec,
            n @ ("s_cbranch_vccz" | "s_cbranch_vccnz") => {
                let vcc = match self.key(|r| inst.read(r), VCC) {
                    Some(k) => self.mask(k).0,
                    None => Bool::FALSE,
                };
                let any = self.b.and(vcc, exec);
                if n.ends_with("nz") {
                    any
                } else {
                    self.b.not(any)
                }
            }
            n => {
                let Some(scc) = inst.read(Reg::Scc) else {
                    return Bool::FALSE;
                };
                let set = match self.scc_lane.get(&scc) {
                    Some(&m) => m,
                    None => {
                        let born = self.born(scc);
                        self.b.atom(Atom::Uniform(scc), born)
                    }
                };
                if n == "s_cbranch_scc1" {
                    set
                } else {
                    self.b.not(set)
                }
            }
        }
    }

    /// What a lane knows on entering each block, to a fixpoint. A loop
    /// header forgets what the back edge says about atoms the loop redefines.
    fn paths(&mut self) -> Result<Vec<Bool>, ShaderError> {
        let n = self.p.blocks.len();
        let mut cond = vec![Bool::FALSE; n];
        if let Some(&entry) = self.order.first() {
            cond[entry] = Bool::TRUE;
        }
        for _ in 0..MAX_ROUNDS {
            let mut changed = false;
            for i in 1..self.order.len() {
                let s = self.order[i];
                let mut c = Bool::FALSE;
                for k in 0..self.incoming[s].len() {
                    let (q, taken) = self.incoming[s][k];
                    let mut e = self.edge(cond[q], q, taken);
                    if i <= self.index[q] {
                        e = self.b.forget(e, i, &mut Map::default());
                    }
                    c = self.b.or(c, e);
                }
                if c != cond[s] {
                    cond[s] = c;
                    changed = true;
                }
            }
            if self.b.overflow {
                return Err(TOO_LARGE);
            }
            if !changed {
                return Ok(cond);
            }
        }
        Err(ShaderError::Isa {
            offset: 0,
            reason: "lane conditions do not settle",
        })
    }
}

const TOO_LARGE: ShaderError = ShaderError::Isa {
    offset: 0,
    reason: "lane conditions too large",
};

/// `ir::build` splits irreducible loops; checked again because everything
/// here assumes a reducible graph.
fn check_reducible(p: &Program, order: &[usize], index: &[usize]) -> Result<(), ShaderError> {
    match crate::ir::irreducible_edge(&p.blocks, order, index) {
        Some((from, _)) => Err(ShaderError::Unsupported {
            offset: p.blocks[from].offset,
            what: "irreducible control flow",
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    // The previous untagged production lookup and growth, including its
    // node limit and memo reset. Used only as a numbering oracle.
    fn old_mk(b: &mut Bools, v: u32, lo: Bool, hi: Bool) -> Bool {
        if lo == hi {
            return lo;
        }
        let mask = b.unique.len() - 1;
        let mut at = mix(v, lo.0, hi.0) & mask;
        while let n @ 1.. = b.unique[at] {
            if b.nodes[n as usize] == (v, lo, hi) {
                return Bool(n);
            }
            at = (at + 1) & mask;
        }
        if b.nodes.len() >= MAX_NODES {
            b.overflow = true;
            return Bool::FALSE;
        }
        let n = Bool(b.nodes.len() as u32);
        b.nodes.push((v, lo, hi));
        b.unique[at] = n.0;
        if b.nodes.len() * 2 > b.unique.len() {
            let places = b.unique.len() * 4;
            b.unique = vec![0; places];
            for n in 2..b.nodes.len() {
                let (v, lo, hi) = b.nodes[n];
                let mut at = mix(v, lo.0, hi.0) & (places - 1);
                while b.unique[at] != 0 {
                    at = (at + 1) & (places - 1);
                }
                b.unique[at] = n as u32;
            }
            b.memo = vec![[Bool::FALSE; 4]; places.min(MAX_MEMO)];
        }
        n
    }

    fn old_ite(b: &mut Bools, f: Bool, g: Bool, h: Bool) -> Bool {
        if f == Bool::TRUE || g == h {
            return g;
        }
        if f == Bool::FALSE {
            return h;
        }
        if (g, h) == (Bool::TRUE, Bool::FALSE) {
            return f;
        }
        let [mf, mg, mh, r] = b.memo[mix(f.0, g.0, h.0) & (b.memo.len() - 1)];
        if (mf, mg, mh) == (f, g, h) {
            return r;
        }
        let top = |x: Bool| b.nodes[x.0 as usize].0;
        let v = top(f).min(top(g)).min(top(h));
        let ((f0, f1), (g0, g1), (h0, h1)) = (b.split(f, v), b.split(g, v), b.split(h, v));
        let lo = old_ite(b, f0, g0, h0);
        let hi = old_ite(b, f1, g1, h1);
        let r = old_mk(b, v, lo, hi);
        let at = mix(f.0, g.0, h.0) & (b.memo.len() - 1);
        b.memo[at] = [f, g, h, r];
        r
    }

    #[test]
    fn tagged_unique_preserves_old_node_numbers_and_memo() {
        let (mut b, mut old) = (Bools::new(), Bools::new());
        let mut values = vec![Bool::FALSE, Bool::TRUE];
        for v in 0..8 {
            let n = b.mk(v, Bool::FALSE, Bool::TRUE);
            assert_eq!(n, old_mk(&mut old, v, Bool::FALSE, Bool::TRUE));
            values.push(n);
        }
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..600 {
            let mut pick = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                values[(state % values.len() as u64) as usize]
            };
            let (f, g, h) = (pick(), pick(), pick());
            let n = b.ite(f, g, h);
            assert_eq!(n, old_ite(&mut old, f, g, h));
            values.push(n);
        }
        assert!(b.unique.len() > 64);
        assert!(!b.overflow);
        assert_eq!(b.nodes, old.nodes);
        assert_eq!(b.memo, old.memo);
        assert_eq!(b.unique.iter().map(|slot| slot & NODE_MASK).collect::<Vec<_>>(), old.unique);
        for (n, &(v, lo, hi)) in old.nodes.iter().enumerate().skip(2) {
            assert_eq!(b.mk(v, lo, hi), Bool(n as u32));
        }
        assert_eq!(b.nodes, old.nodes);
    }

    #[test]
    fn readonly_implication_matches_all_three_variable_truth_tables() {
        fn make(b: &mut Bools, v: u32, assignment: u32, table: u8) -> Bool {
            if v == 3 {
                return if table & (1 << assignment) != 0 { Bool::TRUE } else { Bool::FALSE };
            }
            let lo = make(b, v + 1, assignment, table);
            let hi = make(b, v + 1, assignment | (1 << v), table);
            b.mk(v, lo, hi)
        }

        let mut b = Bools::new();
        for v in 0..3 {
            b.atom(Atom::Constant(1 << v), 0);
        }
        let roots: Vec<_> = (0..=u8::MAX).map(|table| make(&mut b, 0, 0, table)).collect();
        let mut old = b.clone();
        let before = b.clone();
        for (i, &a) in roots.iter().enumerate() {
            for (j, &c) in roots.iter().enumerate() {
                let expected = i & !j == 0;
                assert_eq!(b.implies_readonly(a, c, 1 << 16), Some(expected), "{i:08b} => {j:08b}");
                assert_eq!(old.implies_build(a, c), expected);
            }
        }
        assert!(!old.overflow);
        assert_eq!(b.nodes, before.nodes);
        assert_eq!(b.unique, before.unique);
        assert_eq!(b.memo, before.memo);
        assert_eq!(b.overflow, before.overflow);
    }

    #[test]
    fn readonly_implication_budget_is_not_a_proof() {
        let mut b = Bools::new();
        let x = b.atom(Atom::Constant(1), 0);
        let y = b.atom(Atom::Constant(2), 0);
        let both = b.and(x, y);
        assert_eq!(b.implies_readonly(both, x, 0), None);
        assert_eq!(b.implies_readonly(both, x, 1), Some(true));
        assert_eq!(b.implies_readonly(x, both, 0), None);
        assert_eq!(b.implies_readonly(x, both, 1), Some(false));
        assert_eq!(b.implies_readonly(x, x, 0), Some(true));
        assert_eq!(b.implies_readonly(Bool::TRUE, x, 0), Some(false));
    }

    #[test]
    fn batched_given_matches_all_three_variable_truth_tables() {
        fn make(b: &mut Bools, v: u32, assignment: u32, table: u8) -> Bool {
            if v == 3 {
                return if table & (1 << assignment) != 0 { Bool::TRUE } else { Bool::FALSE };
            }
            let lo = make(b, v + 1, assignment, table);
            let hi = make(b, v + 1, assignment | (1 << v), table);
            b.mk(v, lo, hi)
        }
        let mut b = Bools::new();
        for v in 0..3 {
            b.atom(Atom::Constant(1 << v), 0);
        }
        let roots: Vec<_> = (0..=u8::MAX).map(|table| make(&mut b, 0, 0, table)).collect();
        let mut old = b.clone();
        let before = b.nodes.len();
        for (k, &known) in roots.iter().enumerate() {
            // A literal is forced if the truth table contains no satisfying
            // assignment with its opposite value. FALSE chooses all true.
            let mut force_true = 0usize;
            let mut force_false = 0usize;
            for v in 0..3 {
                let bit = 1 << v;
                if !(0..8).any(|a| k & (1 << a) != 0 && a & bit == 0) {
                    force_true |= bit;
                } else if !(0..8).any(|a| k & (1 << a) != 0 && a & bit != 0) {
                    force_false |= bit;
                }
            }
            for (i, &f) in roots.iter().enumerate() {
                let expected = (0..8).fold(0, |table, a| {
                    let input = (a | force_true) & !force_false;
                    table | (((i >> input) & 1) << a)
                });
                assert_eq!(b.given_batch(f, known), Some(roots[expected]), "{i:08b} given {k:08b}");
                assert_eq!(old.given_each(f, known), roots[expected]);
            }
        }
        assert_eq!(b.nodes.len(), before);
        assert!(!b.overflow && !old.overflow);
    }

    #[test]
    fn batched_given_accounts_for_skipped_variables_and_walk_limit() {
        let mut b = Bools::new();
        let x = b.atom(Atom::Constant(1), 0);
        let y = b.atom(Atom::Constant(2), 0);
        let z = b.atom(Atom::Constant(4), 0);
        let yz = b.and(y, z);
        let known = b.ite(x, yz, z);
        // Both paths require z; only x's true branch requires y.
        assert_eq!(b.forced_literals(known, 3), Some(vec![0, 0, 2]));
        assert_eq!(b.forced_literals(known, 2), None);
        let parity = b.xor(x, yz);
        // Three atoms fit, but four or more reachable nodes do not.
        assert_eq!(b.forced_literals(parity, 3), None);
        assert_eq!(b.forced_literals(parity, 16), Some(Vec::new()));
        // The prefix is free when the condition starts at the last variable.
        assert_eq!(b.forced_literals(z, 3), Some(vec![0, 0, 2]));
        // The suffix is free when the condition reaches TRUE early.
        assert_eq!(b.forced_literals(x, 3), Some(vec![2]));
        let not_y = b.not(y);
        assert_eq!(b.forced_literals(not_y, 3), Some(vec![0, 1]));
        assert_eq!(b.given_batch(yz, Bool::FALSE), Some(Bool::TRUE));
    }

    const S_ENDPGM: u32 = 0xBF81_0000;

    fn build(words: &[u32], wave64: bool) -> Program {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        ir::build(&code, wave64, 256).unwrap()
    }

    fn guarded(s: &Structured) -> usize {
        s.guards.iter().flatten().filter(|g| g.is_some()).count()
    }

    /// The search of [`Bools::meet`] with every case split made anew, as it
    /// was before [`Meets`].
    fn meet_anew(b: &Bools, mut all: Vec<(Bool, bool)>, budget: &mut usize) -> bool {
        let fails = |&(b, holds): &(Bool, bool)| b == if holds { Bool::FALSE } else { Bool::TRUE };
        if all.iter().any(fails) {
            return false;
        }
        all.retain(|&(b, _)| b != Bool::FALSE && b != Bool::TRUE);
        if all.is_empty() || *budget == 0 {
            return true;
        }
        *budget -= 1;
        let top = |x: Bool| b.nodes[x.0 as usize].0;
        let v = all.iter().map(|&(x, _)| top(x)).min().expect("not empty");
        [false, true].into_iter().any(|value| {
            let next = all
                .iter()
                .map(|&(x, holds)| {
                    let (lo, hi) = b.split(x, v);
                    (if value { hi } else { lo }, holds)
                })
                .collect();
            meet_anew(b, next, budget)
        })
    }

    #[test]
    fn a_search_that_remembers_answers_as_one_made_anew() {
        // Functions of 12 variables put together at random, and conditions
        // of two to five of them (repeats and constants among them), under
        // budgets that run out early, late and never: the answer, and where
        // no lane is found the budget left, are those of the search that
        // remembers nothing; with what one `Meets` gathered over all of
        // them, and with an empty one.
        let mut b = Bools::new();
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = move |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let mut f: Vec<Bool> = (0..12).map(|i| b.atom(Atom::Constant(i + 2), 0)).collect();
        f.extend([Bool::FALSE, Bool::TRUE]);
        for _ in 0..120 {
            let (x, y) = (f[random(f.len())], f[random(f.len())]);
            let made = match random(4) {
                0 => b.and(x, y),
                1 => b.or(x, y),
                2 => b.xor(x, y),
                _ => b.not(x),
            };
            f.push(made);
        }
        let mut seen = Meets::default();
        let (mut none, mut some, mut gave_up) = (0, 0, 0);
        for _ in 0..1500 {
            let all: Vec<(Bool, bool)> = (0..2 + random(4))
                .map(|_| (f[random(f.len())], random(2) == 0))
                .collect();
            for budget in [0, 1, 2, 3, 5, 9, 20, 60, 250, 1000, MAX_MEET] {
                let mut left = budget;
                let anew = meet_anew(&b, all.clone(), &mut left);
                for fresh in [false, true] {
                    let mut empty = Meets::default();
                    let seen = if fresh { &mut empty } else { &mut seen };
                    let mut work = all
                        .iter()
                        .map(|&(x, holds)| x.0 << 1 | u32::from(holds))
                        .collect();
                    let mut mine = budget;
                    let found = b.meet_in(0, &mut work, &mut mine, seen);
                    assert_eq!(found, anew, "{all:?} within {budget}");
                    assert!(work.is_empty());
                    if !found {
                        assert_eq!(mine, left, "{all:?} within {budget}");
                    }
                }
                assert_eq!(b.meet_within(&all, budget, &mut seen), anew);
                if !anew {
                    none += 1;
                } else if meet_anew(&b, all.clone(), &mut usize::MAX.clone()) {
                    some += 1;
                } else {
                    gave_up += 1;
                }
            }
        }
        // All three outcomes came up, and searches were remembered.
        assert!(
            none > 100 && some > 100 && gave_up > 100,
            "{none} {some} {gave_up}"
        );
        assert!(seen.none.len() > 100);
    }

    #[test]
    fn divergent_if_becomes_a_lane_branch() {
        let p = build(
            &[
                0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0xBE80_3C6A, // s_and_saveexec_b32 s0, vcc_lo
                0xBF88_0001, // s_cbranch_execz -> 16
                0x7E02_0280, // v_mov_b32 v1, 0
                0x887E_007E, // 16: s_or_b32 exec_lo, exec_lo, s0
                0x7E04_0280, // v_mov_b32 v2, 0
                S_ENDPGM,
            ],
            false,
        );
        let s = structure(&p).unwrap();
        let LaneExit::Branch {
            when,
            taken: 2,
            not_taken: 1,
        } = s.exits[0]
        else {
            panic!("{:?}", s.exits)
        };
        // Skipped exactly where the compare fails.
        let cmp = p.blocks[0].insts[0].write(Reg::S(VCC)).unwrap();
        assert_eq!(
            s.bools.node(when),
            Some((Atom::Lane(cmp), Bool::TRUE, Bool::FALSE))
        );
        assert_eq!(guarded(&s), 0, "{:?}", s.guards);
    }

    #[test]
    fn exec_narrowed_without_a_branch_leaves_a_guard() {
        let p = build(
            &[
                0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
                0x7E02_0280, // v_mov_b32 v1, 0
                S_ENDPGM,
            ],
            true,
        );
        let s = structure(&p).unwrap();
        assert_eq!(s.guards[0][0], None, "the compare runs in every lane");
        let g = s.guards[0][1].expect("guard");
        assert!(matches!(s.bools.support(g)[..], [Atom::Lane(_)]));
    }

    #[test]
    fn guards_follow_exec_and_block_reachability() {
        let p = build(
            &[
                0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
                0x7E02_0280, // v_mov_b32 v1, 0
                0x7E04_0280, // v_mov_b32 v2, 0
                0xBF88_0005, // s_cbranch_execz -> end
                0x7E06_0280, // v_mov_b32 v3, 0
                0x7DA4_0880, // v_cmpx_eq_u32 exec, 0, v4
                0x7E06_0280, // v_mov_b32 v3, 0
                0xBE82_0480, // s_mov_b64 s[2:3], 0
                0x7E0A_0280, // v_mov_b32 v5, 0
                S_ENDPGM,
            ],
            true,
        );
        let s = structure(&p).unwrap();
        let lane = |block: usize, i: usize| {
            Atom::Lane(p.blocks[block].insts[i].write(Reg::S(EXEC)).unwrap())
        };
        let a = s.guards[0][1].unwrap();
        let b = s.guards[1][2].unwrap();
        assert_eq!(s.bools.node(a), Some((lane(0, 0), Bool::FALSE, Bool::TRUE)));
        assert_eq!(s.guards[0], [None, Some(a), Some(a), None]);
        // The fallthrough already implies the first compare. Only the second
        // compare needs testing, and the scalar move never needs a guard.
        assert_eq!(s.bools.node(b), Some((lane(1, 1), Bool::FALSE, Bool::TRUE)));
        assert_eq!(s.guards[1], [None, None, Some(b), None, Some(b)]);
    }

    #[test]
    fn divergent_loop_exits_per_lane() {
        let p = build(
            &[
                0xBE82_0480, // s_mov_b64 s[2:3], 0
                0x4A00_0081, // 4: v_add_nc_u32 v0, 1, v0
                0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0x8882_026A, // s_or_b64 s[2:3], vcc, s[2:3]
                0x8AFE_027E, // s_andn2_b64 exec, exec, s[2:3]
                0xBF89_FFFB, // s_cbranch_execnz -> 4
                0x88FE_027E, // s_or_b64 exec, exec, s[2:3]
                0x7E02_0280, // v_mov_b32 v1, 0
                S_ENDPGM,
            ],
            true,
        );
        let s = structure(&p).unwrap();
        assert_eq!(guarded(&s), 0, "{:?}", s.guards);
        let LaneExit::Branch {
            when,
            taken: 1,
            not_taken: 2,
        } = s.exits[1]
        else {
            panic!("{:?}", s.exits)
        };
        // Back while the lane's compare fails.
        assert!(matches!(
            s.bools.node(when),
            Some((Atom::Lane(_), Bool::TRUE, Bool::FALSE))
        ));
    }

    /// `s_cselect` on the SCC a lane loop ended with (the blend-shape skinning
    /// programs): the loop is left when no lane remains, so the select takes
    /// its second operand; it was a uniform atom whose value no lane has.
    #[test]
    fn a_select_on_the_condition_a_lane_loop_ended_with_takes_its_second_operand() {
        let cnd = 256 | (256 << 9) | (3 << 18);
        let p = build(
            &[
                0xBE83_037E, // 0: s_mov_b32 s3, exec_lo
                0xBE9C_037E, // s_mov_b32 s28, exec_lo
                0x7E3A_0507, // 8: v_readfirstlane_b32 s29, v7
                0x7DA4_0E1D, // v_cmpx_eq_u32 exec_lo, s29, v7
                0xBE9C_471C, // s_andn2_wrexec_b32 s28, s28
                0xBF89_FFFC, // s_cbranch_execnz -> 8
                0xBEFE_0303, // s_mov_b32 exec_lo, s3
                0x8503_807E, // s_cselect_b32 s3, exec_lo, 0
                0xD501_0001,
                cnd, // v_cndmask_b32 v1, v0, v0, s3
                S_ENDPGM,
            ],
            false,
        );
        let s = structure(&p).unwrap();
        let select = p
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.name() == "s_cselect_b32")
            .expect("the select");
        let mask = select.write(Reg::S(3)).unwrap();
        assert_eq!(s.masks.get(&mask), Some(&Bool::FALSE));
    }

    /// A flag read out of a number inside a section the wave skips where no lane runs, then
    /// compared with 0 and branched on (the traced-shadow programs): the register joins the
    /// flag with a saved EXEC, and the branch is the flag's, for every lane alike, not each
    /// lane's own bit of the flag (only lane 0 has one).
    #[test]
    fn a_branch_on_a_flag_joined_with_a_saved_mask_stays_uniform() {
        let p = build(
            &[
                0xBE82_037E, // 0: s_mov_b32 s2, exec_lo
                0x7D84_0080, // v_cmp_eq_u32 vcc_lo, 0, v0
                0xBE83_3C6A, // s_and_saveexec_b32 s3, vcc_lo
                0xBF88_0002, // s_cbranch_execz -> 24
                0x9382_FF01, 0x0001_0015, // 16: s_bfe_u32 s2, s1, 0x10015
                0xBEFE_0303, // 24: s_mov_b32 exec_lo, s3
                0xBF06_8002, // s_cmp_eq_u32 s2, 0
                0xBF85_0001, // s_cbranch_scc1 -> 40
                0x7E02_0280, // v_mov_b32 v1, 0
                S_ENDPGM,    // 40
            ],
            false,
        );
        let s = structure(&p).unwrap();
        let when = s
            .exits
            .iter()
            .filter_map(|e| match *e {
                LaneExit::Branch { when, .. } => Some(when),
                _ => None,
            })
            .next_back()
            .expect("the branch on the compare");
        assert!(matches!(s.bools.support(when)[..], [Atom::Uniform(_)]), "{:?}", s.bools.support(when));
    }

    #[test]
    fn scalar_branches_stay_uniform() {
        let p = build(
            &[
                0xBF06_0100, // s_cmp_eq_u32 s0, s1
                0xBF85_0001, // s_cbranch_scc1 -> 12
                0x7E02_0280, // v_mov_b32 v1, 0
                S_ENDPGM,    // 12
            ],
            true,
        );
        let s = structure(&p).unwrap();
        let LaneExit::Branch { when, .. } = s.exits[0] else {
            panic!()
        };
        assert!(matches!(s.bools.support(when)[..], [Atom::Uniform(_)]));
        assert_eq!(guarded(&s), 0);
    }

    #[test]
    fn a_mask_whose_high_dword_is_rewritten_is_not_the_compare() {
        for reader in [
            0x0202_0480, // v_cndmask_b32 v1, 0, v2, vcc
            0x5002_0480, // v_add_co_ci_u32 v1, vcc, 0, v2, vcc
        ] {
            let p = build(
                &[
                    0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                    0xBEEB_0380, // s_mov_b32 vcc_hi, 0
                    reader,
                    S_ENDPGM,
                ],
                true,
            );
            let s = structure(&p).unwrap();
            let lo = p.blocks[0].insts[2].read(Reg::S(VCC)).unwrap();
            assert_eq!(p.blocks[0].insts[0].write(Reg::S(VCC)), Some(lo));
            // The reader sees (compare low dword, 0): lanes 32-63 are clear.
            // The mask exported for that low dword must not be the compare.
            assert_ne!(
                s.masks.get(&lo).and_then(|&m| s.bools.node(m)),
                Some((Atom::Lane(lo), Bool::FALSE, Bool::TRUE)),
                "{reader:#x}: vcc_hi was zeroed after the compare"
            );
        }
    }

    #[test]
    fn split_scalar_copies_across_a_branch_preserve_both_words_of_a_wave64_mask() {
        for (high, intact) in [(0xBE83_036B, true), (0xBE83_036A, false)] {
            let p = build(
                &[
                    0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                    0xBE84_046A, // s_mov_b64 s[4:5], vcc
                    0xBF06_0100, // s_cmp_eq_u32 s0, s1
                    0xBF85_0004, // s_cbranch_scc1 -> join at 32
                    0xBE82_036A, // s_mov_b32 s2, vcc_lo
                    high,        // s_mov_b32 s3, vcc_hi (or vcc_lo)
                    0xBE84_0302, // s_mov_b32 s4, s2
                    0xBE85_0303, // s_mov_b32 s5, s3
                    0xBEFE_0404, // s_mov_b64 exec, s[4:5]
                    0x7E02_0280, // v_mov_b32 v1, 0
                    S_ENDPGM,
                ],
                true,
            );
            let s = structure(&p).unwrap();
            let compare = p.blocks[0].insts[0].write(Reg::S(VCC)).unwrap();
            let restored = p.blocks[2].insts[0].write(Reg::S(EXEC)).unwrap();
            assert_eq!(s.masks[&restored] == s.masks[&compare], intact);
        }
    }

    // (the next two: `VICTORY_WAVE_RECOVER` on, ported from DoubleGhosty 0da18ad4)
    fn recovering<T>(f: impl FnOnce() -> T) -> T {
        crate::ir::TEST_RECOVER.set(Some(true));
        let r = f();
        crate::ir::TEST_RECOVER.set(None);
        r
    }

    #[test]
    fn paired_dword_moves_keep_exec_mask_provenance() {
        let p = build(
            &[
                0xBE82_047E, // s_mov_b64 s[2:3], exec
                0xBE84_0302, // s_mov_b32 s4, s2
                0xBE85_0303, // s_mov_b32 s5, s3
                0xBE86_0304, // s_mov_b32 s6, s4
                0xBE87_0305, // s_mov_b32 s7, s5
                0xBEFE_0406, // s_mov_b64 exec, s[6:7]
                0x7E02_0280, // v_mov_b32 v1, 0
                S_ENDPGM,
            ],
            true,
        );
        let s = recovering(|| structure(&p).unwrap());
        assert_eq!(guarded(&s), 0, "{:?}", s.guards);
    }

    #[test]
    fn paired_dword_moves_do_not_make_unknown_values_into_masks() {
        let p = build(
            &[
                0xBE84_0300, // s_mov_b32 s4, s0
                0xBE85_0301, // s_mov_b32 s5, s1
                0xBEFE_0404, // s_mov_b64 exec, s[4:5]
                0x7E02_0280, // v_mov_b32 v1, 0
                S_ENDPGM,
            ],
            true,
        );
        let s = recovering(|| structure(&p).unwrap());
        let guard = s.guards[0][3].expect("unknown mask still guards the vector op");
        assert!(
            s.bools
                .support(guard)
                .iter()
                .any(|a| matches!(a, Atom::Opaque(_)))
        );
    }

    #[test]
    fn a_mask_joined_over_a_back_edge_with_a_rewritten_high_dword_is_not_the_compare() {
        let p = build(
            &[
                0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0x0202_0480, // 4: v_cndmask_b32 v1, 0, v2, vcc
                0x7D84_0280, // v_cmp_eq_u32 vcc, 0, v1
                0xBEEB_0380, // s_mov_b32 vcc_hi, 0
                0xBF85_FFFC, // s_cbranch_scc1 -> 4
                S_ENDPGM,
            ],
            true,
        );
        let s = structure(&p).unwrap();
        // The select reads the loop header's join; over the back edge it
        // takes (compare low dword, 0), which only the join sees.
        let lo = p.blocks[1].insts[1].write(Reg::S(VCC)).unwrap();
        assert_ne!(
            s.masks.get(&lo).and_then(|&m| s.bools.node(m)),
            Some((Atom::Lane(lo), Bool::FALSE, Bool::TRUE))
        );
    }

    #[test]
    fn irreducible_loops_are_split() {
        let p = build(
            &[
                0xBF06_0100, // s_cmp_eq_u32 s0, s1
                0xBF85_0001, // s_cbranch_scc1 -> 12, into the loop's middle
                0x8002_8102, // 8: s_add_u32 s2, s2, 1
                0xBF84_FFFE, // 12: s_cbranch_scc0 -> 8
                S_ENDPGM,
            ],
            false,
        );
        // The loop keeps 12 as its header; the entry into 8 gets a copy of it.
        let copy = &p.blocks[4];
        assert_eq!((copy.offset, copy.exit), (8, ir::Exit::Jump(2)));
        assert_eq!(p.blocks[0].exit.successors(), [2, 4]);
        assert_eq!(p.blocks[1].preds, [2]);
        assert!(structure(&p).is_ok());
    }

    #[test]
    fn execz_mask_phi_only_drops_an_unobservable_opaque_input() {
        // Constructed program: s[6:7] holds ordinary scalar data until a
        // guarded compare overwrites it. ORN2 makes those old bits irrelevant
        // only on the direct EXECZ edge, under the exact same EXEC.
        let prefix = [
            0xBE86_0408, // s_mov_b64 s[6:7], s[8:9]
            0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
            0xBE84_246A, // s_and_saveexec_b64 s[4:5], vcc
        ];
        let tail = [
            0x8B86_7E06, // s_orn2_b64 s[6:7], s[6:7], exec
            0xBEFE_0404, // s_mov_b64 exec, s[4:5]
            0x8AFE_067E, // s_andn2_b64 exec, exec, s[6:7]
            0x7E00_0281, // v_mov_b32 v0, 1
            S_ENDPGM,
        ];
        let inspect = |extra_use: bool, changed_exec: bool, on: bool| {
            let mut words = prefix.to_vec();
            let body = if changed_exec {
                vec![0xD485_0006, 0x0002_0480, 0xBEFE_0404]
            } else {
                vec![0xD485_0006, 0x0002_0480] // v_cmp_ne_i32 s[6:7], 0, v2
            };
            words.push(0xBF88_0000 | body.len() as u32); // s_cbranch_execz -> join
            words.extend(body);
            if extra_use {
                words.push(0xBE8A_0406); // s_mov_b64 s[10:11], s[6:7]
            }
            words.extend(tail);
            // Make the extra copied mask observable, so SSA cannot drop it.
            if extra_use {
                let end = words.pop().unwrap();
                words.extend([0xBEFE_040A, 0x7E00_0282, end]);
            }
            let mut p = build(&words, true);
            p.graphics = true;
            let id = p.blocks.iter().flat_map(|b| &b.phis)
                .find(|phi| phi.reg == Reg::S(6)).expect("paired join").value;
            let old = TEST_EXECZ_MASK_PHI.replace(Some(on));
            let s = structure(&p);
            TEST_EXECZ_MASK_PHI.set(old);
            let s = s.unwrap();
            let edges = s.phi_masks.get(&id).expect("mask phi");
            edges.iter().any(|&e| s.bools.support(e).iter().any(|a| matches!(a, Atom::Opaque(_))))
        };
        assert!(inspect(false, false, false), "original opaque incoming");
        assert!(!inspect(false, false, true), "same EXEC makes the incoming dead");
        assert!(inspect(true, false, true), "raw phi escapes to another use");
        assert!(inspect(false, true, true), "EXEC changed across the body");
    }

    #[test]
    fn execz_mask_phi_and_with_independent_prefix() {
        // Synthetic mask join: preserve the raw paired incoming value on
        // every edge other than the direct skip with identical EXEC.
        let inspect = |op: u32, prefix: &[u32], escape: bool, on: bool| {
            let mut words = vec![
                0xBE86_0408, // s_mov_b64 s[6:7], s[8:9]
                0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0xBE84_246A, // s_and_saveexec_b64 s[4:5], vcc
                0xBF88_0002, // s_cbranch_execz -> join
                0xD485_0006, 0x0002_0480, // v_cmp_ne_i32 s[6:7], 0, v2
            ];
            words.extend_from_slice(prefix);
            words.extend([
                op,         // s_and_b64 s[10:11], s[6:7], exec (or swapped)
                0xBEFE_0404, // restore EXEC
                0x87FE_7E0A, // s_and_b64 exec, s[10:11], exec
                0x7E00_0281, // v_mov_b32 v0, 1
            ]);
            if escape {
                words.extend([0xBEFE_0406, 0x7E00_0282]);
            }
            words.push(S_ENDPGM);
            let mut p = build(&words, true);
            p.graphics = true;
            let id = p.blocks.iter().flat_map(|b| &b.phis)
                .find(|phi| phi.reg == Reg::S(6)).expect("paired join").value;
            let old = TEST_EXECZ_MASK_PHI.replace(Some(on));
            let result = structure(&p);
            TEST_EXECZ_MASK_PHI.set(old);
            let s = result.unwrap();
            s.phi_masks[&id].iter().any(|&e| {
                s.bools.support(e).iter().any(|a| matches!(a, Atom::Opaque(_)))
            })
        };
        let and = 0x878A_7E06;
        let swapped = 0x878A_067E;
        let nop = [0xBF80_0000]; // s_nop 0
        assert!(inspect(and, &nop, false, false));
        assert!(!inspect(and, &nop, false, true));
        assert!(!inspect(swapped, &nop, false, true));
        assert!(!inspect(and, &[], false, true));
        assert!(inspect(and, &nop, true, true), "raw phi escapes");
        assert!(inspect(and, &[0xBEFE_0404], false, true), "different EXEC");
    }

    #[test]
    fn execz_mask_phi_adjacent_independent_clips() {
        let inspect = |first: u32, escape: bool, on: bool| {
            let mut words = vec![
                0xBE86_0408, // ordinary scalar pair s[6:7]
                0xBE8C_0410, // ordinary scalar pair s[12:13]
                0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0xBE84_246A, // save and narrow EXEC
                0xBF88_0004, // direct EXECZ -> join
                0xD485_0006, 0x0002_0480, // v_cmp_ne_i32 s[6:7], 0, v2
                0xD485_000C, 0x0002_0680, // v_cmp_ne_i32 s[12:13], 0, v3
                first,
                0x878A_7E0C, // clip second mask to unchanged EXEC
                0xBEFE_0404, // restore
            ];
            // Both outputs are live, so neither clip is dead code.
            words.extend([
                0x878E_7E0E, // use first mask
                0x878A_7E0A, // use second mask
                0x88FE_0A0E, // combine clipped masks in EXEC
                0x7E00_0281,
            ]);
            if escape {
                words.extend([0xBEFE_040C, 0x7E00_0282]); // raw second phi escape
            }
            words.push(S_ENDPGM);
            let mut p = build(&words, true);
            p.graphics = true;
            let ids: Vec<_> = [6, 12].into_iter().map(|code| {
                p.blocks.iter().flat_map(|b| &b.phis)
                    .find(|phi| phi.reg == Reg::S(code)).expect("paired join").value
            }).collect();
            let old = TEST_EXECZ_MASK_PHI.replace(Some(on));
            let old_adjacent = TEST_EXECZ_ADJACENT_CLIP.replace(Some(on));
            let result = structure(&p);
            TEST_EXECZ_MASK_PHI.set(old);
            TEST_EXECZ_ADJACENT_CLIP.set(old_adjacent);
            let s = result.unwrap();
            ids.iter().map(|id| s.phi_masks[id].iter().any(|&e| {
                s.bools.support(e).iter().any(|a| matches!(a, Atom::Opaque(_)))
            })).collect::<Vec<_>>()
        };
        let first = 0x878E_7E06; // s_and_b64 s[14:15], s[6:7], exec
        assert_eq!(inspect(first, false, false), [true, true]);
        assert_eq!(inspect(first, false, true), [false, false]);
        assert_eq!(inspect(first, true, true), [false, true]);
    }

    #[test]
    fn execz_mask_phi_nested_restores_exact_exec() {
        let inspect = |op: u32, restore: u32, on: bool| {
            let words = [
                0xBE86_0408, // s_mov_b64 s[6:7], s[8:9]
                0x7D84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0xBE84_246A, // s_and_saveexec_b64 s[4:5], vcc
                0xBF88_0005, // outer EXECZ -> join
                0xD485_0006, 0x0002_0480, // v_cmp_ne_i32 s[6:7], 0, v2
                0xBE8C_2406, // s_and_saveexec_b64 s[12:13], s[6:7]
                0x7E02_0281, // v_mov_b32 v1, 1
                restore,    // restore exact outer EXEC or a wider saved mask
                op,         // AND/NAND s[10:11], s[6:7], exec
                0xBEFE_0404,
                0x87FE_7E0A, // consume result
                0x7E00_0281,
                S_ENDPGM,
            ];
            let mut p = build(&words, true);
            p.graphics = true;
            let id = p.blocks.iter().flat_map(|b| &b.phis)
                .find(|phi| phi.reg == Reg::S(6)).expect("paired join").value;
            let old = TEST_EXECZ_MASK_PHI.replace(Some(on));
            let result = structure(&p);
            TEST_EXECZ_MASK_PHI.set(old);
            let s = result.unwrap();
            s.phi_masks[&id].iter().any(|&e| {
                s.bools.support(e).iter().any(|a| matches!(a, Atom::Opaque(_)))
            })
        };
        let and = 0x878A_7E06;
        let nand = 0x8C8A_7E06;
        let same = 0xBEFE_040C;
        let wider = 0xBEFE_0404;
        assert!(inspect(and, same, false));
        assert!(!inspect(and, same, true));
        assert!(!inspect(nand, same, true));
        assert!(inspect(and, wider, true), "restore must not enable skipped lanes");
    }

    #[test]
    fn mask_phi_joining_constant_and_compare_records_edge_bools() {
        let cnd = 258 | (259 << 9) | (2 << 18);
        let p = build(
            &[
                0xBF06_8000, // 0: s_cmp_eq_u32 s0, 0
                0xBF85_0002, // 4: s_cbranch_scc1 -> 16
                0xBE82_0380, // 8: s_mov_b32 s2, 0
                0xBF82_0002, // 12: s_branch -> 24
                0xD4C2_0002,
                0x0002_0080, // 16: v_cmp_eq_u32 s2, 0, v0
                0xD501_0001,
                cnd, // 24: v_cndmask_b32 v1, v2, v3, s2
                S_ENDPGM,
            ],
            false,
        );
        let s = structure(&p).unwrap();
        let phi = p
            .blocks
            .iter()
            .flat_map(|b| &b.phis)
            .find(|phi| phi.reg == Reg::S(2))
            .expect("mask phi for s2");
        assert_eq!(
            s.masks.get(&phi.value).and_then(|&m| s.bools.node(m)),
            Some((Atom::Phi(phi.value), Bool::FALSE, Bool::TRUE))
        );
        let edges = &s.phi_masks[&phi.value];
        assert_eq!(edges.len(), 2);
        assert!(edges.contains(&Bool::FALSE), "{edges:?}");
        assert!(
            edges
                .iter()
                .any(|&e| matches!(s.bools.support(e)[..], [Atom::Lane(_)])),
            "{edges:?}"
        );
    }

    #[test]
    fn loop_mask_accumulator_from_zero_tracks_phi_and_edges() {
        let cnd = 258 | (259 << 9) | (2 << 18);
        let p = build(
            &[
                0xBE82_0480, // 0: s_mov_b64 s[2:3], 0
                0xBE84_0380, // 4: s_mov_b32 s4, 0
                0xD501_0001,
                cnd,         // 8: v_cndmask_b32 v1, v2, v3, s[2:3]
                0x7D84_0080, // 16: v_cmp_eq_u32 vcc, 0, v0
                0x8882_026A, // 20: s_or_b64 s[2:3], vcc, s[2:3]
                0x8004_8104, // 24: s_add_u32 s4, s4, 1
                0xBF0A_8404, // 28: s_cmp_lt_u32 s4, 4
                0xBF85_FFF9, // 32: s_cbranch_scc1 -> 8
                0xD501_0004,
                cnd, // 36: v_cndmask_b32 v4, v2, v3, s[2:3]
                S_ENDPGM,
            ],
            true,
        );
        let s = structure(&p).unwrap();
        let phi = p
            .blocks
            .iter()
            .flat_map(|b| &b.phis)
            .find(|phi| phi.reg == Reg::S(2))
            .expect("loop mask phi for s[2:3]");
        assert!(s.masks.contains_key(&phi.value));
        let edges = &s.phi_masks[&phi.value];
        assert_eq!(edges.len(), 2);
        assert!(edges.contains(&Bool::FALSE), "{edges:?}");
        assert!(edges.iter().any(|&e| {
            let sup = s.bools.support(e);
            sup.contains(&Atom::Phi(phi.value)) && sup.iter().any(|a| matches!(a, Atom::Lane(_)))
        }));
    }

    #[test]
    fn loop_mask_phi_reset_to_constant_on_back_edge() {
        let cnd = 258 | (259 << 9) | (2 << 18);
        let p = build(
            &[
                0xD4C2_0002,
                0x0002_0080, // 0: v_cmp_eq_u32 s2, 0, v0
                0xBE84_0380, // 8: s_mov_b32 s4, 0
                0xD501_0001,
                cnd,         // 12: v_cndmask_b32 v1, v2, v3, s2
                0xBE82_0380, // 20: s_mov_b32 s2, 0
                0x8004_8104, // 24: s_add_u32 s4, s4, 1
                0xBF0A_8404, // 28: s_cmp_lt_u32 s4, 4
                0xBF85_FFFA, // 32: s_cbranch_scc1 -> 12
                S_ENDPGM,
            ],
            false,
        );
        let s = structure(&p).unwrap();
        let phi = p
            .blocks
            .iter()
            .flat_map(|b| &b.phis)
            .find(|phi| phi.reg == Reg::S(2))
            .expect("loop mask phi for s2");
        assert!(s.masks.contains_key(&phi.value));
        let edges = &s.phi_masks[&phi.value];
        assert_eq!(edges.len(), 2);
        assert!(edges.contains(&Bool::FALSE), "{edges:?}");
        assert!(
            edges
                .iter()
                .any(|&e| matches!(s.bools.support(e)[..], [Atom::Lane(_)])),
            "{edges:?}"
        );
    }
}
