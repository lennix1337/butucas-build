//! Memory access: title memory addresses, faults, loads and stores through the
//! arena, root and flat paths, scalar memory (`smem`) and constant buffer dwords.
//! Typed buffer and image formats are not here (`buffer`, `image`); descriptors come
//! from `descriptors`.

use super::*;

impl<'a> Lower<'a> {
    /// `lo`, `hi` plus the instruction's byte offset `off`, with the carry.
    pub(super) fn address_plus(&mut self, lo: V, hi: V, off: i32) -> (V, V) {
        if off == 0 {
            return (lo, hi);
        }
        let c = self.cur;
        let i32t = self.s.t.i32;
        let k = self.s.m.i32(off as u32);
        let sum = self.s.m.bin(c, Bin::Add, lo, k);
        // Up: a carry when the sum wrapped below `lo`. Down: a borrow when
        // it wrapped above.
        let wrapped = self
            .s
            .m
            .cmp(c, if off > 0 { pred::IULT } else { pred::IUGT }, sum, lo);
        let one = self.s.m.cast(c, Cast::ZExt, wrapped, i32t);
        let hi = self.s.m.bin(c, if off > 0 { Bin::Add } else { Bin::Sub }, hi, one);
        (sum, hi)
    }

    /// Title memory at the 40-bit address `lo`, `hi` (`shader.rs`
    /// `SLOT_MEMORY`): the handle of the raw view of the host copy holding
    /// it and the byte in that view. A page without a copy reads zeros
    /// (and drops writes) through the null view at the first slot, and its
    /// number is left for the host, for lanes that run (`guard`). Goes on in
    /// Looks up `(lo, hi)` in the [`SLOT_MEMORY`] directory.
    /// Returns `(page, number, copy, byte)`.
    pub(in crate::emit) fn memory_dir(&mut self, lo: V, hi: V) -> (V, V, V, V) {
        use super::super::shader::{MEMORY_PAGES, MEMORY_READ_ONLY, SLOT_MEMORY};
        let c = self.cur;
        let (i32t, res) = (self.s.t.i32, self.s.t.res_ret);
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        let (k16, k8) = (k(self, 16), k(self, 0xFF));
        let low = self.s.m.bin(c, Bin::LShr, lo, k16);
        let high = self.s.m.bin(c, Bin::And, hi, k8);
        let high = self.s.m.bin(c, Bin::Shl, high, k16);
        let page = self.s.m.bin(c, Bin::Or, low, high);
        // Inside the directory whatever the address (lanes that do not run
        // compute one too); its last entry is never filled.
        let last = k(self, MEMORY_PAGES - 1);
        let page = self
            .s
            .op(c, "binary.i32", Attr::ReadNone, i32t, 40, &[page, last]);
        self.s.m.tag(page, Tag::Clamp);
        let k3 = k(self, 3);
        let at = self.s.m.bin(c, Bin::Shl, page, k3);
        let directory = self.s.root_srv_handle(SLOT_MEMORY);
        let (iu, both, align) = (self.s.m.undef(i32t), self.s.m.i8(3), k(self, 4));
        let entry = self.s.op(
            c,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res,
            139,
            &[directory, at, iu, both, align],
        );
        let (copy, start) = (self.s.m.extract(c, entry, 0), self.s.m.extract(c, entry, 1));
        let (number, start) = (self.as_int(copy), self.as_int(start));
        let mask = k(self, !MEMORY_READ_ONLY);
        let copy = self.s.m.bin(c, Bin::And, number, mask);
        let k64k = k(self, 0xFFFF);
        let within = self.s.m.bin(c, Bin::And, lo, k64k);
        let byte = self.s.m.bin(c, Bin::Add, start, within);
        (page, number, copy, byte)
    }

    /// Records a missing-page fault into [`SLOT_FAULTS`] when `missing` holds.
    /// Under `fast_memory()`, uses a division-free bitmask hash instead of
    /// `urem 4095`.
    pub(in crate::emit) fn memory_note_fault(&mut self, page: V, missing: V) {
        use super::super::shader::{MEMORY_FAULTS, SLOT_FAULTS};
        let i32t = self.s.t.i32;
        let iu = self.s.m.undef(i32t);
        let align = self.s.m.i32(4);
        let faults = self.s.root_uav_handle(SLOT_FAULTS);
        let noting = self.begin_guarded(Some(missing));
        let c = self.cur;
        let place = if super::super::fast_memory() {
            let (k12, k4095, zero, one) = (
                self.s.m.i32(12),
                self.s.m.i32(MEMORY_FAULTS - 1),
                self.s.m.i32(0),
                self.s.m.i32(1),
            );
            let hi = self.s.m.bin(c, Bin::LShr, page, k12);
            let mix = self.s.m.bin(c, Bin::Xor, page, hi);
            let h = self.s.m.bin(c, Bin::And, mix, k4095);
            let is_zero = self.s.m.cmp(c, pred::EQ, h, zero);
            self.s.m.select(c, is_zero, one, h)
        } else {
            let places = self.s.m.i32(MEMORY_FAULTS - 1);
            let one = self.s.m.i32(1);
            let rem = self.s.m.bin(c, Bin::URem, page, places);
            self.s.m.bin(c, Bin::Add, rem, one)
        };
        let k2 = self.s.m.i32(2);
        let place = self.s.m.bin(c, Bin::Shl, place, k2);
        let void = self.s.t.void;
        let mask = self.s.m.i8(1);
        self.s.op(
            c,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[faults, place, iu, page, iu, iu, iu, mask, align],
        );
        self.end_guarded(noting, &[]);
    }

