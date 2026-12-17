//! What the lanes of a wave hold alike, and which programs run right as waves of their own.

use super::*;

/// VGPR values that are the same in every lane holding them (`all` is [`all_lane_blocks`]):
/// written by an instruction every arriving lane runs (no guard), lane by lane, from scalars,
/// constants and such values; or loaded from an address made of them. The compiler keeps
/// wave-uniform data in VGPRs and fetches it with `v_readfirstlane`.
/// shortcut: a value joined by a phi counts only where every predecessor is a block all lanes
/// run (no lane branch can have split the arriving lanes); loop-carried values never do.
pub(super) fn lane_uniform(
    p: &Program,
    st: &Structured,
    all: &[bool],
    ordered_lds: bool,
    unstable: &HashSet<(usize, usize)>,
) -> HashSet<Value> {
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let mut same: HashSet<Value> = HashSet::new();
    for b in crate::ir::reverse_postorder(&p.blocks) {
        let block = &p.blocks[b];
        let whole = block.preds.iter().all(|&q| all.get(q).copied().unwrap_or(false));
        for phi in &block.phis {
            if matches!(phi.reg, Reg::V(_)) && whole && phi.args.iter().all(|a| same.contains(a)) {
                same.insert(phi.value);
            }
        }
        for (i, inst) in block.insts.iter().enumerate() {
            let name = inst.name();
            if st.guards[b][i].is_some() {
                continue; // lanes outside EXEC keep another value
            }
            // a ray query (`emit::sites`) reads registers its machine word does not name
            if crate::emit::sites::Synthetic::of(&inst.machine).is_some() {
                continue;
            }
            let ops: Vec<Operand> = match &inst.fields {
                Fields::Valu(v)
                    if v.dpp.is_none()
                        && v.sdwa.is_none()
                        && !name.starts_with("v_mbcnt")
                        && !name.starts_with("v_cmpx")
                        && !name.contains("lane") =>
                {
                    v.src.clone()
                }
                Fields::Ds {
                    addr: Some(Operand::Vector { reg, dwords: 1 }),
                    gds: false,
                    ..
                } if ordered_lds && name == "ds_read_b32" && !unstable.contains(&(b, i)) => {
                    if inst.read(Reg::V(*reg)).is_some_and(|a| same.contains(&a)) {
                        same.extend(inst.writes.iter().map(|w| w.1));
                    }
                    continue;
                }
                _ => continue,
            };
            let alike = ops.iter().all(|op| match *op {
                // a scalar is one value; a lane mask is not, unless a compare of such values made it
                Operand::Scalar { code, .. } if code != NULL => {
                    inst.read(Reg::S(code)).is_none_or(|x| !is_mask(x) || same.contains(&x))
                }
                _ => true,
            });
            // SSA also reads the old destination for EXEC-masked writes. Here the guard
            // is absent, so that read does not matter for a complete overwrite.
            // The arithmetic operands still include every dword and implicit swap reads.
            // MACs, half operations (conservatively including full-width conversions)
            // and relative destinations can use old destination bits even with full EXEC.
            let operands = crate::ir::operand_reads(p, inst);
            let keeps_dst = name.contains("16")
                || matches!(name, "v_mac_f32" | "v_fmac_f32" | "v_fmac_legacy_f32"
                    | "v_dot4c_i32_i8" | "v_movreld_b32" | "v_movrelsd_b32" | "v_movrelsd_2_b32");
            let vector_inputs_alike = inst.reads.iter().all(|(r, v)| {
                !matches!(r, Reg::V(_))
                    || !(operands.contains(r) || keeps_dst && inst.writes.iter().any(|w| w.0 == *r))
                    || same.contains(v)
            });
            if alike && vector_inputs_alike {
                same.extend(inst.writes.iter().filter(|w| w.0 != Reg::Scc).map(|w| w.1));
            }
        }
    }
    same
}

/// The reduction a returning LDS atomic applies to its data dword, for [`wave_local`]: the
/// reservation of a wave's slots on a shared counter that lives in LDS.
fn lds_reservation(name: &str) -> Option<super::super::wave::Op> {
    use super::super::wave::Op;
    Some(match name {
        "ds_add_rtn_u32" => Op::AddU,
        "ds_min_rtn_u32" => Op::MinU,
        "ds_max_rtn_u32" => Op::MaxU,
        "ds_min_rtn_i32" => Op::MinI,
        "ds_max_rtn_i32" => Op::MaxI,
        "ds_or_rtn_b32" => Op::Or,
        "ds_and_rtn_b32" => Op::And,
        "ds_xor_rtn_b32" => Op::Xor,
        _ => return None,
    })
}

