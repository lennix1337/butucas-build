//! Analysis of lane masks as data: which blocks run with every lane, lane regions,
//! the branches around a need for all lanes, and which instructions read a mask as a number.
//! Pure functions of the structure; they emit nothing.

use super::*;

fn is_side_effect_or_synthetic(inst: &Inst) -> bool {
    let n = inst.name();
    n.contains("_store") || n.contains("_atomic") || n.starts_with("ds_")
        || crate::emit::sites::Synthetic::of(&inst.machine).is_some()
}

/// Single-pass def/use index over a program's IR blocks and instructions.
/// Preserves program `(block, inst)` order and deduplicates repeated reads
/// of the same value within one instruction.
struct UseDefIndex {
    defs: HashMap<Value, (usize, usize)>,
    phis: HashMap<Value, (usize, usize)>,
    inst_uses: HashMap<Value, Vec<(usize, usize)>>,
    phi_uses: HashSet<Value>,
    has_side_effect_or_synthetic: bool,
}

impl UseDefIndex {
    fn build(p: &Program) -> Self {
        let mut defs = HashMap::new();
        let mut phis = HashMap::new();
        let mut inst_uses: HashMap<Value, Vec<(usize, usize)>> = HashMap::new();
        let mut phi_uses = HashSet::new();
        let mut has_side_effect_or_synthetic = false;
        for (q, bb) in p.blocks.iter().enumerate() {
            for (pi, phi) in bb.phis.iter().enumerate() {
                phis.insert(phi.value, (q, pi));
                phi_uses.extend(phi.args.iter().copied());
            }
            for (ii, inst) in bb.insts.iter().enumerate() {
                if !has_side_effect_or_synthetic && is_side_effect_or_synthetic(inst) {
                    has_side_effect_or_synthetic = true;
                }
                for &(_, v) in &inst.writes {
                    defs.insert(v, (q, ii));
                }
                for &(_, v) in &inst.reads {
                    let list = inst_uses.entry(v).or_default();
                    if list.last() != Some(&(q, ii)) {
                        list.push((q, ii));
                    }
                }
            }
        }
        Self {
            defs,
            phis,
            inst_uses,
            phi_uses,
            has_side_effect_or_synthetic,
        }
    }

    fn inst_uses(&self, v: Value) -> &[(usize, usize)] {
        self.inst_uses.get(&v).map_or(&[], Vec::as_slice)
    }

    fn has_phi_use(&self, v: Value) -> bool {
        self.phi_uses.contains(&v)
    }
}

/// VICTORY_UNIFORM_HALF_SCC=1: numeric SCC of two scalar half-float
/// comparisons in a native Wave32 pixel program. The same EXEC reaches
/// both complete conversions, both comparisons and the scalar ANDs.
pub(super) fn uniform_half_scc_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_UNIFORM_HALF_SCC"))
}

pub(super) fn uniform_half_scc(
    p: &Program, st: &Structured, res: &Resources, scc: Value, b: usize,
) -> Option<[Value; 2]> {
    if !p.graphics || p.wave64 { return None; }
    let block = p.blocks.get(b)?;
    let ai = block.insts.iter().position(|i| i.write(Reg::Scc) == Some(scc))?;
    let and = &block.insts[ai];
    let exec = and.read(Reg::S(EXEC))?;
    let live = st.mask_bits(exec, None)?;
    let reach = *st.reach.get(b)?;
    if reach == Bool::FALSE || !st.bools.clone().implies(reach, live) { return None; }
    let exec_write = |i: &Inst| i.write(Reg::S(EXEC)).is_some()
        || i.write(Reg::S(EXEC + 1)).is_some();
    let pair = |i: &Inst| {
        let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 1 }), src, .. } = &i.fields else { return None; };
        if i.name() != "s_and_b32" || exec_write(i) { return None; }
        let [Operand::Scalar { code: a, dwords: 1 }, Operand::Scalar { code: c, dwords: 1 }] = src.as_slice() else { return None; };
        Some((*code, *a, *c))
    };
    let (dst, x, y) = pair(and)?;
    if dst >= 106 { return None; }
    let mask = match (x, y) {
        (EXEC, c) | (c, EXEC) if c < 106 || c == crate::ir::VCC => c,
        _ => return None,
    };
    let mask_value = and.read(Reg::S(mask))?;
    let mi = block.insts[..ai].iter().position(|i| i.write(Reg::S(mask)) == Some(mask_value))?;
    let middle = &block.insts[mi];
    let (mdst, a, c) = pair(middle)?;
    if mdst != mask || a == c || a == EXEC || c == EXEC { return None; }
    let mut earliest = mi;
    let mut source = None;
    let mut halves = [0; 2];
    let mut leaves = [Value(0); 2];
    for (n, code) in [a, c].into_iter().enumerate() {
        if code >= 106 && code != crate::ir::VCC { return None; }
        let val = middle.read(Reg::S(code))?;
        let ci = block.insts[..mi].iter().position(|i| i.write(Reg::S(code)) == Some(val))?;
        let cmp = &block.insts[ci];
        let Fields::Valu(v) = &cmp.fields else { return None; };
        let plain = |v: &crate::gfx10::Valu| v.carry.is_none() && v.dpp.is_none()
            && v.neg == 0 && v.abs == 0 && v.neg_hi == 0 && v.opsel == 0
            && v.opsel_hi == 0 && !v.clamp && v.omod == 0;
        if !matches!(cmp.name(), "v_cmp_gt_f32" | "v_cmp_neq_f32")
            || !plain(v) || v.sdwa.is_some()
            || v.dst != Some(Operand::Scalar { code, dwords: 1 })
            || cmp.read(Reg::S(EXEC)) != Some(exec)
            || st.guards[b][ci].is_some()
            || res.waterfall.compares.contains(&(b, ci))
            || res.restored_lanes.contains_key(&(b, ci))
        { return None; }
        let reg = match v.src.as_slice() {
            [Operand::Const(128..=208) | Operand::Literal(_), Operand::Vector { reg, dwords: 1 }]
            | [Operand::Vector { reg, dwords: 1 }, Operand::Const(128..=208) | Operand::Literal(_)] => *reg,
            _ => return None,
        };
        let value = cmp.read(Reg::V(reg))?;
        let vi = block.insts[..ci].iter().position(|i| i.write(Reg::V(reg)) == Some(value))?;
        let cvt = &block.insts[vi];
        let Fields::Valu(v) = &cvt.fields else { return None; };
        if cvt.name() != "v_cvt_f32_f16" || !plain(v)
            || v.dst != Some(Operand::Vector { reg, dwords: 1 })
            || cvt.read(Reg::S(EXEC)) != Some(exec) || st.guards[b][vi].is_some()
            || res.restored_lanes.contains_key(&(b, vi))
        { return None; }
        halves[n] = match v.sdwa {
            None => 4,
            Some(s) if s.dst_sel == 6 && s.sext == 0 && matches!(s.src_sel[0], 4 | 5) => s.src_sel[0],
            _ => return None,
        };
        let [Operand::Scalar { code, dwords: 1 }] = v.src.as_slice() else { return None; };
        if *code >= 106 { return None; }
        let scalar = cvt.read(Reg::S(*code))?;
        if st.masks.contains_key(&scalar) || st.highs.contains_key(&scalar)
            || source.is_some_and(|prior| prior != scalar) { return None; }
        source = Some(scalar);
        earliest = earliest.min(vi);
        leaves[n] = val;
    }
    if halves[0] == halves[1] || leaves[0] == leaves[1]
        || block.insts[earliest..ai].iter().any(exec_write) { return None; }
    // This is an SCC-as-data proof only. The exact raw SCC is copied once,
    // in this block, before EXEC changes. Ordinary scalar lowering still
    // handles its subsequent uses; no mask or branch is rewritten.
    let index = UseDefIndex::build(p);
    let mut copied = None;
    if index.has_phi_use(scc) { return None; }
    for &(q, i) in index.inst_uses(scc) {
        let inst = &p.blocks[q].insts[i];
        if inst.read(Reg::Scc) != Some(scc) { continue; }
        if q != b || i <= ai || inst.name() != "s_mov_b32"
            || !matches!(&inst.fields, Fields::Sop {
                dst: Some(Operand::Scalar { code, dwords: 1 }), src, ..
            } if *code < 106 && matches!(src.as_slice(), [Operand::Const(253)]))
            || block.insts[ai + 1..i].iter().any(exec_write)
        { return None; }
        let Fields::Sop { dst: Some(Operand::Scalar { code, .. }), .. } = &inst.fields else { return None; };
        let value = inst.write(Reg::S(*code))?;
        if copied.replace((i, value, *code)).is_some() { return None; }
    }
    let (copy_i, copy, copy_reg) = copied?;
    // The scalar copy must also stay within this live EXEC region: it
    // becomes one ordinary scalar comparison and then the closing branch.
    // No numeric live-out can be observed by a lane absent from this block.
    let mut comparison = None;
    if index.has_phi_use(copy) { return None; }
    for &(q, i) in index.inst_uses(copy) {
        let inst = &p.blocks[q].insts[i];
        if q != b || i <= copy_i || inst.name() != "s_cmp_lg_i32"
            || !matches!(&inst.fields, Fields::Sop { src, .. }
                if matches!(src.as_slice(),
                    [Operand::Scalar { code, dwords: 1 }, Operand::Const(128)]
                    if *code == copy_reg))
            || block.insts[copy_i + 1..i].iter().any(exec_write)
        { return None; }
        if comparison.replace((i, inst.write(Reg::Scc)?)).is_some() { return None; }
    }
    let (cmp_i, cmp_scc) = comparison?;
    let branch_i = block.insts.len().checked_sub(1)?;
    let branch = &block.insts[branch_i];
    if !matches!(branch.name(), "s_cbranch_scc0" | "s_cbranch_scc1")
        || branch.read(Reg::Scc) != Some(cmp_scc) || cmp_i >= branch_i
        || !matches!(block.exit, Exit::Branch { .. })
        || block.insts[cmp_i + 1..branch_i].iter().any(exec_write)
    { return None; }
    if index.has_phi_use(cmp_scc)
        || index.inst_uses(cmp_scc).iter().any(|&(q, i)| q != b || i != branch_i)
    { return None; }
    Some(leaves)
}

/// SCC as data after AND of a broadcast scalar predicate with the original
/// nonempty vertex EXEC. The native mask is either zero or all ones, not a
/// ballot of unrelated lanes. Do not use this for branches or masked regions.
pub(super) fn broadcast_scc_data_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_BROADCAST_SCC_DATA"))
}