    /// Reads `n` dwords (`1..=4`) from `(lo, hi)` using the fast read-only
    /// path (`VICTORY_BVH_FAST_MEM=1`): when all active lanes hit `copy == 1`
    /// and [`SLOT_ARENA`] is active, reads directly through the uniform root
    /// SRV without heap indexing, `nonUniform` waterfalls, or fault checks;
    /// otherwise falls back to the parallel read-only SRV heap run.
    fn memory_load_fast(&mut self, lo: V, hi: V, guard: Option<V>, n: u8) -> Vec<V> {
        use super::super::shader::{MEMORY_BASE_ARENA, SLOT_ARENA, USER_MEMORY_BASE};
        let (page, number, copy, byte) = self.memory_dir(lo, hi);
        let c = self.cur;
        let (i32t, res) = (self.s.t.i32, self.s.t.res_ret);
        let (iu, align, mask) = (self.s.m.undef(i32t), self.s.m.i32(4), self.s.m.i8((1u8 << n) - 1));
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let raw_base = self.host_word(RootType::Other(USER_MEMORY_BASE), 0, 0);
        let has_arena = self.s.m.cmp(c, pred::SLT, raw_base, zero);
        let is_one = self.s.m.cmp(c, pred::EQ, copy, one);
        let mut lane_ok = self.s.m.bin(c, Bin::And, is_one, has_arena);
        if let Some(g) = guard {
            let t = self.s.m.bool(true);
            let not_g = self.s.m.bin(c, Bin::Xor, g, t);
            lane_ok = self.s.m.bin(c, Bin::Or, lane_ok, not_g);
        }
        self.s.flags |= flags::WAVE_OPS;
        let all_arena = self
            .s
            .op(c, "waveAllTrue", Attr::NoUnwind, self.s.t.i1, 114, &[lane_ok]);
        let (fast_block, slow_block, join) = (
            self.s.m.new_block(),
            self.s.m.new_block(),
            self.s.m.new_block(),
        );
        self.s
            .m
            .terminate(c, Term::CondBr(all_arena, fast_block, slow_block));

        // Fast path: uniform root SRV (`SLOT_ARENA`), L1 read-only cache, zero waterfall.
        self.cur = fast_block;
        let arena_h = self.s.root_srv_handle(SLOT_ARENA);
        let safe_byte = match guard {
            Some(g) => self.s.m.select(fast_block, g, byte, zero),
            None => byte,
        };
        let r_fast = self.s.op(
            fast_block,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res,
            139,
            &[arena_h, safe_byte, iu, mask, align],
        );
        let mut fast_vals = Vec::with_capacity(usize::from(n));
        for k in 0..n {
            let f = self.s.m.extract(fast_block, r_fast, u32::from(k));
            fast_vals.push(self.as_int(f));
        }
        self.s.m.terminate(fast_block, Term::Br(join));

        // Slow path: note missing pages (skipping MEMORY_READ_ONLY sentinels) and
        // load via parallel read-only SRV heap run.
        self.cur = slow_block;
        let mut missing = self.s.m.cmp(slow_block, pred::EQ, number, zero);
        if let Some(g) = guard {
            missing = self.s.m.bin(slow_block, Bin::And, missing, g);
        }
        self.memory_note_fault(page, missing);
        let sc = self.cur;
        let base_mask = self.s.m.i32(!MEMORY_BASE_ARENA);
        let base = self.s.m.bin(sc, Bin::And, raw_base, base_mask);
        let slot = self.s.m.bin(sc, Bin::Add, base, copy);
        let h = self.s.heap_handle(sc, slot, false, true, (11 | 0x1000, 0));
        let r_slow = self.s.op(
            sc,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res,
            139,
            &[h, byte, iu, mask, align],
        );
        let mut slow_vals = Vec::with_capacity(usize::from(n));
        for k in 0..n {
            let f = self.s.m.extract(sc, r_slow, u32::from(k));
            slow_vals.push(self.as_int(f));
        }
        let slow_end = self.cur;
        self.s.m.terminate(slow_end, Term::Br(join));

        self.cur = join;
        let mut out = Vec::with_capacity(usize::from(n));
        for k in 0..usize::from(n) {
            let phi = self.s.m.phi(join, i32t);
            self.s
                .m
                .set_phi(phi, vec![(fast_vals[k], fast_block), (slow_vals[k], slow_end)]);
            out.push(phi);
        }
        out
    }

    /// another block.
    /// With `store`, a page that is not to be written ([`super::super::shader::MEMORY_READ_ONLY`])
    /// is the null view.
    pub(super) fn memory(&mut self, lo: V, hi: V, guard: Option<V>, store: bool) -> (V, V) {
        use super::super::shader::{MEMORY_BASE_ARENA, USER_MEMORY_BASE};
        let (page, number, copy, byte) = self.memory_dir(lo, hi);
        let c = self.cur;
        let zero = self.s.m.i32(0);
        // A page without a copy: its number, at a place by the number. In a
        // branch: the notes lie in the PC's memory, and a store there with
        // every node of every ray would be most of what a trace does.
        // Under `fast_memory()`, pages marked `MEMORY_READ_ONLY` with `copy == 0`
        // have `number != 0`, so known-invalid/refused pages skip fault stores.
        let mut missing = self.s.m.cmp(
            c,
            pred::EQ,
            if super::super::fast_memory() { number } else { copy },
            zero,
        );
        if let Some(g) = guard {
            missing = self.s.m.bin(c, Bin::And, missing, g);
        }
        self.memory_note_fault(page, missing);
        let c = self.cur;
        self.page_there = Some(self.s.m.cmp(c, pred::NE, copy, zero));
        let copy = if store {
            let closed = self.s.m.cmp(c, pred::SLT, number, zero);
            self.s.m.select(c, closed, zero, copy)
        } else {
            copy
        };
        let raw_base = self.host_word(RootType::Other(USER_MEMORY_BASE), 0, 0);
        let spilled = crate::spill::is_spilled(self.x.native);
        let base = if super::super::fast_memory() {
            let base_mask = self.s.m.i32(!MEMORY_BASE_ARENA);
            self.s.m.bin(c, Bin::And, raw_base, base_mask)
        } else {
            raw_base
        };
        let slot = self.s.m.bin(c, Bin::Add, base, copy);
        // The builder's threads read what others of the dispatch wrote (a
        // refit climbs from children to parents): globally coherent.
        let coherent = if spilled { 0x4000 } else { 0 };
        let h = self.s.heap_handle(c, slot, false, true, (11 | 0x1000 | coherent, 0));
        (h, byte)
    }

    /// The title address in the root view `src` is built around, in a program
    /// with a spilled user-data table (`shader.rs` `USER_ROOT_ADDRESS`).
    pub(super) fn root_address(&mut self, src: &Source) -> Option<(V, V)> {
        use super::super::shader::USER_ROOT_ADDRESS;
        let Source::Built { address, .. } = src else {
            return None;
        };
        let rp = *self.x.native.layout.get(address.param)?;
        if rp.root != RootType::Descriptor || !crate::spill::is_spilled(self.x.native) {
            return None;
        }
        let used = self.x.native.used.iter().find(|u| u.user_data == rp.user_data)?;
        if !matches!(used.kind, ResourceType::Srv | ResourceType::Uav) {
            return None;
        }
        let lo = self.host_word(RootType::Other(USER_ROOT_ADDRESS), rp.slot, 0);
        let hi = self.host_word(RootType::Other(USER_ROOT_ADDRESS + 1), rp.slot, 0);
        Some((lo, hi))
    }

