//! Exact per-lane projection of two mask-fill arms of a pixel coverage test.
//! The wave vote is only an optimization of a read-only image test: lanes
//! excluded from the test receive a literal bit. Their scalar temporary
//! state is dead before the next whole-quad region.
use super::*;
use crate::ir::VCC;

type Pair = (Value, Value);
fn pair(r: u8) -> Operand { Operand::Scalar { code: r, dwords: 2 } }
fn read(i: &Inst, r: u8) -> Option<Pair> {
    Some((i.read(Reg::S(r))?, i.read(Reg::S(r.checked_add(1)?))?))
}
fn write(i: &Inst, r: u8) -> Option<Pair> {
    Some((i.write(Reg::S(r))?, i.write(Reg::S(r.checked_add(1)?))?))
}
fn dst(i: &Inst) -> Option<u8> {
    let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), .. } = i.fields else { return None; };
    (code < 105 || matches!(code, EXEC | VCC)).then_some(code)
}
fn sop(i: &Inst, name: &str, d: u8, args: &[Operand]) -> bool {
    i.name() == name && matches!(&i.fields,
        Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. }
        if *code == d && src.as_slice() == args)
}
fn src_pair(i: &Inst, n: usize) -> Option<u8> {
    let Fields::Sop { src, .. } = &i.fields else { return None; };
    let Operand::Scalar { code, dwords: 2 } = *src.get(n)? else { return None; };
    (code < 105 || matches!(code, EXEC | VCC)).then_some(code)
}
fn edge(p: &Program, b: usize, q: usize, v: Pair) -> Option<Pair> {
    let bb = p.blocks.get(b)?;
    let at = bb.preds.iter().position(|&x| x == q)?;
    let one = |v| -> Option<Value> {
        match bb.phis.iter().find(|phi| phi.value == v) {
            Some(phi) => phi.args.get(at).copied(),
            None => Some(v),
        }
    };
    Some((one(v.0)?, one(v.1)?))
}
fn bits(st: &Structured, v: Pair) -> Option<Bool> { st.mask_bits(v.0, Some(v.1)) }
fn plain_cmp(i: &Inst, n: &str, d: u8, src: &[Operand]) -> bool {
    i.name() == n && matches!(&i.fields, Fields::Valu(v)
        if v.dst == Some(pair(d)) && v.src.as_slice() == src
        && v.carry.is_none() && v.dpp.is_none() && v.sdwa.is_none()
        && v.neg == 0 && v.abs == 0 && v.neg_hi == 0 && v.opsel == 0
        && v.opsel_hi == 0 && !v.clamp && v.omod == 0)
}
fn vg(r: u8) -> Operand { Operand::Vector { reg: r, dwords: 1 } }

#[derive(Clone)]
struct Arm {
    blocks: [usize; 5], // pre, vote, bypass, fill, body
    merge: usize,
    join: usize,
    fill_code: u8,
    result_code: u8,
    live: Pair,
    saved: Pair,
    fill_in: Pair,
    exec_out: Pair,
    vcc_out: Pair,
    bypass_out: Pair,
    literal: u8,
    scc: Value,
}

