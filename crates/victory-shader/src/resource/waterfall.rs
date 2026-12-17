//! Waterfall loops and copied descriptors in the resource tracer: the loop that serialises
//! a per-lane descriptor, descriptor words loaded or copied by lane, and scalar copies. Part
//! of `Tracer`; the proof of a form is checked with `Proven` in `resource`.

use super::*;

impl<'a> Tracer<'a> {
    /// Prove a single-block waterfall at the descriptor access. In each
    /// iteration the access serves exactly the matching lanes, and the
    /// back edge keeps exactly the other lanes active. Otherwise, why not.
    ///
    // shortcut: only the accesses are proven. Any other per-lane work in the
    // loop is taken to run once for each lane, as the access does; a body
    // whose effect adds up over the passes a lane waits through (a counter
    // before the mask is narrowed) would differ. Compilers put nothing but
    // the reads, the compares and the access in these loops.
    pub(super) fn waterfall(
        &self,
        b: usize,
        accesses: &[usize],
        reads: &[Value],
    ) -> Result<Waterfall, &'static str> {
        const LOOP: &str = "a descriptor read from the first lane outside a waterfall loop";
        const SPLIT: &str = "a waterfall loop nested in another or split over blocks";
        const SELECT: &str = "a waterfall loop whose compares do not select the access's lanes";
        const RETRY: &str = "a waterfall loop whose retry does not keep the lanes still waiting";
        let access = accesses[0];
        let block = &self.p.blocks[b];
        let lanes = self.lanes.ok_or(LOOP)?;
        let exit = block.insts.last().ok_or(LOOP)?;
        if !matches!(block.exit, Exit::Branch { taken, not_taken } if taken == b && not_taken != b)
            || exit.name() != "s_cbranch_execnz"
        {
            return Err(LOOP);
        }
        let mask = |low: Option<Value>, high: Option<Value>| {
            let high = if self.p.wave64 { Some(high?) } else { None };
            lanes.mask_bits(low?, high)
        };
        let exec = |inst: &Inst| mask(inst.read(Reg::S(EXEC)), inst.read(Reg::S(EXEC + 1)));
        // The reads belong to this loop's own block: a loop around this one
        // (one per operand, as LLVM nests them for a per-lane image and
        // sampler) is not followed.
        if reads
            .iter()
            .any(|v| self.defs[v.0 as usize].is_none_or(|at| at.0 != b))
        {
            return Err(SPLIT);
        }
        let selected = exec(&block.insts[access]).ok_or(SELECT)?;
        if accesses
            .iter()
            .any(|&i| exec(&block.insts[i]) != Some(selected))
        {
            return Err(SELECT);
        }
        let retry = exec(exit).ok_or(RETRY)?;
        let first = self.defs[reads[0].0 as usize].ok_or(LOOP)?;
        let remaining = exec(self.inst(first)).ok_or(SELECT)?;
        if reads.iter().any(|v| {
            self.defs[v.0 as usize]
                .is_none_or(|at| at.1 >= access || exec(self.inst(at)) != Some(remaining))
        }) {
            return Err(SELECT);
        }
        let reach = (lanes.reach[b], true);
        let meet = |conditions: &[(Bool, bool)]| self.meet(lanes, conditions);
        let mut out = Waterfall::default();
        let mut required = vec![(remaining, true)];
        for (i, inst) in block.insts[..access].iter().enumerate() {
            let Fields::Valu(f) = &inst.fields else {
                continue;
            };
            let Some(ty) = inst
                .name()
                .strip_prefix("v_cmp_eq_")
                .or(inst.name().strip_prefix("v_cmpx_eq_"))
            else {
                continue;
            };
            let dwords = match ty {
                "u32" | "i32" => 1,
                "u64" | "i64" => 2,
                _ => continue,
            };
            if f.abs != 0 || f.neg != 0 || f.sdwa.is_some() || f.dpp.is_some() {
                continue;
            }
            // The first lane's dwords on one side, the lane's own on the
            // other.
            let pair = |first: &Operand, own: &Operand| -> Option<Vec<Value>> {
                let (&Operand::Scalar { code, .. }, &Operand::Vector { reg, .. }) = (first, own)
                else {
                    return None;
                };
                (0..dwords)
                    .map(|k| {
                        let Term::Value(x) = self.origin(inst.read(Reg::S(code + k))?) else {
                            return None;
                        };
                        let lane = inst.read(Reg::V(reg + k))?;
                        let (_, read) = self.defs[x.0 as usize]?;
                        let same = reads.contains(&x)
                            && read < i
                            && self.lane_term(Term::Value(self.first_lane_source(x)?))
                                == self.lane_term(Term::Value(lane));
                        same.then_some(x)
                    })
                    .collect()
            };
            let (Some(a), Some(c)) = (f.src.first(), f.src.get(1)) else {
                continue;
            };
            if let Some(xs) = pair(a, c).or_else(|| pair(c, a)) {
                let code = if inst.name().starts_with("v_cmpx_") {
                    EXEC
                } else if let Some(Operand::Scalar { code, .. }) = f.dst {
                    code
                } else {
                    continue;
                };
                let Some(matched) = mask(inst.write(Reg::S(code)), inst.write(Reg::S(code + 1))) else {
                    continue;
                };
                if meet(&[reach, (selected, true), (matched, false)]) {
                    continue;
                }
                required.push((matched, true));
                out.compares.push((b, i));
                for x in xs {
                    if !out.reads.contains(&x) {
                        out.reads.push(x);
                    }
                }
            }
        }
        if reads.iter().any(|v| !out.reads.contains(v))
            || meet(&[reach, (selected, true), (remaining, false)])
        {
            return Err(SELECT);
        }
        // The access must take every match.
        required.extend([reach, (selected, false)]);
        if meet(&required) {
            return Err(SELECT);
        }
        // The retry must keep exactly the lanes that were eligible but did
        // not perform the access.
        if meet(&[reach, (retry, true), (remaining, false)])
            || meet(&[reach, (retry, true), (selected, true)])
            || meet(&[reach, (remaining, true), (selected, false), (retry, false)])
        {
            return Err(RETRY);
        }
        Ok(out)
    }

    /// Consecutive dwords of one scalar load.
    pub(super) fn loaded(&self, words: &[Term]) -> Option<Source> {
        let Term::Value(v0) = words[0] else {
            return None;
        };
        let load = self.defs[v0.0 as usize]?;
        let inst = self.inst(load);
        if !inst.name().starts_with("s_load_") {
            return None;
        }
        let first = inst.writes.iter().position(|w| w.1 == v0)?;
        let same = words.iter().enumerate().all(|(k, w)| {
            inst.writes
                .get(first + k)
                .is_some_and(|x| *w == Term::Value(x.1))
        });
        same.then_some(Source::Loaded {
            load,
            first: first as u8,
        })
    }

    /// A descriptor the code keeps per lane: every dword of `words` is the
    /// first lane (`v_readfirstlane_b32`) of a VGPR that `v_mov_b32` filled
    /// from SGPRs. The console compiler does this to a descriptor loaded on
    /// both sides of a per-lane branch: the join is per lane, so it lives in
    /// VGPRs, and the instruction that needs it in SGPRs runs in a loop over
    /// the distinct values (the first lane's, the lanes holding the same,
    /// then the rest). When every scalar those moves copy is the same dword
    /// of loads from one constant address, the lanes agree and the
    /// descriptor is any of those loads.
    // shortcut: what else the VGPRs held (numbers, on paths or in lanes that
    // never read them as a descriptor) is ignored, and a move is taken to
    // leave either its source or what a move before it wrote; a descriptor
    // read per lane from memory (`global_load_*`) refuses.
    pub(super) fn lane_copies(&self, words: &[Term]) -> Option<Source> {
        let mut loads: Vec<Site> = Vec::new();
        let mut first = None;
        for (k, w) in words.iter().enumerate() {
            let Term::Value(v) = *w else { return None };
            let mut copies = Vec::new();
            if !self.scalar_copies(self.first_lane(v)?, &mut copies) {
                return None;
            }
            let mut found = false;
            for c in copies {
                let Term::Value(c) = c else { continue };
                let Some(site) = self.defs[c.0 as usize] else {
                    continue;
                };
                let load = self.inst(site);
                if !load.name().starts_with("s_load_") {
                    continue;
                }
                // Dword k of the operand is dword `first + k` of each load.
                let dword = load.writes.iter().position(|x| x.1 == c)?;
                let f = dword.checked_sub(k)?;
                if *first.get_or_insert(f) != f {
                    return None;
                }
                if !loads.contains(&site) {
                    loads.push(site);
                }
                found = true;
            }
            if !found {
                return None;
            }
        }
        let address = |site: Site| {
            let inst = self.inst(site);
            match &inst.fields {
                Fields::Smem {
                    base,
                    offset,
                    soffset,
                    ..
                } => self.smem_address(inst, base, *offset, soffset).ok(),
                _ => None,
            }
        };
        let a = address(*loads.first()?)?;
        if a.dynamic.is_some() || loads.iter().any(|&l| address(l) != Some(a)) {
            return None;
        }
        // The handle is made where the descriptor is used, from the load's
        // operands: take a load whose base is the root parameter's own SGPR.
        loads.sort_unstable();
        let load = *loads.iter().find(|&&l| self.base_from_entry(l))?;
        self.lane_copied.borrow_mut().extend(&loads);
        Some(Source::Loaded {
            load,
            first: first? as u8,
        })
    }

    /// The scalars (as origins) that `v_mov_b32` copies put in VGPR value
    /// `v`, through joins, moves between VGPRs and per-lane selects; a move
    /// keeps what it wrote over in the lanes it does not run. False if the
    /// VGPR may hold something read per lane from memory.
    fn scalar_copies(&self, v: Value, out: &mut Vec<Term>) -> bool {
        let (mut seen, mut work) = (Vec::new(), vec![v]);
        while let Some(v) = work.pop() {
            if seen.contains(&v) {
                continue;
            }
            if seen.len() == MAX_COPIES {
                return false;
            }
            seen.push(v);
            if let Some((b, i)) = self.phis[v.0 as usize] {
                work.extend(&self.p.blocks[b].phis[i].args);
                continue;
            }
            // An entry value, or a number some instruction computed.
            let Some(inst) = self.def(v) else { continue };
            if inst.name().starts_with("global_load_") {
                return false;
            }
            let Fields::Valu(f) = &inst.fields else {
                continue;
            };
            let sources = match inst.name() {
                "v_mov_b32" => 1,
                "v_cndmask_b32" => 2,
                _ => continue,
            };
            if f.abs != 0 || f.neg != 0 || f.sdwa.is_some() || f.dpp.is_some() {
                continue;
            }
            for op in f.src.iter().take(sources) {
                match *op {
                    Operand::Vector { reg, .. } => work.extend(inst.read(Reg::V(reg))),
                    Operand::Scalar { code, .. } if code != NULL => {
                        out.extend(inst.read(Reg::S(code)).map(|s| self.origin(s)));
                    }
                    _ => {}
                }
            }
            // Lanes outside EXEC keep the old value.
            if let Some(Operand::Vector { reg, .. }) = f.dst {
                work.extend(inst.read(Reg::V(reg)));
            }
        }
        true
    }

    /// The load at `site` has a constant offset and takes its base from a
    /// root parameter's SGPR through moves alone: a value that exists
    /// wherever the descriptor is used.
    fn base_from_entry(&self, site: Site) -> bool {
        let inst = self.inst(site);
        let Fields::Smem {
            base: Operand::Scalar { code, .. },
            soffset: Operand::Scalar { code: NULL, .. },
            ..
        } = &inst.fields
        else {
            return false;
        };
        let Some(mut v) = inst.read(Reg::S(*code)) else {
            return false;
        };
        loop {
            if self.inputs[v.0 as usize].is_some() {
                return true;
            }
            let Some(def) = self.def(v) else { return false };
            let Some(k) = def.writes.iter().position(|w| w.1 == v) else {
                return false;
            };
            match copy_source(def, k) {
                Some(Moved::Value(s)) => v = s,
                _ => return false,
            }
        }
    }
}