    /// For an access through such a root view: the raw view of the host copy
    /// and the byte in it of the view's byte `off` (signed: an offset below
    /// the address stays below it). [`Lower::handle`] gives the same view for
    /// the rest of the instruction. None for any other source. Goes on in
    /// another block.
    /// shortcut: an access of several dwords is taken not to cross the end
    /// of a host copy (the builder's records lie on their size).
    pub(super) fn root_memory(&mut self, src: &Source, off: V, guard: Option<V>, store: bool) -> Option<(V, V)> {
        let (lo, hi) = self.root_address(src)?;
        let c = self.cur;
        let i32t = self.s.t.i32;
        let sum = self.s.m.bin(c, Bin::Add, lo, off);
        let wrapped = self.s.m.cmp(c, pred::IULT, sum, lo);
        let carry = self.s.m.cast(c, Cast::ZExt, wrapped, i32t);
        let k31 = self.s.m.i32(31);
        let sign = self.s.m.bin(c, Bin::AShr, off, k31);
        let hi = self.s.m.bin(c, Bin::Add, hi, carry);
        let mut hi = self.s.m.bin(c, Bin::Add, hi, sign);
        let mut sum = sum;
        if super::super::builder_bounds() {
            // No structure is near 64 MiB (the greatest seen has 14). One
            // whose memory was written over says it has gigabytes, and the
            // builder's copy of it went through all other structures' memory
            // after it and, past 2 GiB, before it. Nothing is there instead.
            let (below, all, zero) = (self.s.m.i32(16 << 20), self.s.m.i32(80 << 20), self.s.m.i32(0));
            let at = self.s.m.bin(c, Bin::Add, off, below);
            let near = self.s.m.cmp(c, pred::IULT, at, all);
            sum = self.s.m.select(c, near, sum, zero);
            hi = self.s.m.select(c, near, hi, zero);
        }
        let (h, byte) = self.memory(sum, hi, guard, store);
        self.root_copy = Some(h);
        Some((h, byte))
    }

    /// An aligned group of one to four dwords may straddle two separately mapped
    /// 64 KiB title pages. Use one raw operation when it fits, or split the
    /// component masks and resolve the second page's own descriptor when it
    /// crosses. The scalar and vector memory paths share this rule; the per-page
    /// descriptor can name a different allocation (or the null view).
    fn memory_group(
        &mut self,
        lo: V,
        hi: V,
        guard: Option<V>,
        store: bool,
        count: u8,
        mut access: impl FnMut(&mut Self, V, V, std::ops::Range<u8>) -> Vec<V>,
    ) -> Vec<V> {
        const PAGE_BYTES: u32 = 1 << 16;
        let (handle, byte) = self.memory(lo, hi, guard, store);
        if count == 1 {
            return access(self, handle, byte, 0..1);
        }

        let c = self.cur;
        let page_mask = self.s.m.i32(PAGE_BYTES - 1);
        let within = self.s.m.bin(c, Bin::And, lo, page_mask);
        let fast = self.s.m.new_block();
        let split = self.s.m.new_block();
        let join = self.s.m.new_block();
        let last_start = self.s.m.i32(PAGE_BYTES - 4 * u32::from(count));
        let fits = self.s.m.cmp(c, pred::IULE, within, last_start);
        self.s.m.terminate(c, Term::CondBr(fits, fast, split));

        self.cur = fast;
        let words = access(self, handle, byte, 0..count);
        let mut paths = vec![(self.cur, words)];
        self.s.m.terminate(self.cur, Term::Br(join));

        self.cur = split;
        // The last aligned dword gives the following page, including the
        // carry when the low 32 address bits wrap.
        let (last_lo, next_hi) = self.address_plus(lo, hi, 4 * i32::from(count - 1));
        let mask = self.s.m.i32(!(PAGE_BYTES - 1));
        let next_lo = self.s.m.bin(self.cur, Bin::And, last_lo, mask);
        let (next_handle, next_byte) = self.memory(next_lo, next_hi, guard, store);
        for first in (1..count).rev() {
            let next_case = if first > 1 {
                let c = self.cur;
                let first_limit = self.s.m.i32(PAGE_BYTES - 4 * u32::from(first));
                let fits = self.s.m.cmp(c, pred::IULE, within, first_limit);
                let here = self.s.m.new_block();
                let rest = self.s.m.new_block();
                self.s.m.terminate(c, Term::CondBr(fits, here, rest));
                self.cur = here;
                Some(rest)
            } else {
                None
            };
            let mut words = access(self, handle, byte, 0..first);
            words.extend(access(self, next_handle, next_byte, first..count));
            paths.push((self.cur, words));
            self.s.m.terminate(self.cur, Term::Br(join));
            if let Some(next_case) = next_case {
                self.cur = next_case;
            }
        }

        self.cur = join;
        (0..paths[0].1.len())
            .map(|index| {
                let result = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(
                    result,
                    paths.iter().map(|(block, words)| (words[index], *block)).collect(),
                );
                result
            })
            .collect()
    }

    fn memory_load_group(&mut self, lo: V, hi: V, guard: Option<V>, count: u8) -> Vec<V> {
        let (iu, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        self.memory_group(lo, hi, guard, false, count, |l, handle, byte, words| {
            let n = words.end - words.start;
            let mask = l.s.m.i8((1u8 << n) - 1);
            let c = l.cur;
            let result = l.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                l.s.t.res_ret,
                139,
                &[handle, byte, iu, mask, align],
            );
            (0..n)
                .map(|k| {
                    let x = l.s.m.extract(c, result, u32::from(k));
                    l.as_int(x)
                })
                .collect()
        })
    }

    /// The optional uniform-arena shortcut assumes its raw load is within
    /// the first guest page. Keep that shortcut for noncrossing lanes, while
    /// crossing lanes resolve both guest pages through their descriptors.
    fn memory_load_fast_group(&mut self, lo: V, hi: V, guard: Option<V>, count: u8) -> Vec<V> {
        if count == 1 {
            return self.memory_load_fast(lo, hi, guard, count);
        }
        let c = self.cur;
        let mask = self.s.m.i32(0xFFFF);
        let within = self.s.m.bin(c, Bin::And, lo, mask);
        let limit = self.s.m.i32((1 << 16) - 4 * u32::from(count));
        let fits = self.s.m.cmp(c, pred::IULE, within, limit);
        let fast = self.s.m.new_block();
        let crossing = self.s.m.new_block();
        let join = self.s.m.new_block();
        self.s.m.terminate(c, Term::CondBr(fits, fast, crossing));

        self.cur = fast;
        let first = self.memory_load_fast(lo, hi, guard, count);
        let first_end = self.cur;
        self.s.m.terminate(first_end, Term::Br(join));

        self.cur = crossing;
        let second = self.memory_load_group(lo, hi, guard, count);
        let second_end = self.cur;
        self.s.m.terminate(second_end, Term::Br(join));

        self.cur = join;
        first
            .into_iter()
            .zip(second)
            .map(|(a, b)| {
                let result = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(result, vec![(a, first_end), (b, second_end)]);
                result
            })
            .collect()
    }

