//! The paired form of a console wave64 compute program on a host of 32-lane waves
//! (`VICTORY_PAIRED_LANES`).
//!
//! The program is lowered as for a host wave of 64 lanes, then this pass runs over the module:
//! a thread group of `n` threads becomes one of `n / 2`, and host lane `i` runs console lanes `i`
//! and `i + 32` of its console wave, each with a set of values of its own (a "bank"). Every
//! instruction is made once for each bank, bank 0 first, so the banks keep the console's
//! order from one instruction to the next. A wave operation that sees the whole console wave
//! (ballot, any or every lane, first lane, a sum, a lane read) is one host wave operation over
//! the two banks put together, and needs no group barrier: only the console's own barriers stay.
//!
//! What cannot be said as two copies of the same code stays refused:
//! - Code only some lanes run (a guarded store, a lane branch) is made bank 0, then bank 1,
//!   one after the other ("a region"). That keeps the console's meaning where the lanes do not
//!   depend on each other inside it: no wave operation or group barrier, and not both a read
//!   and a write of memory (the other half's write would be seen or missed in another order than
//!   the console's).
//! - A branch whose condition is not the same in every lane must start such a region, with one
//!   way out.
//!
//! Where the two banks cannot differ (every operand is the same in all lanes: constants, buffer
//! reads at one address, results of wave-wide operations) the instruction is made once.
//!
//! The pass was written for this layer after the idea of two sets of values per lane; nothing of
//! another implementation is copied.

mod joint;

use super::*;
use crate::emit::shader::{Shader, flags};
use opt::Effect;

type Pair = [V; 2];
type Result<T> = std::result::Result<T, &'static str>;

/// The console wave's lanes a host lane stands for: its own and the one 32 above.
const HALF: u32 = 32;

/// Code only some lanes run: `head` ends with the lane branch, `join` is where the lanes meet
/// again. Bank 0 leaves the region into `middle`, which starts bank 1's copy.
#[derive(Clone, Copy)]
struct Region {
    head: usize,
    join: usize,
    middle: usize,
}

/// What a block was made into.
struct Blocks {
    ids: Vec<[usize; 2]>,
    starts: Vec<Option<Region>>,
    ends: Vec<Option<Region>>,
    inside: Vec<Option<Region>>,
    /// Blocks a joint region makes ([`joint`]), the join it ends in, and the region by its head.
    jin: Vec<bool>,
    jjoin: Vec<bool>,
    plans: Vec<Option<joint::Plan>>,
}

impl Blocks {
    /// The block bank `bank`'s code of block `b` ends in (bank 1 of a region's head ends in
    /// the region's middle block).
    fn from(&self, b: usize, bank: usize) -> usize {
        if bank == 1
            && let Some(r) = self.starts[b]
        {
            return r.middle;
        }
        self.ids[b][bank]
    }

    /// Where bank `bank`'s code of block `from` goes to for the console's block `to`.
    fn to(&self, from: usize, to: usize, bank: usize) -> usize {
        if bank == 0
            && let Some(r) = self.starts[from].or(self.inside[from])
            && to == r.join
        {
            return r.middle;
        }
        self.ids[to][bank]
    }
}

/// The values an instruction has in each bank.
struct Values(Vec<Option<Pair>>);

impl Values {
    fn get(&self, v: V) -> Result<Pair> {
        match v {
            V::Inst(i) => self.0[i as usize].ok_or("a value outside the code that made it"),
            _ => Ok([v; 2]),
        }
    }

    fn operation(&self, op: &Op, bank: usize) -> Result<Op> {
        let mut copy = op.clone();
        let mut valid = Ok(());
        opt::map_operands(&mut copy, |v| match self.get(v) {
            Ok(pair) => pair[bank],
            Err(e) => {
                valid = Err(e);
                v
            }
        });
        valid.map(|()| copy)
    }
}

// ---- the program's blocks ----

struct Graph {
    preds: Vec<Vec<usize>>,
    reach: Vec<bool>,
    /// Reverse postorder of the blocks that are reached.
    rpo: Vec<usize>,
}

fn graph(blocks: &[Block]) -> Graph {
    let n = blocks.len();
    let mut reach = vec![false; n];
    let mut post = Vec::new();
    let mut stack = vec![(0usize, 0usize)];
    reach[0] = true;
    while let Some(&(b, next)) = stack.last() {
        let to = successors(blocks[b].term);
        if let Some(&t) = to.get(next) {
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            if !std::mem::replace(&mut reach[t], true) {
                stack.push((t, 0));
            }
        } else {
            post.push(b);
            stack.pop();
        }
    }
    post.reverse();
    let mut preds = vec![Vec::new(); n];
    for &b in &post {
        for &t in successors(blocks[b].term).iter() {
            if !preds[t].contains(&b) {
                preds[t].push(b);
            }
        }
    }
    Graph {
        preds,
        reach,
        rpo: post,
    }
}

