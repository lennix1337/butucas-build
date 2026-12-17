//! Split exact comparisons of packed register pairs before ordinary folding.
use super::{Bin, Cast, Inst, Module, Op, V, pred};

pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_PAIR_EQ").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy)]
enum Half {
    Value(V),
    Constant(u32),
}

impl Half {
    fn value(self, m: &mut Module) -> V {
        match self {
            Self::Value(v) => v,
            Self::Constant(k) => m.i32(k),
        }
    }
}

impl Module {
    fn pair_zext(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Cast(Cast::ZExt, word) = self.insts[id as usize].op else { return None };
        (self.int_bits(self.type_of(word)) == Some(32) && self.int_bits(self.type_of(v)) == Some(64)).then_some(word)
    }

    fn pair_high(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Bin(Bin::Shl, word, count) = self.insts[id as usize].op else { return None };
        if self.int_k(count) != Some((64, 32)) || self.int_bits(self.type_of(v)) != Some(64) {
            return None;
        }
        self.pair_zext(word)
    }

    fn packed_halves(&self, v: V) -> Option<[Half; 2]> {
        if let Some((64, k)) = self.int_k(v) {
            return Some([Half::Constant(k as u32), Half::Constant((k >> 32) as u32)]);
        }
        let V::Inst(id) = v else { return None };
        if self.int_bits(self.type_of(v)) != Some(64) {
            return None;
        }
        let Op::Bin(Bin::Or, a, b) = self.insts[id as usize].op else { return None };
        let ordered = |lo, hi| Some([Half::Value(self.pair_zext(lo)?), Half::Value(self.pair_high(hi)?)]);
        ordered(a, b).or_else(|| ordered(b, a))
    }

