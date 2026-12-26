//! A light loop a console wave walks together, walked by each lane over its own lights.
//!
//! The title's programs that light a point from a list of lights OR the lanes' masks of lights over the wave and take
//! the union's bits from the lowest; a lane runs a light only where its own mask holds the bit (`bit & own != 0`, a
//! branch of the lane). The console's scalar unit needs the one mask. Here a warp whose lanes lie far apart (the hits
//! of rays) takes a turn for every light any of them has.
//!
//! The rewrite gives each lane the mask `own | top`, `top` being the union's highest bit. A lane then takes its own
//! bits in the order it did, and its last turn is the union's last turn: every value that leaves the loop is the one
//! it had. A turn a lane no longer takes is one whose branch it did not enter, and the pass checks that such a turn
//! changes nothing the loop carries and that the loop reads the walked mask for its own steps alone. Exact for every
//! input. A loop of any other shape is left as it is.
//!
//! Lanes now leave the loop after different numbers of turns. As after any loop a lane leaves by its own branch in
//! this translator, a later wave operation counts on the driver bringing them together there.
//!
//! The walked mask is read with `waveReadLaneFirst`, so a console wave of 64 run as two host waves (whose loop asks
//! both halves through group memory) is not of this shape.

use std::collections::HashSet;

use super::*;

/// `VICTORY_LANE_LIGHT_LOOPS=0` leaves every light loop as the console walks it. On unset: the rewrite is exact.
pub(crate) fn on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::not_zero("VICTORY_LANE_LIGHT_LOOPS"))
}

/// `dx.op` codes the pass names.
const FIRST_BIT_LOW: i64 = 32;
const READ_FIRST: i64 = 118;
const WAVE_BIT: i64 = 120;
const BINDING_HANDLE: i64 = 217;
const HEAP_HANDLE: i64 = 218;
/// `WaveBitOpKind::Or`.
const OR: i64 = 1;

/// What a turn of the loop may call: handles, reads, samples with no derivative and arithmetic. Nothing that writes,
/// waits or asks the other lanes (`waveReadLaneFirst` is looked at on its own).
fn may_take_a_turn(code: i64) -> bool {
    matches!(code, 6..=56 | 59 | 62 | 63 | 65 | 66 | 68 | 72..=74 | 130 | 131 | 139 | 216..=218 | 223 | 224)
}

/// What gives the same to every lane that passes it the same, in a loop that writes nothing.
fn of_its_arguments(code: i64) -> bool {
    matches!(code, 6..=56 | 59 | 68 | 130 | 131 | 139 | 216..=218)
}

/// Whether the instruction `i` is written, as far as `live` (taken before any rewrite) knows it.
fn written(live: &[bool], i: u32) -> bool {
    live.get(i as usize).copied().unwrap_or(true)
}

/// A block that ends like a light loop's head, before the rest of the loop is looked at.
struct Head {
    head: usize,
    /// The phi of the walked mask, and the `waveReadLaneFirst` that reads it.
    mask: u32,
    first: u32,
    union: V,
    own: V,
    before: usize,
    latch: usize,
    latched: V,
    bit: V,
    index: V,
    body: usize,
    skip: usize,
}

/// A loop to rewrite: its blocks, and the reads of the first lane's value that every lane of a turn holds itself.
struct Walk {
    blocks: Vec<usize>,
    own_reads: Vec<(u32, V)>,
}

