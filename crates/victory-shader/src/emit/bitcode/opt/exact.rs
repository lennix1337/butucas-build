//! Narrow exact adaptations of VODKA's integer/bitfield and raw read passes
//! (175d868, 2a524c5; GPL-3.0-or-later). No float reassociation or speculative
//! address arithmetic: a distinct console load can wrap its 32-bit address.

use super::*;

#[derive(Clone, Copy)]
struct RawRead {
    inst: u32,
    func: u32,
    handle: V,
    base: Option<V>,
    offset: u32,
    width: u32,
}

impl Module {
    /// Integer-only reductions; extension chains never discard a sign bit.
    pub(super) fn exact_integer(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op @ (Bin::UDiv | Bin::URem), x, y) => {
                let bits = self.int_bits(ty)?;
                let (_, n) = self.int_k(y)?;
                if !n.is_power_of_two() || self.int_k(x).is_some() {
                    return None;
                }
                let (op, k) = if op == Bin::UDiv {
                    (Bin::LShr, u64::from(n.trailing_zeros()))
                } else {
                    (Bin::And, n - 1)
                };
                let k = self.k(ty, bits, k);
                self.insts[i as usize].op = Op::Bin(op, x, k);
                *changed = true;
                None
            }
            Op::Cast(outer @ (Cast::Trunc | Cast::ZExt | Cast::SExt), V::Inst(inner)) => {
                let Op::Cast(extension @ (Cast::ZExt | Cast::SExt), x) =
                    self.insts[inner as usize].op
                else {
                    return None;
                };
                let from = self.int_bits(self.type_of(x))?;
                let to = self.int_bits(ty)?;
                let middle = self.int_bits(self.insts[inner as usize].ty)?;
                if middle <= from {
                    return None;
                }
                let cast = match outer {
                    Cast::Trunc if to < middle => match to.cmp(&from) {
                        std::cmp::Ordering::Less => Cast::Trunc,
                        std::cmp::Ordering::Equal => return Some(x),
                        std::cmp::Ordering::Greater => extension,
                    },
                    Cast::SExt if to > middle => extension,
                    Cast::ZExt if to > middle && extension == Cast::ZExt => Cast::ZExt,
                    _ => return None,
                };
                self.insts[i as usize].op = Op::Cast(cast, x);
                *changed = true;
                None
            }
            Op::Call(f, ref args) if self.funcs[f as usize].name == "dx.op.unaryBits.i32" => {
                let [code, x] = args[..] else { return None };
                let (32, 31) = self.int_k(code)? else { return None };
                let (32, n) = self.int_k(x)? else { return None };
                Some(self.i32((n as u32).count_ones()))
            }
            _ => None,
        }
    }

    /// A native extract is equivalent to a shift/mask only with a bounded
    /// offset and a width inside the source word (DXIL masks the offset).
    fn exact_bitfield(&self, i: u32) -> Option<(u32, u32, u32, V)> {
        if self.int_bits(self.insts[i as usize].ty) != Some(32) {
            return None;
        }
        let shift = |v| match self.int_k(v) {
            Some((32, n @ 0..=31)) => Some(n as u32),
            _ => None,
        };
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => {
                let (V::Inst(inner), (32, bits)) = self.int_k(b).map(|k| (a, k))
                    .or_else(|| self.int_k(a).map(|k| (b, k)))? else { return None };
                let width = bits.trailing_ones();
                if !(1..=31).contains(&width) || mask(width) != bits {
                    return None;
                }
                let Op::Bin(Bin::LShr, x, offset) = self.insts[inner as usize].op else {
                    return None;
                };
                let offset = shift(offset)?;
                (width + offset <= 32).then_some((52, width, offset, x))
            }
            Op::Bin(right @ (Bin::LShr | Bin::AShr), V::Inst(inner), r) => {
                let Op::Bin(Bin::Shl, x, l) = self.insts[inner as usize].op else {
                    return None;
                };
                let (l, r) = (shift(l)?, shift(r)?);
                if l == 0 || r < l {
                    return None;
                }
                Some((if right == Bin::AShr { 51 } else { 52 }, 32 - r, r - l, x))
            }
            _ => None,
        }
    }

    pub(super) fn exact_bitfields(&mut self) {
        let work: Vec<_> = self.blocks.iter().flat_map(|b| b.body.iter().copied())
            .filter_map(|i| {
                let (code, width, offset, x) = self.exact_bitfield(i)?;
                self.int_k(x).is_none().then_some((i, code, width, offset, x))
            }).collect();
        if work.is_empty() {
            return;
        }
        let ty = self.int(32);
        let sig = self.func_ty(ty, vec![ty; 4]);
        self.ptr(sig);
        let V::Func(f) = self.function("dx.op.tertiary.i32", sig, Some(Attr::ReadNone), false)
        else { unreachable!() };
        for (i, code, width, offset, x) in work {
            let (code, width, offset) = (self.i32(code), self.i32(width), self.i32(offset));
            self.insts[i as usize].op = Op::Call(f, vec![code, width, offset, x]);
        }
    }

    /// Only an aligned constant or a masked, aligned base plus a constant
    /// gives a proof that two distinct 32-bit address calculations do not wrap.
    fn exact_raw_address(&self, at: V, width: u32) -> Option<(Option<V>, u32)> {
        if let Some((32, n)) = self.int_k(at) {
            return (n % 4 == 0 && n + u64::from(4 * width - 1) <= u64::from(u32::MAX))
                .then_some((None, n as u32));
        }
        let V::Inst(i) = at else { return None };
        let (base, offset) = match self.insts[i as usize].op {
            Op::Bin(Bin::Add, a, b) => self.int_k(b).map(|k| (a, k))
                .or_else(|| self.int_k(a).map(|k| (b, k)))?,
            _ => (at, (32, 0)),
        };
        let (32, offset) = offset else { return None };
        let V::Inst(i) = base else { return None };
        let Op::Bin(Bin::And, a, b) = self.insts[i as usize].op else { return None };
        let (source, (32, max)) = self.int_k(a).map(|k| (b, k))
            .or_else(|| self.int_k(b).map(|k| (a, k)))? else { return None };
        // A masked undef is not necessarily the same address on each use.
        // Start only with a defined invocation ID; no speculative proof
        // through a phi, lane guard, or uninitialised register.
        let V::Inst(source) = source else { return None };
        let Op::Call(f, _) = self.insts[source as usize].op else { return None };
        if !matches!(self.funcs[f as usize].name.as_str(),
            "dx.op.threadId.i32" | "dx.op.groupId.i32" | "dx.op.threadIdInGroup.i32"
            | "dx.op.flattenedThreadIdInGroup.i32")
        {
            return None;
        }
        if max % 4 != 0 || offset % 4 != 0
            || max + offset + u64::from(4 * width - 1) > u64::from(u32::MAX)
        {
            return None;
        }
        Some((Some(base), offset as u32))
    }

    /// Only actual raw SRV heap views have the per-component OOB rule
    /// (DXIL RawBufferLoad inherits SM5.1 ld_raw semantics). Root SRVs
    /// have no descriptor bounds; UAVs may be coherent or volatile.
    fn exact_raw_srv(&self, h: V) -> bool {
        let V::Inst(i) = h else { return false };
        let Op::Call(f, args) = &self.insts[i as usize].op else { return false };
        let [code, V::Inst(creator), V::Const(props)] = args[..] else { return false };
        if self.funcs[*f as usize].name != "dx.op.annotateHandle"
            || self.int_k(code) != Some((32, 216))
        {
            return false;
        }
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else { return false };
        let [kind, components] = fields[..] else { return false };
        if self.int_k(V::Const(kind)) != Some((32, 11))
            || self.int_k(V::Const(components)) != Some((32, 0))
        {
            return false;
        }
        let Op::Call(f, args) = &self.insts[creator as usize].op else { return false };
        let [code, _, sampler, nonuniform] = args[..] else { return false };
        self.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
            && self.int_k(code) == Some((32, 218))
            && self.int_k(sampler) == Some((1, 0))
            && matches!(self.int_k(nonuniform), Some((1, 0 | 1)))
    }

    fn exact_raw_read(&self, i: u32) -> Option<RawRead> {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        let func = &self.funcs[*f as usize];
        if !matches!(func.name.as_str(), "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32")
            || func.attr != Some(Attr::ReadOnly)
        {
            return None;
        }
        let [code, handle, at, element, components, align] = args[..] else { return None };
        if self.int_k(code) != Some((32, 139)) || self.int_k(align) != Some((32, 4))
            || !matches!(element, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
            || !self.exact_raw_srv(handle)
        {
            return None;
        }
        let width = match self.int_k(components) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            _ => return None,
        };
        let (base, offset) = self.exact_raw_address(at, width)?;
        Some(RawRead { inst: i, func: *f, handle, base, offset, width })
    }

    pub(super) fn exact_raw_reads(&mut self) {
        let mut excluded = vec![false; self.insts.len()];
        let mut exclude = |v| {
            if let V::Inst(i) = v {
                excluded[i as usize] = true;
            }
        };
        // A status result or aggregate use would observe the changed vector
        // operation. Only extracts of originally requested data lanes qualify.
        for b in &self.blocks {
            for &i in b.phis.iter().chain(&b.body) {
                let op = &self.insts[i as usize].op;
                if let Op::Extract(V::Inst(r), lane) = *op
                    && self.exact_raw_read(r).is_some_and(|read| lane < read.width)
                {
                    continue;
                }
                for_each_operand(op, &mut exclude);
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                exclude(c);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = md {
                exclude(*v);
            }
        }

        let effects = self.effects();
        let mut lanes = vec![None; self.insts.len()];
        for b in 0..self.blocks.len() {
            let mut pending: Option<RawRead> = None;
            for n in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[n];
                if let Some(read) = self.exact_raw_read(i).filter(|_| !excluded[i as usize]) {
                    if let Some(first) = pending.as_mut()
                        && first.func == read.func && first.handle == read.handle
                        && first.base == read.base
                        && first.offset.checked_add(4 * first.width) == Some(read.offset)
                        && first.width + read.width <= 4
                    {
                        lanes[i as usize] = Some((first.inst, first.width));
                        first.width += read.width;
                        let components = self.i8((1u8 << first.width) - 1);
                        let Op::Call(_, args) = &mut self.insts[first.inst as usize].op
                        else { unreachable!() };
                        args[4] = components;
                        if first.width == 4 {
                            pending = None;
                        }
                        continue;
                    }
                    pending = Some(read);
                } else if self.class(&effects, i) != Effect::Pure {
                    // Never advance a read across another memory effect, wave
                    // operation or barrier, even if it appears to be an SRV.
                    pending = None;
                }
            }
        }
        if lanes.iter().all(Option::is_none) {
            return;
        }
        for b in &mut self.blocks {
            b.body.retain(|&i| lanes[i as usize].is_none());
            for &i in &b.body {
                if let Op::Extract(V::Inst(r), lane) = &mut self.insts[i as usize].op
                    && let Some((first, component)) = lanes[*r as usize]
                {
                    *r = first;
                    *lane += component;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn inst(v: V) -> usize {
        let V::Inst(i) = v else { panic!("expected instruction") };
        i as usize
    }

    fn thread(s: &mut Shader) -> V {
        let axis = s.m.i32(0);
        s.op(s.entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[axis])
    }

    #[test]
    fn native_bitfields_and_integer_reductions_preserve_word_edges() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let x = thread(&mut s);
        let (l, r, n, m) = (s.m.i32(16), s.m.i32(24), s.m.i32(8), s.m.i32(255));
        let shifted = s.m.bin(b, Bin::Shl, x, l);
        let signed_extract = s.m.bin(b, Bin::AShr, shifted, r);
        let shifted = s.m.bin(b, Bin::LShr, x, n);
        let unsigned_extract = s.m.bin(b, Bin::And, shifted, m);
        let dynamic_shift = s.m.bin(b, Bin::LShr, x, x);
        let unbounded = s.m.bin(b, Bin::And, dynamic_shift, m);
        let div = s.m.bin(b, Bin::UDiv, x, n);
        let rem = s.m.bin(b, Bin::URem, x, n);
        let i8t = s.m.int(8);
        let i16t = s.m.int(16);
        let small = s.m.cast(b, Cast::Trunc, x, i8t);
        let wide = s.m.cast(b, Cast::SExt, small, i16t);
        let sign = s.m.cast(b, Cast::SExt, wide, s.t.i32);
        let mixed = s.m.cast(b, Cast::ZExt, wide, s.t.i32);
        s.m.exact_bitfields();
        for (v, expected) in [(signed_extract, 51), (unsigned_extract, 52)] {
            let Op::Call(f, args) = &s.m.insts[inst(v)].op else { panic!("native extract") };
            assert_eq!(s.m.funcs[*f as usize].name, "dx.op.tertiary.i32");
            assert_eq!(s.m.int_value(args[0]), Some(expected));
            assert_eq!(s.m.int_value(args[1]), Some(8));
            assert_eq!(s.m.int_value(args[2]), Some(8));
            assert_eq!(args[3], x);
        }
        assert!(matches!(s.m.insts[inst(unbounded)].op, Op::Bin(Bin::And, ..)));
        let mut changed = false;
        for v in [div, rem, sign, mixed] {
            s.m.exact_integer(inst(v) as u32, &mut changed);
        }
        assert!(changed);
        assert!(matches!(s.m.insts[inst(div)].op, Op::Bin(Bin::LShr, a, k)
            if a == x && s.m.int_value(k) == Some(3)));
        assert!(matches!(s.m.insts[inst(rem)].op, Op::Bin(Bin::And, a, k)
            if a == x && s.m.int_value(k) == Some(7)));
        assert!(matches!(s.m.insts[inst(sign)].op, Op::Cast(Cast::SExt, a) if a == small));
        assert!(matches!(s.m.insts[inst(mixed)].op, Op::Cast(Cast::ZExt, a) if a == wide));
    }

    fn raw(s: &mut Shader, h: V, at: V, components: u8) -> V {
        let (u, mask, align) = (s.m.undef(s.t.i32), s.m.i8(components), s.m.i32(4));
        s.op(s.entry, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139,
            &[h, at, u, mask, align])
    }

    #[test]
    fn raw_reads_widen_only_identical_heap_srv_and_data_components() {
        for case in 0..7 {
            let mut s = Shader::new(false);
            let b = s.entry;
            let (index, next_index) = (s.m.i32(1), s.m.i32(2));
            let h = if case == 4 {
                s.root_srv_handle(0)
            } else {
                s.heap_handle_at(b, index, false, true,
                    (if case == 3 { 11 | 0x1000 } else { 11 }, 0), true)
            };
            let h2 = if case == 5 {
                s.heap_handle_at(b, next_index, false, true, (11, 0), true)
            } else {
                h
            };
            let (a, next) = if case == 6 {
                (s.m.i32(u32::MAX - 3), s.m.i32(0))
            } else {
                (s.m.i32(0), s.m.i32(4))
            };
            let first = raw(&mut s, h, a, 1);
            let x = s.m.extract(b, first, 0);
            if case == 1 {
                s.m.extract(b, first, 4);
            }
            if case == 2 {
                let mode = s.m.i32(1);
                s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
            }
            let second = raw(&mut s, h2, next, 3);
            let y = s.m.extract(b, second, 0);
            let z = s.m.extract(b, second, 1);
            s.m.exact_raw_reads();
            let Op::Call(_, args) = &s.m.insts[inst(first)].op else { panic!() };
            assert_eq!(s.m.int_k(args[4]), Some((8, if case == 0 { 7 } else { 1 })));
            assert!(matches!(s.m.insts[inst(x)].op, Op::Extract(v, 0) if v == first));
            if case == 0 {
                assert!(!s.m.blocks[b].body.contains(&(inst(second) as u32)));
                assert!(matches!(s.m.insts[inst(y)].op, Op::Extract(v, 1) if v == first));
                assert!(matches!(s.m.insts[inst(z)].op, Op::Extract(v, 2) if v == first));
            } else {
                assert!(s.m.blocks[b].body.contains(&(inst(second) as u32)));
                assert!(matches!(s.m.insts[inst(y)].op, Op::Extract(v, 0) if v == second));
            }
        }
    }

    #[test]
    fn raw_dynamic_address_proof_rejects_wrap_and_undef() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let x = thread(&mut s);
        let (safe_mask, unsafe_mask, four) = (s.m.i32(0xfffc), s.m.i32(u32::MAX - 3), s.m.i32(4));
        let safe = s.m.bin(b, Bin::And, x, safe_mask);
        let next = s.m.bin(b, Bin::Add, safe, four);
        assert_eq!(s.m.exact_raw_address(next, 3), Some((Some(safe), 4)));
        let wrap = s.m.bin(b, Bin::And, x, unsafe_mask);
        let next = s.m.bin(b, Bin::Add, wrap, four);
        assert!(s.m.exact_raw_address(next, 1).is_none());
        let undef = s.m.undef(s.t.i32);
        let unknown = s.m.bin(b, Bin::And, undef, safe_mask);
        assert!(s.m.exact_raw_address(unknown, 1).is_none());
    }

    #[test]
    fn repeated_dead_call_cleanup_never_reads_stale_function_index() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let i32t = s.t.i32;
        let sig = s.m.func_ty(i32t, vec![]);
        s.m.ptr(sig);
        for name in ["dead_a", "dead_b", "dead_c"] {
            let f = s.m.function(name, sig, Some(Attr::ReadNone), false);
            s.m.call(b, f, vec![]);
        }
        s.m.terminate(b, Term::Ret);
        s.m.optimise(DEAD);
        assert_eq!(s.m.funcs.len(), 1);
        let f = s.m.function("dead_d", sig, Some(Attr::ReadNone), false);
        s.m.call(b, f, vec![]);
        s.m.optimise(DEAD);
        assert_eq!(s.m.funcs.len(), 1);
        s.m.write();
    }

    #[test]
    fn repeated_dead_table_cleanup_never_reads_stale_global_index() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let (one, two) = (s.m.i32(1), s.m.i32(2));
        let kept = s.m.constant_global("kept", one);
        let shared = s.m.global("shared", s.t.i32, 3);
        let dead = s.m.constant_global("dead", two);
        let value = s.m.load(b, kept);
        s.m.load(b, dead);
        s.m.store(b, shared, value);
        let store = inst(s.m.last_inst());
        s.m.terminate(b, Term::Ret);

        s.m.optimise(DEAD);
        assert_eq!(s.m.globals.len(), 2);
        assert_eq!(s.m.globals[0].name, "kept");
        assert_eq!(s.m.globals[1].name, "shared");

        // A later pass makes the remaining table load dead. Its old
        // neighbour still names index 2 in the dead instruction arena.
        s.m.insts[store].op = Op::Store(shared, two);
        s.m.optimise(DEAD);
        assert_eq!(s.m.globals.len(), 1);
        assert_eq!(s.m.globals[0].name, "shared");
        assert!(matches!(s.m.insts[store].op, Op::Store(V::Global(0), v) if v == two));
        s.m.write();
    }
}