    /// A packed 64-bit word is an injective concatenation of its two 32-bit
    /// halves. EQ is the conjunction of the two equalities; NE is the
    /// disjunction of the two inequalities. Preserve both comparisons even
    /// for identical operands; no speculation, new memory access or movement
    /// of instructions. Only the explicit join64 shape and literals qualify.
    pub(super) fn split_packed_pair_eq(&mut self) -> bool {
        let reached = self.reached();
        let mut changed = false;
        for block in 0..self.blocks.len() {
            if !reached[block] {
                continue;
            }
            let body = std::mem::take(&mut self.blocks[block].body);
            let mut out = Vec::with_capacity(body.len());
            for id in body {
                if let Op::Cmp(p @ (pred::EQ | pred::NE), a, b) = self.insts[id as usize].op
                    && let (Some([al, ah]), Some([bl, bh])) = (self.packed_halves(a), self.packed_halves(b))
                    && !(matches!(a, V::Const(_)) && matches!(b, V::Const(_)))
                {
                    let (al, ah, bl, bh) = (al.value(self), ah.value(self), bl.value(self), bh.value(self));
                    let ty = self.insts[id as usize].ty;
                    let lo = self.insts.len() as u32;
                    self.insts.push(Inst { ty, op: Op::Cmp(p, al, bl) });
                    let hi = self.insts.len() as u32;
                    self.insts.push(Inst { ty, op: Op::Cmp(p, ah, bh) });
                    if let Some(&origin) = self.origins.get(&id) {
                        self.origins.insert(lo, origin);
                        self.origins.insert(hi, origin);
                    }
                    let op = if p == pred::EQ { Bin::And } else { Bin::Or };
                    self.insts[id as usize].op = Op::Bin(op, V::Inst(lo), V::Inst(hi));
                    out.extend([lo, hi]);
                    changed = true;
                }
                out.push(id);
            }
            self.blocks[block].body = out;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Attr;
    use crate::emit::shader::Shader;

    fn id(v: V) -> usize {
        let V::Inst(id) = v else { panic!("expected instruction") };
        id as usize
    }

    fn pack(s: &mut Shader, lo: V, hi: V, shift: i64, cast: Cast, swapped: bool) -> V {
        let t = s.m.int(64);
        let lo = s.m.cast(s.entry, cast, lo, t);
        let hi = s.m.cast(s.entry, Cast::ZExt, hi, t);
        let shift = s.m.int_const(t, shift);
        let hi = s.m.bin(s.entry, Bin::Shl, hi, shift);
        let (lo, hi) = if swapped { (hi, lo) } else { (lo, hi) };
        s.m.bin(s.entry, Bin::Or, lo, hi)
    }

    fn thread(s: &mut Shader, axis: u32) -> V {
        let axis = s.m.i32(axis);
        s.op(s.entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[axis])
    }

    #[test]
    fn pair_eq_only_rewrites_explicit_disjoint_packing() {
        let mut s = Shader::new(false);
        let (x, y, z) = (thread(&mut s, 0), thread(&mut s, 1), thread(&mut s, 2));
        let a = pack(&mut s, x, y, 32, Cast::ZExt, false);
        let b = pack(&mut s, y, z, 32, Cast::ZExt, true);
        let bad_shift = pack(&mut s, x, y, 31, Cast::ZExt, false);
        let bad_ext = pack(&mut s, x, y, 32, Cast::SExt, false);
        let t = s.m.int(64);
        let literal = s.m.int_const(t, 0x1234_5678_9abc_def0);
        let eq = s.m.cmp(s.entry, pred::EQ, a, b);
        let ne = s.m.cmp(s.entry, pred::NE, literal, a);
        let relational = s.m.cmp(s.entry, pred::IULT, a, b);
        let overlapping = s.m.cmp(s.entry, pred::EQ, a, bad_shift);
        let signed = s.m.cmp(s.entry, pred::NE, bad_ext, a);
        assert!(s.m.split_packed_pair_eq());
        for (result, comb, pred, halves) in [
            (eq, Bin::And, pred::EQ, [(x, y), (y, z)]),
            (ne, Bin::Or, pred::NE, [(s.m.i32(0x9abc_def0), x), (s.m.i32(0x1234_5678), y)]),
        ] {
            let Op::Bin(got, lo, hi) = s.m.insts[id(result)].op else { panic!("expected split") };
            assert_eq!(got, comb);
            for (v, (a, b)) in [lo, hi].into_iter().zip(halves) {
                assert!(matches!(s.m.insts[id(v)].op, Op::Cmp(p, x, y) if p == pred && x == a && y == b));
                let body = &s.m.blocks[s.entry].body;
                assert!(body.iter().position(|&i| i as usize == id(v)).unwrap()
                    < body.iter().position(|&i| i as usize == id(result)).unwrap());
            }
        }
        assert!(matches!(s.m.insts[id(relational)].op, Op::Cmp(pred::IULT, ..)));
        assert!(matches!(s.m.insts[id(overlapping)].op, Op::Cmp(pred::EQ, ..)));
        assert!(matches!(s.m.insts[id(signed)].op, Op::Cmp(pred::NE, ..)));
        assert!(!s.m.split_packed_pair_eq());
    }

    #[test]
    fn packed_pair_equality_word_edges_and_random_bits() {
        let edges = [0u32, 1, 0x7fff_ffff, 0x8000_0000, 0xffff_fffe, u32::MAX];
        let check = |a: [u32; 2], b: [u32; 2]| {
            let pack = |[lo, hi]: [u32; 2]| u64::from(lo) | (u64::from(hi) << 32);
            assert_eq!(pack(a) == pack(b), (a[0] == b[0]) && (a[1] == b[1]));
            assert_eq!(pack(a) != pack(b), (a[0] != b[0]) || (a[1] != b[1]));
        };
        for a in edges {
            for b in edges {
                for c in edges {
                    for d in edges {
                        check([a, b], [c, d]);
                    }
                }
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u32
        };
        for _ in 0..10_000 {
            let a = [next(), next()];
            check(a, [next(), next()]);
            check(a, a);
            check(a, [a[0], next()]);
            check(a, [next(), a[1]]);
        }
    }
}
