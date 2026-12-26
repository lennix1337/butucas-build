//! Small arithmetic building blocks the ALU code shares: unary and binary forms,
//! min/max, fused multiply-add, 16-bit rounding, bit-field extract, median, fract, trigonometry
//! in turns, the legacy multiply and the boolean and atom helpers. No operand decoding here
//! (see `operands`) and no dispatch (see `valu`).

use super::*;

impl<'a> Lower<'a> {
    pub(super) fn unary(&mut self, op: u32, f: V) -> V {
        self.s.op(
            self.cur,
            "unary.f32",
            Attr::ReadNone,
            self.s.t.f32,
            op,
            &[f],
        )
    }

    pub(super) fn binary(&mut self, op: u32, a: V, b: V) -> V {
        self.s.op(
            self.cur,
            "binary.f32",
            Attr::ReadNone,
            self.s.t.f32,
            op,
            &[a, b],
        )
    }

    /// The hardware's maximum (`max`) or minimum of two floats: as DXIL's
    /// FMax/FMin, but -0 orders below +0 (RDNA2 ISA, `v_max_f32`), where
    /// the compare and select DXIL specifies gives either zero.
    pub(super) fn max_min(&mut self, max: bool, a: V, b: V) -> V {
        let c = self.cur;
        let r = self.binary(if max { 35 } else { 36 }, a, b);
        if host_rdna() & super::super::rdna::MAX_MIN != 0 {
            return r;
        }
        // This is a test of the operand bits, not a floating-point comparison:
        // even a NaN or subnormal constant makes the two-zero branch impossible.
        let nonzero = |v: V, m: &super::super::bitcode::Module| m.float_k(v).is_some_and(|k| k.to_bits() & 0x7FFF_FFFF != 0);
        if minmax_nonzero() && (nonzero(a, &self.s.m) || nonzero(b, &self.s.m)) {
            return r;
        }
        let (ia, ib) = (self.as_int(a), self.as_int(b));
        let either = self.s.m.bin(c, Bin::Or, ia, ib);
        let magnitude = self.s.m.i32(0x7FFF_FFFF);
        let either = self.s.m.bin(c, Bin::And, either, magnitude);
        let zero = self.s.m.i32(0);
        let zeros = self.s.m.cmp(c, pred::EQ, either, zero);
        // Of two zeros, +0 unless both are -0 (max), -0 unless neither (min).
        let op = if max { Bin::And } else { Bin::Or };
        let sign = self.s.m.bin(c, op, ia, ib);
        let signed = self.as_float(sign);
        self.s.m.select(c, zeros, signed, r)
    }

    pub(super) fn fmad(&mut self, a: V, b: V, c: V) -> V {
        self.s.op(
            self.cur,
            "tertiary.f32",
            Attr::ReadNone,
            self.s.t.f32,
            46,
            &[a, b, c],
        )
    }

    /// `x` as a normalized 16-bit integer in the low 16 bits of an i32
    /// (`v_cvt_pknorm_*16_f32`): see the caller.
    pub(super) fn pknorm_half(&mut self, x: V, signed: bool) -> V {
        let c = self.cur;
        let clamped = if signed {
            let (lo, hi) = (self.s.m.f32((-1.0f32).to_bits()), self.s.m.f32(1.0f32.to_bits()));
            let m = self.binary(35, x, lo);
            let m = self.binary(36, m, hi);
            // DXIL's max and min hand back the other operand for a NaN.
            let ordered = self.s.m.cmp(c, pred::ORD, x, x);
            let zero = self.s.m.f32(0);
            self.s.m.select(c, ordered, m, zero)
        } else {
            // Saturate: 0 for NaN, as the hardware's conversion.
            self.unary(7, x)
        };
        let scale = self.s.m.f32(if signed { 32767.0f32 } else { 65535.0f32 }.to_bits());
        let scaled = self.s.m.bin(c, Bin::Mul, clamped, scale);
        let rounded = self.unary(26, scaled);
        let op = if signed { Cast::FpToSi } else { Cast::FpToUi };
        let n = self.s.m.cast(c, op, rounded, self.s.t.i32);
        let mask = self.s.m.i32(0xFFFF);
        self.s.m.bin(c, Bin::And, n, mask)
    }

    /// `f` as an f16 in the low bits, rounded toward zero: the nearest-even
    /// conversion, one step back toward zero where it rounded away (which
    /// also turns an overflow to infinity into the largest finite half).
    pub(super) fn f16_toward_zero(&mut self, f: V) -> V {
        let c = self.cur;
        let i32t = self.s.t.i32;
        let h = self
            .s
            .op(c, "legacyF32ToF16", Attr::ReadNone, i32t, 130, &[f]);
        let back = self
            .s
            .op(c, "legacyF16ToF32", Attr::ReadNone, self.s.t.f32, 131, &[h]);
        let (fa, ba) = (self.unary(6, f), self.unary(6, back));
        // Ordered: never for NaN.
        let away = self.s.m.cmp(c, pred::OGT, ba, fa);
        let one = self.s.m.i32(1);
        let stepped = self.s.m.bin(c, Bin::Sub, h, one);
        self.s.m.select(c, away, stepped, h)
    }

