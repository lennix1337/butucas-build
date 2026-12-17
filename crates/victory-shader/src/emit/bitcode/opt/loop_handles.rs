//! A deliberately narrow LICM experiment: annotated, uniform heap handles
//! whose index comes from an already evaluated, literal-bound CBV row.
//! No memory read, lane operation, branch, phi, or descriptor is speculated.
use super::{Attr, Bin, Const, Module, Op, Term, V, successors};

/// `VICTORY_SHADER_LOOP_HANDLES=1` (default off): move mandatory uniform
/// heap-handle index chains out of natural loops; no speculative reads.
pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHADER_LOOP_HANDLES").is_some_and(|v| v == "1"))
}

impl Module {
    fn lh_call(&self, v: V, name: &str, opcode: u64, count: usize) -> Option<&[V]> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        let f = &self.funcs[*f as usize];
        (!f.body && f.name == name && f.attr == Some(if opcode == 59 { Attr::ReadOnly } else { Attr::ReadNone })
            && args.len() == count && self.int_k(args[0]) == Some((32, opcode)))
            .then_some(args.as_slice())
    }

    fn lh_fields(&self, v: V) -> Option<Vec<(u32, u64)>> {
        let V::Const(i) = v else { return None };
        let Const::Aggregate(fields) = &self.consts[i as usize].1 else { return None };
        fields.iter().map(|&i| self.int_k(V::Const(i))).collect()
    }

    // Prove uniformity independently of the createHandleFromHeap hint:
    // one statically bound CBV, one literal row and one integer component.
    // None of these instructions moves; their values must dominate insertion.
    fn lh_uniform_word(&self, v: V, available: &impl Fn(V) -> bool) -> bool {
        if self.int_k(v).is_some_and(|(w, _)| w == 32) { return true; }
        let V::Inst(i) = v else { return false };
        if !available(v) || self.int_bits(self.type_of(v)) != Some(32) { return false; }
        let Op::Extract(row, component) = self.insts[i as usize].op else { return false };
        if component >= 4 || !available(row) { return false; }
        let Some(load) = self.lh_call(row, "dx.op.cbufferLoadLegacy.i32", 59, 3) else { return false };
        let Some((32, row)) = self.int_k(load[2]) else { return false };
        if row >= 4096 || !available(load[1]) { return false; }
        let Some(annotate) = self.lh_call(load[1], "dx.op.annotateHandle", 216, 3) else { return false };
        let Some(props) = self.lh_fields(annotate[2]) else { return false };
        if props.len() != 2 || props[0] != (32, 13) || props[1].0 != 32
            || (row + 1) * 16 > props[1].1 || !available(annotate[1]) { return false; }
        let Some(binding) = self.lh_call(annotate[1], "dx.op.createHandleFromBinding", 217, 4) else { return false };
        let Some(fields) = self.lh_fields(binding[1]) else { return false };
        matches!(fields.as_slice(), [(32, lo), (32, hi), (32, _), (8, 2)] if lo == hi)
            && self.int_k(binding[2]) == Some((32, 0))
            && self.int_k(binding[3]) == Some((1, 0))
    }

    /// Return a topologically ordered set of original instructions to move.
    /// Only the exact integer index shape emitted for a clamped table handle
    /// qualifies (with or without the existing heap clamp); arithmetic must be local to the
    /// mandatory block or already dominate the insertion point.
    fn lh_plan(&self, root: u32, local: &impl Fn(V) -> bool, available: &impl Fn(V) -> bool) -> Option<Vec<u32>> {
        let annotation = self.lh_call(V::Inst(root), "dx.op.annotateHandle", 216, 3)?;
        let props = self.lh_fields(annotation[2])?;
        if props.len() != 2 || props.iter().any(|&(w, _)| w != 32) { return None; }
        let V::Inst(handle) = annotation[1] else { return None };
        if !local(annotation[1]) { return None; }
        let create = self.lh_call(annotation[1], "dx.op.createHandleFromHeap", 218, 4)?;
        if self.int_k(create[3]) != Some((1, 0)) || self.int_k(create[2]) != Some((1, 0)) { return None; }
        let (index, clamp) = if let Some(min) = self.lh_call(create[1], "dx.op.binary.i32", 40, 3) {
            if !matches!(self.int_k(min[2]), Some((32, _))) { return None; }
            let V::Inst(clamp) = create[1] else { return None };
            (min[1], Some(clamp))
        } else { (create[1], None) };
        let V::Inst(shift) = index else { return None };
        let Op::Bin(Bin::LShr, a, k) = self.insts[shift as usize].op else { return None };
        if self.int_k(k) != Some((32, 5)) { return None; }
        let V::Inst(add) = a else { return None };
        let Op::Bin(Bin::Add, x, y) = self.insts[add as usize].op else { return None };
        let word = if matches!(self.int_k(y), Some((32, _))) { x }
            else if matches!(self.int_k(x), Some((32, _))) { y } else { return None };
        if !self.lh_uniform_word(word, available) { return None; }
        let mut plan = Vec::new();
        for i in [add, shift].into_iter().chain(clamp).chain([handle, root]) {
            let v = V::Inst(i);
            if available(v) { continue; }
            if !local(v) { return None; }
            plan.push(i);
        }
        Some(plan)
    }

    pub(super) fn move_mandatory_loop_handles(&mut self) -> bool {
        if self.blocks.len() < 3 || self.blocks.len() > 4096 { return false; }
        // Refuse entire shaders with calls that can end lanes or unknown
        // callees. The narrow target uses only ordinary DXIL intrinsics.
        if self.funcs.iter().filter(|f| f.body).count() > 1
            || self.funcs.iter().any(|f| !f.body && (!f.name.starts_with("dx.op.")
            || ["discard", "abort", "demote", "terminate", "ignoreHit", "acceptHitAndEndSearch"].iter().any(|s| f.name.contains(*s)))) {
            return false;
        }
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut parent = vec![usize::MAX; n];
        for &b in &tree.order { for &c in &tree.children[b] { parent[c] = b; } }
        let dom = |a: usize, mut b: usize| {
            while b != usize::MAX { if a == b { return true; } b = parent[b]; }
            false
        };
        let mut defs = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order { for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) { defs[i as usize] = b; } }
        let mut changed = false;
        for &head in &tree.order {
            if head == 0 { continue; }
            let backs: Vec<_> = tree.preds[head].iter().copied().filter(|&b| dom(head, b)).collect();
            if backs.is_empty() { continue; }
            let outside: Vec<_> = tree.preds[head].iter().copied().filter(|&b| !dom(head, b)).collect();
            let [pre] = outside.as_slice() else { continue };
            let pre = *pre;
            if !matches!(self.blocks[pre].term, Some(Term::Br(h)) if h == head) { continue; }
            let mut members = vec![false; n];
            members[head] = true;
            let mut work = backs;
            let mut reducible = true;
            while let Some(b) = work.pop() {
                if members[b] { continue; }
                if !dom(head, b) { reducible = false; break; }
                members[b] = true;
                work.extend(tree.preds[b].iter().copied());
            }
            if !reducible || members[pre] { continue; }
            for &b in &tree.order {
                if !members[b] { continue; }
                let roots: Vec<_> = self.blocks[b].body.iter().copied().filter(|&i| self.lh_call(V::Inst(i), "dx.op.annotateHandle", 216, 3).is_some()).collect();
                if roots.is_empty() { continue; }
                // Least fixed point: only paths which MUST reach b in a
                // finite number of edges qualify. Exits and cycles avoiding
                // b never enter the set, including a zero-trip path.
                let mut good = vec![false; n];
                good[b] = true;
                let mut pending = vec![b];
                while let Some(next_good) = pending.pop() {
                    if next_good == head { continue; }
                    for &k in &tree.preds[next_good] {
                        if good[k] || !members[k] { continue; }
                        let next = successors(self.blocks[k].term);
                        if !next.is_empty() && next.iter().all(|&s| s != head && good[s]) {
                            good[k] = true;
                            pending.push(k);
                        }
                    }
                }
                if !good[head] { continue; }
                for root in roots {
                    let available = |v| matches!(v, V::Inst(i) if defs[i as usize] != usize::MAX && dom(defs[i as usize], pre));
                    let local = |v| matches!(v, V::Inst(i) if defs[i as usize] == b);
                    let Some(plan) = self.lh_plan(root, &local, &available) else { continue };
                    if plan.is_empty() || !plan.iter().all(|i| self.blocks[b].body.contains(i)) { continue; }
                    // Original SSA IDs, annotations, tags and origins stay.
                    // Their earlier definition dominates every original use.
                    self.blocks[b].body.retain(|i| !plan.contains(i));
                    for i in plan { defs[i as usize] = pre; self.blocks[pre].body.push(i); }
                    changed = true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn id(v: V) -> u32 {
        let V::Inst(i) = v else { panic!("expected instruction") }; i
    }

    #[test]
    fn loop_handles_move_only_mandatory_uniform_literal_cbv_shape() {
        // Each variation independently violates one requirement. The
        // positive case moves just five original IDs, not the CBV read.
        for case in 0..9 {
            let mut s = Shader::new(false);
            let entry = s.entry;
            let head = s.m.new_block();
            let body = s.m.new_block();
            let exit = s.m.new_block();
            let pre = s.m.new_block();
            let bind = [s.m.i32(0), s.m.i32(0), s.m.i32(0), s.m.i8(2)];
            let bind = s.m.aggregate(s.t.bind, &bind);
            let zero = s.m.i32(0);
            let f = s.m.bool(false);
            let h = s.op(entry, "createHandleFromBinding", Attr::ReadNone, s.t.handle, 217, &[bind, zero, f]);
            let cbv = s.annotate(entry, h, 13, 32);
            let row = s.m.i32(if case == 4 { 2 } else { 1 });
            let load = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[cbv, row]);
            let uniform = s.m.extract(entry, load, 0);
            let tid = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
            let cond = s.m.cmp(entry, super::super::pred::NE, tid, zero);
            s.m.terminate(entry, Term::Br(pre));
            s.m.terminate(pre, if case == 3 { Term::CondBr(cond, head, exit) } else { Term::Br(head) });
            s.m.terminate(head, if case == 1 { Term::CondBr(cond, body, exit) } else if case == 7 { Term::CondBr(cond, head, body) } else { Term::Br(body) });
            let c = s.m.i32(32);
            let add = s.m.bin(body, Bin::Add, if case == 2 { tid } else { uniform }, c);
            let shift = s.m.i32(if case == 5 { 4 } else { 5 });
            let index = s.m.bin(body, Bin::LShr, add, shift);
            let limit = s.m.i32(999);
            let clamped = if case == 8 { index } else { s.op(body, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[index, limit]) };
            let nu = s.m.bool(case == 6);
            let raw = s.op(body, "createHandleFromHeap", Attr::ReadNone, s.t.handle, 218, &[clamped, f, nu]);
            let handle = s.annotate(body, raw, 11, 0);
            s.m.terminate(body, Term::CondBr(cond, head, exit));
            s.m.terminate(exit, Term::Ret);
            let before = s.m.blocks[body].body.clone();
            let changed = s.m.move_mandatory_loop_handles();
            assert_eq!(changed, case == 0 || case == 8, "case {case}");
            if changed {
                let mut expected = vec![id(add), id(index)];
                if case != 8 { expected.push(id(clamped)); }
                expected.extend([id(raw), id(handle)]);
                assert_eq!(s.m.blocks[pre].body, expected);
                assert!(s.m.blocks[body].body.is_empty());
                assert!(s.m.blocks[entry].body.contains(&id(load)));
                assert!(!s.m.move_mandatory_loop_handles());
            } else {
                assert_eq!(s.m.blocks[body].body, before);
                assert!(s.m.blocks[pre].body.is_empty());
            }
        }
    }
}
