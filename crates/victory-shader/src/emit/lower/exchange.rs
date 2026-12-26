//! Lane and wave machinery: the host wave and the console wave, exchanges of lane
//! values and halves, quad reads, first-lane reads, thread and mesh identity, and the sums
//! that need partners. Talks to `lanes` (which lanes run), `own_bits` and `wave`.
//! It does not decode ALU operands; instructions reach it from `driver::inst` and `valu`.

use super::*;

impl<'a> Lower<'a> {
    /// Finds the whole-wave sections and the values they leave.
    pub(super) fn find_sections(&mut self) {
        let p = self.x.p;
        let mut inside: HashMap<Value, (usize, usize, usize)> = HashMap::new();
        for b in 0..p.blocks.len() {
            let found = super::super::wave::sections(p, b);
            for (&start, sec) in &found {
                for i in start + 1..sec.end {
                    for &(_, w) in &p.blocks[b].insts[i].writes {
                        inside.insert(w, (b, start, sec.end));
                    }
                }
            }
            if !found.is_empty() {
                self.sections.insert(b, found);
            }
        }
        if inside.is_empty() {
            return;
        }
        for (b, block) in p.blocks.iter().enumerate() {
            for phi in &block.phis {
                self.section_out
                    .extend(phi.args.iter().filter(|a| inside.contains_key(a)));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, r) in &inst.reads {
                    if let Some(&(sb, start, end)) = inside.get(&r)
                        && !(sb == b && i > start && i < end)
                    {
                        self.section_out.insert(r);
                    }
                }
            }
        }
    }

    /// An instruction inside a whole-wave section: the values that leave
    /// the section are made from what the simulation found them to be.
    pub(super) fn section_inst(&mut self, b: usize, i: usize, start: usize) {
        const UNKNOWN: Why = "a whole-wave section step the simulation does not follow";
        let inst = &self.x.p.blocks[b].insts[i];
        for &(_, w) in &inst.writes {
            let val = if self.section_out.contains(&w) {
                let shape = self.sections[&b][&start].shapes.get(&w).copied();
                let own = self.own_bits.totals.contains(&w);
                match shape.ok_or(UNKNOWN).and_then(|sh| self.shape(sh, own)) {
                    Ok(x) => Val::I32(x),
                    Err(why) => Val::Missing(why),
                }
            } else {
                Val::Missing(UNKNOWN)
            };
            self.vals.insert(w, val);
        }
    }

    /// A value a whole-wave section leaves, as DXIL wave operations over the
    /// host's active lanes: the console's result with console lanes; on
    /// another wave size, what the HLSL wave operation the console compiler
    /// expanded gives on that wave.
    ///
    /// `own`: a wave OR that only steers a loop over each lane's own bits
    /// ([`super::super::own_bits`]); where two host waves cannot exchange their halves' ORs it is
    /// this host wave's.
    pub(super) fn shape(&mut self, shape: super::super::wave::Shape, own: bool) -> Result<V, Why> {
        use super::super::wave::{Op, Shape};
        let (op, src, mask, ident, prefix) = match shape {
            Shape::K(k) => return Ok(self.s.m.i32(k)),
            Shape::Value(v) => return self.i32_of(v),
            Shape::Active(op, src, mask, ident) => (op, src, mask, ident, None),
            Shape::ActiveF64(lo, hi, mask, high) => {
                return self.active_f64_sum(lo, hi, mask, high);
            }
            Shape::Masked(src, mask, ident) => {
                let c = self.cur;
                let &m = self
                    .x
                    .st
                    .masks
                    .get(&mask)
                    .ok_or("a wave reduction's untracked mask")?;
                let on = self.boolean(m, c)?;
                let x = self.i32_of(src)?;
                let id = self.s.m.i32(ident);
                return Ok(self.s.m.select(c, on, x, id));
            }
            Shape::Prefix(op, src, mask, ident, inclusive) => {
                (op, src, mask, ident, Some(inclusive))
            }
        };
        // Mesh: no host wave size can be declared, so a reduction is over this host wave
        // only. A minimum or maximum is taken that way: the compiler's "next distinct
        // value" loop (the wave's minimum, then the lanes that hold it) serves every
        // lane however the lanes are divided into waves. A sum, a bit reduction or a
        // prefix would be of part of a console wave: still refused.
        if self.mask_data == MaskData::None
            && (prefix.is_some()
                || !matches!(
                    op,
                    Op::MinU | Op::MaxU | Op::MinI | Op::MaxI | Op::MinF | Op::MaxF
                ))
        {
            return Err("a wave reduction in a mesh shader");
        }
        let c = self.cur;
        let &m = self
            .x
            .st
            .masks
            .get(&mask)
            .ok_or("a wave reduction's untracked mask")?;
        let on = self.boolean(m, c)?;
        let x = self.i32_of(src)?;
        let id = self.s.m.i32(ident);
        let x = self.s.m.select(c, on, x, id);
        self.s.flags |= flags::WAVE_OPS;
        if op == Op::AddH {
            return match prefix {
                Some(_) => Err("a wave prefix of an operation other than a sum"),
                None => self.half_sum(x),
            };
        }
        let float = matches!(op, Op::AddF | Op::MinF | Op::MaxF);
        let (i32t, f32t) = (self.s.t.i32, self.s.t.f32);
        let arg = if float { self.as_float(x) } else { x };
        let ty = if float { f32t } else { i32t };
        let sfx = if float { "f32" } else { "i32" };
        let r = match (op, prefix) {
            (Op::AddU | Op::AddF, Some(inclusive)) => {
                let (k0, k1) = (self.s.m.i8(0), self.s.m.i8(1));
                let r = self.s.op(
                    c,
                    &format!("wavePrefixOp.{sfx}"),
                    Attr::NoUnwind,
                    ty,
                    121,
                    &[arg, k0, k1],
                );
                if inclusive {
                    self.s.m.bin(c, Bin::Add, r, arg)
                } else {
                    r
                }
            }
            (_, Some(_)) => return Err("a wave prefix of an operation other than a sum"),
            (Op::Or | Op::And | Op::Xor, None) => {
                let k = self.s.m.i8(match op {
                    Op::And => 0,
                    Op::Or => 1,
                    _ => 2,
                });
                self.s
                    .op(c, "waveActiveBit.i32", Attr::NoUnwind, i32t, 120, &[arg, k])
            }
            (_, None) => {
                let (code, unsigned) = match op {
                    Op::AddU => (0, 1),
                    Op::AddF => (0, 0),
                    Op::MinU => (2, 1),
                    Op::MaxU => (3, 1),
                    Op::MinI | Op::MinF => (2, 0),
                    _ => (3, 0),
                };
                let (k, u) = (self.s.m.i8(code), self.s.m.i8(unsigned));
                self.s.op(
                    c,
                    &format!("waveActiveOp.{sfx}"),
                    Attr::NoUnwind,
                    ty,
                    119,
                    &[arg, k, u],
                )
            }
        };
        // two host waves of 32 hold the console's 64 lanes: their results combine
        let r = if self.local || self.exchange.as_ref().is_some_and(|e| e.1) {
            // this host wave's own result (and prefix): each wave on its own, or a group of
            // 32 threads or fewer, which one host wave holds whole (combining with the 0 a
            // missing half "gives" broke AND, MIN and signed MAX)
            r
        } else if own && prefix.is_none() && op == Op::Or && !self.all_lanes(self.cur_ir) {
            // each thread walks the bits of this value and works only at its own, which the
            // host wave's OR holds: the same run as with the console wave's OR
            r
        } else if self.exchange.is_some() {
            if !self.all_lanes(self.cur_ir) {
                need(self.cur_ir);
                return Err("a wave reduction where not every lane runs");
            }
            let bits = |l: &mut Self, v: V| if float { l.as_int(v) } else { v };
            let back = |l: &mut Self, v: V| if float { l.as_float(v) } else { v };
            match prefix {
                Some(_) => {
                    // the upper half adds the lower half's total to its prefix
                    let (k0, ku) = (self.s.m.i8(0), self.s.m.i8(u8::from(!float)));
                    let total = self.s.op(c, &format!("waveActiveOp.{sfx}"), Attr::NoUnwind, ty, 119, &[arg, k0, ku]);
                    let tb = bits(self, total);
                    let c = self.cur;
                    let (lo, _) = self.exchange_halves(c, tb)?;
                    let c = self.cur;
                    let lo = back(self, lo);
                    let cl = self.console_lane();
                    let k32 = self.s.m.i32(32);
                    let upper = self.s.m.cmp(c, pred::IUGE, cl, k32);
                    let zero = if float { self.s.m.f32(0) } else { self.s.m.i32(0) };
                    let add = self.s.m.select(c, upper, lo, zero);
                    self.s.m.bin(c, Bin::Add, r, add)
                }
                None => {
                    let rb = bits(self, r);
                    let c = self.cur;
                    let (lo, hi) = self.exchange_halves(c, rb)?;
                    let c = self.cur;
                    let (lo, hi) = (back(self, lo), back(self, hi));
                    match op {
                        Op::AddU | Op::AddF => self.s.m.bin(c, Bin::Add, lo, hi),
                        Op::Or => self.s.m.bin(c, Bin::Or, lo, hi),
                        Op::And => self.s.m.bin(c, Bin::And, lo, hi),
                        Op::Xor => self.s.m.bin(c, Bin::Xor, lo, hi),
                        _ => {
                            // FMax 35, FMin 36, IMax 37, IMin 38, UMax 39, UMin 40
                            let code = match op {
                                Op::MaxF => 35,
                                Op::MinF => 36,
                                Op::MinU => 40,
                                Op::MaxU => 39,
                                Op::MinI => 38,
                                _ => 37,
                            };
                            self.s.op(c, &format!("binary.{sfx}"), Attr::ReadNone, ty, code, &[lo, hi])
                        }
                    }
                }
            }
        } else {
            r
        };
        Ok(if float { self.as_int(r) } else { r })
    }

    /// `WaveActiveSum` of 64-bit floats (`f64(lo, hi)` in active lanes, `+0.0` elsewhere),
    /// returning the low (`!high`) or high (`high`) 32-bit word.
    fn active_f64_sum(
        &mut self,
        lo: Value,
        hi: Value,
        mask: Value,
        high: bool,
    ) -> Result<V, Why> {
        if self.mask_data == MaskData::None {
            return Err("a wave reduction in a mesh shader");
        }
        let c = self.cur;
        let &m = self
            .x
            .st
            .masks
            .get(&mask)
            .ok_or("a wave reduction's untracked mask")?;
        let on = self.boolean(m, c)?;
        let lo = self.i32_of(lo)?;
        let hi = self.i32_of(hi)?;
        let z = self.s.m.i32(0);
        let lo = self.s.m.select(c, on, lo, z);
        let hi = self.s.m.select(c, on, hi, z);
        self.s.flags |= flags::WAVE_OPS | flags::DOUBLES;
        let f64t = self.s.m.double();
        let i32t = self.s.t.i32;
        let split_ty = self
            .s
            .m
            .named_struct("dx.types.splitdouble", vec![i32t, i32t]);
        let arg = self
            .s
            .op(c, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[lo, hi]);
        let (k0, k0b) = (self.s.m.i8(0), self.s.m.i8(0));
        let sum = self
            .s
            .op(c, "waveActiveOp.f64", Attr::NoUnwind, f64t, 119, &[arg, k0, k0b]);
        let split = self
            .s
            .op(c, "splitDouble.f64", Attr::ReadNone, split_ty, 102, &[sum]);
        let mut r_lo = self.s.m.extract(c, split, 0);
        let mut r_hi = self.s.m.extract(c, split, 1);
        if self.exchange.is_some() {
            if !self.all_lanes(self.cur_ir) {
                need(self.cur_ir);
                return Err("a wave reduction where not every lane runs");
            }
            let ((lo0, lo1), (hi0, hi1)) = self.exchange_halves2(self.cur, r_lo, r_hi)?;
            let c = self.cur;
            let d0 = self
                .s
                .op(c, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[lo0, hi0]);
            let d1 = self
                .s
                .op(c, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[lo1, hi1]);
            let total = self.s.m.bin(c, Bin::Add, d0, d1);
            let split = self
                .s
                .op(c, "splitDouble.f64", Attr::ReadNone, split_ty, 102, &[total]);
            r_lo = self.s.m.extract(c, split, 0);
            r_hi = self.s.m.extract(c, split, 1);
        }
        Ok(if high { r_hi } else { r_lo })
    }

    /// The sum of two 16-bit floats (the low halves of `a` and `b`) as the console's
    /// `v_add_f16` gives it: added in f32 and rounded to 16 bits, to nearest
    /// ([`Self::f16_nearest`]).
    fn add_halves(&mut self, a: V, b: V) -> V {
        let c = self.cur;
        let f32t = self.s.t.f32;
        let low = self.s.m.i32(0xFFFF);
        let wide = |l: &mut Self, x: V| {
            let h = l.s.m.bin(c, Bin::And, x, low);
            l.s.op(c, "legacyF16ToF32", Attr::ReadNone, f32t, 131, &[h])
        };
        let (fa, fb) = (wide(self, a), wide(self, b));
        let f = self.s.m.bin(c, Bin::Add, fa, fb);
        self.f16_nearest(f)
    }

    /// `WaveActiveSum` of 16-bit floats (`x`: each lane's term in its low half, +0 in the
    /// lanes outside the mask), bit for bit as the console adds it: every addition rounds to
    /// 16 bits, so the order counts, and the compiler's is the balanced tree over the lanes
    /// in their order (lanes 2k and 2k+1, then pairs, ... then the wave's two halves;
    /// [`super::super::wave::buddies`]). Each lane adds its partner's partial sum, read from the
    /// lane whose number differs in one bit, step by step; two host waves of 32 then exchange
    /// their halves' sums for the last addition. The high half of the result is lane 0's,
    /// which no `v_add_f16` writes.
    /// On a host wave of 64 lanes where not every lane runs, the lanes that are elsewhere
    /// count as the console's do (it masks them to +0): a partner's partial sum is read from
    /// the first lane there is of the partner's run of lanes, and is +0 without one. Two host
    /// waves of 32 can only exchange where every lane runs: refused elsewhere, in a thread
    /// group that does not fill its waves, and for each half-wave on its own (half a sum is
    /// no sum).
    pub(super) fn half_sum(&mut self, x: V) -> Result<V, Why> {
        const WHERE: Why = "a wave sum of 16-bit floats where not every lane runs";
        let threads = self.s.threads.ok_or("a wave sum of 16-bit floats outside compute")?;
        if threads.iter().product::<u32>() % 64 != 0 {
            return Err("a wave sum of 16-bit floats in a wave that is not full");
        }
        if self.local {
            return Err("a wave sum of 16-bit floats in a half-wave");
        }
        // two host waves of 32 that exchange, or one host wave of 64 lanes
        let halves = match (&self.exchange, self.s.wave_size) {
            (Some((_, false, _)), _) => true,
            (None, Some(64)) if self.x.p.wave64 => false,
            _ => return Err("a wave sum of 16-bit floats on these waves"),
        };
        let every = if halves {
            self.all_lanes(self.cur_ir)
        } else {
            self.fixed.whole_blocks(self.x.st).is_some_and(|all| all.get(self.cur_ir).copied().unwrap_or(false))
        };
        if !every && halves {
            need(self.cur_ir);
            return Err(WHERE);
        }
        let c = self.cur;
        let i32t = self.s.t.i32;
        let lane = self.s.op(c, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let (high, low, zero) = (self.s.m.i32(0xFFFF_0000), self.s.m.i32(0xFFFF), self.s.m.i32(0));
        // the lanes that are here, when not all are
        let here = (!every).then(|| {
            self.s.flags |= flags::WAVE_OPS;
            let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let yes = self.s.m.bool(true);
            let r = self.s.op(c, "waveActiveBallot", Attr::NoUnwind, four, 116, &[yes]);
            (self.s.m.extract(c, r, 0), self.s.m.extract(c, r, 1))
        });
        // `v` of the first lane here of the `n` (a power of two) lanes from `base`: +0 of none
        let first_of = |l: &mut Self, v: V, base: V, n: u32| {
            let Some((lo, hi)) = here else {
                return l.read_lane(v, base);
            };
            let (k31, k32) = (l.s.m.i32(31), l.s.m.i32(32));
            let lower = l.s.m.cmp(c, pred::IULT, base, k32);
            let word = l.s.m.select(c, lower, lo, hi);
            let shift = l.s.m.bin(c, Bin::And, base, k31);
            let word = l.s.m.bin(c, Bin::LShr, word, shift);
            let run = l.s.m.i32(u32::MAX >> (32 - n));
            let word = l.s.m.bin(c, Bin::And, word, run);
            let any = l.s.m.cmp(c, pred::NE, word, zero);
            let nth = l.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[word]);
            let from = l.s.m.bin(c, Bin::Add, base, nth);
            // (no lane there: this one, which is here; the read is not used)
            let from = l.s.m.select(c, any, from, lane);
            let got = l.read_lane(v, from);
            l.s.m.select(c, any, got, zero)
        };
        let mut sum = x;
        for step in 0..if halves { 5 } else { 6 } {
            let bit = self.s.m.i32(1 << step);
            let mut partner = self.s.m.bin(c, Bin::Xor, lane, bit);
            if !every {
                let run = self.s.m.i32(!((1 << step) - 1));
                partner = self.s.m.bin(c, Bin::And, partner, run);
            }
            let theirs = first_of(self, sum, partner, 1 << step);
            sum = self.add_halves(sum, theirs);
        }
        let first = first_of(self, x, zero, 1);
        let first = self.s.m.bin(c, Bin::And, first, high);
        let sum = self.s.m.bin(c, Bin::And, sum, low);
        let mine = self.s.m.bin(c, Bin::Or, first, sum);
        if !halves {
            return Ok(mine);
        }
        let (lo, hi) = self.exchange_halves(c, mine)?;
        let c = self.cur;
        let total = self.add_halves(lo, hi);
        let total = self.s.m.bin(c, Bin::And, total, low);
        let first = self.s.m.bin(c, Bin::And, lo, high);
        Ok(self.s.m.bin(c, Bin::Or, first, total))
    }

    /// A console wave64 program in host waves of 32: the first console thread of this host wave
    /// (0, 32, 64, ...). A GPU need not give a host wave consecutive thread indices (NVIDIA's
    /// 8 x 8 groups), so each wave takes the next 32 from an LDS counter instead: every thread
    /// zeroes it, the group meets, each wave's first lane adds 32 and the wave takes what it
    /// found. Branch-free, in the entry block, which every thread runs.
    pub(super) fn wave_base(&mut self) -> Option<V> {
        let slot = self.halves.or(self.ticket)?;
        if let Some(v) = self.wave_base {
            return Some(v);
        }
        let (e, i32t) = (self.s.entry, self.s.t.i32);
        let w = self.s.wave_size.unwrap_or(32);
        let group: u32 = self.s.threads.map_or(w, |t| t.iter().product());
        let lds = self.s.lds();
        let k = self.s.m.i32(slot);
        let ptr = self.s.m.element(e, lds, k);
        let zero = self.s.m.i32(0);
        self.s.m.store(e, ptr, zero);
        if let (Some(first), StageIo::Cs(cs)) = (self.pairs, &self.x.native.io) {
            // the console waves' meeting counters too: thread n zeroes counter n (the last one
            // past them)
            let waves = cs.threads.iter().product::<u32>() / 64;
            let i32t = self.s.t.i32;
            let flat = self.s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            let last = self.s.m.i32(waves - 1);
            let past = self.s.m.cmp(e, pred::IUGT, flat, last);
            let n = self.s.m.select(e, past, last, flat);
            let first = self.s.m.i32(first);
            let at = self.s.m.bin(e, Bin::Add, first, n);
            let ptr = self.s.m.element(e, lds, at);
            self.s.m.store(e, ptr, zero);
        }
        self.group_sync(e);
        let one = self.s.m.i32(1);
        let (sum, unsigned) = (self.s.m.i8(0), self.s.m.i8(1));
        let count = self.s.op(e, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[one, sum, unsigned]);
        let rank = self.s.op(e, "wavePrefixOp.i32", Attr::NoUnwind, i32t, 121, &[one, sum, unsigned]);
        let kw = self.s.m.i32(w);
        let full = self.s.m.cmp(e, pred::EQ, count, kw);
        let first = self.s.m.cmp(e, pred::EQ, rank, zero);
        let sixteen = self.s.m.i32(16);
        let high = self.s.m.bin(e, Bin::Shl, count, sixteen);
        let take = self.s.m.select(e, full, kw, high);
        let add = self.s.m.select(e, first, take, zero);
        let ptr = self.s.m.element(e, lds, k);
        let old = self.s.m.atomic(e, Rmw::Add, ptr, add);
        let found = self.s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[old]);
        let low_mask = self.s.m.i32(0xffff);
        let low = self.s.m.bin(e, Bin::And, found, low_mask);
        let past = self.s.m.bin(e, Bin::LShr, found, sixteen);
        let blocks = self.s.m.i32(group / w * w);
        let tail = self.s.m.bin(e, Bin::Add, blocks, past);
        let base = self.s.m.select(e, full, low, tail);
        self.s.flags |= flags::WAVE_OPS;
        self.wave_base = Some(base);
        self.wave_rank = Some(rank);
        Some(base)
    }

    /// The console thread index of this thread in the group: `wave_base` plus the host lane
    /// (host waves of 32), else the wave's first thread index rounded down plus the lane.
    pub(super) fn console_thread(&mut self) -> V {
        let (e, i32t) = (self.s.entry, self.s.t.i32);
        if let Some(base) = self.wave_base() {
            let rank = self.wave_rank.expect("made with the base");
            return self.s.m.bin(e, Bin::Add, base, rank);
        }
        let lane = self.s.op(e, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let flat = self.s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let first = self.s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[flat]);
        let wave = self.s.wave_size.unwrap_or(32);
        let mask = self.s.m.i32(!(wave - 1));
        let base = self.s.m.bin(e, Bin::And, first, mask);
        self.s.m.bin(e, Bin::Add, base, lane)
    }

    /// Whether console offset `offset` falls inside this program's `emit.local_wave_body` range, on a
    /// host of 32-lane waves whose two halves of a console wave would otherwise exchange
    /// (`exchange` set, not already `local`). In such code (a body whose lanes of each half work
    /// on tiles of their own, and whose uniform values the title spilled into lane 0 and 1 of
    /// the wave) the wave operations answer for the host wave alone: no group barrier, no LDS
    /// exchange. The range names the body only: the reductions and atomics that join it are
    /// outside it and still meet both halves. Set only for a program the title's facts name
    /// (`title_rules`, `VICTORY_LOCAL_WAVE_BODY`); never otherwise.
    pub(super) fn in_local_wave_body(&self, offset: usize) -> bool {
        self.exchange.is_some()
            && !self.local
            && crate::emit::title_rules::current().local_wave_body.is_some_and(|(from, to)| (from..to).contains(&offset))
    }

    /// This thread's console lane (0..63): its relabelled thread index (`thread_id`), whose host
    /// wave holds a 32-aligned run of console lanes. Without `exchange`: the host lane.
    pub(super) fn console_lane(&mut self) -> V {
        if self.exchange.is_none() {
            return self.lane_index();
        }
        if let Some(v) = self.clane {
            return v;
        }
        let (e, i32t) = (self.s.entry, self.s.t.i32);
        let f = self.console_thread();
        let _ = i32t;
        let k63 = self.s.m.i32(63);
        let cl = self.s.m.bin(e, Bin::And, f, k63);
        self.s.flags |= flags::WAVE_OPS;
        self.clane = Some(cl);
        cl
    }

    /// With console waves meeting on their own: the ballots of the lane masks `inst` reads as
    /// numbers, and "some lane" of the SCC it reads, exchanged before its own code is lowered.
    /// Their meetings start new blocks ([`Self::meet`]), and an instruction's code goes on in
    /// the block it began in; made here, its code finds them made. What fails here fails
    /// again, and is told, where the instruction reads it.
    pub(super) fn exchange_first(&mut self, inst: &Inst) {
        let needs = snapshot_needs();
        let st = self.x.st;
        let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
        let ops: Vec<Operand> = match &inst.fields {
            Fields::Sop { src, .. } => src.clone(),
            Fields::Valu(v) => v.src.clone(),
            _ => Vec::new(),
        };
        for op in ops {
            let Operand::Scalar { code, .. } = op else { continue };
            if code == NULL {
                continue;
            }
            for c in [code, code + 1] {
                if let Some(v) = inst.read(Reg::S(c)).filter(|&v| is_mask(v)) {
                    let lo = st.highs.get(&v).copied().unwrap_or(v);
                    if !self.ballots.contains_key(&lo) {
                        let _ = self.mask_dword(v);
                    }
                }
            }
        }
        if let Some(v) = inst.read(Reg::Scc)
            && st.scc_some.contains_key(&v)
            && matches!(self.vals.get(&v), None | Some(Val::Missing(_)))
            && let Ok(x) = self.scc_some(v)
        {
            self.vals.insert(v, Val::Bit(x));
        }
        restore_needs(needs);
    }

    /// The two host waves of this thread's console wave meet: what either wrote to LDS
    /// before is seen by both after. A group barrier with an LDS fence; with
    /// [`with_pair_meetings`], the console wave's own meeting: the first lane of each host
    /// wave counts it in on the console wave's LDS counter (two a meeting), and the wave reads
    /// the counter (one load every lane shares, behind a fence so that it is read again)
    /// until it reaches the next even number, at most [`MEETING_POLLS`] times. (The first
    /// form counted each of the 64 lanes in with an atomic and polled with an atomic per lane:
    /// 11.9 ms a frame for a heap defragmentation program alone.) The code
    /// after it is in a new block ([`Self::cur`]).
    pub(super) fn meet(&mut self) {
        self.meets_in(self.cur);
        // (the halves have met after it: [`Self::lds_seen`] starts again)
        self.lds_seen = (false, false);
        if self.pairs.is_none() {
            let c = self.cur;
            self.group_sync(c);
            return;
        }
        let (i1t, i32t, void) = (self.s.t.i1, self.s.t.i32, self.s.t.void);
        let fence = self.s.m.i32(8);
        let head = self.cur;
        self.s.op(head, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
        if super::super::group_sync() == 0 {
            return;
        }
        let index = self.meeting_index();
        let lds = self.s.lds();
        let ptr = self.s.m.element(head, lds, index);
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        // (one lane of the host wave counts it in; every lane learns what it found)
        let first = self.s.op(head, "waveIsFirstLane", Attr::NoUnwind, i1t, 110, &[]);
        self.s.flags |= flags::WAVE_OPS;
        let at = self.begin_guarded(Some(first));
        let old = self.s.m.atomic(self.cur, Rmw::Add, ptr, one);
        let none = self.s.m.undef(i32t);
        let old = self.end_guarded(at, &[(old, none)])[0];
        let c = self.cur;
        let old = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[old]);
        let (even, two) = (self.s.m.i32(!1u32), self.s.m.i32(2));
        let base = self.s.m.bin(c, Bin::And, old, even);
        let target = self.s.m.bin(c, Bin::Add, base, two);
        let (wait, done) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::Br(wait));
        let n = self.s.m.phi(wait, i32t);
        self.s.op(wait, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
        let now = self.s.m.load(wait, ptr);
        let now = self.s.op(wait, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[now]);
        let short = self.s.m.bin(wait, Bin::Sub, now, target);
        let early = self.s.m.cmp(wait, pred::SLT, short, zero);
        let n1 = self.s.m.bin(wait, Bin::Add, n, one);
        let limit = self.s.m.i32(MEETING_POLLS);
        let more = self.s.m.cmp(wait, pred::IULT, n1, limit);
        let again = self.s.m.bin(wait, Bin::And, early, more);
        self.s.m.terminate(wait, Term::CondBr(again, wait, done));
        self.s.m.set_phi(n, vec![(zero, c), (n1, wait)]);
        self.cur = done;
        self.s.op(done, "barrier", Attr::NoDuplicate, void, 80, &[fence]);
    }

    /// With `pairs`: the LDS dword of this console wave's meeting counter (made in the entry
    /// block).
    fn meeting_index(&mut self) -> V {
        if let Some(v) = self.meeting {
            return v;
        }
        let first = self.pairs.expect("console waves meeting on their own");
        let e = self.s.entry;
        let thread = self.console_thread();
        let six = self.s.m.i32(6);
        let wave = self.s.m.bin(e, Bin::LShr, thread, six);
        let base = self.s.m.i32(first);
        let v = self.s.m.bin(e, Bin::Add, base, wave);
        self.meeting = Some(v);
        v
    }

    /// With `pairs`: the first dword of this console wave's exchange buffer for the next
    /// meeting. Each console wave has two buffers of four dwords past the counters (the lower
    /// half's two, then the upper half's), taken in turn by the count of meetings: a half
    /// writes one only after the meeting that the other half's reads of it came before, so an
    /// exchange is one meeting. (Both halves meet as often; between two of its meetings a half
    /// finds the counter at twice its meetings, or one more.)
    pub(super) fn exchange_dword(&mut self) -> V {
        let c = self.cur;
        let counter = self.meeting_index();
        let lds = self.s.lds();
        let ptr = self.s.m.element(c, lds, counter);
        let now = self.s.m.load(c, ptr);
        let i32t = self.s.t.i32;
        let now = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[now]);
        self.s.flags |= flags::WAVE_OPS;
        let (one, two) = (self.s.m.i32(1), self.s.m.i32(2));
        let met = self.s.m.bin(c, Bin::LShr, now, one);
        let buffer = self.s.m.bin(c, Bin::And, met, one);
        let at = self.s.m.bin(c, Bin::Shl, buffer, two);
        let base = match self.pair_base {
            Some(v) => v,
            None => {
                let (e, waves) = (self.s.entry, self.pair_waves);
                let thread = self.console_thread();
                let (six, three) = (self.s.m.i32(6), self.s.m.i32(3));
                let wave = self.s.m.bin(e, Bin::LShr, thread, six);
                let eight = self.s.m.bin(e, Bin::Shl, wave, three);
                let counters = if self.barrier_cut { waves.next_multiple_of(4) } else { waves };
                let first = self.s.m.i32(self.pairs.expect("pairs") + counters);
                let v = self.s.m.bin(e, Bin::Add, first, eight);
                self.pair_base = Some(v);
                v
            }
        };
        self.s.m.bin(c, Bin::Add, base, at)
    }

    /// With `pairs`: each host wave gives the values `mine` (each the same in all its lanes,
    /// two at most) for its half; all get (lower half's, upper half's) of each, after one
    /// meeting.
    pub(super) fn exchange_pairs(&mut self, mine: &[V]) -> Vec<(V, V)> {
        debug_assert!(mine.len() <= 2);
        let at = self.exchange_dword();
        let c = self.cur;
        let cl = self.console_lane();
        let (five, one) = (self.s.m.i32(5), self.s.m.i32(1));
        let half = self.s.m.bin(c, Bin::LShr, cl, five);
        let half = self.s.m.bin(c, Bin::Shl, half, one);
        let own = self.s.m.bin(c, Bin::Add, at, half);
        let lds = self.s.lds();
        for (w, &x) in mine.iter().enumerate() {
            let k = self.s.m.i32(w as u32);
            let dword = self.s.m.bin(c, Bin::Add, own, k);
            let ptr = self.s.m.element(c, lds, dword);
            self.s.m.store(c, ptr, x);
        }
        self.meet();
        let c = self.cur;
        let two = self.s.m.i32(2);
        (0..mine.len())
            .map(|w| {
                let k = self.s.m.i32(w as u32);
                let lo = self.s.m.bin(c, Bin::Add, at, k);
                let hi = self.s.m.bin(c, Bin::Add, lo, two);
                let (p0, p1) = (self.s.m.element(c, lds, lo), self.s.m.element(c, lds, hi));
                (self.s.m.load(c, p0), self.s.m.load(c, p1))
            })
            .collect()
    }

    /// Notes a meeting of the host waves asked in the host block `block` of a ray query's
    /// loop (`query_loops`).
    fn meets_in(&mut self, block: usize) {
        if let Some(b) = self.s.m.owner_of(block).filter(|&b| self.query_loops.holds(b)) {
            self.met_in_query_loop.get_or_insert(b);
        }
    }

    /// A group barrier with an LDS fence in `block`.
    pub(super) fn group_sync(&mut self, block: usize) -> V {
        self.meets_in(block);
        if block == self.cur {
            self.lds_seen = (false, false);
        }
        let mode = self.s.m.i32(meeting_mode());
        let void = self.s.t.void;
        self.s.op(block, "barrier", Attr::NoDuplicate, void, 80, &[mode])
    }

    /// `exchange`: each host wave gives `mine` (the same in all its lanes) for its half; both get
    /// (lower half's, upper half's). A group with no upper half gets 0 for it. The halves
    /// meet ([`Self::meet`]): the results are in [`Self::cur`], which may be a new block;
    /// with console waves meeting on their own, only where the code is being lowered
    /// (`at` is [`Self::cur`]).
    pub(super) fn exchange_halves(&mut self, at: usize, mine: V) -> Result<(V, V), Why> {
        let Some((slot, small, _)) = self.exchange.as_ref().map(|(a, b, _)| (*a, *b, ())) else {
            let z = self.s.m.i32(0);
            return Ok((mine, z));
        };
        if small {
            let z = self.s.m.i32(0);
            return Ok((mine, z));
        }
        if self.local {
            // each host wave on its own: its half holds `mine`, the other nothing
            let cl = self.console_lane();
            let (k32, z) = (self.s.m.i32(32), self.s.m.i32(0));
            let upper = self.s.m.cmp(at, pred::IUGE, cl, k32);
            let lo = self.s.m.select(at, upper, z, mine);
            let hi = self.s.m.select(at, upper, mine, z);
            return Ok((lo, hi));
        }
        if self.pairs.is_some() {
            if at != self.cur {
                // (the meeting would split a block lowered already)
                return Err("a lane mask exchanged after its block, in a group of several console waves");
            }
            return Ok(self.exchange_pairs(&[mine])[0]);
        }
        // the pair of dwords of this thread's console wave: its half's, then both
        let pair = self.exchange_pair(slot);
        let (color, offset) = self.next_slots(firstlane_fuse());
        let pair = self.slots_of(at, pair, color, offset);
        let cl = self.console_lane();
        let five = self.s.m.i32(5);
        let half = self.s.m.bin(at, Bin::LShr, cl, five);
        let index = self.s.m.bin(at, Bin::Add, pair, half);
        let lds = self.s.lds();
        let ptr = self.s.m.element(at, lds, index);
        self.s.m.store(at, ptr, mine);
        self.writes_exchange(color);
        self.group_sync(at);
        let one = self.s.m.i32(1);
        let k1 = self.s.m.bin(at, Bin::Add, pair, one);
        let p0 = self.s.m.element(at, lds, pair);
        let p1 = self.s.m.element(at, lds, k1);
        let lo = self.s.m.load(at, p0);
        let hi = self.s.m.load(at, p1);
        // the slots are written again only after every thread read them
        let end = self.group_sync(at);
        self.ends_exchange(end, color);
        Ok((lo, hi))
    }

    /// [`Self::exchange_halves`] of two values at once, for the non-paired form
    /// (`VICTORY_FIRSTLANE_FUSE` ([`firstlane_fuse`]), which reserves the second pair of dwords): both are stored
    /// before one group barrier and read after it, so the two exchanges that a first-lane read
    /// makes (does this half have a lane, and its first lane's value; neither depends on the
    /// other) cost two group barriers instead of four. Each is (lower half's, upper half's).
    /// Thread: any lane of a compute program of ours; LDS only, no locks.
    pub(super) fn exchange_fused2(&mut self, at: usize, a: V, b: V) -> ((V, V), (V, V)) {
        // a group of one host wave, or host waves on their own (`local`): no LDS is exchanged
        // through (none may be reserved), and `exchange_halves` answers both without failing
        if self.exchange.as_ref().is_none_or(|e| e.1) || self.local {
            let a = self.exchange_halves(at, a).expect("no exchange through LDS");
            let b = self.exchange_halves(at, b).expect("no exchange through LDS");
            return (a, b);
        }
        let slot = self.exchange.as_ref().map(|e| e.0).expect("two host waves that exchange");
        let pair = self.exchange_pair(slot);
        let (color, offset) = self.next_slots(true);
        let pair = self.slots_of(at, pair, color, offset);
        let cl = self.console_lane();
        let (five, one, two) = (self.s.m.i32(5), self.s.m.i32(1), self.s.m.i32(2));
        let half = self.s.m.bin(at, Bin::LShr, cl, five);
        let own = self.s.m.bin(at, Bin::Add, pair, half);
        let lds = self.s.lds();
        let ptr = self.s.m.element(at, lds, own);
        self.s.m.store(at, ptr, a);
        self.writes_exchange(color);
        let own2 = self.s.m.bin(at, Bin::Add, own, two);
        let ptr = self.s.m.element(at, lds, own2);
        self.s.m.store(at, ptr, b);
        self.writes_exchange(color);
        self.group_sync(at);
        let k1 = self.s.m.bin(at, Bin::Add, pair, one);
        let k2 = self.s.m.bin(at, Bin::Add, pair, two);
        let k3 = self.s.m.bin(at, Bin::Add, k2, one);
        let mut get = |k: V| {
            let p = self.s.m.element(at, lds, k);
            self.s.m.load(at, p)
        };
        let (a0, a1) = (get(pair), get(k1));
        let (b0, b1) = (get(k2), get(k3));
        // the slots are written again only after every thread read them
        let end = self.group_sync(at);
        self.ends_exchange(end, color);
        ((a0, a1), (b0, b1))
    }

    /// [`Self::exchange_halves`] of two values, as `(a's, b's)` pairs, for a double sum.
    /// `VICTORY_WAVE_BARRIER_CUT=1` ([`super::super::barrier_cut`]) makes it fewer meetings; off, two
    /// exchanges as before:
    /// - console waves meeting on their own: one meeting for both (the exchange buffer holds
    ///   two values a half);
    /// - else, with `VICTORY_FIRSTLANE_FUSE` also on ([`firstlane_fuse`], which reserves the
    ///   second pair of dwords [`Self::exchange_fused2`] needs): one round of group barriers
    ///   for both;
    /// - else two exchanges. Each switch is read for its own part only.
    pub(super) fn exchange_halves2(&mut self, at: usize, a: V, b: V) -> Result<((V, V), (V, V)), Why> {
        let plain = self.exchange.as_ref().is_some_and(|e| !e.1) && !self.local;
        if self.barrier_cut && plain {
            if self.pairs.is_some() {
                if at == self.cur {
                    let both = self.exchange_pairs(&[a, b]);
                    return Ok((both[0], both[1]));
                }
            } else if firstlane_fuse() {
                return Ok(self.exchange_fused2(at, a, b));
            }
        }
        let first = self.exchange_halves(at, a)?;
        let at = if self.pairs.is_some() { self.cur } else { at };
        Ok((first, self.exchange_halves(at, b)?))
    }

    /// The first of the two exchange dwords of this thread's console wave (made in the entry
    /// block): a group of several console waves has a pair for each.
    pub(super) fn exchange_pair(&mut self, slot: u32) -> V {
        if let Some(v) = self.pair {
            return v;
        }
        let e = self.s.entry;
        let thread = self.console_thread();
        let six = self.s.m.i32(6);
        let wave = self.s.m.bin(e, Bin::LShr, thread, six);
        let one = self.s.m.i32(1);
        // (a pair per console wave; two with FIRSTLANE_FUSE; two sets with `trail`)
        let sets = 1 + u32::from(firstlane_fuse()) + u32::from(trail());
        let shift = if sets == 1 { one } else { self.s.m.i32(sets) };
        let twice = self.s.m.bin(e, Bin::Shl, wave, shift);
        let base = self.s.m.i32(slot);
        let v = self.s.m.bin(e, Bin::Add, base, twice);
        self.pair = Some(v);
        v
    }

    /// The console's decision of the branch closing IR block `b`, which the wave takes
    /// together ([`Structured::wide`]): `when` is the lane's own bit, and the branch is taken
    /// when some lane's `when` holds (`execnz`, `vccnz`, SCC of a mask operation set) or
    /// when every lane's does (`execz`, `vccz`, that SCC clear), [`Structured::wave_any`].
    /// Each host wave asks its lanes and the halves exchange the answers, so both go the
    /// same way and can meet again inside the branch.
    /// SCC of a mask operation as data ([`Structured::scc_some`]): whether some lane of the
    /// console wave has its bit of the result, asked where the operation stands. The lanes
    /// that are elsewhere have no bit (the result is ANDed with EXEC or is EXEC), so with
    /// the console's waves the host wave's answer is the console's; two host waves of 32
    /// exchange theirs, which needs every lane there.
    pub(super) fn scc_some(&mut self, scc: Value) -> Result<V, Why> {
        let &m = self.x.st.scc_some.get(&scc).ok_or(LANE_MASK)?;
        // (a mask every running lane sees alike: the lane's own bit is the wave's answer)
        if !self.console_lanes
            && let Some(&own) = self.x.st.scc_uniform.get(&scc)
        {
            let at = match self.def_block.get(&scc).copied() {
                None => self.s.entry,
                Some(b) if b == self.cur_ir => self.cur,
                Some(b) => self.tail[b].ok_or("a lane mask written after its use")?,
            };
            return self.boolean(own, at);
        }
        // An exact scalar-broadcast mask, intersected with the restored
        // entry EXEC, has SCC equal to the original scalar predicate. This
        // is an SCC *data* certificate, not a branch convergence shortcut.
        if self.x.native.stage == HwStage::Vs && !self.console_lanes
            && super::masks::broadcast_scc_data_on()
            && let Some(&b) = self.def_block.get(&scc)
            && b == self.cur_ir
            && let Some(own) = super::masks::broadcast_scc_data(self.x.p, self.x.st, scc, b)
        {
            return self.boolean(own, self.cur);
        }
        if self.x.native.stage == HwStage::Ps && !self.x.native.wave64
            && !self.console_lanes && super::masks::uniform_half_scc_on()
            && let Some(&b) = self.def_block.get(&scc)
            && b == self.cur_ir
            && let Some([a, c]) = super::masks::uniform_half_scc(self.x.p, self.x.st, self.x.res, scc, b)
            && let (Some(&a), Some(&c)) = (self.lane_bits.get(&a), self.lane_bits.get(&c))
        {
            return Ok(self.s.m.bin(self.cur, Bin::And, a, c));
        }
        // (not for a console wave cut into host waves that do not exchange)
        if !self.console_lanes || self.local || self.exchange.is_none() && self.halves.is_some() {
            return Err(LANE_MASK);
        }
        let made = self.def_block.get(&scc).copied();
        let at = match made {
            None => self.s.entry,
            Some(b) if b == self.cur_ir => self.cur,
            Some(b) => self.tail[b].ok_or("a lane mask written after its use")?,
        };
        let bit = self.boolean(m, at)?;
        let (i1t, i32t) = (self.s.t.i1, self.s.t.i32);
        let some = self.s.op(at, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[bit]);
        self.s.flags |= flags::WAVE_OPS;
        if !self.exchange.as_ref().is_some_and(|e| !e.1)
            || made.is_some_and(|b| self.in_local_wave_body(self.x.p.blocks[b].offset))
        {
            return Ok(some);
        }
        if !made.is_none_or(|b| self.all_lanes(b)) {
            need(made.unwrap_or(0));
            return Err(DIVERGENT_MASK_EXCHANGE);
        }
        let some = self.s.m.cast(at, Cast::ZExt, some, i32t);
        let (lo, hi) = self.exchange_halves(at, some)?;
        // (the halves met: on in a new block)
        let at = if self.pairs.is_some() { self.cur } else { at };
        let both = self.s.m.bin(at, Bin::Or, lo, hi);
        let z = self.s.m.i32(0);
        Ok(self.s.m.cmp(at, pred::NE, both, z))
    }

    pub(super) fn wave_wide(&mut self, b: usize, when: Bool) -> Result<V, Why> {
        const WHY: Why = "a wave-wide branch where not every lane runs";
        let any = self.x.st.wave_any.get(b).copied().flatten().ok_or("a wave-wide branch on a scalar condition")?;
        if super::masks::uniform_cbv_scc_on()
            && let Some((mask, on_true)) =
                super::masks::uniform_cbv_scc(self.x.p, self.x.native, self.x.st, self.x.res, b)
            && let Some(&predicate) = self.lane_bits.get(&mask)
        {
            if on_true {
                return Ok(predicate);
            }
            let t = self.s.m.bool(true);
            return Ok(self.s.m.bin(self.cur, Bin::Xor, predicate, t));
        }
        if matches!(self.x.native.stage, HwStage::Ps | HwStage::Vs)
            && super::masks::guarded_skip_on()
            && super::masks::guarded_wave_skip(self.x.p, self.x.st, b, when, any)
        {
            // Always choose the guarded body; if the guest votes to skip it,
            // the proof guarantees all its writes are inactive.
            return Ok(self.s.m.bool(any));
        }
        let hosts = self.exchange.is_none() && self.halves.is_none() && self.console_lanes && self.mask_data == MaskData::Console;
        let halved = self.x.native.wave64 && super::host_max_wave() == 32;
        if hosts || halved && super::masks::halves_alone(self.x.p, self.x.st, b) {
            // The host's waves are the console's, or nothing one half decides reaches the
            // other: the wave's own answer. The lanes that are elsewhere have no bit set, as
            // on the console, so "some lane" needs no one but the lanes here, and "every
            // lane's bit is clear" is true of the others anyway.
            let c = self.cur;
            let mine = self.boolean(when, c)?;
            let i1t = self.s.t.i1;
            self.s.flags |= flags::WAVE_OPS;
            let (name, code) = if any { ("waveAnyTrue", 113) } else { ("waveAllTrue", 114) };
            return Ok(self.s.op(c, name, Attr::NoUnwind, i1t, code, &[mine]));
        }
        if self.local || !self.exchange.as_ref().is_some_and(|e| !e.1) {
            return Err(WHY);
        }
        if !self.all_lanes(b) {
            need(b);
            return Err(WHY);
        }
        let c = self.cur;
        let mine = self.boolean(when, c)?;
        // what the halves exchange is "some lane speaks against" either way (for `any`:
        // some lane's `when` holds; else: some lane's does not), so a half with no lane says
        // nothing
        let set = if any {
            mine
        } else {
            let t = self.s.m.bool(true);
            self.s.m.bin(c, Bin::Xor, mine, t)
        };
        let (i1t, i32t) = (self.s.t.i1, self.s.t.i32);
        let some = self.s.op(c, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[set]);
        self.s.flags |= flags::WAVE_OPS;
        let some = self.s.m.cast(c, Cast::ZExt, some, i32t);
        let (lo, hi) = self.exchange_halves(c, some)?;
        let c = self.cur;
        let both = self.s.m.bin(c, Bin::Or, lo, hi);
        let z = self.s.m.i32(0);
        Ok(self.s.m.cmp(c, if any { pred::NE } else { pred::EQ }, both, z))
    }

    /// Whether every lane runs IR block `b` (always true without `exchange`).
    pub(super) fn all_lanes(&self, b: usize) -> bool {
        self.exchange.as_ref().is_none_or(|(_, _, all)| all.get(b).copied().unwrap_or(false))
    }

    /// This lane's bit of the mask `lo`, `hi` (wave64).
    pub(super) fn lane_bit(&mut self, at: usize, lo: V, hi: Option<V>) -> V {
        self.s.flags |= flags::WAVE_OPS;
        let lane = if self.exchange.is_some() {
            self.console_lane()
        } else {
            self.s.op(at, "waveGetLaneIndex", Attr::ReadOnly, self.s.t.i32, 111, &[])
        };
        let (k31, k32, one, z) = (
            self.s.m.i32(31),
            self.s.m.i32(32),
            self.s.m.i32(1),
            self.s.m.i32(0),
        );
        let word = match hi {
            Some(hi) => {
                let low = self.s.m.cmp(at, pred::IULT, lane, k32);
                self.s.m.select(at, low, lo, hi)
            }
            None => lo,
        };
        let sh = self.s.m.bin(at, Bin::And, lane, k31);
        let t = self.s.m.bin(at, Bin::LShr, word, sh);
        let t = self.s.m.bin(at, Bin::And, t, one);
        self.s.m.cmp(at, pred::NE, t, z)
    }

    /// The value of the high dword of the wave64 register pair whose low
    /// dword holds `lo` (none in wave32).
    pub(super) fn pair_high(&self, lo: Value) -> Option<Value> {
        if !self.x.native.wave64 {
            return None;
        }
        let p = self.x.p;
        let pick = |reg: Reg| match reg {
            Reg::S(c) => Some(Reg::S(c + 1)),
            _ => None,
        };
        if let Some(&(reg, _)) = p.inputs.iter().find(|i| i.1 == lo) {
            let h = pick(reg)?;
            return p.inputs.iter().find(|i| i.0 == h).map(|i| i.1);
        }
        if let Some(&(b, i)) = self.phi_at.get(&lo) {
            let h = pick(p.blocks[b].phis[i].reg)?;
            return p.blocks[b]
                .phis
                .iter()
                .find(|q| q.reg == h)
                .map(|q| q.value);
        }
        let b = *self.def_block.get(&lo)?;
        let inst = p.blocks[b]
            .insts
            .iter()
            .find(|i| i.writes.iter().any(|w| w.1 == lo))?;
        let &(reg, _) = inst.writes.iter().find(|w| w.1 == lo)?;
        inst.write(pick(reg)?)
    }

    /// Code that depends on the lane layout: wave operations, and in compute
    /// the console's wave size (lanes are thread ids in group order there).
    /// Pixel lanes match only within a quad.
    pub(super) fn cross_lane(&mut self, quad: bool) -> Result<(), Why> {
        if self.s.mesh.is_some() {
            // shortcut: no wave size for mesh shaders in SM 6.6, so host
            // lanes cannot follow the console's; emulate through group-shared
            // memory if mesh programs turn out to need these.
            return Err("a cross-lane operation in a mesh shader");
        }
        if self.s.threads.is_none() && !(quad && self.s.pixel) {
            return Err("a cross-lane operation outside compute");
        }
        debug_assert!(self.s.threads.is_none() || self.console_lanes);
        self.s.flags |= flags::WAVE_OPS;
        Ok(())
    }

    /// Component `c` of the thread id in the group. With console lanes, the
    /// thread is relabelled so that its host lane is its console lane: the
    /// flat id is the wave's first lane's, rounded down to the wave size,
    /// plus the lane index. (A bijection while each host wave holds a
    /// wave-aligned run of flat ids, as the console's waves do.)
    pub(super) fn thread_id(&mut self, c: u8) -> Val {
        if !self.console_lanes {
            return self.compute_id("threadIdInGroup.i32", 95, c);
        }
        let [x, y, _] = self.s.threads.expect("compute");
        let e = self.s.entry;
        let i32t = self.s.t.i32;
        if self.halves.is_some() || self.ticket.is_some() {
            let f = self.console_thread();
            self.s.flags |= flags::WAVE_OPS;
            let (xk, yk, xy) = (self.s.m.i32(x), self.s.m.i32(y), self.s.m.i32(x * y));
            return Val::I32(match c {
                0 => self.s.m.bin(e, Bin::URem, f, xk),
                1 => {
                    let t = self.s.m.bin(e, Bin::UDiv, f, xk);
                    self.s.m.bin(e, Bin::URem, t, yk)
                }
                _ => self.s.m.bin(e, Bin::UDiv, f, xy),
            });
        }
        let flat = self.s.op(
            e,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            i32t,
            96,
            &[],
        );
        let first = self.s.op(
            e,
            "waveReadLaneFirst.i32",
            Attr::NoUnwind,
            i32t,
            118,
            &[flat],
        );
        let wave = self.s.wave_size.expect("set with console lanes");
        let mask = self.s.m.i32(!(wave - 1));
        let base = self.s.m.bin(e, Bin::And, first, mask);
        let lane = self.lane_index();
        let f = self.s.m.bin(e, Bin::Add, base, lane);
        self.s.flags |= flags::WAVE_OPS;
        let (xk, yk, xy) = (self.s.m.i32(x), self.s.m.i32(y), self.s.m.i32(x * y));
        Val::I32(match c {
            0 => self.s.m.bin(e, Bin::URem, f, xk),
            1 => {
                let t = self.s.m.bin(e, Bin::UDiv, f, xk);
                self.s.m.bin(e, Bin::URem, t, yk)
            }
            _ => self.s.m.bin(e, Bin::UDiv, f, xy),
        })
    }

    /// Mesh: the counts and the primitives no lane exports. The console's
    /// counts come from one lane's allocation request, which DXIL cannot
    /// express (one call, dominating every output write).
    // shortcut: the counts are the declared maxima and each lane first culls
    // its primitive (all indices 0, zero area), so primitives past the
    // program's count are culled and vertices past it unused; this costs
    // the host the unused vertex and primitive slots. Pass the program's own
    // counts if that shows in frame time.
    pub(super) fn mesh_prologue(&mut self, mut mesh: super::super::shader::Mesh) -> Result<(), Why> {
        let threads = self.s.threads.expect("mesh")[0];
        if mesh.topology != 2 {
            return Err("a mesh shader not drawing triangles");
        }
        if threads > 128 || mesh.max_vertices > 256 || mesh.max_primitives > 256 {
            return Err("a mesh shader beyond the host's limits");
        }
        // D3D12 caps the outputs of the declared maxima at 32 KiB. Lane n
        // writes only vertex n and primitive n, so maxima past the lanes are
        // never reached: they come down to the lane count when the outputs
        // do not fit.
        use super::super::container::{MESH_OUTPUT_LIMIT, mesh_output_bytes};
        let (outputs, prims) = (&self.s.outputs, &self.s.prims);
        let fits = |m: super::super::shader::Mesh| {
            mesh_output_bytes(outputs, prims, m.max_vertices, m.max_primitives) <= MESH_OUTPUT_LIMIT
        };
        if !fits(mesh) {
            mesh.max_vertices = mesh.max_vertices.min(threads);
            mesh.max_primitives = mesh.max_primitives.min(threads);
            // shortcut: outputs past the cap even at the lane count are
            // still emitted with the lower maxima (drivers take them);
            // refuse them here if one hangs.
            // Experiment (`VICTORY_MESH_OUTPUT_STRICT=1`): they are refused.
            if !fits(mesh) && crate::asked::var_os("VICTORY_MESH_OUTPUT_STRICT").is_some() {
                return Err("a mesh shader whose outputs pass the host's 32 KiB");
            }
            self.s.mesh = Some(mesh);
        }
        let e = self.s.entry;
        let void = self.s.t.void;
        let (v, p) = (
            self.s.m.i32(mesh.max_vertices),
            self.s.m.i32(mesh.max_primitives),
        );
        self.s
            .op(e, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[v, p]);
        let flat = self.mesh_thread();
        let z = self.s.m.i32(0);
        // Every primitive of the declared count starts culled, also those
        // past the lanes (a count of 256 with 128 lanes): lane n culls
        // primitives n, n + lanes, ... The host draws all it was promised,
        // and one never written has whatever indices its memory held: long
        // triangles over the whole target, each pixel of them shaded.
        let passes = mesh.max_primitives.div_ceil(threads.max(1));
        for pass in 0..passes {
            let index = if pass == 0 {
                flat
            } else {
                let past = self.s.m.i32(pass * threads);
                self.s.m.bin(self.cur, Bin::Add, flat, past)
            };
            let guard = ((pass + 1) * threads > mesh.max_primitives)
                .then(|| self.s.m.cmp(self.cur, pred::IULT, index, p));
            let at = self.begin_guarded(guard);
            self.s.op(
                self.cur,
                "emitIndices",
                Attr::NoUnwind,
                void,
                169,
                &[index, z, z, z],
            );
            self.end_guarded(at, &[]);
        }
        Ok(())
    }

    /// Mesh: the thread's index in the group, which is its vertex and
    /// primitive index.
    pub(super) fn mesh_thread(&mut self) -> V {
        if let Some(f) = self.flat {
            return f;
        }
        let e = self.s.entry;
        let f = self.s.op(
            e,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            self.s.t.i32,
            96,
            &[],
        );
        self.flat = Some(f);
        f
    }

    /// The console wave size.
    pub(super) fn wave(&self) -> u32 {
        if self.x.native.wave64 { 64 } else { 32 }
    }

    pub(super) fn lane_index(&mut self) -> V {
        if self.s.mesh.is_some() {
            // The console's lane: mesh code reads no other lanes, so host
            // waves need not match the console's.
            let f = self.mesh_thread();
            let m = self.s.m.i32(self.wave() - 1);
            return self.s.m.bin(self.s.entry, Bin::And, f, m);
        }
        self.s.op(
            self.cur,
            "waveGetLaneIndex",
            Attr::ReadOnly,
            self.s.t.i32,
            111,
            &[],
        )
    }

    /// The gradients of the first `spatial` of `cs` along x and y (x's at 0..3, y's at 3..6, the
    /// rest undefined) as the console takes them in a compute wave: from the quad of lanes
    /// 4n..4n+3, laid out 2x2 (lane 0 top left, 1 top right, 2 bottom left, 3 bottom right), the
    /// right lane's value minus the left's, the bottom's minus the top's. The neighbour is
    /// read with a wave read at the lane with its x or y bit flipped: the host lane of a compute
    /// program is its console lane (`thread_id`), so quads match, and in two host waves of 32 the
    /// neighbour is in the same one. `bias` scales both by 2^bias (the bias adds to the level,
    /// which is the log of the gradients' length). `VICTORY_COMPUTE_IMPLICIT_LOD`.
    pub(super) fn quad_gradients(&mut self, cs: &[V], spatial: usize, bias: Option<V>) -> Result<Vec<V>, Why> {
        self.cross_lane(false)?;
        let c = self.cur;
        let mut g = vec![self.s.m.undef(self.s.t.f32); 6];
        let lane = self.lane_index();
        let scale = bias.map(|b| self.unary(21, b)); // 2^bias
        for axis in 0..2usize {
            let bit = self.s.m.i32(1 << axis);
            let partner = self.s.m.bin(c, Bin::Xor, lane, bit);
            let mine = self.s.m.bin(c, Bin::And, lane, bit);
            let zero = self.s.m.i32(0);
            let far = self.s.m.cmp(c, pred::NE, mine, zero);
            for (k, &x) in cs.iter().enumerate().take(spatial) {
                let xi = self.as_int(x);
                let other = self.read_lane(xi, partner);
                let other = self.as_float(other);
                let forward = self.s.m.bin(c, Bin::Sub, other, x);
                let backward = self.s.m.bin(c, Bin::Sub, x, other);
                let mut d = self.s.m.select(c, far, backward, forward);
                if let Some(s) = scale {
                    d = self.s.m.bin(c, Bin::Mul, d, s);
                }
                g[3 * axis + k] = d;
            }
        }
        Ok(g)
    }

    /// `x` of lane `src` (in this lane's quad) through quad reads, whose
    /// lane must be a constant.
    pub(super) fn quad_pick(&mut self, x: V, src: V) -> V {
        self.s.flags |= flags::WAVE_OPS;
        let c = self.cur;
        let three = self.s.m.i32(3);
        let q = self.s.m.bin(c, Bin::And, src, three);
        let mut r = x;
        for n in 0..4 {
            let kn = self.s.m.i32(n);
            let read = self.s.op(
                c,
                "quadReadLaneAt.i32",
                Attr::NoUnwind,
                self.s.t.i32,
                122,
                &[x, kn],
            );
            let is = self.s.m.cmp(c, pred::EQ, q, kn);
            r = self.s.m.select(c, is, read, r);
        }
        r
    }

    /// Whether a quad-local read takes its lane with the host's quad
    /// operations: in a pixel program always. Lanes of a quad the primitive
    /// does not cover, or that were discarded, are helpers on the host;
    /// wave reads leave those out (AMD gives 0 from them), quad reads are
    /// what reaches them.
    pub(super) fn helpers_read(&self, quad: bool) -> bool {
        quad && self.s.pixel
    }

    /// `x` of the lane of this lane's quad that `lanes` names for each of
    /// the quad's four, by the host's quad operations.
    pub(super) fn quad_read(&mut self, x: V, lanes: [u8; 4]) -> V {
        self.s.flags |= flags::WAVE_OPS;
        let c = self.cur;
        let i32t = self.s.t.i32;
        if lanes == [0, 1, 2, 3] {
            return x;
        }
        // One lane for all.
        if lanes.iter().all(|&l| l == lanes[0]) {
            let n = self.s.m.i32(lanes[0].into());
            return self.s.op(
                c,
                "quadReadLaneAt.i32",
                Attr::NoUnwind,
                i32t,
                122,
                &[x, n],
            );
        }
        // Else each lane's own, its neighbour across in x (1) or y (2), or
        // the diagonal one (3).
        let across = |i: usize| i as u8 ^ lanes[i];
        let mut r = None;
        for by in 0..4u8 {
            if !(0..4).any(|i| across(i) == by) {
                continue;
            }
            let read = if by == 0 {
                x
            } else {
                // QuadReadAcrossX, Y, Diagonal.
                let kind = self.s.m.i8(by - 1);
                self.s
                    .op(c, "quadOp.i32", Attr::NoUnwind, i32t, 123, &[x, kind])
            };
            r = Some(match r {
                None => read,
                Some(r) => {
                    let mut here = self.s.m.bool(false);
                    let lane = self.lane_index();
                    let three = self.s.m.i32(3);
                    let at = self.s.m.bin(c, Bin::And, lane, three);
                    for i in (0..4).filter(|&i| across(i) == by) {
                        let k = self.s.m.i32(i as u32);
                        let is = self.s.m.cmp(c, pred::EQ, at, k);
                        here = self.s.m.bin(c, Bin::Or, here, is);
                    }
                    self.s.m.select(c, here, read, r)
                }
            });
        }
        r.unwrap_or(x)
    }

    /// `x` in the first lane of this host wave where `guard` holds, and whether it has such a
    /// lane: the console reads the first lane of EXEC, and a lane that got here with EXEC clear
    /// (a guard, not a branch) is not one. With none, `x` of the wave's first lane here.
    ///
    /// A helper lane of a pixel shader takes its own value: the console's whole-quad mode has
    /// helper lanes in EXEC, so a waterfall loop serves them too, and the host's wave operations
    /// leave them out. Once only helper lanes are left in such a loop none of them ever matched:
    /// they ran to the iteration limit, and left with no sample for their quad's derivatives,
    /// along every triangle's edges (upstream #908, the fix of #1733 for this tree's form).
    pub(super) fn first_lane(&mut self, x: V, guard: Option<V>) -> (V, V) {
        let (first, any) = self.first_live_lane(x, guard);
        if !self.s.pixel || !super::super::helper_own() {
            return (first, any);
        }
        let helper = self.helper_lane();
        let c = self.cur;
        let yes = self.s.m.bool(true);
        (self.s.m.select(c, helper, x, first), self.s.m.select(c, helper, yes, any))
    }

    /// Whether this lane of a pixel shader is a helper lane.
    pub(super) fn helper_lane(&mut self) -> V {
        let i1t = self.s.t.i1;
        self.s.op(self.cur, "isHelperLane.i1", Attr::ReadOnly, i1t, 221, &[])
    }

    fn first_live_lane(&mut self, x: V, guard: Option<V>) -> (V, V) {
        let c = self.cur;
        let i32t = self.s.t.i32;
        self.s.flags |= flags::WAVE_OPS;
        let first = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[x]);
        let Some(g) = guard else {
            return (first, self.s.m.bool(true));
        };
        let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let r = self.s.op(c, "waveActiveBallot", Attr::NoUnwind, four, 116, &[g]);
        let (lo, hi) = (self.s.m.extract(c, r, 0), self.s.m.extract(c, r, 1));
        let (z, k32) = (self.s.m.i32(0), self.s.m.i32(32));
        // FirstbitLo (dx.op 32): the lowest set bit
        let flo = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[lo]);
        let fhi = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[hi]);
        let fhi = self.s.m.bin(c, Bin::Add, fhi, k32);
        let in_lo = self.s.m.cmp(c, pred::NE, lo, z);
        let in_hi = self.s.m.cmp(c, pred::NE, hi, z);
        let any = self.s.m.bin(c, Bin::Or, in_lo, in_hi);
        let lane = self.s.m.select(c, in_lo, flo, fhi);
        // no lane in EXEC: read this lane (one that is here); the read is not used
        let me = self.s.op(c, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let lane = self.s.m.select(c, any, lane, me);
        let at = self.read_lane(x, lane);
        (self.s.m.select(c, any, at, first), any)
    }

    pub(super) fn read_lane(&mut self, x: V, lane: V) -> V {
        self.s.op(
            self.cur,
            "waveReadLaneAt.i32",
            Attr::NoUnwind,
            self.s.t.i32,
            117,
            &[x, lane],
        )
    }

    /// Packs whether each consecutive group of four pixels has a set bit.
    pub(super) fn quad_mask(&mut self, pixels: V) -> V {
        let c = self.cur;
        let one = self.s.m.i32(1);
        let shifted = self.s.m.bin(c, Bin::LShr, pixels, one);
        let mut mask = self.s.m.bin(c, Bin::Or, pixels, shifted);
        // Fold each nibble into its bottom bit, then gather those bits into
        // the low byte in three stages without needing a 64-bit operation.
        for (distance, keep) in [
            (2, 0x1111_1111),
            (3, 0x0303_0303),
            (6, 0x000f_000f),
            (12, 0x0000_00ff),
        ] {
            let distance = self.s.m.i32(distance);
            let shifted = self.s.m.bin(c, Bin::LShr, mask, distance);
            let combined = self.s.m.bin(c, Bin::Or, mask, shifted);
            let keep = self.s.m.i32(keep);
            mask = self.s.m.bin(c, Bin::And, combined, keep);
        }
        mask
    }
}