    /// `f` as an f16 in the low bits, rounded to nearest, ties to even, as the console's
    /// 16-bit float operations round, whatever the host's own conversion does: D3D lets
    /// `f32tof16` round toward zero, and the NVIDIA driver's does (measured on an RTX 4070:
    /// `wave64_tests`). The conversion toward zero, or the next half away from zero where
    /// that one is nearer, or as near and the first one odd. Past the largest half the next
    /// one counts as 2^16, the bound IEEE rounds by, so 65520 and up become infinity.
    /// (`f` is an f32 result of two halves here; rounding it again to 16 bits gives the
    /// rounding of the exact result, 24 bits being more than twice 11 and two.)
    pub(super) fn f16_nearest(&mut self, f: V) -> V {
        let c = self.cur;
        let f32t = self.s.t.f32;
        let lo = self.f16_toward_zero(f);
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        let hi = self.s.m.bin(c, Bin::Add, lo, one);
        let size = |l: &mut Self, h: V| {
            let w = l.s.op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h]);
            l.unary(6, w)
        };
        let (below, above) = (size(self, lo), size(self, hi));
        let (magnitude, infinity) = (self.s.m.i32(0x7FFF), self.s.m.i32(0x7C00));
        let m = self.s.m.bin(c, Bin::And, hi, magnitude);
        let top = self.s.m.cmp(c, pred::EQ, m, infinity);
        let bound = self.s.m.f32(65536.0f32.to_bits());
        let above = self.s.m.select(c, top, bound, above);
        let fa = self.unary(6, f);
        // (both differences are exact: the three values lie within one half's step)
        let under = self.s.m.bin(c, Bin::Sub, fa, below);
        let over = self.s.m.bin(c, Bin::Sub, above, fa);
        // Ordered: never for NaN, which stays what the conversion made of it.
        let nearer = self.s.m.cmp(c, pred::OLT, over, under);
        let tie = self.s.m.cmp(c, pred::OEQ, over, under);
        let odd = self.s.m.bin(c, Bin::And, lo, one);
        let odd = self.s.m.cmp(c, pred::NE, odd, zero);
        let tie = self.s.m.bin(c, Bin::And, tie, odd);
        let up = self.s.m.bin(c, Bin::Or, nearer, tie);
        self.s.m.select(c, up, hi, lo)
    }

    /// `(a >> off[4:0]) & ((1 << width) - 1)`, sign-extended from the field's
    /// top bit when `signed`; widths from 32 on take every bit. A signed
    /// field that runs past bit 31 extends from bit 31, as the hardware
    /// does: the shift is arithmetic then.
    pub(super) fn bfe(&mut self, a: V, off: V, width: V, signed: bool) -> V {
        let c = self.cur;
        let (k31, k32, zero, one, ones) = (
            self.s.m.i32(31),
            self.s.m.i32(32),
            self.s.m.i32(0),
            self.s.m.i32(1),
            self.s.m.i32(u32::MAX),
        );
        let off = self.s.m.bin(c, Bin::And, off, k31);
        let shift = if signed { Bin::AShr } else { Bin::LShr };
        let shifted = self.s.m.bin(c, shift, a, off);
        let full = self.s.m.cmp(c, pred::IUGE, width, k32);
        let w = self.s.m.bin(c, Bin::And, width, k31);
        let mask = self.s.m.bin(c, Bin::Shl, one, w);
        let mask = self.s.m.bin(c, Bin::Sub, mask, one);
        let mask = self.s.m.select(c, full, ones, mask);
        let r = self.s.m.bin(c, Bin::And, shifted, mask);
        if !signed {
            return r;
        }
        // Sign-extend a field narrower than 32 bits (none for width 0).
        let left = self.s.m.bin(c, Bin::Sub, k32, w);
        let left = self.s.m.bin(c, Bin::And, left, k31);
        let t = self.s.m.bin(c, Bin::Shl, r, left);
        let t = self.s.m.bin(c, Bin::AShr, t, left);
        let is0 = self.s.m.cmp(c, pred::EQ, w, zero);
        let keep = self.s.m.bin(c, Bin::Or, full, is0);
        self.s.m.select(c, keep, r, t)
    }

    /// Whether an f32 value is NaN, tested in integer arithmetic so host
    /// drivers (such as NVIDIA) do not fold `fcmp uno` away under fast-math.
    pub(super) fn is_nan_f32(&mut self, f: V) -> V {
        let c = self.cur;
        let bits = self.as_int(f);
        let mask = self.s.m.i32(0x7FFF_FFFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mask);
        let inf = self.s.m.i32(0x7F80_0000);
        self.s.m.cmp(c, pred::IUGT, abs, inf)
    }

    /// The median of three. With a NaN among them the hardware gives the
    /// minimum of the three instead (the host's minimum skips NaNs, so that
    /// is the smallest number among them).
    pub(super) fn med3(&mut self, a: V, b: V, third: V) -> V {
        let c = self.cur;
        // Between two constants in order: the lower one for a NaN either way.
        if host_rdna() & super::super::rdna::MED3 != 0 {
            let k = [a, b, third].map(|x| self.s.m.float_k(x));
            let ordered = match k {
                [None, Some(x), Some(y)] => Some((a, b, third, x, y)),
                [Some(x), None, Some(y)] => Some((b, a, third, x, y)),
                [Some(x), Some(y), None] => Some((third, a, b, x, y)),
                _ => None,
            };
            if let Some((v, p, q, x, y)) = ordered
                && !x.is_nan()
                && !y.is_nan()
                && x != y
            {
                let (low, high) = if x < y { (p, q) } else { (q, p) };
                let t = self.binary(35, v, low);
                return self.binary(36, t, high);
            }
        }
        if med3_clamp_on()
            && let Some(r) = self.med3_clamp(a, b, third)
        {
            return r;
        }
        let lo = self.binary(36, a, b);
        let hi = self.binary(35, a, b);
        let t = self.binary(36, hi, third);
        let median = self.binary(35, lo, t);
        let least = self.binary(36, lo, third);
        let nan_a = self.is_nan_f32(a);
        let nan_b = self.is_nan_f32(b);
        let nan_3 = self.is_nan_f32(third);
        let nan_ab = self.s.m.bin(c, Bin::Or, nan_a, nan_b);
        let nan = self.s.m.bin(c, Bin::Or, nan_ab, nan_3);
        self.s.m.select(c, nan, least, median)
    }

    /// `a - floor(a)`, which on the hardware never reaches 1.0: where it
    /// would round to it (a tiny negative `a`), the result is `below_one`,
    /// the largest value under 1.0 in the operation's width. Hosts differ
    /// here (some give 1.0). Comparing against a `threshold` distinct from
    /// `below_one` prevents drivers (observed on NVIDIA) from folding
    /// `r > k ? k : r` into `minNum` (`FMNMX`) and swallowing NaN.
    pub(super) fn fract(&mut self, a: V, threshold: f32, below_one: f32) -> V {
        let c = self.cur;
        let r = self.unary(22, a);
        if host_rdna() & super::super::rdna::FRACT != 0 && below_one == f32::from_bits(0x3F7F_FFFF) {
            return r;
        }
        let limit = self.s.m.f32(threshold.to_bits());
        let k = self.s.m.f32(below_one.to_bits());
        let over = self.s.m.cmp(c, pred::OGE, r, limit);
        self.s.m.select(c, over, k, r)
    }

    /// Sine, or cosine, of an angle in turns, as the hardware takes it. The
    /// whole turns are taken off first (`x - round_even(x)`, exact, within
    /// half a turn), so a large angle keeps its fraction; scaling to radians
    /// first rounds it away. A zero passes unreduced (the sine of -0 is -0).
    /// The sine of a half turn and the cosine of a quarter turn are exactly
    /// +0 on the hardware, where the host's function of the rounded angle
    /// gives about 1e-7. Infinities and NaN give NaN.
    /// shortcut: below 2^-12 turns the hardware scales by a slightly
    /// different constant than 2π (a last-place difference).
    pub(super) fn trig_turns(&mut self, x: V, cosine: bool) -> V {
        let c = self.cur;
        let zero = self.s.m.f32(0);
        let whole = self.unary(26, x);
        let part = self.s.m.bin(c, Bin::Sub, x, whole);
        let is_zero = self.s.m.cmp(c, pred::OEQ, x, zero);
        let part = self.s.m.select(c, is_zero, x, part);
        let k = self.s.m.f32(TWO_PI.to_bits());
        let angle = self.s.m.bin(c, Bin::Mul, part, k);
        let r = self.unary(if cosine { 12 } else { 13 }, angle);
        let at = if cosine { 0.25f32 } else { 0.5 };
        let at = self.s.m.f32(at.to_bits());
        let size = self.unary(6, part);
        let exact = self.s.m.cmp(c, pred::OEQ, size, at);
        self.s.m.select(c, exact, zero, r)
    }

    /// The high dword of a 32 × 32-bit product.
    pub(super) fn mul_hi(&mut self, a: V, b: V, signed: bool) -> V {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let ext = if signed { Cast::SExt } else { Cast::ZExt };
        let a = self.s.m.cast(c, ext, a, i64t);
        let b = self.s.m.cast(c, ext, b, i64t);
        let m = self.s.m.bin(c, Bin::Mul, a, b);
        let k32 = self.s.m.int_const(i64t, 32);
        let hi = self.s.m.bin(c, Bin::LShr, m, k32);
        self.s.flags |= flags::INT64;
        self.s.m.cast(c, Cast::Trunc, hi, self.s.t.i32)
    }

    /// `VICTORY_LEGACY_MUL_PLAIN` (off by default, read once; part of the shader cache key): a
    /// legacy multiply on a host that is not RDNA is a plain multiply, with no zero guard. NOT
    /// exact: 0 times infinity or NaN is NaN where the console gives 0, and a zero product keeps
    /// its sign. Live (mp1, 3/12) it let vegetation vanish for single frames, so it is a policy:
    /// `1` or `all` every stage; else a comma list of the stages that get it (`ps`, `vs`, `ms`,
    /// `cs`, `gs` for the geometry, hull and the other merged stages). A program named in
    /// `VICTORY_LEGACY_MUL_KEEP` (comma list of 16-hex title hashes, its value part of the key)
    /// keeps its guard whatever the stage. The replay of the street frame gives -0.9 ms for all.
    fn legacy_plain(&self) -> bool {
        struct Policy {
            stages: u8,
            keep: Vec<String>,
        }
        static POLICY: crate::asked::Memo<Policy> = crate::asked::Memo::new();
        let p = POLICY.get(|| {
            let value = crate::asked::var("VICTORY_LEGACY_MUL_PLAIN").unwrap_or_default();
            let mut stages = 0u8;
            for word in value.split(',').map(str::trim) {
                stages |= match word {
                    "1" | "all" => 0x1f,
                    "ps" => 1,
                    "vs" => 2,
                    "ms" => 4,
                    "cs" => 8,
                    "gs" => 16,
                    "cs-tex" => 32,
                    _ => 0,
                };
            }
            let keep = crate::asked::var("VICTORY_LEGACY_MUL_KEEP")
                .unwrap_or_default()
                .split(',')
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty())
                .collect();
            Policy { stages, keep }
        });
        if p.stages == 0 {
            return false;
        }
        let bit = match self.x.native.stage {
            HwStage::Ps => 1,
            HwStage::Vs => 2,
            HwStage::Ms => 4,
            HwStage::Cs => 8,
            _ => 16,
        };
        // (`cs-tex`: a compute program that stores only to images, not to buffers or memory)
        let tex = p.stages & 32 != 0 && matches!(self.x.native.stage, HwStage::Cs) && !self.writes_buffers;
        (p.stages & bit != 0 || tex) && !super::super::SHADER.with_borrow(|name| p.keep.iter().any(|k| k == name))
    }

    /// Whether the program in hand is named in `VICTORY_LEGACY_MUL_PROGRAMS`
    /// ([`super::super::legacy_mul_programs`]).
    fn legacy_listed() -> bool {
        let listed = super::super::legacy_mul_programs();
        !listed.is_empty()
            && super::super::SHADER.with_borrow(|name| u64::from_str_radix(name, 16).is_ok_and(|h| listed.contains(&h)))
    }

    /// A +0 the driver cannot prove, made once in the entry block: x(x+1) is even for every x, here
    /// the lane's number, so its low bit read as a float is +0 (no host word, no root binding). As
    /// the addend of a multiply-add it turns a -0 product into the +0 the console gives and leaves
    /// every other product as it is (fused: an underflow keeps its -0). A literal +0 does not do
    /// this: the driver folds `mad(a, b, 0)` into `a * b`. Both seen on an RTX 4070 SUPER, 24/12.
    fn hidden_zero(&mut self) -> V {
        if let Some(z) = self.hidden_zero {
            return z;
        }
        let entry = self.s.entry;
        let i32t = self.s.t.i32;
        self.s.flags |= flags::WAVE_OPS;
        let x = self.s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let one = self.s.m.i32(1);
        let next = self.s.m.bin(entry, Bin::Add, x, one);
        let product = self.s.m.bin(entry, Bin::Mul, x, next);
        let bit = self.s.m.bin(entry, Bin::And, product, one);
        let z = self.s.m.cast(entry, Cast::Bitcast, bit, self.s.t.f32);
        self.hidden_zero = Some(z);
        z
    }

    /// `VICTORY_LEGACY_MUL_WATCH=1` (diagnostics builds only, off by default; part of the key):
    /// every guarded legacy multiply notes, in the dword of its program in the tail of the faults
    /// buffer, a 1 when the guard changed the result to something other than
    /// the plain product's value (zero times infinity or NaN: a NaN made 0). `=2` also counts a
    /// zero product whose sign the guard changed (a -0 made +0). The program's counter is the low
    /// 12 bits of its hash ([`super::super::watch_index`]); the layer logs the counts with the hashes.
    /// With a list of programs ([`super::super::legacy_mul_watched`]) only those are noted, each on the
    /// counter of its place in the list: the NaN flag, which is all the unguarded form of theirs would
    /// change (the sign of a zero is the console's there, so `=2` adds nothing), and the same counter of
    /// the second kind, `ran`: without it, a quiet NaN flag could be a program that never ran. That second
    /// flag is stored by one lane a wave at one place of the program, so that hundreds of programs can be
    /// watched at once: of `VICTORY_LEGACY_MUL_PROGRAMS` its first legacy multiply; of one only
    /// `VICTORY_LEGACY_MUL_TRUST` names, its first guard with a test that rests on the trust. It says
    /// nothing of the program's other guards.
    /// Every guard of a listed program stays. A program of `VICTORY_LEGACY_MUL_PROGRAMS` notes every
    /// guard; one only `VICTORY_LEGACY_MUL_TRUST` names notes the tests that the trusted form would
    /// take out ([`super::super::bitcode::legacy::WATCH_GATE`]).
    #[cfg(feature = "diagnostics")]
    fn legacy_watch() -> u8 {
        static ON: crate::asked::Memo<u8> = crate::asked::Memo::new();
        *ON.get(|| match crate::asked::var("VICTORY_LEGACY_MUL_WATCH").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        })
    }

    /// See [`Self::legacy_watch`]: counts where the guard `z` changed the product `m`.
    #[cfg(feature = "diagnostics")]
    fn legacy_note(&mut self, z: V, m: V) {
        use super::super::bitcode::legacy::{WATCH_RAN, WATCH_TESTS};
        use super::super::shader::MEMORY_FAULTS;
        let mode = Self::legacy_watch();
        if mode == 0 {
            return;
        }
        let Some(index) = super::super::SHADER.with_borrow(|name| super::super::watch_index(name)) else {
            return;
        };
        if !super::super::watch_listed() {
            let c = self.cur;
            let nan = self.s.m.cmp(c, pred::UNE, m, m);
            let changed = self.s.m.bin(c, Bin::And, z, nan);
            self.watch_store(index, changed);
            if mode == 2 {
                let c = self.cur;
                let bits = self.as_int(m);
                let k = self.s.m.i32(0x8000_0000);
                let neg_zero = self.s.m.cmp(c, pred::EQ, bits, k);
                let changed = self.s.m.bin(c, Bin::And, z, neg_zero);
                self.watch_store(MEMORY_FAULTS + index, changed);
            }
            return;
        }
        let listed = Self::legacy_listed();
        if !listed {
            // (one guard of the program passes the gate, which the proof names: the others' blocks are pruned)
            let here = self.watch_gate(WATCH_RAN, z);
            let at = self.begin_guarded(Some(here));
            let first = self.watch_first_lane();
            self.watch_store(MEMORY_FAULTS + index, first);
            self.end_guarded(at, &[]);
        } else if !self.watch_ran {
            self.watch_ran = true;
            let first = self.watch_first_lane();
            self.watch_store(MEMORY_FAULTS + index, first);
        }
        // (`is_nan_f32` reads the bits: no driver drops it.)
        let nan = self.is_nan_f32(m);
        let tests = if listed { z } else { self.watch_gate(WATCH_TESTS, z) };
        let changed = self.s.m.bin(self.cur, Bin::And, tests, nan);
        self.watch_store(index, changed);
    }

    /// Whether the lane is the wave's first: one store a wave.
    #[cfg(feature = "diagnostics")]
    fn watch_first_lane(&mut self) -> V {
        let i1 = self.s.t.i1;
        self.s.flags |= flags::WAVE_OPS;
        self.s.op(self.cur, "waveIsFirstLane", Attr::NoUnwind, i1, 110, &[])
    }

    /// The condition of kind `code` that stands, at the guard `z`, until the module's proof says what it
    /// is ([`super::super::bitcode::legacy`]).
    #[cfg(feature = "diagnostics")]
    fn watch_gate(&mut self, code: u32, z: V) -> V {
        let (i1, i32t) = (self.s.t.i1, self.s.t.i32);
        let fty = self.s.m.func_ty(i1, vec![i32t, i1]);
        self.s.m.ptr(fty);
        // (declared as a call with effects, so that no clean-up pass merges or drops one)
        let f = self.s.m.function(super::super::bitcode::legacy::WATCH_GATE, fty, Some(Attr::NoUnwind), false);
        let code = self.s.m.i32(code);
        self.s.m.call(self.cur, f, vec![code, z])
    }

    /// Stores a 1 in flag `place` of the faults buffer's tail where `hit`.
    #[cfg(feature = "diagnostics")]
    fn watch_store(&mut self, place: u32, hit: V) {
        use super::super::shader::{MEMORY_FAULTS, SLOT_FAULTS};
        let i32t = self.s.t.i32;
        let iu = self.s.m.undef(i32t);
        let faults = self.s.root_uav_handle(SLOT_FAULTS);
        let at = self.begin_guarded(Some(hit));
        let byte = self.s.m.i32((MEMORY_FAULTS + place) * 4);
        let (one, align, mask) = (self.s.m.i32(1), self.s.m.i32(4), self.s.m.i8(1));
        let void = self.s.t.void;
        // A plain store, as the page faults are noted: the buffer lies in the PC's memory,
        // where the card's atomics are not known to work. The layer reads it and clears it.
        self.s.op(
            self.cur,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[faults, byte, iu, one, iu, iu, iu, mask, align],
        );
        self.end_guarded(at, &[]);
    }

    #[cfg(not(feature = "diagnostics"))]
    fn legacy_note(&mut self, _z: V, _m: V) {}

    /// `VICTORY_LEGACY_MUL_COUNT=<slot>` (diagnostics builds, unset off; part of the key): at every guarded legacy
    /// multiply, counts of the lanes `inst` writes into the site's [`super::super::mul_count::STRIDE`] dwords of the
    /// raw view at that heap slot: how often the guard's zero met an infinity or a NaN, and how often the plain
    /// product is -0 where the guard gives +0 (`z` the guard's test, `m` the plain product). A lane with such a
    /// product adds one itself, inside one branch a site. How many lanes ran it is counted once for all the sites of
    /// one block under one lane mask, at the first of them, by one addition a host wave.
    #[cfg(feature = "diagnostics")]
    fn legacy_count(&mut self, inst: &Inst, a: V, b: V, z: V, m: V) {
        use super::super::mul_count;
        let Some(slot) = mul_count::slot() else {
            return;
        };
        let (guard, addend) = (self.count.0, self.count.1);
        let hash = super::super::SHADER.with_borrow(|name| name.clone());
        let (stage, program) = (self.x.native.stage, self.x.p);
        let site = mul_count::site(
            &hash,
            inst.machine.offset,
            || format!("{stage:?}\t{}\t{}\t{:?}", inst.name(), addend.is_some(), inst.fields),
            || listing(program),
        );
        let i32t = self.s.t.i32;
        let view = self.count_view(slot);
        let helper = self.s.pixel.then(|| self.helper_lane());
        let c = self.cur;
        let yes = self.s.m.bool(true);
        let exec = guard.unwrap_or(yes);
        let iu = self.s.m.undef(i32t);
        let none = self.s.m.i32(0);
        let one = self.s.m.i32(1);
        let base = site * mul_count::STRIDE * 4;
        let void = self.s.t.void;
        // The lanes that run this block under this mask: counted at the first such site, named to the rest.
        let key = (self.cur_ir, guard);
        let leader = match self.count_groups.iter().find(|g| g.0 == key) {
            Some(g) => g.1,
            None => {
                self.count_groups.push((key, site));
                let not_helper = helper.map(|h| self.s.m.bin(c, Bin::Xor, h, yes));
                let live = match not_helper {
                    Some(n) => self.s.m.bin(c, Bin::And, exec, n),
                    None => exec,
                };
                let x = self.s.m.cast(c, Cast::ZExt, live, i32t);
                let (sum, unsigned) = (self.s.m.i8(0), self.s.m.i8(1));
                let total = self.s.op(c, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[x, sum, unsigned]);
                let rank = self.s.op(c, "wavePrefixOp.i32", Attr::NoUnwind, i32t, 121, &[x, sum, unsigned]);
                let first = self.s.m.cmp(c, pred::EQ, rank, none);
                let first = self.s.m.bin(c, Bin::And, live, first);
                let outer = self.begin_guarded(Some(first));
                let at = self.s.m.i32(base);
                self.s.op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[view, none, at, iu, iu, total]);
                self.end_guarded(outer, &[]);
                site
            }
        };
        mul_count::group(site, leader);
        let c = self.cur;
        let (ia, ib, im) = (self.as_int(a), self.as_int(b), self.as_int(m));
        let magnitude = self.s.m.i32(0x7FFF_FFFF);
        let infinity = self.s.m.i32(0x7F80_0000);
        let sign = self.s.m.i32(0x8000_0000);
        let mm = self.s.m.bin(c, Bin::And, im, magnitude);
        let nan = self.s.m.cmp(c, pred::IUGT, mm, infinity);
        let negative_zero = self.s.m.cmp(c, pred::EQ, im, sign);
        let either = self.s.m.bin(c, Bin::Or, nan, negative_zero);
        let met = self.s.m.bin(c, Bin::And, z, either);
        let met = self.s.m.bin(c, Bin::And, exec, met);
        let hit = self.begin_guarded(Some(met));
        let c = self.cur;
        let zero = self.s.m.f32(0);
        let source0_zero = self.s.m.cmp(c, pred::OEQ, a, zero);
        let other = self.s.m.select(c, source0_zero, ib, ia);
        let other = self.s.m.bin(c, Bin::And, other, magnitude);
        let other_infinite = self.s.m.cmp(c, pred::EQ, other, infinity);
        let word = |l: &mut Self, k: u32| l.s.m.i32(base + 4 * k);
        let (w1, w2, w3, w4, w5, w6, w7) = (
            word(self, 1), word(self, 2), word(self, 3), word(self, 4), word(self, 5), word(self, 6), word(self, 7),
        );
        let unbounded = self.s.m.select(c, other_infinite, w1, w2);
        let mut at = self.s.m.select(c, nan, unbounded, w3);
        if let Some(h) = helper {
            at = self.s.m.select(c, h, w6, at);
        }
        self.s.op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[view, none, at, iu, iu, one]);
        // (word 7 is where an addition that counts nothing goes)
        let by_source0 = self.s.m.bin(c, Bin::And, nan, source0_zero);
        let mut at = self.s.m.select(c, by_source0, w5, w7);
        if let Some(x) = addend {
            // (+0 and -0 differ after an addition only where the addend is -0)
            let x = self.as_int(x);
            let minus = self.s.m.cmp(c, pred::EQ, x, sign);
            let kept = self.s.m.bin(c, Bin::And, negative_zero, minus);
            at = self.s.m.select(c, kept, w4, at);
        }
        self.s.op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[view, none, at, iu, iu, one]);
        let (align, mask) = (self.s.m.i32(4), self.s.m.i8(1));
        for (k, x) in [(8u32, ia), (9, ib)] {
            let kept = word(self, k);
            let drop = word(self, 7);
            let c = self.cur;
            let at = self.s.m.select(c, nan, kept, drop);
            self.s.op(self.cur, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[view, at, iu, x, iu, iu, iu, mask, align]);
        }
        self.end_guarded(hit, &[]);
    }

    /// The raw view the counters are written through, made once in the entry block.
    #[cfg(feature = "diagnostics")]
    fn count_view(&mut self, slot: u32) -> V {
        if let Some(h) = self.count.2 {
            return h;
        }
        let k = self.s.m.i32(slot);
        let entry = self.s.entry;
        let h = self.s.heap_handle_at(entry, k, false, false, (11 | 0x1000, 0), true);
        self.s.flags |= flags::WAVE_OPS;
        self.count.2 = Some(h);
        h
    }

    /// The site of register `n` of those `inst` writes, for a program of [`super::super::mul_count::births`].
    #[cfg(feature = "diagnostics")]
    fn birth_site(&mut self, inst: &Inst, n: usize, reg: Reg) -> u32 {
        use super::super::mul_count;
        let hash = super::super::SHADER.with_borrow(|name| name.clone());
        let (stage, program) = (self.x.native.stage, self.x.p);
        mul_count::site(
            &hash,
            inst.machine.offset | (n + 1) << 32,
            || format!("{stage:?}\tbirth {}\t{reg:?}\t{:?}", inst.name(), inst.fields),
            || listing(program),
        )
    }

    /// Before `inst` of a listed program: where a load leaves the heap index of the view it reads.
    #[cfg(feature = "diagnostics")]
    pub(super) fn birth_before(&mut self, inst: &Inst) {
        use super::super::mul_count;
        self.s.probe = None;
        let Some(slot) = mul_count::slot() else { return };
        let name = inst.name();
        let load = name.starts_with("image_") || name.starts_with("buffer_load") || name.starts_with("tbuffer_load");
        if !load || !super::super::SHADER.with_borrow(|h| mul_count::births(h)) {
            return;
        }
        let Some(&(reg, _)) = inst.writes.first() else { return };
        let view = self.count_view(slot);
        let site = self.birth_site(inst, 0, reg);
        self.s.probe = Some((view, self.s.m.i32(site * mul_count::STRIDE * 4 + 40)));
    }

    /// After `inst`: the lanes it wrote an infinity or a NaN to, register by register.
    #[cfg(feature = "diagnostics")]
    pub(super) fn birth_after(&mut self, inst: &Inst, b: usize, i: usize) {
        use super::super::mul_count;
        self.s.probe = None;
        let Some(slot) = mul_count::slot() else { return };
        if !super::super::SHADER.with_borrow(|h| mul_count::births(h)) {
            return;
        }
        let smem = inst.name().starts_with("s_buffer_load") || inst.name().starts_with("s_load");
        let written: Vec<(usize, Reg, V)> = inst
            .writes
            .iter()
            .enumerate()
            .filter(|(_, w)| matches!(w.0, Reg::V(_)) || smem)
            .filter_map(|(n, &(reg, v))| match self.vals.get(&v) {
                Some(&Val::I32(x)) => Some((n, reg, x)),
                _ => None,
            })
            .collect();
        if written.is_empty() {
            return;
        }
        let Ok(guard) = self.guard(b, i) else { return };
        let view = self.count_view(slot);
        for (n, reg, x) in written {
            let site = self.birth_site(inst, n, reg);
            mul_count::group(site, site);
            let base = site * mul_count::STRIDE * 4;
            let c = self.cur;
            let magnitude = self.s.m.i32(0x7FFF_FFFF);
            let infinity = self.s.m.i32(0x7F80_0000);
            let size = self.s.m.bin(c, Bin::And, x, magnitude);
            let mut bad = self.s.m.cmp(c, pred::IUGE, size, infinity);
            if let Some(g) = guard.filter(|_| !smem) {
                bad = self.s.m.bin(c, Bin::And, g, bad);
            }
            let at = self.begin_guarded(Some(bad));
            let c = self.cur;
            let i32t = self.s.t.i32;
            let iu = self.s.m.undef(i32t);
            let (w1, w2) = (self.s.m.i32(base + 4), self.s.m.i32(base + 8));
            let inf = self.s.m.cmp(c, pred::EQ, size, infinity);
            let word = self.s.m.select(c, inf, w1, w2);
            let (none, one) = (self.s.m.i32(0), self.s.m.i32(1));
            self.s.op(self.cur, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[view, none, word, iu, iu, one]);
            let void = self.s.t.void;
            let (align, mask, sample) = (self.s.m.i32(4), self.s.m.i8(1), self.s.m.i32(base + 32));
            self.s.op(self.cur, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[view, sample, iu, x, iu, iu, iu, mask, align]);
            self.end_guarded(at, &[]);
        }
    }

    /// Whether [`Self::fsrc`] reads sources 0 and 1 of `inst` as one value: the same operand with the same
    /// selection and modifiers, source 0 not replaced by another lane's value.
    fn squares(&self, inst: &Inst) -> bool {
        let Fields::Valu(v) = &inst.fields else {
            return false;
        };
        !v.src.is_empty()
            && v.src.first() == v.src.get(1)
            && self.src0.is_none()
            && Self::sdwa_src(inst, 0) == Self::sdwa_src(inst, 1)
            && v.abs & 1 == v.abs >> 1 & 1
            && v.neg & 1 == v.neg >> 1 & 1
    }

    /// `0 × anything = 0`, as in D3D9.
    pub(super) fn legacy_mul(&mut self, inst: &Inst, a: V, b: V) -> V {
        let c = self.cur;
        if self_mul() && self.squares(inst) {
            SELF_MUL_APPLIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return self.s.m.bin(c, Bin::Mul, a, b);
        }
        if host_rdna() & super::super::rdna::LEGACY == 0 {
            if Self::legacy_listed() {
                // With the watch on, a listed program keeps its guard and is watched.
                #[cfg(feature = "diagnostics")]
                let watched = Self::legacy_watch() != 0;
                #[cfg(not(feature = "diagnostics"))]
                let watched = false;
                if !watched {
                    let zero = self.hidden_zero();
                    return self.fmad(a, b, zero);
                }
            } else if self.legacy_plain() {
                return self.s.m.bin(c, Bin::Mul, a, b);
            }
        }
        if host_rdna() & super::super::rdna::LEGACY != 0 {
            let m = self.s.m.bin(c, Bin::Mul, a, b);
            let zero = self.s.m.f32(0);
            // A product is not 0 only where one factor is 0 and the other an
            // infinity or no number: never of a value with itself, nor of two
            // finite ones, and only where the finite one of two is 0.
            let (fa, fb) = (self.s.m.bounded(a, 12).is_some(), self.s.m.bounded(b, 12).is_some());
            let not_zero = |l: &Self, x: V| l.s.m.float_k(x).is_some_and(|k| k != 0.0 && k.is_finite());
            if a == b || fa && fb || not_zero(self, a) || not_zero(self, b) {
                return m;
            }
            let asked = match (fa, fb) {
                (true, _) => a,
                (_, true) => b,
                _ => {
                    let (a, b) = (self.unary(6, a), self.unary(6, b));
                    self.binary(36, a, b)
                }
            };
            let z = self.s.m.cmp(c, pred::OEQ, asked, zero);
            let r = self.s.m.select(c, z, zero, m);
            self.s.m.tag(z, Tag::Legacy);
            self.s.m.tag(r, Tag::Legacy);
            return r;
        }
        let m = self.s.m.bin(c, Bin::Mul, a, b);
        let zero = self.s.m.f32(0);
        let az = self.s.m.cmp(c, pred::OEQ, a, zero);
        let bz = self.s.m.cmp(c, pred::OEQ, b, zero);
        let z = self.s.m.bin(c, Bin::Or, az, bz);
        self.legacy_note(z, m);
        #[cfg(feature = "diagnostics")]
        self.legacy_count(inst, a, b, z, m);
        let c = self.cur;
        let r = self.s.m.select(c, z, zero, m);
        for t in [az, bz, z, r] {
            self.s.m.tag(t, Tag::Legacy);
        }
        r
    }

    // ---- lane booleans ----

    pub(super) fn boolean(&mut self, b: Bool, at: usize) -> Result<V, Why> {
        if b == Bool::TRUE || b == Bool::FALSE {
            return Ok(self.s.m.bool(b == Bool::TRUE));
        }
        if let Some(&v) = self.bools.get(&(at, b)) {
            return Ok(v);
        }
        let (atom, lo, hi) = self.x.st.bools.node(b).expect("not a constant");
        let a = self.atom(atom, at)?;
        let m = &mut self.s.m;
        let v = match (lo, hi) {
            (Bool::FALSE, Bool::TRUE) => a,
            (Bool::TRUE, Bool::FALSE) => {
                let t = m.bool(true);
                m.bin(at, Bin::Xor, a, t)
            }
            (Bool::FALSE, h) => {
                let h = self.boolean(h, at)?;
                self.s.m.bin(at, Bin::And, a, h)
            }
            (l, Bool::TRUE) => {
                let l = self.boolean(l, at)?;
                self.s.m.bin(at, Bin::Or, a, l)
            }
            (l, h) => {
                let l = self.boolean(l, at)?;
                let h = self.boolean(h, at)?;
                self.s.m.select(at, a, h, l)
            }
        };
        self.bools.insert((at, b), v);
        Ok(v)
    }

    pub(super) fn atom(&mut self, atom: Atom, at: usize) -> Result<V, Why> {
        match atom {
            Atom::Lane(v) => self.lane_bits.get(&v).copied().ok_or_else(|| {
                self.lane_fail
                    .get(&v)
                    .copied()
                    .unwrap_or("a lane mask from a carry")
            }),
            Atom::Uniform(v) => match self.get(v)? {
                Val::Bit(x) => Ok(x),
                Val::I32(x) => {
                    let z = self.s.m.i32(0);
                    Ok(self.s.m.cmp(at, pred::NE, x, z))
                }
                Val::Missing(w) => Err(w),
            },
            Atom::Phi(id) => {
                if let Some(&v) = self.mask_phis.get(&id) {
                    return Ok(v);
                }
                let &(b, i) = self
                    .phi_at
                    .get(&id)
                    .ok_or("a lane-mask join without a phi")?;
                let blk = self.block[b].ok_or("an unreachable join")?;
                let v = self.s.m.phi(blk, self.s.t.i1);
                self.mask_phis.insert(id, v);
                self.pending_masks.push((v, b, i));
                Ok(v)
            }
            // shortcut: "some lane of the quad is set" is taken as true: the
            // lanes it adds only feed derivatives, and exports keep their own
            // masks. Wrong if such a section had a side effect.
            Atom::Quad(_) => Ok(self.s.m.bool(true)),
            // With console lanes, a mask held as a number is the console's:
            // the lane tests its own bit.
            Atom::Opaque(v) if self.console_lanes => {
                let hi = match self.pair_high(v) {
                    Some(h) => Some(self.get(h)?),
                    None => None,
                };
                let lo = self.get(v)?;
                let word = |w: Val| match w {
                    Val::I32(x) => Ok(x),
                    _ => Err("an opaque lane mask"),
                };
                let lo = word(lo)?;
                let hi = hi.map(word).transpose()?;
                Ok(self.lane_bit(at, lo, hi))
            }
            Atom::Constant(k) if self.console_lanes => {
                let lo = self.s.m.i32(k as u32);
                let hi = self.s.m.i32((k >> 32) as u32);
                Ok(self.lane_bit(at, lo, Some(hi)))
            }
            Atom::Opaque(_) => Err("an opaque lane mask"),
            Atom::Constant(_) => Err("a constant lane mask"),
        }
    }
}

/// The program as the IR holds it, for the offline look at where a site's sources come from
/// (`VICTORY_LEGACY_MUL_COUNT`): `B` a block, `P` a phi, `I` an instruction, `N` the program's inputs.
#[cfg(feature = "diagnostics")]
fn listing(p: &crate::ir::Program) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let pairs = |v: &[(Reg, Value)]| v.iter().map(|(r, x)| format!("{r:?}={}", x.0)).collect::<Vec<_>>().join(" ");
    let _ = writeln!(out, "N\t{}", pairs(&p.inputs));
    for (n, b) in p.blocks.iter().enumerate() {
        let _ = writeln!(out, "B\t{n}\t{}\t{:?}\t{:?}", b.offset, b.preds, b.exit);
        for f in &b.phis {
            let _ = writeln!(out, "P\t{}\t{:?}\t{}", f.value.0, f.reg, f.args.iter().map(|a| a.0.to_string()).collect::<Vec<_>>().join(" "));
        }
        for i in &b.insts {
            let _ = writeln!(out, "I\t{}\t{}\t{}\t{}\t{:?}", i.machine.offset, i.name(), pairs(&i.reads), pairs(&i.writes), i.fields);
        }
    }
    out
}