fn arm(p: &Program, native: &NativeProgram, st: &Structured, res: &Resources, b: usize) -> Option<Arm> {
    let vote = p.blocks.get(b)?;
    let [pre] = vote.preds.as_slice() else { return None; };
    let pre = *pre;
    let bb = p.blocks.get(pre)?;
    let Exit::Branch { taken: body, not_taken } = bb.exit else { return None; };
    if not_taken != b || bb.insts.last()?.name() != "s_cbranch_execz"
        || st.wide.contains(&pre) || st.wave_scc.contains(&pre) || st.load_skips.contains(&pre)
    { return None; }
    let save = bb.insts.get(bb.insts.len().checked_sub(2)?)?;
    let r = dst(save)?;
    if r >= 105 { return None; }
    let (literal, selected) = match bb.insts.as_slice() {
        [save0, _] if sop(save0, "s_and_saveexec_b64", r, &[pair(VCC)]) => (128, read(save0,VCC)?),
        [not, save0, _] if sop(not, "s_not_b64", r, &[pair(VCC)])
            && sop(save0, "s_and_saveexec_b64", r, &[pair(r)])
            && read(save0,r) == write(not,r) => (193, read(save0,r)?),
        _ => return None,
    };
    let saved = write(save,r)?;
    let e = write(save,EXEC)?;
    let original = read(save,EXEC)?;
    if read(bb.insts.last()?,EXEC) != Some(e) { return None; }
    let [complement, branch] = vote.insts.as_slice() else { return None; };
    if !sop(complement,"s_andn2_b64",r,&[pair(r),pair(EXEC)])
        || read(complement,r) != Some(saved) || read(complement,EXEC) != Some(e)
        || branch.name() != "s_cbranch_scc1"
    { return None; }
    let scc = complement.write(Reg::Scc)?;
    if branch.read(Reg::Scc) != Some(scc) { return None; }
    let rem = write(complement,r)?;
    let mut proof = st.bools.clone();
    let s = bits(st,saved)?;
    let em = bits(st,e)?;
    let rm = bits(st,rem)?;
    let sel = bits(st,selected)?;
    let old = bits(st,original)?;
    let intersect = proof.and(s,sel);
    let not_e = proof.not(em);
    let rest = proof.and(s,not_e);
    if !proof.implies(old,s) || !proof.implies(s,old)
        || !proof.implies(em,intersect) || !proof.implies(intersect,em)
        || !proof.implies(rm,rest) || !proof.implies(rest,rm)
        || st.scc_some.get(&scc) != Some(&rm) || proof.overflowed()
    { return None; }
    let Exit::Branch { taken: fill, not_taken: bypass } = vote.exit else { return None; };
    let fb = p.blocks.get(fill)?;
    let kb = p.blocks.get(bypass)?;
    let lb = p.blocks.get(body)?;
    let [set_fill] = fb.insts.as_slice() else { return None; };
    let set_bypass = kb.insts.first()?;
    if kb.insts.len() > 2 || (kb.insts.len() == 2 && kb.insts[1].name() != "s_branch") { return None; }
    let f = dst(set_fill)?;
    let result = dst(set_bypass)?;
    if f >= 105 || result >= 105 || [r,f,result].iter().any(|&x|
        [r,f,result].iter().filter(|&&y| x.abs_diff(y) < 2).count() != 1)
        || !sop(set_fill,"s_mov_b64",f,&[Operand::Const(literal)])
        || !sop(set_bypass,"s_mov_b64",result,&[Operand::Const(literal)])
        || fb.preds.as_slice() != [b] || kb.preds.as_slice() != [b]
        || fb.exit != Exit::Jump(body) || lb.preds.len() != 2
        || !lb.preds.contains(&pre) || !lb.preds.contains(&fill)
    { return None; }
    let Exit::Jump(join) = kb.exit else { return None; };
    let Exit::Jump(merge) = lb.exit else { return None; };
    // The image test has no derivative, wave, scalar data-dependent or
    // writable memory operation. Only the resource descriptor load is scalar.
    let xs = if lb.insts.last()?.name() == "s_branch" {
        &lb.insts[..lb.insts.len()-1]
    } else { lb.insts.as_slice() };
    let [load, restore, narrow, image, widen, nz, ge, both] = xs else { return None; };
    if !sop(restore,"s_mov_b64",EXEC,&[pair(r)]) { return None; }
    let body_r = read(restore,r)?;
    if edge(p,body,pre,body_r) != Some(saved) || edge(p,body,fill,body_r) != Some(rem)
        || !sop(narrow,"s_and_saveexec_b64",r,&[pair(src_pair(narrow,0)?)])
        || read(narrow,EXEC) != write(restore,EXEC)
    { return None; }
    let live_reg = src_pair(narrow,0)?;
    if live_reg >= 105 || [r,f,result].iter().any(|&x| x.abs_diff(live_reg)<2) { return None; }
    let live = read(narrow,live_reg)?;
    if !proof.implies(bits(st,live)?,s) || proof.overflowed() { return None; }
    if !sop(widen,"s_or_saveexec_b64",result,&[pair(r)])
        || read(widen,r) != write(narrow,r) || read(widen,EXEC) != write(narrow,EXEC)
    { return None; }
    let exec_out = write(widen,EXEC)?;
    let Fields::Smem { data: Some(Operand::Scalar { code: descriptor, dwords: 8 }),
        base: Operand::Scalar { code: root_reg, dwords: 2 }, offset,
        soffset: Operand::Scalar { code: NULL, .. }, .. } = load.fields else { return None; };
    if load.name() != "s_load_dwordx8" || descriptor > 98 || root_reg != result || offset < 0
        || [r,f,result,live_reg].iter().any(|&x| x < descriptor + 8 && descriptor < x + 2)
    { return None; }
    let Fields::Image { data: Operand::Vector { reg: value, dwords: 1 }, rsrc,
        sampler: None, dmask: 1, tfe: false, lwe: false, ref addr, .. } = image.fields else { return None; };
    if image.name() != "image_load" || rsrc != (Operand::Scalar { code: descriptor, dwords: 8 })
        || addr.is_empty() || !addr.iter().all(|x| matches!(x, Operand::Vector { .. }))
        || read(image,EXEC) != write(narrow,EXEC)
        || (0..8).any(|k| load.write(Reg::S(descriptor+k)).is_none()
            || image.read(Reg::S(descriptor+k)) != load.write(Reg::S(descriptor+k)))
    { return None; }
    // Both entries to this load must use the same table root; the fill
    // arm changes only the constant, not a descriptor address.
    let root_pair = read(load,root_reg)?;
    if edge(p,body,pre,root_pair) != edge(p,body,fill,root_pair) { return None; }
    let li = lb.insts.iter().position(|i| std::ptr::eq(i,load))?;
    let ii = lb.insts.iter().position(|i| std::ptr::eq(i,image))?;
    let site = (body,li);
    let address = res.scalar.iter().find(|(s,_)| *s == site)?.1;
    let root = native.layout.get(address.param)?;
    if root.root != RootType::Table || address.dynamic.is_some() || address.second.is_some()
        || address.offset != u32::try_from(offset).ok()? || address.offset % 4 != 0
    { return None; }
    let mut used = native.used.iter().filter(|u| u.root == RootType::Table
        && u.user_data == root.user_data && u.table_offset_dwords == address.offset / 4);
    let u = used.next()?;
    if used.next().is_some() || u.kind != ResourceType::Srv || u.dwords != 8 { return None; }
    let d = res.descriptors.iter().find(|d| d.site == (body,ii) && d.role == Role::Resource)?;
    if d.source != (Source::Loaded { load: site, first: 0 })
        || res.waterfall.loads.contains(&site) || res.restored_lanes.contains_key(&(body,ii))
        || res.lane_copied.contains(&site)
    { return None; }
    let Fields::Valu(g) = &ge.fields else { return None; };
    let [a, Operand::Vector { reg: other, dwords: 1 }] = g.src.as_slice() else { return None; };
    if *a != vg(value)
        || !plain_cmp(nz,"v_cmp_neq_f32",VCC,&[Operand::Const(128),vg(value)])
        || !plain_cmp(ge,"v_cmp_ge_f32",result,&[vg(value),vg(*other)])
        || read(nz,EXEC) != Some(exec_out) || read(ge,EXEC) != Some(exec_out)
        || image.write(Reg::V(value)).is_none()
        || nz.read(Reg::V(value)) != image.write(Reg::V(value))
        || ge.read(Reg::V(value)) != image.write(Reg::V(value))
        || !sop(both,"s_and_b64",VCC,&[pair(VCC),pair(result)])
        || read(both,VCC) != write(nz,VCC) || read(both,result) != write(ge,result)
        || res.waterfall.compares.iter().any(|&(q,_)| q == body)
        || res.restored_lanes.keys().any(|&(q,_)| q == body)
    { return None; }
    let merge_block = p.blocks.get(merge)?;
    let [outside, inside, union] = merge_block.insts.as_slice() else { return None; };
    let temp = dst(inside)?;
    if temp != r || !sop(outside,"s_andn2_b64",result,&[pair(f),pair(EXEC)])
        || !sop(inside,"s_and_b64",temp,&[pair(VCC),pair(EXEC)])
        || !sop(union,"s_or_b64",result,&[pair(result),pair(temp)])
        || read(union,result) != write(outside,result) || read(union,temp) != write(inside,temp)
        || read(outside,EXEC) != read(inside,EXEC)
        || edge(p,merge,body,read(outside,EXEC)?) != Some(exec_out)
        || edge(p,merge,body,read(inside,VCC)?) != write(both,VCC)
        || merge_block.exit != Exit::Jump(join)
    { return None; }
    let fill_in = edge(p,merge,body,read(outside,f)?)?;
    if edge(p,body,fill,fill_in) != write(set_fill,f) { return None; }
    // On the direct EXECZ edge the fill value is arbitrary, but the
    // restored EXEC is S, so its contribution is outside S and thus L.
    Some(Arm { blocks:[pre,b,bypass,fill,body],merge,join,fill_code:f,
        result_code:result, live,saved,fill_in,exec_out,vcc_out:write(both,VCC)?,
        bypass_out:write(set_bypass,result)?,literal,scc })
}