pub(super) fn broadcast_scc_data(p: &Program, st: &Structured, scc: Value, b: usize) -> Option<Bool> {
    type Pair = (Value, Value);
    if !p.graphics || !p.wave64 || p.blocks.len() > 256 { return None; }
    let block = p.blocks.get(b)?;
    let (ai, and) = block.insts.iter().enumerate().find(|(_, i)| i.write(Reg::Scc) == Some(scc))?;
    let pair = |i: &Inst, r: u8| Some((i.read(Reg::S(r))?, i.read(Reg::S(r + 1))?));
    let writes = |i: &Inst, r: u8| Some((i.write(Reg::S(r))?, i.write(Reg::S(r + 1))?));
    let exec_write = |i: &Inst| i.write(Reg::S(EXEC)).is_some() || i.write(Reg::S(EXEC + 1)).is_some();
    let Fields::Sop { dst: Some(Operand::Scalar { code: dst, dwords: 2 }), src, .. } = &and.fields else { return None; };
    const VCC: u8 = crate::ir::VCC;
    if and.name() != "s_and_b64" || *dst >= 105 || exec_write(and)
        || !matches!(src.as_slice(),
            [Operand::Scalar { code: VCC, dwords: 2 }, Operand::Scalar { code: EXEC, dwords: 2 }]
            | [Operand::Scalar { code: EXEC, dwords: 2 }, Operand::Scalar { code: VCC, dwords: 2 }])
    { return None; }
    let e = pair(and, EXEC)?;
    let mask = pair(and, VCC)?;
    let value = *st.scc_some.get(&scc)?;

    // Only the exact scalar multiply which converts SCC into float bits
    // zero/one. In particular no SCC branch or phi, and no later use after
    // changing EXEC. The AND result itself is not changed.
    let index = UseDefIndex::build(p);
    let defs = &index.defs;
    let phis = &index.phis;
    if index.has_phi_use(scc) { return None; }
    let mut use_count = 0;
    for &(q, ii) in index.inst_uses(scc) {
        let i = &p.blocks[q].insts[ii];
        if i.read(Reg::Scc) != Some(scc) { continue; }
        if q != b || ii <= ai || i.name() != "s_mul_i32"
            || !matches!(&i.fields, Fields::Sop { src, .. }
                if matches!(src.as_slice(), [Operand::Const(242), Operand::Const(253)]))
            || block.insts[ai + 1..ii].iter().any(exec_write)
        { return None; }
        use_count += 1;
    }
    if use_count != 1 { return None; }
    let input = |r| p.inputs.iter().find(|(reg, _)| *reg == r).map(|(_, v)| *v);
    let entry = (input(Reg::S(EXEC))?, input(Reg::S(EXEC + 1))?);
    // Both halves must come from the *same* exact 64-bit move.
    let move_from = |k: Pair, r: u8| {
        let &(q, ii) = defs.get(&k.0)?;
        if defs.get(&k.1) != Some(&(q, ii)) { return None; }
        let i = &p.blocks[q].insts[ii];
        let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. } = &i.fields else { return None; };
        let [Operand::Scalar { code: source, dwords: 2 }] = src.as_slice() else { return None; };
        if i.name() != "s_mov_b64" || *code != r || *source >= 127 || *source == NULL
            || writes(i, r) != Some(k) { return None; }
        Some(((q, ii), *source, pair(i, *source)?))
    };
    let (restore, saved_reg, saved) = move_from(e, EXEC)?;
    let (save, from, original) = move_from(saved, saved_reg)?;
    if save.0 != 0 || from != EXEC || original != entry { return None; }

    // A scalar comparison with numerical scalar operands. Existing numeric
    // lowering must still succeed; never turn SCC of a lane mask into a
    // scalar condition. The raw branch and structured exit must agree.
    let scalar_cmp = |v: Value| {
        let &(q, ii) = defs.get(&v)?;
        let i = &p.blocks[q].insts[ii];
        let Fields::Sop { src, .. } = &i.fields else { return None; };
        if !i.name().starts_with("s_cmp_") || !(i.name().ends_with("_i32") || i.name().ends_with("_u32"))
            || st.scc_some.contains_key(&v) || src.len() != 2
            || !src.iter().all(|s| match *s {
                Operand::Const(128..=208) | Operand::Literal(_) => true,
                Operand::Scalar { code: 0..=105, dwords: 1 } => {
                    let Operand::Scalar { code, .. } = *s else { unreachable!() };
                    i.read(Reg::S(code)).is_some_and(|x| !st.masks.contains_key(&x) && !st.highs.contains_key(&x))
                }
                _ => false,
            }) { return None; }
        Some(())
    };
    // All paths back to the unique entry-EXEC restore must be acyclic,
    // scalar-controlled, and free of intervening EXEC writes. The restore
    // may be in the middle of a block. No reliance on host wave membership.
    let mut region = HashSet::new();
    let mut todo = vec![b];
    while let Some(q) = todo.pop() {
        if !region.insert(q) { continue; }
        let bb = p.blocks.get(q)?;
        let start = if q == restore.0 { restore.1 + 1 } else { 0 };
        let end = if q == b { ai } else { bb.insts.len() };
        if start > end || bb.insts[start..end].iter().any(exec_write) { return None; }
        if q == restore.0 { continue; }
        if bb.preds.is_empty() || bb.phis.iter().any(|f| matches!(f.reg, Reg::S(EXEC) | Reg::S(127))) { return None; }
        for &pred in &bb.preds {
            let pb = p.blocks.get(pred)?;
            if pb.offset >= bb.offset || !pb.exit.successors().contains(&q)
                || st.wide.contains(&pred) || st.wave_scc.contains(&pred) || st.load_skips.contains(&pred)
            { return None; }
            match (pb.exit, st.exits.get(pred)?) {
                (Exit::Jump(_), LaneExit::Jump(_)) => {},
                (Exit::Branch { .. }, LaneExit::Branch { when, .. }) => {
                    let last = pb.insts.last()?;
                    if !matches!(last.name(), "s_cbranch_scc0" | "s_cbranch_scc1")
                        || !st.bools.support(*when).iter().all(|a| matches!(a, Atom::Uniform(_)))
                    { return None; }
                    scalar_cmp(last.read(Reg::Scc)?)?;
                }
                _ => return None,
            }
            todo.push(pred);
        }
    }
    if !region.contains(&restore.0) { return None; }

    // The exact VCC pair is a join (possibly nested) of whole-width scalar
    // constants or scalar cselects. No vector compare, individual half,
    // carry, opaque bit pattern, or loop may supply an incoming word.
    let mut checked = HashSet::new();
    let mut mask_phis = HashSet::new();
    let mut todo = vec![mask];
    while let Some(k) = todo.pop() {
        if !checked.insert(k) { continue; }
        if checked.len() > 64 { return None; }
        match (phis.get(&k.0), phis.get(&k.1)) {
            (Some(&(q, lo)), Some(&(h, hi))) if q == h && region.contains(&q) => {
                let bb = &p.blocks[q];
                let (l, h) = (&bb.phis[lo], &bb.phis[hi]);
                if l.reg != Reg::S(VCC) || h.reg != Reg::S(VCC + 1)
                    || l.args.len() != bb.preds.len() || h.args.len() != bb.preds.len()
                    || bb.preds.is_empty() || q == restore.0
                { return None; }
                mask_phis.insert(k.0);
                todo.extend(l.args.iter().copied().zip(h.args.iter().copied()));
            }
            (None, None) => {
                let &(q, ii) = defs.get(&k.0)?;
                if defs.get(&k.1) != Some(&(q, ii)) || !region.contains(&q)
                    || (q == restore.0 && ii <= restore.1) || (q == b && ii >= ai)
                { return None; }
                let i = &p.blocks[q].insts[ii];
                if writes(i, VCC) != Some(k) { return None; }
                let Fields::Sop { dst: Some(Operand::Scalar { code: VCC, dwords: 2 }), src, .. } = &i.fields else { return None; };
                match (i.name(), src.as_slice()) {
                    ("s_mov_b64", [Operand::Const(128 | 193)]) => {},
                    ("s_cselect_b64", [Operand::Const(128 | 193), Operand::Const(128 | 193)]) => {
                        scalar_cmp(i.read(Reg::Scc)?)?;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    // Only these certified phi atoms or actual scalar comparisons may occur
    // in the existing lowering's expression, including every incoming edge.
    let mut bools = vec![value];
    let mut checked_phis = HashSet::new();
    while let Some(m) = bools.pop() {
        for a in st.bools.support(m) {
            match a {
                Atom::Uniform(v) => { scalar_cmp(v)?; }
                Atom::Phi(v) if mask_phis.contains(&v) => {
                    if checked_phis.insert(v) { bools.extend(st.phi_masks.get(&v)?.iter().copied()); }
                }
                _ => return None,
            }
        }
    }
    Some(value)
}


/// Off by default until the actual rejected vertex programs translate and
/// pass the ordinary validation gates.
pub(super) fn uniform_cbv_scc_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_UNIFORM_CBV_SCC"))
}

/// On a direct nonempty-EXEC edge, a compare of a fixed draw constant
/// against zero followed by AND of the unchanged EXEC has SCC == the raw
/// scalar predicate. Neither host-wave votes nor per-lane approximations
/// are needed. Check raw SSA pairs; the low-word mask alone is insufficient.
pub(super) fn uniform_cbv_scc(
    p: &Program, native: &NativeProgram, st: &Structured, res: &Resources, b: usize,
) -> Option<(Value, bool)> {
    static REGION: crate::asked::Memo<bool> = crate::asked::Memo::new();
    let region = *REGION.get(|| crate::asked::is_one("VICTORY_UNIFORM_CBV_SCC_REGION"));
    uniform_cbv_scc_impl(p, native, st, res, b, region)
}

fn uniform_cbv_scc_impl(
    p: &Program, native: &NativeProgram, st: &Structured, res: &Resources, b: usize,
    allow_region: bool,
) -> Option<(Value, bool)> {
    if native.stage != HwStage::Vs || !p.wave64 || !native.wave64
        || !st.wave_scc.contains(&b)
    {
        return None;
    }
    let block = p.blocks.get(b)?;
    if block.insts.iter().any(|i| i.write(Reg::S(EXEC)).is_some()
        || i.write(Reg::S(EXEC + 1)).is_some())
    { return None; }
    let branch = block.insts.last()?;
    let on_true = match branch.name() {
        "s_cbranch_scc0" => false,
        "s_cbranch_scc1" => true,
        _ => return None,
    };
    let scc = branch.read(Reg::Scc)?;
    let and_index = block.insts.iter().position(|i| i.write(Reg::Scc) == Some(scc))?;
    let and = &block.insts[and_index];
    if and.name() != "s_and_b64" { return None; }
    let e = (and.read(Reg::S(EXEC))?, and.read(Reg::S(EXEC + 1))?);
    let Fields::Sop { src, .. } = &and.fields else { return None };
    let code = match src.as_slice() {
        [Operand::Scalar { code: EXEC, dwords: 2 }, Operand::Scalar { code, dwords: 2 }]
        | [Operand::Scalar { code, dwords: 2 }, Operand::Scalar { code: EXEC, dwords: 2 }] => *code,
        _ => return None,
    };
    if code >= 105 { return None; }
    let lo = and.read(Reg::S(code))?;
    let hi = and.read(Reg::S(code + 1))?;
    let ci = block.insts[..and_index].iter().position(|i| {
        i.write(Reg::S(code)) == Some(lo) && i.write(Reg::S(code + 1)) == Some(hi)
    })?;
    let cmp = &block.insts[ci];
    let local = allow_region && cmp.name() == "v_cmp_neq_f32";
    if !(cmp.name() == "v_cmp_lt_f32" || local)
        || cmp.read(Reg::S(EXEC)) != Some(e.0)
        || cmp.read(Reg::S(EXEC + 1)) != Some(e.1)
        || res.waterfall.compares.contains(&(b, ci))
        || res.restored_lanes.contains_key(&(b, ci))
    {
        return None;
    }
    let Fields::Valu(v) = &cmp.fields else { return None };
    if v.dst != Some(Operand::Scalar { code, dwords: 2 }) || v.carry.is_some()
        || v.dpp.is_some() || v.sdwa.is_some() || v.neg != 0 || v.abs != 0
        || v.neg_hi != 0 || v.opsel != 0 || v.opsel_hi != 0 || v.clamp || v.omod != 0
    {
        return None;
    }
    let source = match (local, v.src.as_slice()) {
        (false, [Operand::Const(128), Operand::Scalar { code, dwords: 1 }]) => *code,
        (true, [Operand::Scalar { code, dwords: 1 }, Operand::Const(128)]) => *code,
        _ => return None,
    };
    if source >= 106 { return None; }
    let value = cmp.read(Reg::S(source))?;
    if local {
        // The compare consumes an immediately reaching scalar CBV load in
        // this block, whose descriptor is unchanged from the entry. A
        // guard may dominate through a diamond, provided EXEC never changes.
        let li = block.insts[..ci].iter().position(|i| i.write(Reg::S(source)) == Some(value))?;
        if native.used.iter().any(|u| u.kind == crate::native::ResourceType::Uav)
            || p.blocks.iter().flat_map(|block| &block.insts).any(is_side_effect_or_synthetic)
            || !crate::resource::static_cbv_load_local(p, native, res, (b, li))
            || !nonempty_exec_region(p, st, b, e)
        { return None; }
    } else {
        // Preserve the original entry-load/direct-edge certificate.
        let [pred] = block.preds.as_slice() else { return None };
        if !nonempty_exec_edge(p, st, *pred, b, e) { return None; }
        let li = p.blocks[0].insts.iter().position(|i| i.write(Reg::S(source)) == Some(value))?;
        if !crate::resource::static_cbv_load_entry(p, native, res, (0, li)) { return None; }
    }
    Some((lo, on_true))
}

fn nonempty_exec_edge(p: &Program, st: &Structured, q: usize, b: usize, e: (Value, Value)) -> bool {
    if q >= b || st.wide.contains(&q) || st.wave_scc.contains(&q) || st.load_skips.contains(&q) {
        return false;
    }
    let Some(from) = p.blocks.get(q) else { return false };
    let Some(guard) = from.insts.last() else { return false };
    let Some(live) = st.mask_bits(e.0, Some(e.1)) else { return false };
    guard.name() == "s_cbranch_execz"
        && matches!(from.exit, Exit::Branch { taken, not_taken } if taken != b && not_taken == b)
        && guard.read(Reg::S(EXEC)) == Some(e.0) && guard.read(Reg::S(EXEC + 1)) == Some(e.1)
        && matches!(st.exits[q], LaneExit::Branch { when, not_taken, .. }
            if not_taken == b && st.edge_implies(q, when, false, live))
}

/// VICTORY_LOCAL_MASK_SELECT_SCC=1: materialize a proven scalar SCC
/// before lane-mask-only selects, whose normal SOP lowering skips them.
pub(super) fn local_mask_select_scc_on() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_LOCAL_MASK_SELECT_SCC"))
}

pub(super) fn local_mask_select_scc(
    p: &Program, native: &NativeProgram, st: &Structured, res: &Resources,
    b: usize, ai: usize, scc: Value,
) -> Option<Value> {
    if native.stage != HwStage::Ps || !native.wave64 || !p.wave64 || !p.graphics
        || !st.scc_uniform.contains_key(&scc)
        || native.used.iter().any(|u| u.kind == ResourceType::Uav)
    { return None; }
    let block = p.blocks.get(b)?;
    let and = block.insts.get(ai)?;
    let pair = |i: &Inst, r: u8| Some((i.read(Reg::S(r))?, i.read(Reg::S(r + 1))?));
    let exec_write = |i: &Inst| i.write(Reg::S(EXEC)).is_some() || i.write(Reg::S(EXEC + 1)).is_some();
    const VCC: u8 = crate::ir::VCC;
    let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. } = &and.fields else { return None; };
    if and.name() != "s_and_b64" || *code >= 105 || and.write(Reg::Scc) != Some(scc)
        || !matches!(src.as_slice(),
            [Operand::Scalar { code: VCC, dwords: 2 }, Operand::Scalar { code: EXEC, dwords: 2 }]
            | [Operand::Scalar { code: EXEC, dwords: 2 }, Operand::Scalar { code: VCC, dwords: 2 }])
        || block.insts[..ai].iter().any(exec_write)
    { return None; }
    let e = pair(and, EXEC)?;
    let [pred] = block.preds.as_slice() else { return None; };
    if !nonempty_exec_edge(p, st, *pred, b, e) { return None; }
    let (lo, hi) = pair(and, VCC)?;
    let use_def = UseDefIndex::build(p);
    if use_def.has_side_effect_or_synthetic { return None; }
    let &(cb, ci) = use_def.defs.get(&lo)?;
    if use_def.defs.get(&hi) != Some(&(cb, ci)) { return None; }
    let cmp = &p.blocks[cb].insts[ci];
    if cmp.write(Reg::S(VCC)) != Some(lo) || cmp.write(Reg::S(VCC + 1)) != Some(hi) {
        return None;
    }
    let Fields::Valu(v) = &cmp.fields else { return None; };
    if cmp.name() != "v_cmp_lt_f32"
        || v.dst != Some(Operand::Scalar { code: VCC, dwords: 2 })
        || v.carry.is_some() || v.dpp.is_some() || v.sdwa.is_some()
        || v.neg != 0 || v.abs != 0 || v.neg_hi != 0 || v.opsel != 0
        || v.opsel_hi != 0 || v.clamp || v.omod != 0
        || st.guards[cb][ci].is_some()
        || res.waterfall.compares.contains(&(cb, ci))
        || res.restored_lanes.contains_key(&(cb, ci))
    { return None; }
    let [Operand::Const(128), Operand::Scalar { code: scalar, dwords: 1 }] = v.src.as_slice() else { return None; };
    if *scalar >= 106 { return None; }
    let source = cmp.read(Reg::S(*scalar))?;
    let li = p.blocks[0].insts.iter().position(|i| i.write(Reg::S(*scalar)) == Some(source))?;
    if !crate::resource::static_cbv_load_entry(p, native, res, (0, li)) { return None; }
    let ce = pair(cmp, EXEC)?;
    let live = st.mask_bits(e.0, Some(e.1))?;
    let compared = st.mask_bits(ce.0, Some(ce.1))?;
    // The scalar comparison was valid for every current active lane.
    // The exact pair and CFG edge forbid a ballot approximation.
    let mut bools = st.bools.clone();
    if !bools.implies(live, compared) { return None; }
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; p.blocks.len()];
    for (n, &q) in order.iter().enumerate() { index[q] = n; }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let mut d = b;
    while d != cb {
        let next = *idom.get(d)?;
        if next == d || next == usize::MAX { return None; }
        d = next;
    }
    if cb == b && ci >= ai { return None; }
    if use_def.has_phi_use(scc) { return None; }
    let mut selected = Vec::new();
    for &(q, i) in use_def.inst_uses(scc) {
        let inst = &p.blocks[q].insts[i];
        if inst.read(Reg::Scc) != Some(scc) { continue; }
        if q != b || i <= ai || inst.name() != "s_cselect_b64"
            || block.insts[ai + 1..i].iter().any(exec_write)
        { return None; }
        let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. } = &inst.fields else { return None; };
        if *code >= 105 || !matches!(src.as_slice(),
            [Operand::Scalar { dwords: 2, .. }, Operand::Scalar { dwords: 2, .. }])
        { return None; }
        let a = inst.write(Reg::S(*code))?;
        let c = inst.write(Reg::S(*code + 1))?;
        st.mask_bits(a, Some(c))?;
        selected.push((a, c));
    }
    if selected.is_empty() { return None; }
    for &(a, c) in &selected {
        if use_def.has_phi_use(a) || use_def.has_phi_use(c) { return None; }
        for v in [a, c] {
            for &(q, ii) in use_def.inst_uses(v) {
                let inst = &p.blocks[q].insts[ii];
                // Check operand roles as well as names: a cndmask can
                // consume scalar numeric data in its first two operands.
                if q != b { return None; }
                let code = match (&inst.fields, inst.name()) {
                    (Fields::Sop { src, .. }, "s_and_saveexec_b64") => {
                        let [Operand::Scalar { code, dwords: 2 }] = src.as_slice() else { return None; };
                        *code
                    }
                    (Fields::Valu(v), "v_cndmask_b32") => {
                        let [x, y, Operand::Scalar { code, dwords: 2 }] = v.src.as_slice() else { return None; };
                        if [x, y].iter().any(|op| {
                            if let Operand::Scalar { code, dwords } = **op {
                                (0..dwords).any(|k| inst.read(Reg::S(code + k))
                                    .is_some_and(|val| val == a || val == c))
                            } else { false }
                        }) { return None; }
                        *code
                    }
                    _ => return None,
                };
                if code >= 127 || pair(inst, code) != Some((a, c)) { return None; }
            }
        }
    }
    Some(lo)
}