impl Module {
    /// The `dx.op` code and the arguments of a call.
    fn dx_call(&self, v: V) -> Option<(i64, &[V])> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        if !self.funcs[*f as usize].name.starts_with("dx.op.") {
            return None;
        }
        Some((self.int_value(*args.first()?)?, args.as_slice()))
    }

    fn operands_of(&self, v: V, op: Bin) -> Option<(V, V)> {
        let V::Inst(i) = v else { return None };
        match self.insts[i as usize].op {
            Op::Bin(o, a, b) if o == op => Some((a, b)),
            _ => None,
        }
    }

    fn compared(&self, v: V, test: u8) -> Option<(V, V)> {
        let V::Inst(i) = v else { return None };
        match self.insts[i as usize].op {
            Op::Cmp(p, a, b) if p == test => Some((a, b)),
            _ => None,
        }
    }

    /// The `i` of `1 << (i & 31)` (the translation masks a shift amount, sometimes twice), with `i` the lowest set bit
    /// of `of`.
    fn lowest_bit_of(&self, bit: V, of: V) -> Option<V> {
        let (one, mut at) = self.operands_of(bit, Bin::Shl)?;
        if self.int_value(one) != Some(1) {
            return None;
        }
        while let Some((a, b)) = self.operands_of(at, Bin::And) {
            at = if self.int_value(b) == Some(31) {
                a
            } else if self.int_value(a) == Some(31) {
                b
            } else {
                return None;
            };
        }
        let (code, args) = self.dx_call(at)?;
        (code == FIRST_BIT_LOW && args.get(1) == Some(&of)).then_some(at)
    }

    /// The instructions and branches that read `v`; a phi nothing reads is never written, so it is no reader.
    fn readers(&self, v: V, live: &[bool]) -> (Vec<u32>, usize) {
        let mut insts = Vec::new();
        let mut branches = 0;
        for block in &self.blocks {
            for &i in block.phis.iter().chain(&block.body) {
                if !written(live, i) {
                    continue;
                }
                let mut reads = false;
                for_each_operand(&self.insts[i as usize].op, |x| reads |= x == v);
                if reads {
                    insts.push(i);
                }
            }
            if matches!(block.term, Some(Term::CondBr(c, ..)) if c == v) {
                branches += 1;
            }
        }
        (insts, branches)
    }

    /// `block` as the head of a light loop: `first = waveReadLaneFirst(mask)`, `bit = 1 << firstbitlow(first)`, and a
    /// branch on `(bit & own) != 0`, where `mask` starts as the wave's OR of `own` and goes on as `bit ^ first`.
    fn light_head(&self, block: usize, unions: &[(V, V)]) -> Option<Head> {
        let Some(Term::CondBr(gate, body, skip)) = self.blocks[block].term else { return None };
        let (a, b) = self.compared(gate, pred::NE)?;
        let both = if self.int_value(a) == Some(0) {
            b
        } else if self.int_value(b) == Some(0) {
            a
        } else {
            return None;
        };
        let (a, b) = self.operands_of(both, Bin::And)?;
        for &first in &self.blocks[block].body {
            let Some((READ_FIRST, args)) = self.dx_call(V::Inst(first)) else { continue };
            let Some(&V::Inst(mask)) = args.get(1) else { continue };
            if !self.blocks[block].phis.contains(&mask) {
                continue;
            }
            let Op::Phi(edges) = &self.insts[mask as usize].op else { continue };
            let &[x, y] = edges.as_slice() else { continue };
            for ((union, before), (latched, latch)) in [(x, y), (y, x)] {
                let Some(&(_, own)) = unions.iter().find(|u| u.0 == union) else { continue };
                let bit = if a == own {
                    b
                } else if b == own {
                    a
                } else {
                    continue;
                };
                let Some(index) = self.lowest_bit_of(bit, V::Inst(first)) else { continue };
                let Some((p, q)) = self.operands_of(latched, Bin::Xor) else { continue };
                if !(p == bit && q == V::Inst(first) || q == bit && p == V::Inst(first)) {
                    continue;
                }
                return Some(Head { head: block, mask, first, union, own, before, latch, latched, bit, index, body, skip });
            }
        }
        None
    }

    /// Whether every lane of one turn holds the same `v`: it comes from the light's number and from what is the same
    /// for the whole wave.
    fn same_in_a_turn(&self, v: V, turn: [V; 2], seen: &mut HashSet<u32>) -> bool {
        let V::Inst(i) = v else { return true };
        if turn.contains(&v) || !seen.insert(i) {
            return true;
        }
        match &self.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                self.same_in_a_turn(*a, turn, seen) && self.same_in_a_turn(*b, turn, seen)
            }
            Op::Cast(_, a) | Op::Extract(a, _) => self.same_in_a_turn(*a, turn, seen),
            Op::Select(a, b, c) => [*a, *b, *c].into_iter().all(|x| self.same_in_a_turn(x, turn, seen)),
            // (a first-lane read of what every lane of the turn holds is that value)
            Op::Call(_, args) => {
                self.dx_call(v).is_some_and(|(code, _)| code == READ_FIRST || of_its_arguments(code))
                    && args.iter().all(|&x| self.same_in_a_turn(x, turn, seen))
            }
            // the counter of a loop around this one: a constant, then itself plus a constant. (No other phi: which
            // constant a lane holds after its own branch is the lane's.)
            Op::Phi(edges) => {
                let step = |x: V| {
                    self.operands_of(x, Bin::Add).is_some_and(|(a, b)| a == v && matches!(b, V::Const(_)))
                };
                matches!(edges.as_slice(), &[(x, _), (y, _)]
                    if matches!(x, V::Const(_)) && step(y) || matches!(y, V::Const(_)) && step(x))
            }
            _ => false,
        }
    }

    /// The whole loop of `h`, if the rewrite is exact for it; else what stands in the way.
    fn light_walk(&self, h: &Head, preds: &[Vec<usize>], live: &[bool]) -> Result<Walk, &'static str> {
        // every block that reaches the way back without passing the head
        let mut inside = vec![false; self.blocks.len()];
        inside[h.head] = true;
        let mut work = vec![h.latch];
        let mut blocks = vec![h.head];
        while let Some(b) = work.pop() {
            if inside[b] {
                continue;
            }
            if preds[b].is_empty() {
                return Err("the head does not stand before the whole loop");
            }
            inside[b] = true;
            blocks.push(b);
            work.extend(preds[b].iter().copied());
        }
        if inside[h.before] || !inside[h.body] || !inside[h.skip] {
            return Err("not the loop's shape");
        }
        // the lane that does not enter the branch: straight to where the two ways meet
        let skip = &self.blocks[h.skip];
        let Some(Term::Br(meet)) = skip.term else { return Err("the way past the branch branches") };
        if !skip.body.is_empty() || !skip.phis.is_empty() || preds[h.skip] != [h.head] {
            return Err("the way past the branch does something");
        }
        let Some(Term::CondBr(done, out, again)) = self.blocks[meet].term else { return Err("no way out after the branch") };
        let last = self.compared(done, pred::EQ).is_some_and(|(a, b)| {
            let first = V::Inst(h.first);
            a == first && b == h.bit || b == first && a == h.bit
        });
        if !last || inside[out] || again != h.latch {
            return Err("the way out is not the union's last bit");
        }
        for &b in &blocks {
            let leaves = successors(self.blocks[b].term)
                .iter()
                .any(|&t| !inside[t] && !(b == meet && t == out) && !self.aborts.contains(&t));
            if leaves {
                return Err("a second way out");
            }
        }
        // what the loop carries stays as it was on the way past the branch
        let Some(Term::CondBr(limit, ..)) = self.blocks[h.latch].term else { return Err("a way back with no limit") };
        for &p in &self.blocks[h.head].phis {
            if p == h.mask || !written(live, p) {
                continue;
            }
            let Op::Phi(edges) = &self.insts[p as usize].op else { return Err("not a phi") };
            let Some(&(v, _)) = edges.iter().find(|e| e.1 == h.latch) else { return Err("a phi with no way back") };
            let carried = V::Inst(p);
            if v == carried {
                continue;
            }
            let kept = matches!(v, V::Inst(q) if self.blocks[meet].phis.contains(&q)
                && matches!(&self.insts[q as usize].op,
                    Op::Phi(ways) if ways.iter().any(|&(x, from)| from == h.skip && x == carried)));
            // the translation's own count of turns, read by its limit alone
            let counter = self.operands_of(v, Bin::Add).is_some_and(|(a, b)| a == carried && matches!(b, V::Const(_)))
                && self.readers(carried, live).0.iter().all(|&i| V::Inst(i) == v)
                && self.readers(carried, live).1 == 0
                && self.readers(v, live).0.iter().all(|&i| i == p || V::Inst(i) == limit)
                && self.readers(limit, live).0.is_empty();
            if !kept && !counter {
                return Err("a value carried past the branch changes");
            }
        }
        // the OR was taken by the lanes that enter together: no ways join between it and the loop's entry, so each
        // holds the one union, with its own word in it
        let mut at = h.before;
        while !self.blocks[at].body.iter().any(|&i| V::Inst(i) == h.union) {
            let &[one] = preds[at].as_slice() else { return Err("ways join between the OR and the loop") };
            at = one;
        }
        // the walked mask is another before the last turn: in the loop, only the walk's own steps may read it
        let within: HashSet<u32> =
            blocks.iter().flat_map(|&b| self.blocks[b].phis.iter().chain(&self.blocks[b].body)).copied().collect();
        let only = |v: V, by: &[V]| {
            self.readers(v, live).0.iter().all(|&i| !within.contains(&i) || by.contains(&V::Inst(i)))
        };
        let (mask, first) = (V::Inst(h.mask), V::Inst(h.first));
        if !only(mask, &[first]) || !only(first, &[h.index, h.latched, done]) || !only(h.latched, &[mask]) {
            return Err("the walked mask is read by more than the walk");
        }
        let turn = [h.index, h.bit];
        let mut own_reads = Vec::new();
        for &b in &blocks {
            for &i in &self.blocks[b].body {
                match &self.insts[i as usize].op {
                    Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => {}
                    Op::Call(_, args) => {
                        if i == h.first {
                            continue;
                        }
                        let Some((code, _)) = self.dx_call(V::Inst(i)) else { return Err("a call of another kind") };
                        if code == READ_FIRST {
                            let Some(&read) = args.get(1) else { return Err("a first-lane read of nothing") };
                            if !self.same_in_a_turn(read, turn, &mut HashSet::new()) {
                                return Err("a first-lane value the lanes of a turn need not share");
                            }
                            own_reads.push((i, read));
                        } else if !may_take_a_turn(code) {
                            return Err("a write, a wait or a wave operation");
                        }
                    }
                    _ => return Err("an access to memory"),
                }
            }
        }
        Ok(Walk { blocks, own_reads })
    }

    /// Every read of `old` reads `new`.
    fn read_instead(&mut self, old: V, new: V) {
        let swap = |v: &mut V| {
            if *v == old {
                *v = new;
            }
        };
        for inst in &mut self.insts {
            match &mut inst.op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
                    swap(a);
                    swap(b);
                }
                Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => swap(v),
                Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
                    swap(a);
                    swap(b);
                    swap(c);
                }
                Op::Call(_, args) => args.iter_mut().for_each(swap),
                Op::Phi(edges) => edges.iter_mut().for_each(|e| swap(&mut e.0)),
                Op::Gep(_, p, at) => {
                    swap(p);
                    at.iter_mut().for_each(swap);
                }
            }
        }
        for block in &mut self.blocks {
            if let Some(Term::CondBr(c, ..)) = &mut block.term {
                swap(c);
            }
        }
    }

    fn rewrite_walk(&mut self, h: &Head, walk: &Walk) {
        // the union's highest bit, at the end of the block the loop is entered from
        let mut smear = h.union;
        for by in [1, 2, 4, 8, 16] {
            let by = self.i32(by);
            let lower = self.bin(h.before, Bin::LShr, smear, by);
            smear = self.bin(h.before, Bin::Or, smear, lower);
        }
        let one = self.i32(1);
        let below = self.bin(h.before, Bin::LShr, smear, one);
        let top = self.bin(h.before, Bin::Xor, smear, below);
        let start = self.bin(h.before, Bin::Or, h.own, top);
        self.set_phi(V::Inst(h.mask), vec![(start, h.before), (h.latched, h.latch)]);
        // each lane walks its own mask
        self.read_instead(V::Inst(h.first), V::Inst(h.mask));
        self.blocks[h.head].body.retain(|&i| i != h.first);
        for &(i, mut read) in &walk.own_reads {
            // (a read of a read that goes too: the value under both)
            while let Some(&(_, under)) = walk.own_reads.iter().find(|r| V::Inst(r.0) == read) {
                read = under;
            }
            self.read_instead(V::Inst(i), read);
            for &b in &walk.blocks {
                self.blocks[b].body.retain(|&x| x != i);
            }
        }
        // the lanes of a turn hold different lights now, so what picks a resource by the light may differ
        let yes = self.bool(true);
        for &b in &walk.blocks {
            for i in self.blocks[b].body.clone() {
                let pick = match self.dx_call(V::Inst(i)) {
                    Some((HEAP_HANDLE, _)) => true,
                    Some((BINDING_HANDLE, args)) => !matches!(args.get(2), Some(V::Const(_))),
                    _ => false,
                };
                if pick
                    && let Op::Call(_, args) = &mut self.insts[i as usize].op
                    && let Some(uniform) = args.get_mut(3)
                {
                    // both handle calls take "non-uniform index" fourth
                    *uniform = yes;
                }
            }
        }
    }

    /// Rewrites every light loop of the shape above; how many were, and why each of the others was left.
    pub(crate) fn lane_light_loops(&mut self) -> (usize, Vec<&'static str>) {
        let mut left = Vec::new();
        // the waves' ORs, each with the lane's own word
        let mut unions = Vec::new();
        for block in &self.blocks {
            for &i in &block.body {
                if let Some((WAVE_BIT, args)) = self.dx_call(V::Inst(i))
                    && args.get(2).and_then(|&k| self.int_value(k)) == Some(OR)
                    && let Some(&own) = args.get(1)
                {
                    unions.push((V::Inst(i), own));
                }
            }
        }
        if unions.is_empty() {
            return (0, left);
        }
        // (the ways from blocks the entry reaches: a clean-up leaves others behind)
        let reached = self.reached();
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for (b, block) in self.blocks.iter().enumerate().filter(|b| reached[b.0]) {
            for &t in successors(block.term).iter() {
                preds[t].push(b);
            }
        }
        let live = self.live();
        let mut done = 0;
        for block in 0..self.blocks.len() {
            let Some(head) = self.light_head(block, &unions) else { continue };
            match self.light_walk(&head, &preds, &live) {
                Ok(walk) => {
                    self.rewrite_walk(&head, &walk);
                    done += 1;
                }
                Err(why) => left.push(why),
            }
        }
        if done != 0 {
            // (the first-lane read's declaration may have lost its last call, and the validator refuses one unused)
            self.drop_unused_functions();
        }
        (done, left)
    }
}