/// Reject every scalar result/phi of the split region that is read outside
/// that region before the identical live mask is restored. Vector results
/// are identical per lane (the only vector write is the guarded image load).
fn scalar_dead(p: &Program, region: &HashSet<usize>, join: usize, clip_i: usize) -> bool {
    let mut tainted = HashSet::new();
    for &b in region {
        for i in &p.blocks[b].insts {
            tainted.extend(i.writes.iter().filter_map(|&(r,v)| (!matches!(r,Reg::V(_))).then_some(v)));
        }
    }
    // The first instruction of the join negates the possibly different
    // bits outside L. The clip itself defines a mask equal on every bit.
    tainted.extend(p.blocks[join].insts[..clip_i].iter().flat_map(|i|
        i.writes.iter().filter_map(|&(r,v)| (!matches!(r,Reg::V(_))).then_some(v))));
    let mut changed = true;
    while changed {
        changed = false;
        for bb in &p.blocks {
            for phi in &bb.phis {
                if phi.args.iter().any(|a| tainted.contains(a)) {
                    changed |= tainted.insert(phi.value);
                }
            }
        }
    }
    p.blocks.iter().enumerate().all(|(b,bb)| bb.insts.iter().enumerate().all(|(i,inst)|
        region.contains(&b) || b == join && i <= clip_i
        || inst.reads.iter().all(|&(_,v)| !tainted.contains(&v))))
}