/// Every raw predecessor path reaches a certified nonempty edge of the
/// very same EXEC pair. Refuse loops, alternate entries and EXEC phis or
/// writes, even if a symbolic lane bit happens to look identical.
fn nonempty_exec_region(p: &Program, st: &Structured, b: usize, e: (Value, Value)) -> bool {
    let mut work = vec![b];
    let mut seen = HashSet::new();
    while let Some(x) = work.pop() {
        if !seen.insert(x) { continue; }
        if seen.len() > 64 { return false; }
        let Some(block) = p.blocks.get(x) else { return false };
        if block.preds.is_empty()
            || block.phis.iter().any(|phi| matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1))
            || block.insts.iter().any(|i| i.write(Reg::S(EXEC)).is_some() || i.write(Reg::S(EXEC + 1)).is_some())
        { return false; }
        for &q in &block.preds {
            if q >= x || !p.blocks[q].exit.successors().contains(&x) { return false; }
            if !nonempty_exec_edge(p, st, q, x, e) { work.push(q); }
        }
    }
    true
}

/// Instructions that read a lane mask (not EXEC implicitly, not a lane's
/// bit) as a number.
/// Per IR block: every execution includes all lanes of the wave that started the program.
/// A lane branch's region includes its loop latch when reachable by a backedge: lanes may
/// leave after different iterations. None with an indirect exit (not followed).
pub(super) fn all_lane_blocks(st: &Structured) -> Option<Vec<bool>> {
    all_lane_blocks_of(st, false)
}

