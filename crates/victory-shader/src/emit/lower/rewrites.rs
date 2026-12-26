use super::*;

/// Exact float rewrites from Mandy 52db6f8d (after trustno1-coder/VIctory-NVIDIA
/// d08360e3, mizzied, GPL-3.0-or-later). Translation switches, off by default;
/// their values also belong to the shader cache's key.
pub(super) fn minmax_nonzero() -> bool {
    #[cfg(test)]
    if let Some((on, _)) = TEST_FLOAT_REWRITES.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_MINMAX_NONZERO"))
}

pub(super) fn med3_clamp_on() -> bool {
    #[cfg(test)]
    if let Some((_, on)) = TEST_FLOAT_REWRITES.get() {
        return on;
    }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_MED3_CLAMP"))
}

impl Lower<'_> {
    /// With two normal or infinite bounds the median is `min(max(x, lo), hi)`.
    /// A NaN `x` gives `lo` in both forms. Zero and subnormal bounds retain the
    /// general form: a host's tie-breaking and denormal mode can affect their bits.
    pub(super) fn med3_clamp(&mut self, a: V, b: V, third: V) -> Option<V> {
        let k = [a, b, third].map(|v| self.s.m.float_k(v).map(f32::to_bits));
        let (x, c1, c2) = match k {
            [None, Some(p), Some(q)] => (a, p, q),
            [Some(p), None, Some(q)] => (b, p, q),
            [Some(p), Some(q), None] => (third, p, q),
            _ => return None,
        };
        let exceptional = |k: u32| k & 0x7FFF_FFFF > 0x7F80_0000 || k & 0x7F80_0000 == 0;
        if exceptional(c1) || exceptional(c2) {
            return None;
        }
        // Order without host floating-point arithmetic, including negative infinities.
        let key = |k: u32| if k & 0x8000_0000 != 0 { !k } else { k | 0x8000_0000 };
        let (lo, hi) = if key(c1) <= key(c2) { (c1, c2) } else { (c2, c1) };
        let (lo, hi) = (self.s.m.f32(lo), self.s.m.f32(hi));
        let t = self.binary(35, x, lo);
        Some(self.binary(36, t, hi))
    }

    pub(super) fn lds_sub_cas_enabled() -> bool {
        #[cfg(test)]
        if let Some(on) = TEST_LDS_SUB_CAS.get() {
            return on;
        }
        static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
        *ON.get(|| {
            crate::asked::var_os("VICTORY_SHADER_LDS_SUB_CAS").is_some_and(|v| v != "0")
        })
    }

    /// Optional workaround for a driver compiler failure on LDS subtract, also spelled
    /// `atomic add (0 - data)`. Keep wrapping arithmetic and the old value returned by DS.
    pub(super) fn lds_int_sub(&mut self, p: V, data: V) -> V {
        let pre = self.cur;
        let init = self.s.m.load(pre, p);
        let (lp, exit) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(pre, Term::Br(lp));
        let old = self.s.m.phi(lp, self.s.t.i32);
        let new = self.s.m.bin(lp, Bin::Sub, old, data);
        let prev = self.s.m.cmpxchg(lp, p, old, new);
        let done = self.s.m.cmp(lp, pred::EQ, prev, old);
        self.s.m.set_phi(old, vec![(init, pre), (prev, lp)]);
        self.s.m.terminate(lp, Term::CondBr(done, exit, lp));
        self.cur = exit;
        old
    }
}