pub(in crate::emit) fn mask_fill_scc<'p>(p: &'p Program,native: &NativeProgram,st: &Structured,res: &Resources) -> Option<[&'p Inst;2]> {
    if native.stage != HwStage::Ps || !native.wave64 || !p.wave64 || !p.graphics
        || st.wave_scc.len() != 2 || !st.wide.is_empty() || !st.load_skips.is_empty()
    { return None; }
    let mut votes = st.wave_scc.iter().copied();
    let a = arm(p,native,st,res,votes.next()?)?;
    let c = arm(p,native,st,res,votes.next()?)?;
    if a.merge != c.merge || a.join != c.join || a.fill_code != c.fill_code
        || a.result_code != c.result_code || a.live != c.live || a.literal == c.literal
    { return None; }
    let mut region = HashSet::new();
    for b in a.blocks.into_iter().chain(c.blocks) {
        if !region.insert(b) { return None; }
    }
    if !region.insert(a.merge) || region.contains(&a.join) { return None; }
    // Check the remaining raw branch users, not only wave_scc membership:
    // with_per_lane must not reclassify a third vote or scalar SCC use.
    for (b,bb) in p.blocks.iter().enumerate() {
        if region.contains(&b) && bb.insts.iter().any(|i| crate::emit::sites::Synthetic::of(&i.machine).is_some()) {
            return None;
        }
        for i in &bb.insts {
            if matches!(i.fields,Fields::Sopp { .. })
                && i.read(Reg::Scc).is_some_and(|v| st.scc_some.contains_key(&v))
                && !((b == a.blocks[1] && i.read(Reg::Scc) == Some(a.scc))
                    || (b == c.blocks[1] && i.read(Reg::Scc) == Some(c.scc))) { return None; }
            if i.read(Reg::Scc).is_some_and(|v| v==a.scc || v==c.scc)
                && !(i.name()=="s_cbranch_scc1" && st.wave_scc.contains(&b)) { return None; }
        }
        if bb.phis.iter().any(|phi| phi.args.contains(&a.scc) || phi.args.contains(&c.scc)) { return None; }
    }
    let join = p.blocks.get(a.join)?;
    if join.preds.len()!=3 || !join.preds.contains(&a.merge)
        || !join.preds.contains(&a.blocks[2]) || !join.preds.contains(&c.blocks[2])
    { return None; }
    let [not, clip, wqm, branch] = join.insts.as_slice() else { return None; };
    let n = dst(not)?;
    let live_reg = dst(clip)?;
    if n>=105 || live_reg>=105 || !sop(not,"s_not_b64",n,&[pair(a.result_code)])
        || !sop(clip,"s_andn2_b64",live_reg,&[pair(live_reg),pair(n)])
        || read(clip,n)!=write(not,n) || read(clip,live_reg)!=Some(a.live)
        || !sop(wqm,"s_wqm_b64",EXEC,&[pair(live_reg)])
        || read(wqm,live_reg)!=write(clip,live_reg)
        || branch.name()!="s_cbranch_execz" || read(branch,EXEC)!=write(wqm,EXEC)
    { return None; }
    let mask = read(not,a.result_code)?;
    let union = p.blocks[a.merge].insts.last()?;
    if edge(p,a.join,a.merge,mask)!=write(union,a.result_code)
        || edge(p,a.join,a.blocks[2],mask)!=Some(a.bypass_out)
        || edge(p,a.join,c.blocks[2],mask)!=Some(c.bypass_out)
    { return None; }
    // In both arms S contains L; the only observation of the mask is
    // L & result. The next WQM sees that exact same L on every lane.
    let mut proof=st.bools.clone();
    let l=bits(st,a.live)?;
    if !proof.implies(l,bits(st,a.saved)?) || !proof.implies(l,bits(st,c.saved)?)
        || proof.overflowed() || !scalar_dead(p,&region,a.join,1)
    { return None; }
    // Require the actual result of the body to reach the merge; avoid
    // silently accepting a changed phi or a different saved EXEC pair.
    for arm in [&a,&c] {
        let m=&p.blocks[arm.merge];
        let outside=&m.insts[0];
        let inside=&m.insts[1];
        let q=arm.blocks[4];
        if edge(p,arm.merge,q,read(outside,arm.fill_code)?)!=Some(arm.fill_in)
            || edge(p,arm.merge,q,read(inside,VCC)?)!=Some(arm.vcc_out)
            || edge(p,arm.merge,q,read(inside,EXEC)?)!=Some(arm.exec_out) { return None; }
    }
    if region.iter().any(|&b| p.blocks[b].insts.iter().any(|i|
        i.write(Reg::S(live_reg)).is_some() || i.write(Reg::S(live_reg+1)).is_some())) { return None; }
    Some([p.blocks[a.blocks[1]].insts.last()?,p.blocks[c.blocks[1]].insts.last()?])
}