/// [`all_lane_blocks`]; with `group`, of every console wave of the thread group: the branches
/// a console wave takes together ([`Structured::wide`]) count as per-lane branches too, as
/// two console waves of one group may take them different ways.
pub(super) fn all_lane_blocks_of(st: &Structured, group: bool) -> Option<Vec<bool>> {
    let n = st.exits.len();
    let mut all = vec![true; n];
    for (_, region) in lane_regions_of(st, group)? {
        for b in (0..n).filter(|&b| region[b]) {
            all[b] = false;
        }
    }
    Some(all)
}

/// Whether each host half of a console wave may take the branch closing block `b` by its
/// own lanes, in a program whose walks are host queries: nothing under it is seen by the
/// other half. Under it (the blocks some lanes of the wave run and others do not) nothing
/// reads another lane or shares group memory with one, no other wave branch stands, and no
/// scalar register or SCC written there is read outside. What a half that has left does not
/// run again could then only have changed the state of lanes it has none left of.
pub(super) fn halves_alone(p: &Program, st: &Structured, b: usize) -> bool {
    let insts = || p.blocks.iter().flat_map(|block| &block.insts);
    if !insts().any(|i| crate::emit::sites::Synthetic::of(&i.machine).is_some()) {
        return false;
    }
    let Some((_, mut region)) = lane_regions_of(st, true).and_then(|all| all.into_iter().find(|r| r.0 == b)) else {
        return false;
    };
    region[b] = true;
    let mut scalars = HashSet::new();
    for (k, block) in p.blocks.iter().enumerate().filter(|(k, _)| region[*k]) {
        if k != b && (st.wide.contains(&k) || st.wave_scc.contains(&k)) {
            return false;
        }
        let phis = block.phis.iter().map(|f| (f.reg, f.value));
        for (reg, v) in phis.chain(block.insts.iter().flat_map(|i| i.writes.iter().copied())) {
            if !matches!(reg, Reg::V(_)) {
                scalars.insert(v);
            }
        }
        let meets = |name: &str| {
            ["ds_", "s_barrier", "s_wqm", "s_bcnt", "s_ff", "s_flbit", "v_readlane", "v_readfirstlane", "v_writelane", "v_mbcnt", "v_permlane"]
                .iter()
                .any(|op| name.starts_with(op))
                || name.contains("atomic")
        };
        // (a mask or its SCC read as a number asks the whole wave where it stands; the
        // branch in question is what is being decided)
        let decided = block.insts.len() - usize::from(k == b);
        if block.insts.iter().any(|i| meets(i.name()))
            || block.insts[..decided]
                .iter()
                .any(|i| reads_mask_as_data(st, i) || i.reads.iter().any(|r| st.scc_some.contains_key(&r.1)))
        {
            return false;
        }
    }
    // what an instruction outside reads, through the joins on the way
    let joins: HashMap<Value, &[Value]> =
        p.blocks.iter().flat_map(|block| &block.phis).map(|f| (f.value, f.args.as_slice())).collect();
    let mut work: Vec<Value> = p
        .blocks
        .iter()
        .enumerate()
        .filter(|(k, _)| !region[*k])
        .flat_map(|(_, block)| block.insts.iter().flat_map(|i| i.reads.iter().map(|r| r.1)))
        .collect();
    let mut seen = HashSet::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if scalars.contains(&v) {
            return false;
        }
        work.extend(joins.get(&v).copied().into_iter().flatten().copied());
    }
    true
}

/// Every per-lane branch (by its block) with its region: the blocks reachable from it that do
/// not post-dominate it, which only some lanes run. Not the branches the wave takes together
/// ([`Structured::wide`]), nor those on scalar conditions. None with an indirect exit.
fn lane_regions(st: &Structured) -> Option<Vec<(usize, Vec<bool>)>> {
    lane_regions_of(st, false)
}

/// [`lane_regions`]; with `group`, the wave-wide branches too ([`all_lane_blocks_of`]).
/// A branch that closes a loop is in its own region: a lane that left the loop does not run
/// it again. This applies to every lowering that places meetings or exchanges in the region.
fn lane_regions_of(st: &Structured, group: bool) -> Option<Vec<(usize, Vec<bool>)>> {
    let n = st.exits.len();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (b, e) in st.exits.iter().enumerate() {
        match *e {
            LaneExit::Jump(t) => succ[b].push(t),
            LaneExit::Branch { taken, not_taken, .. } => {
                succ[b].push(taken);
                succ[b].push(not_taken);
            }
            LaneExit::End => {}
            LaneExit::Indirect => return None,
        }
    }
    // post-dominators (bitsets; a virtual exit after every End)
    let words = n.div_ceil(64);
    let full = vec![u64::MAX; words];
    let mut pdom: Vec<Vec<u64>> = (0..n).map(|b| if succ[b].is_empty() { let mut v = vec![0; words]; v[b / 64] |= 1 << (b % 64); v } else { full.clone() }).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..n).rev() {
            if succ[b].is_empty() {
                continue;
            }
            let mut v = full.clone();
            for &t in &succ[b] {
                for w in 0..words {
                    v[w] &= pdom[t][w];
                }
            }
            v[b / 64] |= 1 << (b % 64);
            if v != pdom[b] {
                pdom[b] = v;
                changed = true;
            }
        }
    }
    let mut regions = Vec::new();
    for (d, e) in st.exits.iter().enumerate() {
        let LaneExit::Branch { when, .. } = *e else { continue };
        if st.wide.contains(&d) && !group || st.bools.support(when).iter().all(|a| matches!(a, Atom::Uniform(_))) {
            continue; // a wave-wide or uniform branch: all lanes go the same way
        }
        // blocks reachable from the lane branch that do not post-dominate it
        let mut seen = vec![false; n];
        let mut stack: Vec<usize> = succ[d].clone();
        while let Some(b) = stack.pop() {
            if seen[b] || pdom[d][b / 64] >> (b % 64) & 1 == 1 && b != d {
                continue;
            }
            seen[b] = true;
            stack.extend(succ[b].iter().copied());
        }
        regions.push((d, seen));
    }
    Some(regions)
}