    /// `global_load_*`, `global_store_*` and `global_atomic_*` on title
    /// memory by address (`resource::MEMORY`): the address is the VGPR
    /// pair, each lane its own.
    pub(super) fn memory_flat(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Flat {
            dst,
            addr,
            data,
            saddr,
            offset,
            lds,
            cache,
        } = &inst.fields
        else {
            unreachable!()
        };
        if *lds || !matches!(saddr, None | Some(Operand::Scalar { code: NULL, .. })) {
            return Err("a global address with a scalar base");
        }
        let Some(Operand::Vector { reg: areg, .. }) = *addr else {
            return Err("a global address not in VGPRs");
        };
        let word = |l: &mut Self, k: u8| -> Result<V, Why> {
            let v = inst.read(Reg::V(areg + k)).ok_or("a global address")?;
            l.i32_of(v)
        };
        let (lo, hi) = (word(self, 0)?, word(self, 1)?);
        let (lo, hi) = self.address_plus(lo, hi, i32::from(*offset));
        let guard = self.guard(b, i)?;
        let (i32t, res, void) = (self.s.t.i32, self.s.t.res_ret, self.s.t.void);
        let iu = self.s.m.undef(i32t);
        let align = self.s.m.i32(4);
        let name = inst.name();
        let count = |rest: &str| match rest {
            "dword" => Ok(1u8),
            "dwordx2" => Ok(2),
            "dwordx3" => Ok(3),
            "dwordx4" => Ok(4),
            _ => Err(name),
        };
        if let Some(rest) = name.strip_prefix("global_load_") {
            let n = count(rest)?;
            let Some(Operand::Vector { reg, .. }) = *dst else {
                return Err("a global load result");
            };
            if super::super::fast_memory() && !crate::spill::is_spilled(self.x.native) {
                let vals = self.memory_load_fast_group(lo, hi, guard, n);
                for (k, &x) in vals.iter().enumerate() {
                    self.write(inst, Reg::V(reg + k as u8), x, guard);
                }
                return Ok(());
            }
            let words = self.memory_load_group(lo, hi, guard, n);
            for (k, x) in (0..n).zip(words) {
                self.write(inst, Reg::V(reg + k), x, guard);
            }
            return Ok(());
        }
        if let Some(rest) = name.strip_prefix("global_store_") {
            let n = count(rest)?;
            let d = data.as_ref().ok_or("global store data")?;
            let vals = self.vgprs(inst, d, n)?;
            let at = self.begin_guarded(guard);
            self.memory_group(lo, hi, None, true, n, |l, handle, byte, words| {
                let count = words.end - words.start;
                let mask = l.s.m.i8((1u8 << count) - 1);
                let mut args = vec![handle, byte, iu];
                args.extend_from_slice(&vals[usize::from(words.start)..usize::from(words.end)]);
                args.resize(3 + 4, iu);
                args.extend([mask, align]);
                l.s.op(l.cur, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
                Vec::new()
            });
            self.end_guarded(at, &[]);
            return Ok(());
        }
        let Some(op) = name.strip_prefix("global_atomic_") else {
            return Err(name);
        };
        let d = data.as_ref().ok_or("global atomic data")?;
        let v = self.vgprs(inst, d, 1)?[0];
        // With `glc` the value from before comes back, in the result
        // register the instruction names.
        let back = match (*dst, cache.glc) {
            (Some(Operand::Vector { reg, .. }), true) => Some(reg),
            _ => None,
        };
        let old = match back.and_then(|reg| inst.read(Reg::V(reg))) {
            Some(x) => self.i32_of(x)?,
            None => self.s.m.i32(0),
        };
        let (h, byte) = self.memory(lo, hi, guard, true);
        let c = self.cur;
        // DXIL's atomic operations: add 0, and 1, or 2, xor 3, signed
        // minimum 4 and maximum 5, unsigned 6 and 7, exchange 8.
        let simple = match op {
            "add" => Some((0, v)),
            "sub" => {
                let zero = self.s.m.i32(0);
                Some((0, self.s.m.bin(c, Bin::Sub, zero, v)))
            }
            "and" => Some((1, v)),
            "or" => Some((2, v)),
            "xor" => Some((3, v)),
            "smin" => Some((4, v)),
            "smax" => Some((5, v)),
            "umin" => Some((6, v)),
            "umax" => Some((7, v)),
            "swap" => Some((8, v)),
            "fmin" | "fmax" => None,
            _ => return Err(name),
        };
        let at = self.begin_guarded(guard);
        let was = match simple {
            Some((code, x)) => {
                let code = self.s.m.i32(code);
                self.s.op(
                    self.cur,
                    "atomicBinOp.i32",
                    Attr::NoUnwind,
                    i32t,
                    78,
                    &[h, code, byte, iu, iu, x],
                )
            }
            None => {
                // A float minimum or maximum has no atomic operation on
                // the host: the dword is exchanged for the smaller (larger)
                // of itself and the value until no other thread got in
                // between. Each failed pass means another one's succeeded;
                // the limit only keeps a broken card from hanging.
                let head = self.cur;
                let mask = self.s.m.i8(1);
                let first = self.s.op(
                    head,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    res,
                    139,
                    &[h, byte, iu, mask, align],
                );
                let first = self.s.m.extract(head, first, 0);
                let first = self.as_int(first);
                let (pass, done) = (self.s.m.new_block(), self.s.m.new_block());
                self.s.m.terminate(head, Term::Br(pass));
                self.cur = pass;
                let seen = self.s.m.phi(pass, i32t);
                let n = self.s.m.phi(pass, i32t);
                let (f32t, fv) = (self.s.t.f32, self.as_float(v));
                let fseen = self.as_float(seen);
                // `dx.op.binary`: FMax 35, FMin 36.
                let pick = if op == "fmin" { 36 } else { 35 };
                let wanted = self
                    .s
                    .op(pass, "binary.f32", Attr::ReadNone, f32t, pick, &[fseen, fv]);
                let wanted = self.as_int(wanted);
                let found = self.s.op(
                    pass,
                    "atomicCompareExchange.i32",
                    Attr::NoUnwind,
                    i32t,
                    79,
                    &[h, byte, iu, iu, seen, wanted],
                );
                let one = self.s.m.i32(1);
                let n1 = self.s.m.bin(pass, Bin::Add, n, one);
                let lost = self.s.m.cmp(pass, pred::NE, found, seen);
                let limit = self.s.m.i32(1 << 16);
                let more = self.s.m.cmp(pass, pred::IULT, n1, limit);
                let again = self.s.m.bin(pass, Bin::And, lost, more);
                self.s.m.terminate(pass, Term::CondBr(again, pass, done));
                let zero = self.s.m.i32(0);
                self.s.m.set_phi(seen, vec![(first, head), (found, pass)]);
                self.s.m.set_phi(n, vec![(zero, head), (n1, pass)]);
                self.cur = done;
                found
            }
        };
        let was = self.end_guarded(at, &[(was, old)])[0];
        if let Some(reg) = back {
            self.write(inst, Reg::V(reg), was, None);
        }
        Ok(())
    }

    /// `s_load_dword*` from title memory by address (`resource::MEMORY`):
    /// the SGPR pair plus the instruction's offsets.
    fn memory_smem(&mut self, inst: &Inst) -> Result<(), Why> {
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            base: Operand::Scalar { code: base, .. },
            offset,
            soffset,
            ..
        } = inst.fields
        else {
            return Err("a scalar load from memory");
        };
        let count = match inst.name().strip_prefix("s_load_dword") {
            Some("") => 1u8,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Err("a scalar memory access by address"),
        };
        let word = |l: &mut Self, k: u8| -> Result<V, Why> {
            let v = inst.read(Reg::S(base + k)).ok_or("an address not in SGPRs")?;
            l.i32_of(v)
        };
        let (mut lo, mut hi) = (word(self, 0)?, word(self, 1)?);
        let c = self.cur;
        let i32t = self.s.t.i32;
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            // An offset register counts up from the address.
            let so = self.operand(inst, &soffset)?;
            let sum = self.s.m.bin(c, Bin::Add, lo, so);
            let carry = self.s.m.cmp(c, pred::IULT, sum, lo);
            let carry = self.s.m.cast(c, Cast::ZExt, carry, i32t);
            hi = self.s.m.bin(c, Bin::Add, hi, carry);
            lo = sum;
        }
        for first in (0..count).step_by(4) {
            let n = (count - first).min(4);
            let (lo, hi) = self.address_plus(lo, hi, offset + 4 * i32::from(first));
            let words = self.memory_load_group(lo, hi, None, n);
            for (k, x) in (0..n).zip(words) {
                self.write(inst, Reg::S(code + first + k), x, None);
            }
        }
        Ok(())
    }

    /// Whether the dwords of one console load are read by one call for up
    /// to four of them (`bitcode::opt::WIDE` of `VICTORY_SHADER_OPT`), not
    /// by a call each.
    fn wide_loads() -> bool {
        super::super::shader_opt() & super::super::bitcode::opt::WIDE != 0
    }

    /// `count` dwords from byte `addr` on of the raw view `h`, as integers,
    /// read in the current block by one call for every four of them
    /// ([`Self::wide_loads`]). They are the dwords of ONE console load,
    /// which the console reads as one (address plus 4, 8, ... without
    /// wrapping at 32 bits): the same bytes as a call a dword reads. Loads
    /// of different console instructions are never joined: the program
    /// computes their offsets in 32-bit registers, and `x - 4` and `x` at
    /// `x = 0` are one dword out of the view and its first one, where one
    /// call from `x - 4` on would read both out of it.
    pub(super) fn raw_dwords(&mut self, h: V, addr: V, count: u32) -> Vec<V> {
        let c = self.cur;
        let (u, al) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let mut out = Vec::with_capacity(count as usize);
        for first in (0..count).step_by(4) {
            let n = (count - first).min(4);
            let off = self.s.m.i32(4 * first);
            let a = self.s.m.bin(c, Bin::Add, addr, off);
            let mask = self.s.m.i8((1u8 << n) - 1);
            let r = self.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[h, a, u, mask, al],
            );
            for k in 0..n {
                let x = self.s.m.extract(c, r, k);
                out.push(self.as_int(x));
            }
        }
        out
    }

    /// Like [`Self::raw_dwords`], clamping dynamic offsets to `[0, bound - 4*count]`
    /// and returning 0 when out of bounds so unbounded root SRVs (`VICTORY_ROOT_CBV=1`)
    /// never page-fault on out-of-bounds or masked-lane offsets. Constant offsets
    /// inside `bound` emit no extra instructions.
    pub(super) fn bounded_raw_dwords(&mut self, h: V, addr: V, count: u32, bound: u32) -> Vec<V> {
        let max_off = bound.saturating_sub(4 * count);
        // `V::Const` names an entry in the constant pool, not its value.
        if let Some((32, off)) = self.s.m.int_k(addr) {
            if off <= u64::from(max_off) {
                return self.raw_dwords(h, addr, count);
            }
            return vec![self.s.m.i32(0); count as usize];
        }
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let limit = self.s.m.i32(max_off);
        let ok = self.s.m.cmp(c, pred::IULE, addr, limit);
        let safe_addr = self.s.m.select(c, ok, addr, zero);
        self.raw_dwords(h, safe_addr, count)
            .into_iter()
            .map(|x| self.s.m.select(c, ok, x, zero))
            .collect()
    }

    pub(super) fn smem(&mut self, inst: &Inst, site: Site) -> Result<(), Why> {
        // `emit.submerged_volume_columns`: the program's per-pixel UV (two dwords of the setup buffer
        // at byte 0x28, read in the entry block) that the 3D volume store partition needs.
        if self.submerged_volume_columns
            && site.0 == 0
            && self.submerged_pixel_uv.is_none()
            && inst.name() == "s_buffer_load_dwordx2"
            && let Fields::Smem {
                data: Some(Operand::Scalar { code, .. }),
                offset: 0x28,
                soffset: Operand::Scalar { code: NULL, .. },
                ..
            } = &inst.fields
            && let (Some(vx), Some(vy)) = (inst.write(Reg::S(*code)), inst.write(Reg::S(*code + 1)))
        {
            self.submerged_pixel_uv = Some((vx, vy));
        }
        let Fields::Smem {
            data,
            offset,
            soffset,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        self.root_copy = None;
        let name = inst.name();
        if let Some(a) = self.scalar.get(&site).copied().filter(|a| a.param == CODE) {
            return self.code_smem(inst, a);
        }
        if self.scalar.get(&site).is_some_and(|a| a.param == MEMORY) {
            if self.s.geometry.is_some() {
                // the hardware's table (where the rings lie), which has no copy on the host
                return Err("a geometry program's read of the hardware's table");
            }
            return self.memory_smem(inst);
        }
        if self.scalar.get(&site).is_some_and(|a| self.vertex_table(a.param)) {
            // A vertex buffer's descriptor: the fetches through it read the
            // host's input layout (`vertex_fetch`), and its dwords (an
            // address, a stride, a size) have no value here.
            for &(_, v) in &inst.writes {
                self.vals.insert(v, Val::Missing("a vertex buffer's descriptor read as data"));
                self.stale.insert(v);
            }
            return Ok(());
        }
        let Some(rest) = name.strip_prefix("s_buffer_load_dword") else {
            return self.descriptor_data(inst, site);
        };
        let count = match rest {
            "" => 1,
            "x2" => 2,
            "x4" => 4,
            "x8" => 8,
            "x16" => 16,
            _ => return Err("a scalar buffer load"),
        };
        let Some(Operand::Scalar { code, .. }) = *data else {
            return Err("a scalar buffer load");
        };
        let src = self
            .descriptors
            .get(&(site, false))
            .copied()
            .ok_or("an untracked descriptor")?;
        let kind = self.used_kind(src);
        let c = self.cur;
        let (base, extra) = self.built_offset(src)?;
        let offset = &((*offset as u32).wrapping_add(base) as i32);
        let mut addr = self.s.m.i32(*offset as u32);
        if let Some(x) = extra {
            addr = self.s.m.bin(c, Bin::Add, addr, x);
        }
        if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
            let so = self.operand(inst, soffset)?;
            addr = self.s.m.bin(c, Bin::Add, addr, so);
        }
        if matches!(src, Source::Built { address, .. } if address.param == CODE) {
            // A descriptor built around a table in the code.
            for k in 0..count {
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, addr, off);
                let x = self.code_dword(a)?;
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        // A buffer the program picks from the view heap by an index it
        // computes (`ResourceHeap`) has no used-resource entry, and the
        // heap holds a buffer view there, not a constant buffer: read as
        // raw bytes, as a table's SRV is below. Read as a constant buffer
        // (the host's validation: "Descriptor Type in Heap: SRV, Register
        // Type: CBV", heap index 17) the loads gave nothing:
        // the title's meshlet culling (BatchCullMeshlets,
        // BatchCullPreSkinnedMeshlets, BatchCullBatchCSMeshlets) reads its
        // batch records, mesh headers and instance transforms this way, so
        // it passed no meshlet and every indirect mesh draw ran empty.
        // The host's table of strides by heap slot tells a buffer view
        // (a stride) from a constant buffer view (a dword of 0), which is read
        // as one; only the load that fits the slot runs. Any other slot
        // (`VIEW_NOT_CONSTANT`) has no constants: its lanes load nothing and
        // read 0.
        if raw_cbv_diamond_on() && kind.is_none()
            && super::super::shader::constants_raw() && super::super::shader::raw_views() != 0
            && (Self::wide_loads() || count == 1)
            && matches!(src, Source::Loaded { load, .. } if self.scalar.get(load)
                .and_then(|a| self.x.native.layout.get(a.param)).is_some_and(|p| p.root == RootType::ResourceHeap))
        {
            // Both arms issue exactly the same raw load. Keep the root SRV
            // advertisement: the host uses it to prepare heap buffers.
            let _ = self.s.root_srv_handle(super::super::shader::SLOT_STRIDES);
            let h = self.handle(site, src, false, (11, 0))?;
            for (k, x) in self.raw_dwords(h, addr, count).into_iter().enumerate() {
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        let picked = match kind {
            None => self.slot_word(src, false)?,
            Some(_) => None,
        };
        if let Some(word) = picked {
            let zero = self.s.m.i32(0);
            let bits = self.s.m.i32(super::super::shader::VIEW_STRIDE_BITS);
            let stride = self.s.m.bin(self.cur, Bin::And, word, bits);
            let is_buffer = self.s.m.cmp(self.cur, pred::NE, stride, zero);
            let at = self.begin_guarded(Some(is_buffer));
            let h = self.handle(site, src, false, (11, 0))?;
            let mut raw = Vec::new();
            let wide = Self::wide_loads();
            if wide {
                let dwords = self.raw_dwords(h, addr, count);
                raw.extend(dwords.into_iter().map(|x| (x, zero)));
            }
            for k in 0..if wide { 0 } else { count } {
                let b = self.cur;
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(b, Bin::Add, addr, off);
                let mask = self.s.m.i8(1);
                let (u, al) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
                let r = self.s.op(
                    b,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    139,
                    &[h, a, u, mask, al],
                );
                let x = self.s.m.extract(b, r, 0);
                let x = self.as_int(x);
                raw.push((x, zero));
            }
            let raw = self.end_guarded(at, &raw);
            let other = self.s.m.cmp(self.cur, pred::EQ, word, zero);
            let at = self.begin_guarded(Some(other));
            // (Renderer port 5: the twin of a constant buffer's slot is a
            // raw view of its bytes, read as one.)
            let as_raw = super::super::shader::constants_raw() && super::super::shader::raw_views() != 0;
            let h = if as_raw {
                self.handle(site, src, false, (11, 0))?
            } else {
                self.handle(site, src, false, (13, 0x1_0000))?
            };
            let mut both = Vec::new();
            let dwords = if as_raw { self.raw_dwords(h, addr, raw.len() as u32) } else { Vec::new() };
            for (k, &r) in raw.iter().enumerate() {
                let b = self.cur;
                let x = match dwords.get(k) {
                    Some(&x) => x,
                    None => {
                        let off = self.s.m.i32(4 * k as u32);
                        let a = self.s.m.bin(b, Bin::Add, addr, off);
                        self.cbuffer_dword(h, a)
                    }
                };
                both.push((x, r));
            }
            let both = self.end_guarded(at, &both);
            for (k, x) in both.into_iter().enumerate() {
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        if matches!(kind, Some(u) if u.kind == ResourceType::Srv) {
            // The size in a structure's header (its second dword), which a
            // copy of it loops over.
            let size = *offset == 4
                && count == 1
                && extra.is_none()
                && matches!(soffset, Operand::Scalar { code: NULL, .. })
                && super::super::builder_bounds();
            let mut root = false;
            let h = match self.root_memory(src, addr, None, false) {
                Some((h, byte)) => {
                    addr = byte;
                    root = true;
                    h
                }
                None => self.handle(site, src, false, (11, 0))?,
            };
            if Self::wide_loads() {
                for (k, x) in self.raw_dwords(h, addr, count).into_iter().enumerate() {
                    self.write(inst, Reg::S(code + k as u8), x, None);
                }
                return Ok(());
            }
            let c = self.cur;
            for k in 0..count {
                let off = self.s.m.i32(4 * k);
                let a = self.s.m.bin(c, Bin::Add, addr, off);
                let mask = self.s.m.i8(1);
                let (u, al) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
                let r = self.s.op(
                    c,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    self.s.t.res_ret,
                    139,
                    &[h, a, u, mask, al],
                );
                let x = self.s.m.extract(c, r, 0);
                let mut x = self.as_int(x);
                if size && root {
                    let (most, zero) = (self.s.m.i32(1 << 20), self.s.m.i32(0));
                    let sane = self.s.m.cmp(c, pred::IULT, x, most);
                    x = self.s.m.select(c, sane, x, zero);
                }
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        if let Some((h, bounded)) = self.constants_raw(site, src)? {
            let dwords = if bounded {
                self.bounded_raw_dwords(h, addr, count, 65536)
            } else {
                self.raw_dwords(h, addr, count)
            };
            for (k, x) in dwords.into_iter().enumerate() {
                self.write(inst, Reg::S(code + k as u8), x, None);
            }
            return Ok(());
        }
        let h = self.handle(site, src, false, (13, 0x1_0000))?;
        let constant = match addr {
            V::Const(_)
                if matches!(soffset, Operand::Scalar { code: NULL, .. }) && extra.is_none() =>
            {
                Some(*offset as u32)
            }
            _ => None,
        };
        let mut rows: HashMap<u32, V> = HashMap::new();
        for k in 0..count {
            let x = match constant {
                Some(base) => {
                    let byte = base + 4 * k;
                    let row = match rows.get(&(byte >> 4)) {
                        Some(&r) => r,
                        None => {
                            let ri = self.s.m.i32(byte >> 4);
                            let r = self.s.op(
                                c,
                                "cbufferLoadLegacy.i32",
                                Attr::ReadOnly,
                                self.s.t.cbuf_ret,
                                59,
                                &[h, ri],
                            );
                            rows.insert(byte >> 4, r);
                            r
                        }
                    };
                    self.s.m.extract(c, row, (byte >> 2) & 3)
                }
                None => {
                    let off = self.s.m.i32(4 * k);
                    let a = self.s.m.bin(c, Bin::Add, addr, off);
                    self.cbuffer_dword(h, a)
                }
            };
            self.write(inst, Reg::S(code + k as u8), x, None);
        }
        Ok(())
    }

    /// `s_load_dword*` from the program's constant table.
    fn code_smem(&mut self, inst: &Inst, a: Address) -> Result<(), Why> {
        let Fields::Smem {
            data: Some(Operand::Scalar { code, .. }),
            ..
        } = inst.fields
        else {
            return Err("a scalar load");
        };
        let count = match inst.name().strip_prefix("s_load_dword") {
            Some("") => 1u32,
            Some("x2") => 2,
            Some("x4") => 4,
            Some("x8") => 8,
            Some("x16") => 16,
            _ => return Err("a scalar load from the code"),
        };
        let c = self.cur;
        let mut addr = self.s.m.i32(a.offset);
        for value in [a.dynamic, a.second].into_iter().flatten() {
            let mut d = self.i32_of(value)?;
            // A term held per lane reached the address through
            // `v_readfirstlane_b32`: the first lane's.
            let per_lane = self.def_block.get(&value).is_some_and(|&b| {
                let writes = |i: &Inst| i.writes.iter().any(|w| w.1 == value && matches!(w.0, Reg::V(_)));
                self.x.p.blocks[b].insts.iter().any(writes)
            });
            if per_lane {
                self.s.flags |= flags::WAVE_OPS;
                let i32t = self.s.t.i32;
                let first = self.s.op(c, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[d]);
                d = if self.s.pixel && super::super::helper_own() {
                    let helper = self.helper_lane();
                    self.s.m.select(c, helper, d, first)
                } else {
                    first
                };
            }
            addr = self.s.m.bin(c, Bin::Add, addr, d);
        }
        for k in 0..count {
            let off = self.s.m.i32(4 * k);
            let at = self.s.m.bin(c, Bin::Add, addr, off);
            let x = self.code_dword(at)?;
            self.write(inst, Reg::S(code + k as u8), x, None);
        }
        Ok(())
    }

    /// Renderer port 5 (`VICTORY_PORT_CBV=1`, [`super::super::shader::constants_raw`]):
    /// the handle a constant buffer `src` is read through as raw bytes, or
    /// `None` to read it as a constant buffer, as before.
    ///
    /// The console takes constant buffers on 16 bytes, the host on 256: the
    /// layer copied each one the title's tables name into upload memory of
    /// its own at every submission (some 23,000 a frame of the city, out of
    /// the title's graphics memory, which renderer port 1 has the card read
    /// in place), and each root one not on 256 bytes (64 KiB each). A raw
    /// view starts on 16 bytes and a root SRV anywhere on 4, so read so the
    /// card can take the title's bytes where they are:
    /// - a table's (or one picked from the view heap): through the raw twin
    ///   of its slot ([`super::super::shader::raw_views`]), which the host makes a
    ///   raw view of the same bytes; a twin's reads end where the view does,
    ///   as a constant buffer's do;
    /// - a root one: as the root SRV `t<slot>` in [`super::super::shader::ROOT_CBV_SPACE`],
    ///   which the host binds at the title's address like any root SRV.
    ///
    /// Anything else (a descriptor built otherwise, or chosen between kinds of
    /// parameter) stays a constant buffer.
    pub(super) fn constants_raw(&mut self, site: Site, src: &Source) -> Result<Option<(V, bool)>, Why> {
        // `VICTORY_ROOT_CBV=1`: promote a static descriptor-table CBV to a
        // direct 2-dword root SRV (`TABLE_CBV_SPACE`) so the host binds its
        // 4-byte-aligned address directly without rebuilding the table.
        if super::super::shader::root_cbv()
            && let Some(key) = self.promotion_key(src)
            && !self.computed_constants.contains(&key)
        {
            let is_cbv = self.x.native.used.iter().any(|u| {
                u.root == RootType::Table
                    && u.slot == key.0
                    && u.table_offset_dwords == key.1
                    && u.kind == ResourceType::Cbv
            });
            let max_user = self.user_reads.values().map(|u| u.index + 1).max().unwrap_or(0).next_multiple_of(4) as usize;
            let base_dwords = max_user
                + 2 * self.s.root_cbvs.len()
                + 2 * self.s.root_srvs.len()
                + 2 * self.s.root_uavs.len()
                + usize::from(!self.samplers.is_empty());
            // Keep multi-stage graphics pipelines safely under D3D12's 64-dword
            // root signature limit (28 dwords per stage -> <= 56 total).
            let (dword_cap, count_cap) = if self.x.native.stage == crate::HwStage::Cs {
                (60usize, 12usize)
            } else {
                (28usize, 8usize)
            };
            if is_cbv
                && (self.s.table_cbvs.iter().any(|r| r.0 == key)
                    || (self.s.table_cbvs.len() < count_cap
                        && base_dwords + 2 * (self.s.table_cbvs.len() + 1) <= dword_cap))
            {
                return Ok(Some((self.s.table_cbv_handle(key.0, key.1), true)));
            }
        }
        if !super::super::shader::constants_raw() {
            return Ok(None);
        }
        if let Source::Built { address, .. } = src {
            if self.root_copy.is_some() {
                return Ok(None);
            }
            let Some(&rp) = self.x.native.layout.get(address.param) else {
                return Ok(None);
            };
            let kind = self.x.native.used.iter().find(|u| u.user_data == rp.user_data).map(|u| u.kind);
            if rp.root == RootType::Descriptor && matches!(kind, Some(ResourceType::Cbv) | None) {
                return Ok(Some((self.title_root_srv(rp), false)));
            }
            return Ok(None);
        }
        if super::super::shader::raw_views() == 0 {
            return Ok(None);
        }
        let x = self.x;
        let scalar = &self.scalar;
        let through_heap = src.leaves().iter().all(|leaf| match leaf {
            Source::Loaded { load, .. } | Source::Fetched { load, .. } => scalar
                .get(load)
                .and_then(|a| x.native.layout.get(a.param))
                .is_some_and(|p| matches!(p.root, RootType::Table | RootType::ResourceHeap)),
            _ => false,
        });
        if !through_heap {
            return Ok(None);
        }
        // (Raw, so `raw_twin` gives the twin's index.)
        Ok(Some((self.handle(site, src, false, (11, 0))?, false)))
    }

    /// The table entry `src` names alone, whose constant buffer view a root view can stand for.
    fn promotion_key(&self, src: &Source) -> Option<(u8, u32)> {
        let leaves = src.leaves();
        let [Source::Loaded { load, .. } | Source::Fetched { load, .. }] = leaves[..] else { return None };
        let a = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(a.param)?;
        (a.dynamic.is_none() && a.second.is_none() && a.offset.is_multiple_of(4) && rp.root == RootType::Table)
            .then_some((rp.slot, a.offset / 4))
    }

    /// Before anything is lowered: how the program reads each table entry that could be a root view.
    /// A root view carries no size, so a read past the view's end returns the bytes beside it, where
    /// the console's returns 0. The furthest read at a fixed offset is noted, and the host gives a
    /// shorter view a copy with zeros after it. `VICTORY_CBV_BOUNDS=0`: nothing is noted.
    ///
    /// `VICTORY_CBV_BOUNDS=1` also keeps an entry read at an offset the code computes as a constant
    /// buffer view of the table (one binding: one computed read keeps all of its reads there). Off
    /// by default: that view still ends at the next 256 bytes, not at the view's size, and the list
    /// threads make the table again for each draw.
    pub(super) fn find_constant_reads(&mut self) {
        if !super::super::shader::root_cbv() || !crate::asked::not_zero("VICTORY_CBV_BOUNDS") {
            return;
        }
        let keep_computed = crate::asked::is_one("VICTORY_CBV_BOUNDS");
        // The offset a scalar offset operand adds, if the instruction says it.
        let fixed = |o: &Operand| match *o {
            Operand::Scalar { code: NULL, .. } => Some(0),
            Operand::Const(code @ 128..=192) => Some(i64::from(code) - 128),
            Operand::Const(code @ 193..=208) => Some(192 - i64::from(code)),
            _ => None,
        };
        let p = self.x.p;
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                // Where the read ends, or `None` for one at a computed offset.
                let end = match &inst.fields {
                    Fields::Smem { data, offset, soffset, .. } if inst.name().starts_with("s_buffer_load") => {
                        let dwords = match data {
                            Some(Operand::Scalar { dwords, .. }) => i64::from(*dwords),
                            _ => 16,
                        };
                        fixed(soffset).map(|s| s + i64::from(*offset) + 4 * dwords)
                    }
                    Fields::Buffer { soffset, offset, offen, idxen, .. } => {
                        let name = inst.name();
                        let bytes = [("x4", 16), ("x3", 12), ("x2", 8)]
                            .iter()
                            .find(|(x, _)| name.contains(&format!("dword{x}")))
                            .map_or(if name.contains("format") { 16 } else { 4 }, |&(_, n)| n);
                        fixed(soffset).filter(|_| !*offen && !*idxen).map(|s| s + i64::from(*offset) + bytes)
                    }
                    _ => continue,
                };
                let Some(&src) = self.descriptors.get(&((b, i), false)) else { continue };
                let Some(key) = self.promotion_key(src) else { continue };
                match end {
                    None if keep_computed => {
                        self.computed_constants.insert(key);
                    }
                    // (Past 65536 the code itself reads 0.)
                    Some(end @ 1..=65536) => {
                        let most = self.constant_ends.entry(key).or_insert(0);
                        *most = (*most).max(end as u32);
                    }
                    None | Some(_) => {}
                }
            }
        }
    }

    /// The dword at a computed byte address of a constant buffer.
    pub(super) fn cbuffer_dword(&mut self, h: V, a: V) -> V {
        let c = self.cur;
        let four = self.s.m.i32(4);
        let ri = self.s.m.bin(c, Bin::LShr, a, four);
        let r = self.s.op(
            c,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            self.s.t.cbuf_ret,
            59,
            &[h, ri],
        );
        let two = self.s.m.i32(2);
        let three = self.s.m.i32(3);
        let comp = self.s.m.bin(c, Bin::LShr, a, two);
        let comp = self.s.m.bin(c, Bin::And, comp, three);
        let mut x = self.s.m.extract(c, r, 0);
        for j in 1..4 {
            let e = self.s.m.extract(c, r, j);
            let jc = self.s.m.i32(j);
            let is = self.s.m.cmp(c, pred::EQ, comp, jc);
            x = self.s.m.select(c, is, e, x);
        }
        x
    }

    /// Read a byte or halfword through aligned dword loads.
    pub(super) fn load_subword(
        &mut self,
        byte: V,
        bits: u32,
        signed: bool,
        dword: impl Fn(&mut Self, V) -> V,
    ) -> V {
        let c = self.cur;
        let (three, not3) = (self.s.m.i32(3), self.s.m.i32(!3));
        let within = self.s.m.bin(c, Bin::And, byte, three);
        let aligned = self.s.m.bin(c, Bin::And, byte, not3);
        let shift = self.s.m.bin(c, Bin::Shl, within, three);
        let low = dword(self, aligned);
        let mut x = self.s.m.bin(c, Bin::LShr, low, shift);
        if bits == 16 {
            // Address the dword containing the last byte. This also stays in
            // bounds for a halfword wholly inside the final dword of a CBV.
            let one = self.s.m.i32(1);
            let last = self.s.m.bin(c, Bin::Add, byte, one);
            let last = self.s.m.bin(c, Bin::And, last, not3);
            let high = dword(self, last);
            let eight = self.s.m.i32(8);
            let high = self.s.m.bin(c, Bin::Shl, high, eight);
            let crosses = self.s.m.cmp(c, pred::EQ, within, three);
            let zero = self.s.m.i32(0);
            let high = self.s.m.select(c, crosses, high, zero);
            x = self.s.m.bin(c, Bin::Or, x, high);
        }
        if signed {
            let extend = self.s.m.i32(32 - bits);
            let x = self.s.m.bin(c, Bin::Shl, x, extend);
            self.s.m.bin(c, Bin::AShr, x, extend)
        } else {
            let mask = self.s.m.i32((1 << bits) - 1);
            self.s.m.bin(c, Bin::And, x, mask)
        }
    }
}