/// The immediate post-dominator of each reached block: `blocks.len()` where the program's end
/// is the next thing every way leads to.
fn post_dominators(blocks: &[Block], g: &Graph, abort: &[bool]) -> Vec<usize> {
    let n = blocks.len();
    let unknown = usize::MAX;
    let ends: Vec<usize> = g
        .rpo
        .iter()
        .copied()
        .filter(|&b| successors(blocks[b].term).is_empty() && !abort[b])
        .collect();
    // (the ways to a loop's abort do not count: they end the program for the lanes that take
    // them, and are what keeps every loop from having a join)
    let ways_of = |b: usize| -> Vec<usize> {
        let succ: Vec<usize> = successors(blocks[b].term)
            .iter()
            .copied()
            .filter(|&t| !abort[t])
            .collect();
        if succ.is_empty() { vec![n] } else { succ }
    };
    // the reverse graph from the end, depth first
    let mut number = vec![unknown; n + 1];
    let mut post = Vec::new();
    let mut seen = vec![false; n + 1];
    let mut stack = vec![(n, 0usize)];
    seen[n] = true;
    while let Some(&(b, next)) = stack.last() {
        let to: &[usize] = if b == n { &ends } else { &g.preds[b] };
        let to: Vec<usize> = to.iter().copied().filter(|&t| !abort[t]).collect();
        if let Some(&t) = to.get(next) {
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            if !std::mem::replace(&mut seen[t], true) {
                stack.push((t, 0));
            }
        } else {
            number[b] = post.len();
            post.push(b);
            stack.pop();
        }
    }
    let mut idom = vec![unknown; n + 1];
    idom[n] = n;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in post.iter().rev().skip(1) {
            let mut new = unknown;
            for p in ways_of(b) {
                if idom[p] == unknown {
                    continue;
                }
                new = if new == unknown {
                    p
                } else {
                    let (mut a, mut c) = (p, new);
                    while a != c {
                        while number[a] < number[c] {
                            a = idom[a];
                        }
                        while number[c] < number[a] {
                            c = idom[c];
                        }
                    }
                    a
                };
            }
            if new != idom[b] {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

/// The blocks reached from the ways out of `head` without passing `join` (`head` itself when a
/// way comes back to it).
fn interior(blocks: &[Block], head: usize, join: usize) -> Vec<usize> {
    let mut seen = vec![false; blocks.len()];
    let mut out = Vec::new();
    let mut pending: Vec<usize> = successors(blocks[head].term).to_vec();
    while let Some(b) = pending.pop() {
        if b == join || std::mem::replace(&mut seen[b], true) {
            continue;
        }
        out.push(b);
        pending.extend_from_slice(&successors(blocks[b].term));
    }
    out
}

// ---- which values are the same in every lane ----

/// How a call's result depends on the lanes.
enum Lanes {
    /// The same in every lane when its operands are.
    Operands,
    /// The same in every lane whatever the operands.
    Always,
    /// The same in every lane when the operand at this place is.
    Index(usize),
    /// Lane by lane.
    Never,
}

fn call_lanes(m: &Module, f: u32, args: &[V]) -> Lanes {
    match args.first().and_then(|&a| m.int_value(a)) {
        Some(112 | 113 | 114 | 115 | 116 | 118 | 119 | 120) => Lanes::Always,
        Some(117) => Lanes::Index(2),
        Some(80 | 95 | 96 | 110 | 111 | 121 | 122 | 123) => Lanes::Never,
        Some(_) => match opt::effect(&m.funcs[f as usize]) {
            Effect::Pure | Effect::Reads => Lanes::Operands,
            Effect::Lanes | Effect::Writes => Lanes::Never,
        },
        None => Lanes::Never,
    }
}

/// Whether each instruction has the same value in every lane of the console wave, and the
/// branches that are not the same in every lane.
fn uniform(
    m: &Module,
    insts: &[Inst],
    blocks: &[Block],
    g: &Graph,
    post: &[usize],
) -> (Vec<bool>, Vec<usize>) {
    let n = blocks.len();
    let mut same = vec![true; insts.len()];
    // blocks whose phis can take a value that differs by lane: after a lane branch
    let mut split = vec![false; n];
    let mut heads: Vec<usize> = Vec::new();
    loop {
        let mut changed = false;
        for &b in &g.rpo {
            let block = &blocks[b];
            for &i in block.phis.iter().chain(&block.body) {
                if !same[i as usize] {
                    continue;
                }
                let of = |v: V, same: &[bool]| !matches!(v, V::Inst(k) if !same[k as usize]);
                let all = match &insts[i as usize].op {
                    Op::Phi(edges) => !split[b] && edges.iter().all(|&(v, _)| of(v, &same)),
                    Op::Load(_) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
                    Op::Call(f, args) => match call_lanes(m, *f, args) {
                        Lanes::Always => true,
                        Lanes::Operands => args.iter().all(|&a| of(a, &same)),
                        Lanes::Index(k) => args.get(k).is_none_or(|&a| of(a, &same)),
                        Lanes::Never => false,
                    },
                    op => {
                        let mut all = true;
                        opt::map_operands(&mut op.clone(), |v| {
                            all &= of(v, &same);
                            v
                        });
                        all
                    }
                };
                if !all {
                    same[i as usize] = false;
                    changed = true;
                }
            }
            if let Some(Term::CondBr(c, ..)) = block.term
                && matches!(c, V::Inst(k) if !same[k as usize])
                && !heads.contains(&b)
            {
                heads.push(b);
                changed = true;
                let join = post[b];
                for x in interior(blocks, b, join) {
                    split[x] = true;
                }
                if join < n {
                    split[join] = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    (same, heads)
}

/// Whether `op` is a read or write of memory, for the rule on what a region holds.
fn memory(m: &Module, op: &Op) -> (bool, bool) {
    match op {
        Op::Load(_) => (true, false),
        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => (false, true),
        Op::Call(f, args) => {
            if args.first().and_then(|&a| m.int_value(a)) == Some(80) {
                return (false, false);
            }
            match opt::effect(&m.funcs[*f as usize]) {
                Effect::Reads => (true, false),
                Effect::Writes => (false, true),
                Effect::Pure | Effect::Lanes => (false, false),
            }
        }
        _ => (false, false),
    }
}

/// The regions of the program: its lane branches, each with one way out.
#[allow(clippy::too_many_arguments)]
fn regions(
    m: &mut Module,
    insts: &[Inst],
    blocks: &[Block],
    g: &Graph,
    post: &[usize],
    heads: &[usize],
    abort: &[bool],
    blame: &mut Vec<(usize, usize)>,
) -> Result<Blocks> {
    let n = blocks.len();
    let mut dest = Blocks {
        ids: vec![[usize::MAX; 2]; n],
        starts: vec![None; n],
        ends: vec![None; n],
        inside: vec![None; n],
        jin: vec![false; n],
        jjoin: vec![false; n],
        plans: (0..n).map(|_| None).collect(),
    };
    let mut chosen = Vec::new();
    let mut failed: Option<&'static str> = None;
    blame.clear();
    for &h in &g.rpo {
        if !heads.contains(&h) || dest.inside[h].is_some() || dest.jin[h] {
            continue;
        }
        let join = post[h];
        // (what the lowering is told: where the pass stopped, and the branch to make the wave's)
        let mut at = h;
        let checked: Result<(Region, Vec<usize>)> = (|| {
            if join >= n {
                return Err("a lane branch with no join");
            }
            let body = interior(blocks, h, join);
            if body.contains(&h) {
                return Err("a lane branch in a loop");
            }
            let (mut reads, mut writes) = (false, false);
            for &x in &body {
                if g.preds[x].iter().any(|p| *p != h && !body.contains(p)) {
                    return Err("a lane branch with more than one way in");
                }
                for &i in &blocks[x].body {
                    let op = &insts[i as usize].op;
                    if let Op::Call(_, args) = op {
                        match args.first().and_then(|&a| m.int_value(a)) {
                            Some(80) if m.int_value(args[1]).is_none_or(|mode| mode & 1 != 0) => {
                                at = x;
                                return Err("a group barrier where only some lanes run");
                            }
                            Some(110 | 113..=123) => {
                                at = x;
                                return Err("a wave operation where only some lanes run");
                            }
                            _ => {}
                        }
                    }
                    let (r, w) = memory(m, op);
                    reads |= r;
                    writes |= w;
                }
            }
            if reads && writes {
                return Err("a lane branch that reads and writes memory");
            }
            if g.preds[join].iter().any(|p| *p != h && !body.contains(p)) {
                return Err("a lane branch with more than one way out");
            }
            if dest.ends[join].is_some() || dest.jjoin[join] {
                return Err("two lane branches with one join");
            }
            Ok((
                Region {
                    head: h,
                    join,
                    middle: usize::MAX,
                },
                body,
            ))
        })();
        match checked {
            Ok((region, body)) => {
                for &x in &body {
                    dest.inside[x] = Some(region);
                }
                dest.starts[h] = Some(region);
                dest.ends[join] = Some(region);
                chosen.push(h);
            }
            Err(why) => {
                // what cannot be made one bank after the other is made by both together
                let joint = if join < n && (dest.ends[join].is_some() || dest.jjoin[join]) {
                    Err("two lane branches with one join")
                } else {
                    joint::plan(m, insts, blocks, g, abort, h, join)
                };
                match joint {
                    Ok(plan) => {
                        for &x in &plan.all {
                            dest.jin[x] = true;
                        }
                        if join < n {
                            dest.jjoin[join] = true;
                        }
                        dest.plans[h] = Some(plan);
                    }
                    Err(_) => {
                        failed.get_or_insert(why);
                        blame.push((at, h));
                    }
                }
            }
        }
    }
    if let Some(why) = failed {
        return Err(why);
    }
    // blocks of both banks, and the middle of each region
    for &b in &g.rpo {
        if dest.jin[b] && !abort[b] {
            continue;
        }
        let first = m.new_block();
        dest.ids[b] = [first; 2];
    }
    for &h in &chosen {
        let middle = m.new_block();
        let region = dest.starts[h].expect("chosen");
        let region = Region { middle, ..region };
        dest.starts[h] = Some(region);
        dest.ends[region.join] = Some(region);
        for x in 0..n {
            if dest.inside[x].is_some_and(|r| r.head == h) {
                dest.inside[x] = Some(region);
                dest.ids[x][1] = m.new_block();
            }
        }
    }
    Ok(dest)
}

// ---- the console's threads ----

/// Number the complete host waves once at entry. The API does not promise that a host wave
/// owns consecutive flattened thread ids, so each takes the next 64 console threads from a
/// counter in the first dword of shared memory, which the program has not used yet. Returns the
/// lane index and the console thread index of each bank.
fn thread_numbers(s: &mut Shader, group: u32) -> (Pair, Pair) {
    let b = s.entry;
    let lane = s.op(b, "waveGetLaneIndex", Attr::ReadOnly, s.t.i32, 111, &[]);
    let high = {
        let k = s.m.i32(HALF);
        s.m.bin(b, Bin::Add, lane, k)
    };
    let lanes = [lane, high];
    if group == 2 * HALF {
        return (lanes, lanes);
    }
    s.lds_dwords = s.lds_dwords.max(1);
    let lds = s.lds();
    let zero = s.m.i32(0);
    let flat = s.op(
        b,
        "flattenedThreadIdInGroup.i32",
        Attr::ReadNone,
        s.t.i32,
        96,
        &[],
    );
    let first = s.m.cmp(b, pred::EQ, flat, zero);
    let init = s.m.new_block();
    let count = s.m.new_block();
    s.m.terminate(b, Term::CondBr(first, init, count));
    let p = s.m.element(init, lds, zero);
    s.m.store(init, p, zero);
    s.m.terminate(init, Term::Br(count));
    let mode = s.m.i32(1 | 8);
    s.op(count, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
    let leader = s.m.cmp(count, pred::EQ, lane, zero);
    let stride = s.m.i32(2 * HALF);
    let add = s.m.select(count, leader, stride, zero);
    let p = s.m.element(count, lds, zero);
    let ticket = s.m.atomic(count, Rmw::Add, p, add);
    let base = s.op(
        count,
        "waveReadLaneFirst.i32",
        Attr::NoUnwind,
        s.t.i32,
        118,
        &[ticket],
    );
    s.op(count, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
    let flat = lanes.map(|l| s.m.bin(count, Bin::Add, base, l));
    s.entry = count;
    (lanes, flat)
}

/// The thread group's size, when it is whole console waves.
fn guest_threads(shape: [u32; 3], group_waits: bool) -> Result<u32> {
    let group = shape
        .into_iter()
        .try_fold(1u32, u32::checked_mul)
        .ok_or("an invalid compute group")?;
    if group == 0 || group > 1024 || !group.is_multiple_of(2 * HALF) {
        return Err("paired lanes need whole console waves");
    }
    if group > 2 * HALF && !group_waits {
        return Err("paired lanes need group barriers to number the waves");
    }
    Ok(group)
}

/// The shared memory kinds of access the fences follow.
const READ: u8 = 0;
const WRITE: u8 = 1;
/// A group barrier has just made every access before it seen.
const MET: u8 = 2;

/// Whether `ptr` points into shared memory.
fn shared(m: &Module, ptr: V) -> bool {
    matches!(m.types[m.type_of(ptr).0 as usize], TypeDef::Ptr(_, 3))
}

/// Makes the pass over the module of `s`.
pub(crate) fn run(s: &mut Shader) -> Result<()> {
    let shape = s.threads.ok_or("no compute group")?;
    let group = guest_threads(shape, crate::emit::group_sync() != 0)?;
    if s.entry != 0 {
        return Err("a program that does not start at its first block");
    }
    let old = std::mem::take(&mut s.m.blocks);
    let insts = std::mem::take(&mut s.m.insts);
    s.m.tags.clear();
    s.m.exchanges.clear();
    let g = graph(&old);
    let mut abort = vec![false; old.len()];
    for &a in &s.m.aborts {
        abort[a] = true;
    }
    let post = post_dominators(&old, &g, &abort);
    let (same, heads) = uniform(&s.m, &insts, &old, &g, &post);
    s.entry = s.m.new_block();
    let (lanes, flat) = thread_numbers(s, group);
    let dest = regions(
        &mut s.m,
        &insts,
        &old,
        &g,
        &post,
        &heads,
        &abort,
        &mut s.blame,
    );
    if dest.is_err()
        && crate::asked::diag_set("VICTORY_PAIRED_DEBUG")
        && let Some(&(_, head)) = s.blame.first()
        && let Some(Term::CondBr(V::Inst(c), ..)) = old[head].term
    {
        // why the condition is not the same in every lane: the first operands that are not
        let mut at = vec![(c, 0)];
        let mut shown = 0;
        while let Some((i, depth)) = at.pop() {
            if shown > 14 || depth > 6 {
                continue;
            }
            shown += 1;
            let op = &insts[i as usize].op;
            let mut kids = Vec::new();
            opt::map_operands(&mut op.clone(), |v| {
                if let V::Inst(k) = v
                    && !same[k as usize]
                {
                    kids.push(k);
                }
                v
            });
            let name = match op {
                Op::Call(f, a) => format!(
                    "call {} {:?}",
                    s.m.funcs[*f as usize].name,
                    a.first().and_then(|&a| s.m.int_value(a))
                ),
                Op::Phi(e) => format!("phi{:?}", e.iter().map(|x| x.1).collect::<Vec<_>>()),
                other => format!("{other:?}").chars().take(40).collect(),
            };
            eprintln!(
                "PAIRED   {}i{i} {name} not-same operands {kids:?}",
                "  ".repeat(depth)
            );
            for k in kids.into_iter().rev() {
                at.push((k, depth + 1));
            }
        }
    }
    if let (Err(why), Some(&(at, head))) = (&dest, s.blame.first())
        && crate::asked::diag_set("VICTORY_PAIRED_DEBUG")
    {
        let ops: Vec<String> = old[head]
            .body
            .iter()
            .rev()
            .take(3)
            .map(|&i| {
                format!("{:?}", insts[i as usize].op)
                    .chars()
                    .take(60)
                    .collect()
            })
            .collect();
        eprintln!(
            "PAIRED pass: {why}: head b{head} (join b{}, {} blocks) at b{at} term {:?} arms {:?} last ops {ops:?}; ir {:?} {:?}",
            post[head],
            old.len(),
            old[head].term,
            successors(old[head].term)
                .iter()
                .map(|&t| (t, old[t].body.len(), old[t].term))
                .collect::<Vec<_>>(),
            s.m.owner_of(head),
            s.m.owner_of(at)
        );
    }
    let dest = dest?;
    s.m.terminate(s.entry, Term::Br(dest.ids[0][0]));
    s.entry = 0;
    let void = s.t.void;
    let mut values = Values(vec![None; insts.len()]);
    let mut pending = Vec::new();
    let mut def = vec![0usize; insts.len()];
    for (b, block) in old.iter().enumerate() {
        for &i in block.phis.iter().chain(&block.body) {
            def[i as usize] = b;
        }
    }
    let common = joint::Shared {
        insts: &insts,
        old: &old,
        g: &g,
        same: &same,
        abort: &abort,
        lanes,
        flat,
        shape,
        def: &def,
    };
    for &b in &g.rpo {
        if dest.jin[b] {
            // (a loop's limit way out is shared: it ends the program wherever it is reached)
            if abort[b] {
                s.m.terminate(dest.ids[b][0], Term::Ret);
            }
            continue;
        }
        let block = &old[b];
        let ids = dest.ids[b];
        let one = ids[0] == ids[1];
        let mut access = [None::<u8>; 2];
        for &i in block.phis.iter().filter(|_| !dest.jjoin[b]) {
            let ty = insts[i as usize].ty;
            let pair = if same[i as usize] {
                let phi = s.m.phi(ids[0], ty);
                [phi; 2]
            } else {
                let low = dest.ends[b].map_or(ids[0], |r| r.middle);
                [s.m.phi(low, ty), s.m.phi(ids[1], ty)]
            };
            values.0[i as usize] = Some(pair);
            pending.push((i, pair));
        }
        for &i in &block.body {
            let Inst { ty, op } = insts[i as usize].clone();
            let special: Option<Pair> = match &op {
                Op::Call(f, args) => {
                    let opcode = args
                        .first()
                        .and_then(|&a| s.m.int_value(a))
                        .ok_or("an unknown DXIL call")?;
                    match opcode {
                        111 => Some(lanes),
                        112 => Some([s.m.i32(2 * HALF); 2]),
                        96 => Some(flat),
                        95 => {
                            let dim =
                                s.m.int_value(args[1])
                                    .ok_or("a thread dimension that is not constant")?;
                            let dim = usize::try_from(dim)
                                .ok()
                                .filter(|&d| d < 3)
                                .ok_or("an invalid thread dimension")?;
                            let stride = s.m.i32(shape[..dim].iter().product());
                            let size = s.m.i32(shape[dim]);
                            Some(std::array::from_fn(|k| {
                                let at = s.m.bin(ids[k], Bin::UDiv, flat[k], stride);
                                s.m.bin(ids[k], Bin::URem, at, size)
                            }))
                        }
                        80 => {
                            let sync = s.m.int_value(args[1]).is_none_or(|mode| mode & 1 != 0);
                            if sync && !one {
                                return Err("a group barrier where only some lanes run");
                            }
                            if sync {
                                access = [Some(MET); 2];
                                Some([s.m.call(ids[0], V::Func(*f), args.clone()); 2])
                            } else {
                                None
                            }
                        }
                        110 | 113..=123 if !one => {
                            return Err("a wave operation where only some lanes run");
                        }
                        110 | 113..=123 => Some(wave(s, ids[0], *f, opcode, args, &values, None)?),
                        _ => None,
                    }
                }
                Op::Extract(V::Inst(a), field) if matches!(&insts[*a as usize].op, Op::Call(_, args) if s.m.int_value(args[0]) == Some(116)) =>
                {
                    let ballot = values.get(V::Inst(*a))?;
                    // (the word of each bank where the banks have blocks of their own)
                    Some(if *field < 2 {
                        let at = |s: &mut Shader, k: usize| {
                            s.m.extract(ids[k], ballot[*field as usize], 0)
                        };
                        let low = at(s, 0);
                        [low, if one { low } else { at(s, 1) }]
                    } else {
                        [s.m.i32(0); 2]
                    })
                }
                _ => None,
            };
            let pair = match special {
                Some(pair) => pair,
                None if one && same[i as usize] => {
                    let v = s.m.push(ids[0], ty, values.operation(&op, 0)?);
                    [v; 2]
                }
                None => {
                    // accesses to shared memory are fenced where the other lanes' accesses
                    // before them could be missed: a memory fence, no wait
                    let kind = match &op {
                        Op::Load(p) if shared(&s.m, values.get(*p)?[0]) => Some(READ),
                        Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, ..)
                            if shared(&s.m, values.get(*p)?[0]) =>
                        {
                            Some(WRITE)
                        }
                        _ => None,
                    };
                    let mut pair = [V::Const(0); 2];
                    for k in 0..2 {
                        let at = ids[k];
                        if let Some(kind) = kind {
                            let state = &mut access[if one { 0 } else { k }];
                            if !matches!(*state, Some(MET)) && *state != Some(kind) {
                                let mode = s.m.i32(8);
                                s.op(at, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
                            }
                            *state = Some(kind);
                        }
                        pair[k] = s.m.push(at, ty, values.operation(&op, k)?);
                    }
                    pair
                }
            };
            values.0[i as usize] = Some(pair);
        }
        if let Some(plan) = &dest.plans[b] {
            // (both banks together: the region ends where the join starts, or the program does)
            let end = joint::emit(s, &common, plan, &mut values, ids[0])?;
            let to = if plan.join < old.len() {
                Term::Br(dest.ids[plan.join][0])
            } else {
                Term::Ret
            };
            s.m.terminate(end, to);
            continue;
        }
        let banks = if dest.starts[b].is_some() || dest.inside[b].is_some() {
            2
        } else {
            1
        };
        for k in 0..banks {
            let target = |next| dest.to(b, next, k);
            let term = match block.term.ok_or("an unterminated block")? {
                Term::Br(t) => Term::Br(target(t)),
                Term::CondBr(c, t, f) => Term::CondBr(values.get(c)?[k], target(t), target(f)),
                Term::Ret => Term::Ret,
            };
            s.m.terminate(dest.from(b, k), term);
        }
    }
    for (i, pair) in pending {
        let Op::Phi(edges) = &insts[i as usize].op else {
            unreachable!()
        };
        for (k, phi) in pair.into_iter().enumerate() {
            if k == 1 && pair[0] == pair[1] {
                break;
            }
            let edges = edges
                .iter()
                .filter(|&&(_, pred)| g.reach[pred])
                .map(|&(v, pred)| Ok((values.get(v)?[k], dest.from(pred, k))))
                .collect::<Result<Vec<_>>>()?;
            s.m.set_phi(phi, edges);
        }
    }
    for (_, handle) in s
        .root_cbvs
        .iter_mut()
        .chain(&mut s.root_srvs)
        .chain(&mut s.root_uavs)
    {
        *handle = values.get(*handle)?[0];
    }
    // the replaced system values leave declarations nothing calls
    s.m.drop_unused_functions();
    s.flags |= flags::WAVE_OPS;
    s.wave_size = Some(HALF);
    s.threads = Some([group / 2, 1, 1]);
    Ok(())
}

/// A wave operation of the console wave as host wave operations over both banks. With `masked`
/// (the lanes each bank runs, and the console lane numbers) only those lanes take part.
fn wave(
    s: &mut Shader,
    b: usize,
    f: u32,
    opcode: i64,
    args: &[V],
    vals: &Values,
    masked: Option<(Pair, Pair)>,
) -> Result<Pair> {
    let arg = |i: usize| {
        args.get(i)
            .ok_or("a wave operation without its operand")
            .and_then(|&v| vals.get(v))
    };
    // (the operand `i` of bank `k`, where the lane is out of the bank's mask: `outside`)
    let operand = |s: &mut Shader, k: usize, i: usize, outside: Option<V>| -> Result<V> {
        let v = arg(i)?[k];
        Ok(match (masked, outside) {
            (Some((mask, _)), Some(out)) => s.m.select(b, mask[k], v, out),
            _ => v,
        })
    };
    let call = |s: &mut Shader, k: usize, outside: Option<V>| -> Result<V> {
        let mut operands = args
            .iter()
            .map(|&v| Ok(vals.get(v)?[k]))
            .collect::<Result<Vec<_>>>()?;
        if outside.is_some() && operands.len() > 1 {
            operands[1] = operand(s, k, 1, outside)?;
        }
        Ok(s.m.call(b, V::Func(f), operands))
    };
    // the first lane of the console wave that takes part, as a console lane number
    let first = |s: &mut Shader, mask: Pair, lanes: Pair| -> V {
        let none = s.m.i32(u32::MAX);
        let low = [0, 1].map(|k| {
            let at = s.m.select(b, mask[k], lanes[k], none);
            let (kind, unsigned) = (s.m.i8(2), s.m.i8(1));
            let t = s.t.i32;
            s.op(
                b,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                t,
                119,
                &[at, kind, unsigned],
            )
        });
        let t = s.t.i32;
        s.op(b, "binary.i32", Attr::ReadNone, t, 40, &low)
    };
    Ok(match opcode {
        // the first lane of the console wave is the first lane of bank 0
        110 => match masked {
            None => [call(s, 0, None)?, s.m.bool(false)],
            Some((mask, lanes)) => {
                let at = first(s, mask, lanes);
                [0, 1].map(|k| {
                    let is = s.m.cmp(b, pred::EQ, lanes[k], at);
                    s.m.bin(b, Bin::And, mask[k], is)
                })
            }
        },
        // some lane, every lane (the lanes outside the mask say no, and yes)
        113 | 114 => {
            let outside = masked.map(|_| s.m.bool(opcode == 114));
            let halves = [call(s, 0, outside)?, call(s, 1, outside)?];
            [s.m.bin(
                b,
                if opcode == 113 { Bin::Or } else { Bin::And },
                halves[0],
                halves[1],
            ); 2]
        }
        // the ballot of each bank is one word of the console wave's; the quad operations
        // never reach across the banks
        116 => {
            let outside = masked.map(|_| s.m.bool(false));
            [call(s, 0, outside)?, call(s, 1, outside)?]
        }
        122 | 123 => [call(s, 0, None)?, call(s, 1, None)?],
        117 => {
            let src = arg(1)?;
            let indices = arg(2)?;
            let mask = s.m.i32(HALF - 1);
            let wave_mask = s.m.i32(2 * HALF - 1);
            let mut read = |idx: V| {
                // V_READLANE uses the low six bits, including for the bank selection.
                let idx = s.m.bin(b, Bin::And, idx, wave_mask);
                let lane = s.m.bin(b, Bin::And, idx, mask);
                let lower = s.m.cmp(b, pred::IULE, idx, mask);
                let halves = src.map(|v| s.m.call(b, V::Func(f), vec![args[0], v, lane]));
                s.m.select(b, lower, halves[0], halves[1])
            };
            [read(indices[0]), read(indices[1])]
        }
        118 => match masked {
            None => [call(s, 0, None)?; 2],
            Some((mask, lanes)) => {
                // the lowest lane of either bank takes part: read it from its bank
                let at = first(s, mask, lanes);
                let width = s.m.i32(HALF - 1);
                let lane = s.m.bin(b, Bin::And, at, width);
                let low = s.m.cmp(b, pred::IULE, at, width);
                let name = s.m.funcs[f as usize]
                    .name
                    .replace("waveReadLaneFirst", "waveReadLaneAt");
                let name = name.strip_prefix("dx.op.").unwrap_or(&name).to_string();
                let src = arg(1)?;
                let ty = s.m.type_of(src[0]);
                let halves = src.map(|v| s.op(b, &name, Attr::NoUnwind, ty, 117, &[v, lane]));
                [s.m.select(b, low, halves[0], halves[1]); 2]
            }
        },
        119..=121 => {
            let kind =
                s.m.int_value(args[2])
                    .ok_or("a wave operation that is not constant")?;
            let ty = s.m.type_of(arg(1)?[0]);
            // what a lane outside the mask adds: nothing
            let outside = if masked.is_none() {
                None
            } else {
                let unsigned = args.get(3).and_then(|&a| s.m.int_value(a)) == Some(1);
                Some(match s.m.types[ty.0 as usize].clone() {
                    TypeDef::Int(bits) if bits <= 32 => {
                        let top = 1i64 << (bits - 1);
                        let v = match (opcode, kind) {
                            (120, 0) => -1,
                            (120, _) | (_, 0) => 0,
                            (_, 1) => 1,
                            (_, 2) if unsigned => -1,
                            (_, 2) => top - 1,
                            (_, _) if unsigned => 0,
                            _ => -top,
                        };
                        s.m.int_const(ty, v)
                    }
                    TypeDef::Float => s.m.f32(match kind {
                        0 => 0,
                        1 => 0x3f80_0000,
                        2 => 0x7f80_0000,
                        _ => 0xff80_0000,
                    }),
                    _ => return Err("a wave operation on an unknown type"),
                })
            };
            let halves = [call(s, 0, outside)?, call(s, 1, outside)?];
            // a prefix: bank 1 adds the total of bank 0
            let left = if opcode == 121 {
                let name = s.m.funcs[f as usize]
                    .name
                    .replace("dx.op.wavePrefixOp.", "waveActiveOp.");
                let name = name.strip_prefix("dx.op.").unwrap_or(&name).to_string();
                let low = operand(s, 0, 1, outside)?;
                s.op(b, &name, Attr::NoUnwind, ty, 119, &[low, args[2], args[3]])
            } else {
                halves[0]
            };
            let right = halves[1];
            let joined = match (opcode, kind) {
                (120, 0) => s.m.bin(b, Bin::And, left, right),
                (120, 1) => s.m.bin(b, Bin::Or, left, right),
                (120, 2) => s.m.bin(b, Bin::Xor, left, right),
                (120, _) => return Err("an unknown wave bit operation"),
                (_, 0) => s.m.bin(b, Bin::Add, left, right),
                (_, 1) => s.m.bin(b, Bin::Mul, left, right),
                (_, 2 | 3) => {
                    let (name, min, max) = match s.m.types[ty.0 as usize] {
                        TypeDef::Float => ("binary.f32", 36, 35),
                        TypeDef::Double => ("binary.f64", 36, 35),
                        TypeDef::Int(32) if s.m.int_value(args[3]) == Some(1) => {
                            ("binary.i32", 40, 39)
                        }
                        TypeDef::Int(32) => ("binary.i32", 38, 37),
                        _ => return Err("a wave operation on an unknown type"),
                    };
                    s.op(
                        b,
                        name,
                        Attr::ReadNone,
                        ty,
                        if kind == 2 { min } else { max },
                        &[left, right],
                    )
                }
                _ => return Err("an unknown wave operation"),
            };
            if opcode == 121 {
                [halves[0], joined]
            } else {
                [joined; 2]
            }
        }
        _ => return Err("a wave operation paired lanes do not have"),
    })
}

/// The group barriers (thread-group syncs) a module has.
pub(crate) fn sync_barriers(m: &Module) -> u32 {
    let mut n = 0;
    for blk in &m.blocks {
        for &i in &blk.body {
            if let Op::Call(_, args) = &m.insts[i as usize].op
                && args.first().and_then(|&a| m.int_value(a)) == Some(80)
                && args
                    .get(1)
                    .and_then(|&a| m.int_value(a))
                    .is_none_or(|mode| mode & 1 != 0)
            {
                n += 1;
            }
        }
    }
    n
}