#[cfg(test)]
std::thread_local! {
    pub(in crate::emit) static TEST_GUARDED_SKIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// VICTORY_COMPLEMENT_PS_SCC=1: a particular seven-block pixel program
/// partitions entry EXEC into two disjoint sets before a final export.
/// Its sole mask-SCC branch can be split exactly: the skipped lane never
/// executes a vector instruction in the complementary arm, and the arm's
/// scalar state is dead at the final restore. No wave operation is added.
pub(in crate::emit) fn complement_ps_scc(
    p: &Program, native: &NativeProgram, st: &Structured, res: &Resources,
) -> Option<()> {
    if native.stage != HwStage::Ps || !native.wave64 || !p.wave64 || !p.graphics
        || p.blocks.len() != 7 || st.wave_scc.len() != 1 || !st.wide.is_empty()
        || !st.load_skips.is_empty()
        || native.used.iter().any(|u| !matches!(u.kind, ResourceType::Srv | ResourceType::Cbv | ResourceType::Sampler))
        || !res.waterfall.compares.is_empty() || !res.waterfall.loads.is_empty()
        || !res.waterfall.reads.is_empty() || !res.restored_lanes.is_empty()
        || !res.lane_copied.is_empty() || !res.proven.is_empty()
    { return None; }
    // Exact raw CFG, with no loops, side entrance or other live SCC vote.
    let [entry, arm, inner, clip, restore, body, final_block] = p.blocks.as_slice() else { return None; };
    if entry.exit != (Exit::Branch { taken: 5, not_taken: 1 })
        || arm.exit != (Exit::Branch { taken: 3, not_taken: 2 })
        || inner.exit != Exit::Jump(3)
        || clip.exit != (Exit::Branch { taken: 6, not_taken: 4 })
        || restore.exit != Exit::Jump(5) || body.exit != Exit::Jump(6)
        || final_block.exit != Exit::End || !st.wave_scc.contains(&3)
        || !entry.preds.is_empty() || arm.preds.as_slice() != [0]
        || inner.preds.as_slice() != [1] || clip.preds.len() != 2
        || !clip.preds.contains(&1) || !clip.preds.contains(&2)
        || restore.preds.as_slice() != [3] || body.preds.len() != 2
        || !body.preds.contains(&0) || !body.preds.contains(&4)
        || final_block.preds.len() != 2 || !final_block.preds.contains(&3)
        || !final_block.preds.contains(&5)
    { return None; }
    let input = |r| p.inputs.iter().find(|&&(reg, _)| reg == Reg::S(r)).map(|&(_, v)| v);
    let initial = (input(EXEC)?, input(EXEC + 1)?);
    let read = |i: &Inst, r: u8| Some((i.read(Reg::S(r))?, i.read(Reg::S(r + 1))?));
    let write = |i: &Inst, r: u8| Some((i.write(Reg::S(r))?, i.write(Reg::S(r + 1))?));
    let exec_write = |i: &Inst| i.write(Reg::S(EXEC)).is_some() || i.write(Reg::S(EXEC + 1)).is_some();
    let mov = |i: &Inst, dst: u8| -> Option<u8> {
        if i.name() != "s_mov_b64" { return None; }
        let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. } = &i.fields else { return None; };
        if *code != dst { return None; }
        let [Operand::Scalar { code, dwords: 2 }] = src.as_slice() else { return None; };
        (*code < 127).then_some(*code)
    };
    // The first branch is a fixed draw CBV test, not another lane vote.
    let branch0 = entry.insts.last()?;
    if branch0.name() != "s_cbranch_scc0" { return None; }
    let scc0 = branch0.read(Reg::Scc)?;
    if st.scc_some.contains_key(&scc0) || entry.insts.iter().any(exec_write) { return None; }
    let ci = entry.insts.iter().position(|i| i.write(Reg::Scc) == Some(scc0))?;
    let cmp = &entry.insts[ci];
    let Fields::Sop { src, .. } = &cmp.fields else { return None; };
    let [Operand::Scalar { code, dwords: 1 }, Operand::Const(128)] = src.as_slice() else { return None; };
    if cmp.name() != "s_cmp_eq_i32" || *code >= 106 { return None; }
    let v = cmp.read(Reg::S(*code))?;
    let li = entry.insts[..ci].iter().position(|i| i.write(Reg::S(*code)) == Some(v))?;
    if !crate::resource::static_cbv_load_entry(p, native, res, (0, li)) { return None; }
    let finish = final_block.insts.first()?;
    let saved_entry_reg = mov(finish, EXEC)?;
    if saved_entry_reg >= 105 { return None; }
    let saved_entry = read(finish, saved_entry_reg)?;
    if !entry.insts.iter().any(|i| mov(i, saved_entry_reg) == Some(EXEC)
        && read(i, EXEC) == Some(initial) && write(i, saved_entry_reg) == Some(saved_entry))
    { return None; }
    // Clip block: restore S, intersect a tracked mask into EXEC, and write
    // zeros only to those lanes. SCC tests R = S & ~E, not the current E.
    let branch = clip.insts.last()?;
    let complement = clip.insts.get(clip.insts.len().checked_sub(2)?)?;
    let scc = branch.read(Reg::Scc)?;
    let Fields::Sop { dst: Some(Operand::Scalar { code: r, dwords: 2 }), src, .. } = &complement.fields else { return None; };
    if *r >= 105 || *r == saved_entry_reg || *r + 1 == saved_entry_reg || *r == saved_entry_reg + 1
        || complement.name() != "s_andn2_b64"
        || !matches!(src.as_slice(), [Operand::Scalar { code, dwords: 2 }, Operand::Scalar { code: EXEC, dwords: 2 }] if code == r)
        || branch.name() != "s_cbranch_scc0" || complement.write(Reg::Scc) != Some(scc)
    { return None; }
    let saved = read(complement, *r)?;
    let remaining = write(complement, *r)?;
    let masked = read(complement, EXEC)?;
    let saved_i = arm.insts.iter().position(|i| mov(i, *r) == Some(EXEC)
        && read(i, EXEC) == Some(initial) && write(i, *r) == Some(saved))?;
    if arm.insts[..saved_i].iter().any(exec_write)
        || arm.insts.last()?.name() != "s_cbranch_execz"
        || inner.insts.iter().any(exec_write)
    { return None; }
    let mut writes_exec = clip.insts.iter().enumerate().filter(|(_, i)| exec_write(i));
    let (restore_i, restore_s) = writes_exec.next()?;
    let (mask_i, mask_i_inst) = writes_exec.next()?;
    if writes_exec.next().is_some() || mask_i != restore_i + 1
        || mov(restore_s, EXEC) != Some(*r) || read(restore_s, *r) != Some(saved)
        || mask_i_inst.name() != "s_and_b64" || read(mask_i_inst, EXEC) != write(restore_s, EXEC)
        || write(mask_i_inst, EXEC) != Some(masked)
    { return None; }
    let Fields::Sop { dst: Some(Operand::Scalar { code: EXEC, dwords: 2 }), src, .. } = &mask_i_inst.fields else { return None; };
    let mreg = match src.as_slice() {
        [Operand::Scalar { code: EXEC, dwords: 2 }, Operand::Scalar { code, dwords: 2 }]
        | [Operand::Scalar { code, dwords: 2 }, Operand::Scalar { code: EXEC, dwords: 2 }]
            if *code < 105 || *code == crate::ir::VCC => *code,
        _ => return None,
    };
    let mask = read(mask_i_inst, mreg)?;
    st.mask_bits(mask.0, Some(mask.1))?;
    let sm = st.mask_bits(saved.0, Some(saved.1))?;
    let em = st.mask_bits(masked.0, Some(masked.1))?;
    let rm = st.mask_bits(remaining.0, Some(remaining.1))?;
    if st.scc_some.get(&scc) != Some(&rm) { return None; }
    let mut proof = st.bools.clone();
    let not_e = proof.not(em);
    let complement_bits = proof.and(sm, not_e);
    if !proof.implies(em, sm) || !proof.implies(rm, complement_bits)
        || !proof.implies(complement_bits, rm) || proof.overflowed()
    { return None; }
    let zeroes = &clip.insts[mask_i + 1..clip.insts.len()-2];
    if zeroes.is_empty() || zeroes.iter().any(|i| {
        !matches!(i.name(), "v_lshrrev_b64" | "v_mov_b32")
            || !matches!(&i.fields, Fields::Valu(v) if v.src.iter().all(|o| *o == Operand::Const(128))
                && v.dpp.is_none() && v.sdwa.is_none() && v.neg == 0 && v.abs == 0
                && v.opsel == 0 && v.opsel_hi == 0 && v.neg_hi == 0
                && !v.clamp && v.omod == 0)
            || read(i, EXEC) != Some(masked) || i.writes.is_empty()
            || i.writes.iter().any(|&(r, _)| !matches!(r, Reg::V(_)))
    }) { return None; }
    let [restore_r] = restore.insts.as_slice() else { return None; };
    if mov(restore_r, EXEC) != Some(*r) || read(restore_r, *r) != Some(remaining) { return None; }
    // No SCC vote besides this one is reclassified by with_per_lane.
    // No other instruction may observe the numeric SCC or remainder.
    for (b, bb) in p.blocks.iter().enumerate() {
        for i in &bb.insts {
            if crate::emit::sites::Synthetic::of(&i.machine).is_some() { return None; }
            if matches!(i.fields, Fields::Sopp { .. }) && i.read(Reg::Scc).is_some_and(|v| st.scc_some.contains_key(&v))
                && !(b == 3 && std::ptr::eq(i, branch)) { return None; }
            if i.reads.iter().any(|&(_, v)| v == scc) && !(b == 3 && std::ptr::eq(i, branch)) { return None; }
        }
        if bb.phis.iter().any(|phi| phi.args.contains(&scc)) { return None; }
    }
    // Fixed table resources only, with the exact declared descriptor start.
    let fixed_table = |site: Site| -> Option<(&crate::native::RootParam, u32)> {
        let a = res.scalar.iter().find(|(s, _)| *s == site)?.1;
        let root = native.layout.get(a.param)?;
        (root.root == RootType::Table && a.dynamic.is_none() && a.second.is_none()
            && a.offset % 4 == 0).then_some((root, a.offset / 4))
    };
    let fixed_resource = |site: Site, image: bool| -> Option<()> {
        let d = res.descriptors.iter().find(|d| d.site == site && d.role == Role::Resource)?;
        let Source::Loaded { load, first } = d.source else { return None; };
        let (root, start) = fixed_table(load)?;
        let at = start.checked_add(u32::from(first))?;
        let mut used = native.used.iter().filter(|u| u.root == RootType::Table
            && u.user_data == root.user_data && u.table_offset_dwords == at);
        let u = used.next()?;
        if used.next().is_some() || (if image { u.kind != ResourceType::Srv || u.dwords != 8 }
            else { !matches!(u.kind, ResourceType::Srv | ResourceType::Cbv) || u.dwords != 4 })
        { return None; }
        if image {
            let d = res.descriptors.iter().find(|d| d.site == site && d.role == Role::Sampler)?;
            if !matches!(&d.source, Source::Constant(words) if words.len() == 4)
                || native.used.iter().filter(|u| u.kind == ResourceType::Sampler
                    && u.root == RootType::ImmediateSampler && u.dwords == 4).count() != 1
            { return None; }
        }
        Some(())
    };
    // Common arm: no wave effects, derivatives, memory writes or EXEC
    // changes. Both scalar-path and complement-path callers see the same
    // normal descriptor provenance; the retry verifies it again.
    for (i, inst) in body.insts.iter().enumerate() {
        if exec_write(inst) || reads_mask_as_data(st, inst) { return None; }
        let name = inst.name();
        match (&inst.fields, name) {
            (Fields::Smem { soffset: Operand::Scalar { code: NULL, .. }, .. },
                "s_load_dwordx4" | "s_load_dwordx8") => { fixed_table((5, i))?; }
            (Fields::Smem { soffset: Operand::Scalar { code: NULL, .. }, .. },
                "s_buffer_load_dword") => { fixed_resource((5, i), false)?; }
            (Fields::Image { tfe: false, lwe: false, .. }, "image_sample_lz") => {
                fixed_resource((5, i), true)?;
            }
            (Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 1 }), src, .. }, "s_mov_b32")
                if *code < 106 && src.as_slice() == [Operand::Const(128)] => {}
            (Fields::Sop { dst: Some(Operand::Scalar { code: crate::ir::M0, dwords: 1 }), src, .. }, "s_mov_b32")
                if matches!(src.as_slice(), [Operand::Scalar { code, dwords: 1 }] if *code < 106) => {}
            (Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. }, "s_mov_b64" | "s_bfm_b64")
                if *code < 105 && src.iter().all(|o| matches!(o, Operand::Const(_) | Operand::Literal(_))) => {}
            (Fields::Vintrp { .. }, "v_interp_p1_f32" | "v_interp_p2_f32" | "v_interp_mov_f32") => {}
            (Fields::Valu(v), "v_mov_b32" | "v_cvt_f32_ubyte0" | "v_cvt_f32_ubyte1"
                | "v_cvt_f32_ubyte2" | "v_mul_f32" | "v_fmamk_f32"
                | "v_log_f32" | "v_exp_f32")
                if v.dpp.is_none() && v.sdwa.is_none()
                    && inst.writes.iter().all(|&(r, _)| matches!(r, Reg::V(_))) => {}
            _ => return None,
        }
    }
    // After the final restore no scalar written on either arm survives:
    // only entry EXEC and the lane's own VGPR outputs are observed.
    let final_exec = write(finish, EXEC)?;
    let mut exports = 0;
    for inst in &final_block.insts[1..] {
        if exec_write(inst) || inst.reads.iter().any(|&(r, v)| match r {
            Reg::V(_) => false,
            Reg::S(EXEC) => v != final_exec.0,
            Reg::S(r) if r == EXEC + 1 => v != final_exec.1,
            _ => true,
        }) { return None; }
        match (&inst.fields, inst.name()) {
            (Fields::Valu(v), "v_cvt_pkrtz_f16_f32")
                if v.dpp.is_none() && v.sdwa.is_none() => {}
            (Fields::Exp { done: true, .. }, "exp") => exports += 1,
            (Fields::Sopp { .. }, "s_endpgm") => {}
            _ => return None,
        }
    }
    (exports == 1).then_some(())
}