/// What a register value holds, for [`wave_local`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wave {
    /// Nothing that depends on how the threads are divided into waves.
    Plain,
    /// The number of the wave's first lane in a mask (`s_ff1`).
    First,
    /// A reduction over the wave's lanes: a count, a sum, a minimum...
    Total(super::super::wave::Op),
    /// A count or sum over the lanes below this one.
    Prefix,
    /// Derived from what a first-lane atomic returned: the slots the wave reserved.
    Base,
    /// A mix the idiom does not make.
    Mixed,
}

/// Whether a console wave64 program may run with each host wave as a wave of its own
/// ([`with_local_waves`]): its wave-wide values are used only as the allocation idiom uses
/// them, which does not care how the threads are divided into waves. A first-lane number only
/// picks the first lane; a count or sum only goes into that lane's atomic on a shared counter;
/// a prefix only goes onto the base that atomic returned; the first lane does nothing else.
/// Anything else done with them takes one wave to be the whole thread group (a tile's result,
/// say) and is refused, with the offset and what was found.
/// Lane masks read as numbers by other instructions and lane reads outside whole-wave sections
/// are stopped by the lowering itself.
// shortcut: `v_readfirstlane` of a value that differs between lanes is taken as it is (this
// host wave's first lane), and a guarded write of a plain value over a wave-dependent one is
// the only mix of old and new lanes that is looked at.
pub(in crate::emit) fn wave_local(p: &Program, st: &Structured) -> Result<(), (usize, &'static str)> {
    use super::super::wave::{Op, Shape};
    const FIRST: Why = "a wave's first-lane number used as data";
    const TOTAL: Why = "a count or sum over the wave used as data";
    const PREFIX: Why = "a count or sum over the lanes below used without a reserved base";
    const MIXED: Why = "a value that depends on the wave on some paths only";
    const EFFECT: Why = "a write by the wave's first lane other than its reservation";
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LaneNumber {
        Low,
        Full,
    }
    fn of(kind: &HashMap<Value, Wave>, v: Option<Value>) -> Wave {
        v.and_then(|v| kind.get(&v).copied()).unwrap_or(Wave::Plain)
    }
    fn put(kind: &mut HashMap<Value, Wave>, v: Value, k: Wave) {
        if k == Wave::Plain {
            kind.remove(&v);
        } else {
            kind.insert(v, k);
        }
    }
    let wild = |k: Wave| !matches!(k, Wave::Plain | Wave::Base);
    let why = |k: Wave| match k {
        Wave::First => FIRST,
        Wave::Total(_) => TOTAL,
        Wave::Prefix => PREFIX,
        _ => MIXED,
    };
    // A mask that depends on a first-lane comparison; also used to veto other effects.
    let first_mask = |firsts: &HashSet<Value>, m: Option<Value>| {
        m.and_then(|m| st.masks.get(&m)).is_some_and(|&b| {
            st.bools
                .support(b)
                .iter()
                .any(|a| matches!(a, Atom::Lane(v) if firsts.contains(v)))
        })
    };
    let value = |inst: &Inst, op: &Operand| match *op {
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        Operand::Scalar { code, .. } if code != NULL => inst.read(Reg::S(code)),
        _ => None,
    };
    let unmodified = |inst: &Inst| matches!(&inst.fields, Fields::Valu(v)
        if v.neg == 0 && v.abs == 0 && v.neg_hi == 0 && v.opsel == 0 && v.opsel_hi == 0
            && !v.clamp && v.omod == 0 && v.sdwa.is_none() && v.dpp.is_none());
    // One instruction outside a section: the kind of what it writes, and whether it is a
    // first lane's reservation.
    let step = |inst: &Inst, kind: &HashMap<Value, Wave>, firsts: &mut HashSet<Value>, numbers: &HashMap<Value, LaneNumber>, verify: bool| -> Result<(Wave, bool), Why> {
        let name = inst.name();
        let val = |op: &Operand| value(inst, op);
        let ops: Vec<Operand> = match &inst.fields {
            Fields::Valu(v) => v.src.clone(),
            Fields::Sop { dst, src, .. } => {
                let mut o = src.clone();
                if matches!(name, "s_addk_i32" | "s_mulk_i32") {
                    o.extend(dst.iter().copied());
                }
                o
            }
            Fields::Buffer { data, .. } if name.contains("_atomic_") || name.contains("_store_") => {
                data.iter().copied().collect()
            }
            // (LDS atomics too: the reservation may be on a counter in LDS)
            Fields::Ds { data, gds: false, .. } if lds_reservation(name).is_some() => data.clone(),
            _ => Vec::new(),
        };
        let kinds: Vec<Wave> = ops.iter().map(|o| of(kind, val(o))).collect();
        // Everything else it reads (addresses, descriptors, SCC, the high dwords of wide
        // operands) must not depend on the wave. Not EXEC, and not the old value of a VGPR it
        // writes, which only the lanes outside EXEC keep.
        let named: Vec<Value> = ops.iter().filter_map(&val).collect();
        for &(r, v) in &inst.reads {
            let kept = matches!(r, Reg::V(_)) && inst.writes.iter().any(|w| w.0 == r);
            if matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) || kept || named.contains(&v) {
                continue;
            }
            let k = of(kind, Some(v));
            if wild(k) {
                return Err(why(k));
            }
        }
        let w = kinds.iter().copied().find(|&k| wild(k)).unwrap_or(Wave::Mixed);
        let sum = |k: Wave| k == Wave::Total(Op::AddU);
        let is_mask = |o: &Operand| {
            val(o).is_some_and(|v| st.masks.contains_key(&v) || st.highs.contains_key(&v))
        };
        let mut reserved = false;
        let out = match (name, &kinds[..]) {
            ("s_ff1_i32_b64" | "s_ff1_i32_b32", _) if ops.first().is_some_and(is_mask) => Wave::First,
            ("s_bcnt1_i32_b64" | "s_bcnt1_i32_b32", _) if ops.first().is_some_and(is_mask) => {
                Wave::Total(Op::AddU)
            }
            // bits of a mask below the lane; with -1 for the mask, the lane's number
            ("v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32", [_, b]) => {
                match (matches!(ops[0], Operand::Scalar { .. }), *b) {
                    (_, Wave::Prefix) | (true, Wave::Plain | Wave::Base) => Wave::Prefix,
                    (false, Wave::Plain | Wave::Base) => Wave::Plain,
                    (_, k) => return Err(why(k)),
                }
            }
            // nothing wave-dependent goes in; what derives from a reserved base stays marked
            _ if !kinds.iter().any(|&k| wild(k)) => {
                let derives = matches!(inst.fields, Fields::Valu(_) | Fields::Sop { .. });
                if derives && kinds.contains(&Wave::Base) { Wave::Base } else { Wave::Plain }
            }
            ("v_mov_b32" | "s_mov_b32", [k]) => *k,
            ("v_cmp_eq_i32" | "v_cmp_eq_u32" | "v_cmpx_eq_i32" | "v_cmpx_eq_u32", [a, b]) => {
                // the lane whose own number is the first lane's
                let lane = match (*a, *b) {
                    (Wave::First, k) if !wild(k) => &ops[1],
                    (k, Wave::First) if !wild(k) => &ops[0],
                    _ => return Err(why(w)),
                };
                if !matches!(lane, Operand::Vector { .. }) {
                    return Err(FIRST);
                }
                if verify && (!unmodified(inst)
                    || !matches!(lane, Operand::Vector { dwords: 1, .. })
                    || !val(lane).is_some_and(|v| numbers.get(&v) == Some(&LaneNumber::Full)))
                {
                    return Err(FIRST);
                }
                let mask = match &inst.fields {
                    _ if name.starts_with("v_cmpx") => inst.write(Reg::S(EXEC)),
                    Fields::Valu(v) => match v.dst {
                        Some(Operand::Scalar { code, .. }) => inst.write(Reg::S(code)),
                        _ => None,
                    },
                    _ => None,
                };
                firsts.extend(mask);
                Wave::Plain
            }
            ("v_add_nc_u32" | "s_add_i32", [a, b]) => match (*a, *b) {
                (Wave::Prefix, Wave::Base) | (Wave::Base, Wave::Prefix) => Wave::Base,
                (Wave::Prefix, Wave::Plain | Wave::Prefix) | (Wave::Plain, Wave::Prefix) => Wave::Prefix,
                (x, y) if sum(x) && sum(y) => x,
                _ => return Err(why(w)),
            },
            ("v_sub_nc_u32" | "s_sub_i32", [a, b]) => match (*a, *b) {
                (Wave::Base, Wave::Prefix) => Wave::Base,
                (Wave::Prefix, Wave::Plain) => Wave::Prefix,
                (Wave::Plain, y) if sum(y) && matches!(ops[0], Operand::Const(128)) => y,
                _ => return Err(why(w)),
            },
            ("s_mul_i32" | "v_mul_lo_u32" | "v_mul_u32_u24", [a, b]) => match (*a, *b) {
                (x, Wave::Plain) | (Wave::Plain, x) if sum(x) || x == Wave::Prefix => x,
                _ => return Err(why(w)),
            },
            ("s_lshl_b32", [x, Wave::Plain]) | ("v_lshlrev_b32", [Wave::Plain, x])
                if sum(*x) || *x == Wave::Prefix =>
            {
                *x
            }
            ("v_lshl_add_u32", [Wave::Prefix, Wave::Plain, c]) if !wild(*c) => {
                if *c == Wave::Base { Wave::Base } else { Wave::Prefix }
            }
            // the reservation: the first lane adds its wave's total to a shared counter
            (_, [Wave::Total(op)]) if name.contains("_atomic_") => {
                let want = match op {
                    Op::AddU => "buffer_atomic_add",
                    Op::MinU => "buffer_atomic_umin",
                    Op::MaxU => "buffer_atomic_umax",
                    Op::MinI => "buffer_atomic_smin",
                    Op::MaxI => "buffer_atomic_smax",
                    Op::Or => "buffer_atomic_or",
                    Op::And => "buffer_atomic_and",
                    Op::Xor => "buffer_atomic_xor",
                    _ => "",
                };
                if name != want || !first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err(TOTAL);
                }
                reserved = true;
                Wave::Base
            }
            // the same on a counter in LDS: what the atomic returns is the base
            (_, [Wave::Total(op)]) if lds_reservation(name).is_some() => {
                if lds_reservation(name) != Some(*op) || !first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err(TOTAL);
                }
                reserved = true;
                Wave::Base
            }
            _ => return Err(why(w)),
        };
        // A reservation must run on the same set of lanes as its first-lane
        // test. Implication alone permits a subset that drops a half's reserve.
        // Keep first_mask's dependency test above: it also vetoes other effects.
        if verify && reserved && !inst.read(Reg::S(EXEC))
            .and_then(|m| st.masks.get(&m))
            .is_some_and(|m| firsts.iter().any(|v| st.masks.get(v) == Some(m)))
        {
            return Err(TOTAL);
        }
        Ok((out, reserved))
    };
    let sections: Vec<_> = (0..p.blocks.len()).map(|b| super::super::wave::sections(p, b)).collect();
    // Where each value is read, for `confined`: the lanes outside EXEC that a guarded write
    // leaves with the old (wave-dependent) value only matter to a reader that runs them.
    let mut readers: HashMap<Value, Vec<Option<Bool>>> = HashMap::new();
    let mut phi_read: HashSet<Value> = HashSet::new();
    for (b, block) in p.blocks.iter().enumerate() {
        phi_read.extend(block.phis.iter().flat_map(|phi| phi.args.iter().copied()));
        for (i, inst) in block.insts.iter().enumerate() {
            for &(_, v) in &inst.reads {
                readers.entry(v).or_default().push(st.guards[b][i]);
            }
        }
    }
    // a value only read by instructions that run exactly the lanes of the guarded write that
    // made it (the loaded value of a lane-branch body, say): the old lanes are never looked at
    let confined = |w: Value, guard: Option<Bool>| {
        !phi_read.contains(&w) && readers.get(&w).is_none_or(|rs| rs.iter().all(|&g| g == guard))
    };
    let order = crate::ir::reverse_postorder(&p.blocks);
    // Plain does not prove a lane number. Seed that fact with mbcnt(-1, 0),
    // including its high half for wave64, and carry it through plain copies.
    // Facts only grow from proven inputs; an unresolved loop phi proves nothing.
    let literal = |op: &Operand, want: u32| match *op {
        Operand::Const(c) => crate::resource::inline(c) == Some(want),
        Operand::Literal(n) => n == want,
        _ => false,
    };
    let mut numbers: HashMap<Value, LaneNumber> = HashMap::new();
    loop {
        let before = numbers.len();
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                if let Some(n) = phi.args.first().and_then(|v| numbers.get(v)).copied()
                    && phi.args.iter().all(|v| numbers.get(v) == Some(&n))
                {
                    numbers.entry(phi.value).or_insert(n);
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if !unmodified(inst) {
                    continue;
                }
                let Fields::Valu(v) = &inst.fields else { continue };
                let number = match (inst.name(), v.src.as_slice()) {
                    ("v_mbcnt_lo_u32_b32", [mask, base])
                        if literal(mask, u32::MAX) && literal(base, 0) =>
                    {
                        Some(if p.wave64 { LaneNumber::Low } else { LaneNumber::Full })
                    }
                    ("v_mbcnt_hi_u32_b32", [mask, base])
                        if literal(mask, u32::MAX)
                            && value(inst, base).is_some_and(|v| numbers.get(&v) == Some(&LaneNumber::Low)) =>
                    {
                        Some(LaneNumber::Full)
                    }
                    ("v_mov_b32", [src]) => value(inst, src).and_then(|v| numbers.get(&v).copied()),
                    _ => None,
                };
                let Some(number) = number else { continue };
                for &(r, w) in &inst.writes {
                    if matches!(r, Reg::V(_))
                        && (st.guards[b][i].is_none()
                            || inst.read(r).is_some_and(|v| numbers.get(&v) == Some(&number))
                            || confined(w, st.guards[b][i]))
                    {
                        numbers.entry(w).or_insert(number);
                    }
                }
            }
        }
        if numbers.len() == before {
            break;
        }
    }
    let pass = |kind: &mut HashMap<Value, Wave>, firsts: &mut HashSet<Value>, check: bool| -> Result<(), (usize, Why)> {
        for &b in &order {
            let block = &p.blocks[b];
            for phi in &block.phis {
                let mut k = Wave::Plain;
                for (n, &a) in phi.args.iter().enumerate() {
                    let x = of(kind, Some(a));
                    k = match (k, x) {
                        _ if n == 0 => x,
                        (k, x) if k == x => k,
                        (Wave::Plain, m @ (Wave::Base | Wave::Prefix))
                        | (m @ (Wave::Base | Wave::Prefix), Wave::Plain) => m,
                        _ => Wave::Mixed,
                    };
                }
                put(kind, phi.value, k);
            }
            for (i, inst) in block.insts.iter().enumerate() {
                // inside a whole-wave section: what the simulation found each value to be
                if let Some((_, sec)) = sections[b].iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let k = match sec.shapes.get(&w) {
                            None => Wave::Mixed,
                            Some(&Shape::K(_)) => Wave::Plain,
                            Some(&Shape::Value(v)) => of(kind, Some(v)),
                            Some(&Shape::Masked(src, _, _)) => of(kind, Some(src)),
                            Some(&Shape::Active(op, src, mask, _)) => match of(kind, Some(src)) {
                                Wave::Plain | Wave::Base => Wave::Total(op),
                                // the first lane's own sum of a total is that total
                                Wave::Total(o) if o == op && first_mask(firsts, Some(mask)) => Wave::Total(op),
                                _ => Wave::Mixed,
                            },
                            Some(&Shape::Prefix(Op::AddU, src, mask, _, _)) => match of(kind, Some(src)) {
                                Wave::Plain | Wave::Base => Wave::Prefix,
                                Wave::Total(Op::AddU) if first_mask(firsts, Some(mask)) => Wave::Prefix,
                                _ => Wave::Mixed,
                            },
                            Some(_) => Wave::Mixed,
                        };
                        put(kind, w, k);
                    }
                    continue;
                }
                let name = inst.name();
                if name.starts_with("s_cbranch") {
                    continue; // with the block's exit, below
                }
                let (k, reserved) = match step(inst, kind, firsts, &numbers, check) {
                    Ok(r) => r,
                    Err(why) if check => return Err((inst.machine.offset, why)),
                    Err(_) => (Wave::Mixed, false),
                };
                // the same test as `Lower::inst`'s `effect`
                let effect = matches!(inst.fields, Fields::Exp { .. })
                    || matches!(inst.fields, Fields::Flat { .. }) && !name.starts_with("global_load_")
                    || name.contains("store")
                    || name.contains("atomic")
                    || matches!(inst.fields, Fields::Ds { .. })
                        && !(name.starts_with("ds_read")
                            || name.starts_with("ds_swizzle")
                            || name.contains("permute"));
                if check && effect && !reserved && first_mask(firsts, inst.read(Reg::S(EXEC))) {
                    return Err((inst.machine.offset, EFFECT));
                }
                let guarded = st.guards[b][i].is_some();
                for &(r, w) in &inst.writes {
                    let mut kw = match r {
                        // "some lane is counted" keeps the count's kind; any other SCC is one bit of data
                        Reg::Scc if !name.starts_with("s_bcnt1") => {
                            if wild(k) { Wave::Mixed } else { Wave::Plain }
                        }
                        _ => k,
                    };
                    // a guarded write leaves the old value in the lanes outside EXEC
                    if guarded
                        && matches!(r, Reg::V(_))
                        && kw == Wave::Plain
                        && matches!(of(kind, inst.read(r)), Wave::First | Wave::Total(_) | Wave::Prefix)
                        && !confined(w, st.guards[b][i])
                    {
                        kw = Wave::Mixed;
                    }
                    put(kind, w, kw);
                }
            }
            // a branch on "some lane is counted": fine where the structure made it the lane's
            // own bit (the mask is EXEC under a scalar condition)
            if check
                && let Some(last) = block.insts.last()
                && last.name().starts_with("s_cbranch_scc")
                && let Some(scc) = last.read(Reg::Scc)
                && wild(of(kind, Some(scc)))
            {
                let own = matches!(st.exits[b], LaneExit::Branch { when, .. }
                    if !st.bools.support(when).iter().any(|a| matches!(a, Atom::Uniform(v) if *v == scc)));
                if !own {
                    return Err((last.machine.offset, TOTAL));
                }
            }
        }
        Ok(())
    };
    let mut kind: HashMap<Value, Wave> = HashMap::new();
    let mut firsts: HashSet<Value> = HashSet::new();
    // to a fixpoint (values carried around loops), then once more to say what is wrong
    let mut settled = false;
    for _ in 0..16 {
        let before = (kind.clone(), firsts.len());
        pass(&mut kind, &mut firsts, false)?;
        if (&before.0, before.1) == (&kind, firsts.len()) {
            settled = true;
            break;
        }
    }
    if !settled {
        return Err((0, MIXED));
    }
    pass(&mut kind, &mut firsts, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_uniform_rejects_per_lane_accumulator() {
        let words = [
            0xbefe_04c1u32, // s_mov_b64 exec, -1
            0x7e02_02f2, // v_mov_b32 v1, 1.0
            (0x2b << 25) | (1 << 9) | 242, // v_fmac_f32 v0, 1.0, v1 (per-lane v0)
            (0x2b << 25) | (1 << 17) | (1 << 9) | 242, // v_fmac_f32 v1, 1.0, v1 (uniform v1)
            0xbf81_0000,
        ];
        let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let p = crate::ir::build(&bytes, true, 8).expect("ir");
        let st = crate::structure::structure(&p).expect("structure");
        let all = vec![true; p.blocks.len()];
        let uniform = lane_uniform(&p, &st, &all, false, &HashSet::new());
        let insts = &p.blocks[0].insts;
        let mov_i = insts.iter().position(|i| i.name() == "v_mov_b32").unwrap();
        let mov = &insts[mov_i];
        let fmac = &insts[mov_i + 1];
        let uniform_fmac = &insts[mov_i + 2];
        assert!(st.guards[0][mov_i..=mov_i + 2].iter().all(Option::is_none),
            "all three vector writes must be unguarded");
        assert_eq!(fmac.name(), "v_fmac_f32");
        assert_eq!(uniform_fmac.name(), "v_fmac_f32");
        assert!(fmac.read(Reg::V(0)).is_some(), "implicit accumulator read");
        let mov_value = mov.write(Reg::V(1)).unwrap();
        assert_eq!(fmac.read(Reg::V(1)), Some(mov_value));
        assert_eq!(uniform_fmac.read(Reg::V(1)), Some(mov_value));
        assert!(uniform.contains(&mov_value), "constant overwrite is uniform");
        assert!(!uniform.contains(&fmac.write(Reg::V(0)).unwrap()), "per-lane accumulator");
        assert!(uniform.contains(&uniform_fmac.write(Reg::V(1)).unwrap()), "uniform accumulator");
    }
}