/// Experimental graphics recovery. The real rejected-pieces corpus showed
/// no admission, so keep it off until a real benefit is established.
pub(super) fn guarded_skip_on() -> bool {
    #[cfg(test)]
    if TEST_GUARDED_SKIP.get() { return true; }
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_GRAPHICS_GUARDED_SKIP"))
}

/// A guest-wide branch that only skips a lane-local, guarded VALU block
/// can always execute that block. When no guest lane votes to enter it,
/// every guarded write preserves its old value. The other case already
/// executes the block on the guest. No host/guest wave correspondence is
/// required, and the structured guards and join facts remain unchanged.
pub(super) fn guarded_wave_skip(p: &Program, st: &Structured, b: usize, when: Bool, any: bool) -> bool {
    let LaneExit::Branch { taken, not_taken, .. } = st.exits[b] else {
        return false;
    };
    // The body must be the edge taken if SOME lane wants it.
    let (body, join) = if any { (taken, not_taken) } else { (not_taken, taken) };
    if !(p.blocks[b].offset < p.blocks[body].offset && p.blocks[body].offset < p.blocks[join].offset)
        || p.blocks[body].preds.as_slice() != [b]
        || st.exits[body] != LaneExit::Jump(join)
        || st.reach[b] != st.reach[body]
    {
        return false;
    }
    let mut proof = st.bools.clone();
    let enters = if any { when } else { proof.not(when) };
    let mut writes = false;
    for (i, inst) in p.blocks[body].insts.iter().enumerate() {
        if i + 1 == p.blocks[body].insts.len() && inst.name() == "s_branch" {
            continue;
        }
        // Only pure lane-local full-dword results. No descriptors, memory,
        // derivatives, exports, special synthetic operations, scalar state,
        // or cross-lane participation may be changed by executing the body.
        if !matches!(inst.name(), "v_mov_b32" | "v_add_f32" | "v_sub_f32"
            | "v_mul_f32" | "v_fma_f32" | "v_add_nc_u32" | "v_sub_nc_u32"
            | "v_and_b32" | "v_or_b32" | "v_xor_b32")
            || !matches!(&inst.fields, Fields::Valu(v) if v.dpp.is_none() && v.sdwa.is_none())
            || crate::emit::sites::Synthetic::of(&inst.machine).is_some()
            || inst.writes.is_empty()
            || inst.writes.iter().any(|(r, _)| !matches!(r, Reg::V(_)) || inst.read(*r).is_none())
        {
            return false;
        }
        let Some(guard) = st.guards[body][i] else { return false };
        if !proof.implies(guard, enters) || proof.overflowed() {
            return false;
        }
        writes = true;
    }
    writes
}


/// The per-lane branches (by block) whose regions hold a block of `needs` (blocks where two
/// host waves must meet, [`take_needs`]): the ones to take wave-wide
/// ([`crate::structure::structure_wide`]) so that every lane runs those blocks. None if one
/// of them is a branch whose wave-wide meaning is not known ([`Structured::wave_any`]).
pub(in crate::emit) fn branches_around(st: &Structured, needs: &[usize]) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for (d, region) in lane_regions(st)? {
        if needs.iter().any(|&b| region.get(b).copied().unwrap_or(false)) {
            st.wave_any.get(d).copied().flatten()?;
            out.push(d);
        }
    }
    Some(out)
}

/// As [`branches_around`], without giving up when a branch around a block cannot be the wave's:
/// the branches that can be.
pub(in crate::emit) fn branches_around_each(st: &Structured, needs: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    for (d, region) in lane_regions(st).unwrap_or_default() {
        if needs.iter().any(|&b| region.get(b).copied().unwrap_or(false))
            && st.wave_any.get(d).copied().flatten().is_some()
        {
            out.push(d);
        }
    }
    out
}

/// Masks held as numbers or constant lane sets in guards or lane branches: the lane tests its
/// own bit by its console lane.
pub(super) fn lane_constant_masks(st: &Structured) -> bool {
    let whens = st.exits.iter().filter_map(|e| match *e {
        LaneExit::Branch { when, .. } => Some(when),
        _ => None,
    });
    let mut work: Vec<Bool> = st.guards.iter().flatten().flatten().copied().chain(whens).collect();
    // Through lane-mask joins too: an edge that brings a number or a constant lane set needs
    // the lane's own bit of it.
    // shortcut: masks only selects read (`v_cndmask_b32`, carries in) are not followed; such
    // a program still stops with "a constant lane mask" or "an opaque lane mask".
    let (mut seen, mut joins) = (HashSet::new(), HashSet::new());
    while let Some(g) = work.pop() {
        if !seen.insert(g) {
            continue;
        }
        for a in st.bools.support(g) {
            match a {
                Atom::Opaque(_) | Atom::Constant(_) => return true,
                Atom::Phi(id) if joins.insert(id) => {
                    if let Some(edges) = st.phi_masks.get(&id) {
                        work.extend(edges.iter().copied());
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Whether `native` was made from loose pieces ([`Lower::made_from_pieces`]),
/// asked before a [`Lower`] exists.
pub(super) fn from_pieces(native: &NativeProgram) -> bool {
    let range = crate::native::VERTEX_BUFFERS >> 8;
    native
        .layout
        .iter()
        .any(|p| matches!(p.root, RootType::Other(code) if code >> 8 == range))
}

/// A `v_cndmask_b32` whose mask is no lane mask the structuring tracks: a
/// number the code holds (`s_cselect` of all lanes or none, a bit pattern).
/// The select takes this lane's own bit of it ([`Lower::valu_op`]), which
/// needs the console's lane numbers. [`reads_mask_as_data`] leaves selects
/// out on purpose (their masks are mostly tracked ones), so a program whose
/// only such use is this one would be lowered with host lanes.
pub(super) fn selects_by_number(st: &Structured, i: &Inst) -> bool {
    let Fields::Valu(v) = &i.fields else {
        return false;
    };
    i.name() == "v_cndmask_b32"
        && matches!(v.src.get(2), Some(&Operand::Scalar { code, .. })
            if i.read(Reg::S(code)).is_some_and(|m| !st.masks.contains_key(&m)))
}

pub(in crate::emit) fn reads_mask_as_data(st: &Structured, i: &Inst) -> bool {
    // A scalar select uses the condition of the whole guest wave, even
    // when the preceding mask operation has no scalar-dword consumers. With
    // `VICTORY_SCC_WAVE=1` so does a scalar branch (ported from DoubleGhosty 9a4aa8d3).
    if (matches!(i.fields, Fields::Sop { .. } | Fields::Valu(_))
        || crate::structure::scc_wave_on()
            && !crate::structure::per_lane_scc(i)
            && matches!(i.fields, Fields::Sopp { .. }))
        && i.read(Reg::Scc).is_some_and(|s| st.scc_some.contains_key(&s))
    {
        return true;
    }
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let ops: Vec<&Operand> = match &i.fields {
        // A mask operation (its result a mask) is no data use.
        Fields::Sop { .. }
            if i.writes
                .iter()
                .any(|&(r, w)| matches!(r, Reg::S(_)) && is_mask(w)) =>
        {
            return false;
        }
        Fields::Sop { src, .. } => src.iter().collect(),
        Fields::Valu(v)
            if !matches!(i.name(), "v_cndmask_b32") && !i.name().contains("_co_ci_") =>
        {
            v.src.iter().collect()
        }
        _ => return false,
    };
    ops.into_iter().any(|op| match *op {
        Operand::Scalar { code, .. } if code != NULL => i.read(Reg::S(code)).is_some_and(is_mask),
        _ => false,
    })
}

#[cfg(test)]
mod corpus_tests {
    use super::*;

    /// Inspect actual rejected inputs without printing shader identifiers,
    /// bytecode, or title-specific facts. The corpus remains external.
    #[test]
    #[ignore = "offline external rejected-pieces corpus; VICTORY_REJECTED_CORPUS=<directory>"]
    fn rejected_wave_branch_shapes() {
        let dir = std::path::PathBuf::from(crate::asked::var_os("VICTORY_REJECTED_CORPUS").expect("external corpus"));
        victory_core::policy::ensure_outside_repo(&dir).unwrap();
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        let mut count = |s: String| *counts.entry(s).or_default() += 1;
        for entry in std::fs::read_dir(dir).unwrap().take(512) {
            let entry = entry.unwrap();
            if entry.path().extension().is_none_or(|e| e != "dxbc") {
                continue;
            }
            let data = std::fs::read(entry.path()).unwrap();
            let Ok(container) = crate::Container::parse(&data) else { count("invalid container".into()); continue };
            let Ok(programs) = crate::native::container_programs(&data, &container) else { count("native parse refused".into()); continue };
            for native in programs {
                count(format!("stage {:?}", native.stage));
                if !matches!(native.stage, HwStage::Ps | HwStage::Vs) { continue }
                let Ok(p) = crate::spill::build(&native) else { count("IR refused".into()); continue };
                let Ok(st) = crate::structure::structure(&p) else { count("structure refused".into()); continue };
                if st.wave_scc.is_empty() { count("no wave SCC branch in initial structure".into()); }
                for &b in &st.wave_scc {
                    let LaneExit::Branch { when, taken, not_taken } = st.exits[b] else { continue };
                    let Some(any) = st.wave_any[b] else { count("no vote direction".into()); continue };
                    if guarded_wave_skip(&p, &st, b, when, any) { count("narrow proof accepted branch".into()); continue }
                    let (body, join) = if any { (taken, not_taken) } else { (not_taken, taken) };
                    if p.blocks[body].offset <= p.blocks[b].offset || p.blocks[join].offset <= p.blocks[body].offset {
                        count("backedge or non-forward skip".into()); continue;
                    }
                    let mut at = body;
                    let mut prev = b;
                    let mut proof = st.bools.clone();
                    let enters = if any { when } else { proof.not(when) };
                    let mut blocks = 0usize;
                    let mut failure = None;
                    while at != join && blocks < 64 {
                        if p.blocks[at].preds.as_slice() != [prev] { failure = Some("shared entry".into()); break }
                        if st.reach[b] != st.reach[at] { failure = Some("different reach".into()); break }
                        let LaneExit::Jump(next) = st.exits[at] else { failure = Some("nested branch or exit".into()); break };
                        if p.blocks[next].offset <= p.blocks[at].offset || p.blocks[next].offset > p.blocks[join].offset {
                            failure = Some("non-forward chain".into()); break;
                        }
                        for (i, inst) in p.blocks[at].insts.iter().enumerate() {
                            if i + 1 == p.blocks[at].insts.len() && inst.name() == "s_branch" { continue }
                            if !matches!(&inst.fields, Fields::Valu(v) if v.dpp.is_none() && v.sdwa.is_none())
                                || crate::emit::sites::Synthetic::of(&inst.machine).is_some()
                                || inst.writes.is_empty()
                                || inst.writes.iter().any(|(r, _)| !matches!(r, Reg::V(_)) || inst.read(*r).is_none())
                            { failure = Some(format!("non-pure or scalar: {}", inst.name())); break }
                            let Some(guard) = st.guards[at][i] else { failure = Some("unguarded vector write".into()); break };
                            if !proof.implies(guard, enters) || proof.overflowed() { failure = Some("guard implication failed".into()); break }
                        }
                        if failure.is_some() { break }
                        blocks += 1;
                        prev = at;
                        at = next;
                    }
                    count(failure.unwrap_or_else(|| if at == join { format!("guarded VALU chain shape: {blocks} blocks") } else { "chain limit".into() }));
                }
            }
        }
        for (reason, n) in counts { println!("{n:5} {reason}"); }
    }
}

// The opcodes below are an independently constructed instruction stream;
// the certificate must reject altered data provenance and raw mask pairs.
#[cfg(test)]
mod uniform_cbv_scc_tests {
    use super::*;
    use crate::native::{RootParam, RootType, ResourceType, StageIo, UsedResource};

    fn fixture() -> NativeProgram {
        let words: [u32; 16] = [
            0xBE86_0304, // s_mov_b32 s6, s4
            0xBE87_0380, // s_mov_b32 s7, 0
            0x3D << 26 | 2 << 18 | 8 << 6 | 3,
            125 << 25 | 32, // s_load_dwordx4 s[8:11], s[6:7], 32
            0x3D << 26 | 8 << 18 | 12 << 6 | 4,
            125 << 25 | 4, // s_buffer_load_dword s12, s[8:11], 4
            0xBE94_047E, // s_mov_b64 s[20:21], exec
            0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
            0xBF88_0005, // s_cbranch_execz -> restore
            0xD401_0010, 0x0000_1880, // v_cmp_lt_f32 s[16:17], 0, s12
            0x8790_7E10, // s_and_b64 s[16:17], s[16:17], exec
            0xBF84_0001, // s_cbranch_scc0 -> restore
            0x7E04_02F2, // v_mov_b32 v2, 1.0
            0xBEFE_0414, // restore exec
            0xBF81_0000, // s_endpgm
        ];
        NativeProgram {
            stage: HwStage::Vs, wave64: true, vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table, table_offset_dwords: 0, sgprs: 1,
                base_register: 0, user_data: 4, slot: 1,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Cbv, root: RootType::Table, table_offset_dwords: 8,
                lower_bound: 0, stride: 0, dwords: 4, user_data: 4, slot: 1,
            }],
            io: StageIo::Vs { inputs: vec![], outputs: vec![], fetch: vec![] },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    #[test]
    fn complementary_pixel_branch_requires_exact_partition_and_dead_scalar_state() {
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) { crate::structure::TEST_SCC_WAVE.set(self.0); }
        }
        let _reset = Reset(crate::structure::TEST_SCC_WAVE.replace(Some(true)));
        let mut native = fixture();
        native.stage = HwStage::Ps;
        native.io = StageIo::Ps { inputs: vec![], input_addr: 0, db_shader_control: 0, cb_shader_mask: 0, patches: vec![] };
        let words = [
            0xBE86_0304, 0xBE87_0380,
            0x3D << 26 | 2 << 18 | 8 << 6 | 3, 125 << 25 | 32,
            0x3D << 26 | 8 << 18 | 12 << 6 | 4, 125 << 25 | 4,
            0xBE94_047E, // save entry EXEC
            0xBF00_800C, // compare CBV scalar to zero
            0xBF84_000C, // branch to common body
            0xBE96_047E, // S = entry EXEC
            0x7D04_0280, // v_cmp_eq_i32 vcc, 0, v1
            0x7DA4_0080, // narrow EXEC
            0xBF88_0001, // EXECZ to clip
            0x7E02_0281, // v_mov_b32 v1, 1
            0x8790_7E6A, // clip VCC to current EXEC
            0xBEFE_0416, // restore S
            0x87FE_7E10, // E = S & mask
            0x7E00_0280, // zero output on E
            0x8A96_7E16, // R = S & ~E
            0xBF84_0002, // SCC0 to finish
            0xBEFE_0416, // restore R
            0x7E00_0281, // common body: lane-local output
            0xBEFE_0414, // restore entry EXEC
            0x5E00_0300, // pack output
            0xF800_1C0F, 0x8080_0000, // export
            0xBF81_0000,
        ];
        native.code = words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect();
        let mut p = crate::ir::build(&native.code, true, native.vgprs).unwrap();
        p.graphics = true;
        let st = crate::structure::structure(&p).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let prove = |p: &Program, st: &Structured, res: &Resources, native: &NativeProgram|
            complement_ps_scc(p, native, st, res);
        assert!(prove(&p, &st, &res, &native).is_some());
        let mut bad = p.clone();
        let r = &mut bad.blocks[4].insts[0];
        r.reads.iter_mut().find(|(reg, _)| *reg == Reg::S(23)).unwrap().1 = Value(u32::MAX);
        assert!(prove(&bad, &st, &res, &native).is_none(), "torn remainder pair");
        let mut bad = p.clone();
        bad.blocks[6].insts[1].reads.push((Reg::S(22), Value(u32::MAX)));
        assert!(prove(&bad, &st, &res, &native).is_none(), "scalar live-out");
        let mut bad = p.clone();
        bad.blocks[5].preds.push(2);
        assert!(prove(&bad, &st, &res, &native).is_none(), "extra entry");
        let mut bad = native.clone();
        bad.used[0].kind = ResourceType::Uav;
        assert!(prove(&p, &st, &res, &bad).is_none(), "writable resource");
        let mut bad = st.clone();
        bad.wave_scc.insert(0);
        assert!(prove(&p, &bad, &res, &native).is_none(), "second wave vote");
    }

    #[test]
    fn local_mask_select_scc_uses_existing_scalar_compare() {
        let mut native = fixture();
        native.stage = HwStage::Ps;
        let words = [
            0xBE86_0304, 0xBE87_0380,
            0x3D << 26 | 2 << 18 | 8 << 6 | 3, 125 << 25 | 32,
            0x3D << 26 | 8 << 18 | 12 << 6 | 4, 125 << 25 | 4,
            0xD401_006A, 0x0000_1880, // v_cmp_lt_f32 vcc, 0, s12
            0xBE94_047E, // save EXEC
            0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
            0xBF88_0008, // direct EXECZ -> restore
            0xD485_0010, 0x0002_0280, // v_cmp_ne_i32 s[16:17], 0, v1
            0xD485_0012, 0x0002_0480, // v_cmp_ne_i32 s[18:19], 0, v2
            0x8796_7E6A, // s_and_b64 s[22:23], vcc, exec
            0x8590_1210, // s_cselect_b64 s[16:17], s[16:17], s[18:19]
            0xD501_0002, 0x0041_E480, // v_cndmask_b32 v2, 0, 1.0, s[16:17]
            0xBEFE_0414, 0xBF81_0000,
        ];
        native.code = words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect();
        let mut p = crate::ir::build(&native.code, true, native.vgprs).unwrap();
        p.graphics = true;
        let st = crate::structure::structure(&p).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let (b, i) = p.blocks.iter().enumerate().find_map(|(b, bb)|
            bb.insts.iter().position(|i| i.name() == "s_and_b64").map(|i| (b, i))).unwrap();
        let scc = p.blocks[b].insts[i].write(Reg::Scc).unwrap();
        let prove = |p: &Program, st: &Structured| local_mask_select_scc(p, &native, st, &res, b, i, scc);
        assert!(prove(&p, &st).is_some());
        let mut bad = p.clone();
        let cmp = bad.blocks[0].insts.iter_mut().find(|i| i.name() == "v_cmp_lt_f32").unwrap();
        let Fields::Valu(v) = &mut cmp.fields else { panic!() };
        v.src[1] = Operand::Vector { reg: 3, dwords: 1 };
        assert!(prove(&bad, &st).is_none(), "varying comparison");
        let mut bad = p.clone();
        let use_i = bad.blocks[b].insts.iter().position(|i| i.name() == "s_cselect_b64").unwrap();
        bad.blocks[b].insts[use_i].reads.push((Reg::S(16), scc));
        // Replace the raw consumer with an instruction that reads SCC as data.
        bad.blocks[b].insts[use_i].fields = Fields::Sop {
            dst: Some(Operand::Scalar { code: 16, dwords: 1 }),
            src: vec![Operand::Const(253)], imm: None,
        };
        assert!(prove(&bad, &st).is_none(), "not a mask select");
        let mut bad = st.clone();
        bad.scc_uniform.remove(&scc);
        assert!(prove(&p, &bad).is_none(), "no existing uniform SCC proof");
    }

    #[test]
    fn local_cbv_scc_reconverged_region_and_counterexamples() {
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) { crate::structure::TEST_SCC_WAVE.set(self.0); }
        }
        let _reset = Reset(crate::structure::TEST_SCC_WAVE.replace(Some(true)));
        let mut native = fixture();
        let words: [u32; 23] = [
            0xBE86_0304, 0xBE87_0380,
            0x3D << 26 | 2 << 18 | 8 << 6 | 3, 125 << 25 | 32,
            0xBE94_047E, 0x7DA4_0080, 0xBF88_000E,
            0x3D << 26 | 8 << 18 | 12 << 6 | 4, 125 << 25 | 4,
            0xD40D_0010, 0x0001_000C, 0x8790_7E10, 0xBF84_0001, 0x7E04_02F2,
            0x3D << 26 | 8 << 18 | 12 << 6 | 4, 125 << 25 | 8,
            0xD40D_0010, 0x0001_000C, 0x8790_7E10, 0xBF84_0001, 0x7E04_02F4,
            0xBEFE_0414, 0xBF81_0000,
        ];
        native.code = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut p = crate::ir::build(&native.code, true, native.vgprs).unwrap();
        p.graphics = true;
        let st = crate::structure::structure(&p).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let branches: Vec<_> = p.blocks.iter().enumerate().filter_map(|(b, block)|
            block.insts.last().is_some_and(|i| i.name() == "s_cbranch_scc0").then_some(b)).collect();
        assert_eq!(branches.len(), 2);
        assert_eq!(p.blocks[branches[1]].preds.len(), 2);
        let proof = |p: &Program, b| uniform_cbv_scc_impl(p, &native, &st, &res, b, true);
        for &b in &branches {
            let cmp = p.blocks[b].insts.iter().find(|i| i.name() == "v_cmp_neq_f32").unwrap();
            assert_eq!(proof(&p, b), Some((cmp.write(Reg::S(16)).unwrap(), false)));
            assert!(uniform_cbv_scc_impl(&p, &native, &st, &res, b, false).is_none());
        }
        let b = branches[1];
        let mut bad = p.clone();
        bad.blocks[b].preds.push(0); // alternate incoming path, no certified guard
        assert!(proof(&bad, b).is_none());
        let mut bad = p.clone();
        let load = bad.blocks[b].insts.iter_mut().find(|i| i.name() == "s_buffer_load_dword").unwrap();
        load.reads.iter_mut().find(|r| r.0 == Reg::S(11)).unwrap().1 = Value(u32::MAX);
        assert!(proof(&bad, b).is_none(), "descriptor high word no longer matches");
        let mut bad = p.clone();
        let q = bad.blocks[b].preds.iter().copied().find(|&q| q != branches[0]).unwrap();
        bad.blocks[q].insts[0].writes.push((Reg::S(EXEC + 1), Value(u32::MAX)));
        assert!(proof(&bad, b).is_none(), "one predecessor changes EXEC");
    }

    #[test]
    fn cbv_scc_exact_certificate_and_counterexamples() {
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) { crate::structure::TEST_SCC_WAVE.set(self.0); }
        }
        let _reset = Reset(crate::structure::TEST_SCC_WAVE.replace(Some(true)));
        let native = fixture();
        let mut p = crate::ir::build(&native.code, true, native.vgprs).unwrap();
        p.graphics = true;
        let st = crate::structure::structure(&p).unwrap();
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let b = p.blocks.iter().position(|block| block.insts.last()
            .is_some_and(|i| i.name() == "s_cbranch_scc0")).unwrap();
        let ci = p.blocks[b].insts.iter().position(|i| i.name() == "v_cmp_lt_f32").unwrap();
        let ai = p.blocks[b].insts.iter().position(|i| i.name() == "s_and_b64").unwrap();
        let lo = p.blocks[b].insts[ci].write(Reg::S(16)).unwrap();
        let proof = |p: &Program, native: &NativeProgram, st: &Structured, res: &Resources| {
            uniform_cbv_scc(p, native, st, res, b)
        };
        assert_eq!(proof(&p, &native, &st, &res), Some((lo, false)));

        let mut bad_native = native.clone();
        bad_native.used[0].kind = ResourceType::Uav;
        assert_eq!(proof(&p, &bad_native, &st, &res), None);

        let mut bad = p.clone();
        let Fields::Valu(v) = &mut bad.blocks[b].insts[ci].fields else { panic!() };
        v.src[1] = Operand::Vector { reg: 0, dwords: 1 };
        assert_eq!(proof(&bad, &native, &st, &res), None);

        let mut bad = p.clone();
        let pred = bad.blocks[b].preds[0];
        bad.blocks[b].preds.push(pred);
        assert_eq!(proof(&bad, &native, &st, &res), None);

        let mut bad = p.clone();
        bad.blocks[b].insts[ai].reads.iter_mut().find(|(r, _)| *r == Reg::S(17)).unwrap().1 =
            Value(u32::MAX);
        assert_eq!(proof(&bad, &native, &st, &res), None);

        let mut bad = p.clone();
        bad.blocks[b].insts[ci].writes.push((Reg::S(EXEC + 1), Value(u32::MAX)));
        assert_eq!(proof(&bad, &native, &st, &res), None);

        let mut bad = p.clone();
        let Fields::Sop { src, .. } = &mut bad.blocks[0].insts[1].fields else { panic!() };
        src[0] = Operand::Const(129);
        assert_eq!(proof(&bad, &native, &st, &res), None);

        let mut bad_res = res.clone();
        bad_res.waterfall.compares.push((b, ci));
        assert_eq!(proof(&p, &native, &st, &bad_res), None);
        let mut bad_res = res.clone();
        bad_res.scalar[0].1.dynamic = Some(Value(u32::MAX));
        assert_eq!(proof(&p, &native, &st, &bad_res), None);
    }
}

#[cfg(test)]
mod uniform_half_scc_tests {
    use super::*;

    #[test]
    fn two_scalar_half_predicates_only_under_the_same_exec() {
        let words = [
            0x7E04_1604, // v_cvt_f32_f16 v2, s4
            0x7E06_16F9, 0x0085_0604, // v_cvt_f32_f16 v3, s4 src0_sel:WORD_1
            0xD40D_0006, 0x0002_0480, // v_cmp_neq_f32 s6, 0, v2
            0x7C08_06FF, 0x461C_4000, // v_cmp_gt_f32 vcc_lo, literal, v3 (actual operand form)
            0x876A_066A, // s_and_b32 vcc_lo, vcc_lo, s6
            0x8708_7E6A, // s_and_b32 s8, vcc_lo, exec_lo
            0xBE89_03FD, // s_mov_b32 s9, src_scc
            0xBF01_8009, // s_cmp_lg_i32 s9, 0
            0xBF84_0001, // skip one vector instruction
            0x7E00_0281, // v_mov_b32 v0, 1
            0xBF81_0000,
        ];
        let bytes: Vec<_> = words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect();
        let mut p = crate::ir::build(&bytes, false, 8).unwrap();
        p.graphics = true;
        let st = crate::structure::structure(&p).unwrap();
        let res = crate::resource::track(&p, &[], HwStage::Ps, Some(&st)).unwrap();
        let (b, i) = p.blocks.iter().enumerate().find_map(|(b, bb)| bb.insts.iter()
            .position(|i| i.name() == "s_and_b32" && i.write(Reg::S(8)).is_some())
            .map(|i| (b, i))).unwrap();
        let scc = p.blocks[b].insts[i].write(Reg::Scc).unwrap();
        let prove = |p: &Program, st: &Structured| uniform_half_scc(p, st, &res, scc, b);
        assert!(prove(&p, &st).is_some());
        let mut bad = p.clone();
        let conv = bad.blocks[b].insts.iter_mut().find(|i| i.name() == "v_cvt_f32_f16").unwrap();
        let Fields::Valu(v) = &mut conv.fields else { panic!() };
        v.src[0] = Operand::Vector { reg: 1, dwords: 1 };
        assert!(prove(&bad, &st).is_none(), "per-lane operand");
        let mut bad = p.clone();
        let conv = bad.blocks[b].insts.iter_mut().find(|i| i.name() == "v_cvt_f32_f16"
            && matches!(&i.fields, Fields::Valu(v) if v.sdwa.is_some())).unwrap();
        let Fields::Valu(v) = &mut conv.fields else { panic!() };
        v.sdwa.as_mut().unwrap().dst_sel = 4;
        assert!(prove(&bad, &st).is_none(), "partial write");
        let mut bad = p.clone();
        let cmp = bad.blocks[b].insts.iter_mut().find(|i| i.name() == "v_cmp_gt_f32").unwrap();
        cmp.reads.iter_mut().find(|(r, _)| *r == Reg::S(EXEC)).unwrap().1 = Value(u32::MAX);
        assert!(prove(&bad, &st).is_none(), "different EXEC");
        let mut bad = st.clone();
        bad.reach[b] = Bool::FALSE;
        assert!(prove(&p, &bad).is_none(), "unreachable block");
        let mut bad = p.clone();
        let later = bad.blocks[b].insts.iter_mut().find(|i| i.name() == "s_cmp_lg_i32").unwrap();
        later.reads.push((Reg::Scc, scc));
        assert!(prove(&bad, &st).is_none(), "extra raw SCC use");
    }
}

#[cfg(test)]
mod broadcast_scc_data_tests {
    use super::*;

    #[test]
    fn paired_broadcast_scc_is_numeric_only_after_exact_entry_restore() {
        let words = [
            0xBE94_047E, // save entry EXEC
            0xBEFE_0414, // restore entry EXEC
            0xBF04_00C1, // s_cmp_lt_i32 -1, s0
            0xBF84_0003, // scalar branch to constant arm
            0xBF04_01C1, // s_cmp_lt_i32 -1, s1
            0x85EA_80C1, // s_cselect_b64 vcc, -1, 0
            0xBF82_0001, // join
            0xBEEA_04C1, // s_mov_b64 vcc, -1
            0x8796_7E6A, // s_and_b64 s[22:23], vcc, exec
            0x9313_FDF2, // s_mul_i32 s19, 1.0, src_scc
            0x7E00_0213, // v_mov_b32 v0, s19
            0xBF81_0000,
        ];
        let build = |words: &[u32]| {
            let code: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let mut p = crate::ir::build(&code, true, 8).unwrap();
            p.graphics = true;
            p
        };
        let p = build(&words);
        let st = crate::structure::structure(&p).unwrap();
        let (b, i) = p.blocks.iter().enumerate().find_map(|(b, bb)| bb.insts.iter().position(|i| i.name() == "s_and_b64").map(|i| (b, i))).unwrap();
        let scc = p.blocks[b].insts[i].write(Reg::Scc).unwrap();
        let prove = |p: &Program| broadcast_scc_data(p, &st, scc, b);
        assert!(prove(&p).is_some());
        let mut bad = p.clone();
        bad.blocks[b].insts[i].reads.iter_mut().find(|(r, _)| *r == Reg::S(EXEC + 1)).unwrap().1 = Value(u32::MAX);
        assert!(prove(&bad).is_none(), "different EXEC high word");
        let mut bad = p.clone();
        let phi = bad.blocks[b].phis.iter_mut().find(|phi| phi.reg == Reg::S(crate::ir::VCC + 1)).unwrap();
        phi.args[0] = Value(u32::MAX);
        assert!(prove(&bad).is_none(), "mixed mask pair");
        let mut bad = p.clone();
        let arm = bad.blocks.iter_mut().flat_map(|bb| &mut bb.insts).find(|i| i.name() == "s_mov_b64" && i.write(Reg::S(crate::ir::VCC)).is_some()).unwrap();
        let Fields::Sop { src, .. } = &mut arm.fields else { panic!() };
        src[0] = Operand::Const(129);
        assert!(prove(&bad).is_none(), "a partial constant mask");
        let mut bad = p.clone();
        let use_i = bad.blocks[b].insts.iter().position(|i| i.name() == "s_mul_i32").unwrap();
        let Fields::Sop { src, .. } = &mut bad.blocks[b].insts[use_i].fields else { panic!() };
        src[0] = Operand::Const(129);
        assert!(prove(&bad).is_none(), "other SCC consumers stay refused");
        let mut bad = p.clone();
        bad.blocks[b].preds.push(b);
        assert!(prove(&bad).is_none(), "backedge");
    }
}
