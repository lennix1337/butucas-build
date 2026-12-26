//! Control flow of the lowering: loop liveness and lane exit, loop entry and
//! iteration counts, block exits and edges, and the filling of phis at the end.
//! Block structure comes from `crate::structure`; no instruction decoding here.

use super::*;

impl<'a> Lower<'a> {
    /// With [`loop_lane_exit_mode`]: the lane's EXEC bit along the back edge from IR block `b` to the loop header `t`, as
    /// a value in the current block, when a wave with no lane having it can leave (see the switch). None when the
    /// switch is off or any of these fails: a compute program; no meeting of host waves; the header has an EXEC phi;
    /// no `s_barrier` in the loop; every way out of the loop is a lane's own branch whose condition, with what reaching
    /// its block says, implies the header's EXEC bit (so a lane without it never leaves, and what it would do in the
    /// passes left out is nothing: its vector instructions are guarded by the same bit).
    pub(super) fn loop_live(&mut self, t: usize, b: usize) -> Option<V> {
        // (no wave intrinsic in a query loop: its lanes are at candidates of their own)
        if loop_lane_exit_mode() == 0 || self.query_loops.heads.contains(&t) {
            return None;
        }
        match self.loop_live_why(t, b) {
            Ok(live) => {
                if crate::asked::diag_set("VICTORY_WAVE_WHY") {
                    super::super::wave_why!("LOOP-LANE-EXIT yes (loop at IR block {t})");
                }
                Some(live)
            }
            Err(why) => {
                if crate::asked::diag_set("VICTORY_WAVE_WHY") {
                    super::super::wave_why!("LOOP-LANE-EXIT no (loop at IR block {t}): {why}");
                }
                None
            }
        }
    }

    fn loop_live_why(&mut self, t: usize, b: usize) -> Result<V, &'static str> {
        if self.s.pixel || self.s.mesh.is_some() || self.s.threads.is_none() {
            return Err("not a compute program");
        }
        let (p, st) = (self.x.p, self.x.st);
        let at = p.blocks[t].preds.iter().position(|&q| q == b).ok_or("no back edge")?;
        let phi = p.blocks[t].phis.iter().find(|ph| ph.reg == Reg::S(EXEC)).ok_or("no EXEC phi at the header")?;
        let back = *st.phi_masks.get(&phi.value).and_then(|v| v.get(at)).ok_or("no lane bit along the back edge")?;
        let header = *st.masks.get(&phi.value).ok_or("no lane bit of the header's EXEC")?;
        // the natural loop: the blocks that reach the latch without passing the header
        let n = p.blocks.len();
        let mut inside = vec![false; n];
        inside[t] = true;
        let mut work = vec![b];
        while let Some(q) = work.pop() {
            if inside[q] {
                continue;
            }
            inside[q] = true;
            work.extend(p.blocks[q].preds.iter().copied());
        }
        // (a group barrier of the lowering inside the loop, of an exchange or a meeting of host waves, or
        // one the program holds: a wave that left would be missing there)
        if self.loop_barriers.get(&t) != Some(&self.s.barriers) {
            return Err("a group barrier in the loop");
        }
        for q in (0..n).filter(|&q| inside[q]) {
            if self.rpo[q] > self.rpo[b] {
                return Err("a block of the loop is lowered after its latch");
            }
            if p.blocks[q].insts.iter().any(|i| i.name() == "s_barrier") {
                return Err("a barrier in the loop");
            }
            let ways: Vec<(usize, bool)> = match st.exits[q] {
                LaneExit::Jump(to) => vec![(to, true)],
                LaneExit::Branch { taken, not_taken, .. } => vec![(taken, true), (not_taken, false)],
                LaneExit::End => vec![],
                LaneExit::Indirect => return Err("an indirect jump"),
            };
            for (to, is_taken) in ways {
                if inside[to] {
                    continue;
                }
                let LaneExit::Branch { when, .. } = st.exits[q] else {
                    return Err("a jump out of the loop");
                };
                if st.wide.contains(&q) || st.wave_scc.contains(&q) || st.load_skips.contains(&q) {
                    return Err("a wave-wide way out");
                }
                if loop_lane_exit_mode() == 1 && !st.edge_implies(q, when, is_taken, header) {
                    return Err("a way out a lane without its EXEC bit could take");
                }
            }
        }
        self.boolean(back, self.cur).map_err(|_| "the lane bit is not a value here")
    }

    /// With [`with_early_exits`]: for block `b`, whose early-out to the end of the program was
    /// left out and which goes on to `t`, whether some lane of the console wave is live at `t`
    /// (a wave operation: the wave is the same one for all its lanes). `None` where it cannot
    /// be said exactly: then the wave goes on, as without the exit.
    fn early_exit(&mut self, b: usize, t: usize) -> Option<V> {
        if !super::switches::early_exit_contains(b) || self.s.pixel || self.s.mesh.is_some() {
            return None;
        }
        let (p, st) = (self.x.p, self.x.st);
        // Everything every lane of the wave runs from here: no lane branch has taken lanes
        // away, and no group barrier is left for the waves that leave to be missed at.
        if st.reach[t] != Bool::TRUE || p.blocks.iter().any(|k| k.insts.iter().any(|i| i.name() == "s_barrier")) {
            return None;
        }
        // The lane's EXEC bit at the successor's entry is the guard of its first vector
        // instruction, unless EXEC is written first.
        let mut guard = None;
        for (i, inst) in p.blocks[t].insts.iter().enumerate() {
            if let Some(g) = st.guards[t][i] {
                guard = Some(g);
                break;
            }
            if inst.write(Reg::S(EXEC)).is_some() || inst.write(Reg::S(EXEC + 1)).is_some() {
                return None;
            }
        }
        let live = self.boolean(guard?, self.cur).ok()?;
        self.s.flags |= flags::WAVE_OPS;
        let i1t = self.s.t.i1;
        Some(self.s.op(self.cur, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[live]))
    }

    pub(super) fn exit(&mut self, b: usize) -> Result<(), Stop> {
        let offset = self.x.p.blocks[b]
            .insts
            .last()
            .map_or(self.x.p.blocks[b].offset, |i| i.machine.offset);
        let term = match self.x.st.exits[b] {
            LaneExit::Jump(t) if self.counters.contains_key(&t) && self.rpo[t] <= self.rpo[b] => {
                let mut ok = self.count_iteration(t, pred::IULT);
                if let Some(live) = self.loop_live(t, b) {
                    LANE_EXIT_APPLIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let i1t = self.s.t.i1;
                    let any = self.s.op(self.cur, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[live]);
                    self.s.flags |= flags::WAVE_OPS;
                    ok = self.s.m.bin(self.cur, Bin::And, ok, any);
                }
                let abort = self.abort_block();
                Term::CondBr(ok, self.block[t].expect("reachable"), abort)
            }
            LaneExit::Jump(t) => {
                let leave = self.early_exit(b, t);
                self.enter_loop(b, t, self.cur);
                match leave {
                    Some(live) => {
                        let gone = self.s.m.new_block();
                        self.s.m.terminate(gone, Term::Ret);
                        Term::CondBr(live, self.block[t].expect("reachable"), gone)
                    }
                    None => Term::Br(self.block[t].expect("reachable")),
                }
            }
            LaneExit::Branch {
                when,
                taken,
                not_taken,
            } => {
                // A negated condition branches the other way round.
                let (cond, taken, not_taken) = match self.x.st.bools.node(when) {
                    _ if self.x.st.load_skips.contains(&b) => {
                        // This straight-line region has only uniform constant
                        // loads and lane-local guarded writes. An empty host
                        // half can skip it without any observable difference.
                        let bit = self.boolean(when, self.cur).map_err(|w| unsupported(offset, w))?;
                        self.s.flags |= flags::WAVE_OPS;
                        let c = self.s.op(self.cur, "waveAllTrue", Attr::NoUnwind, self.s.t.i1, 114, &[bit]);
                        (c, taken, not_taken)
                    }
                    _ if self.x.st.wide.contains(&b) || self.x.st.wave_scc.contains(&b) => {
                        let c = self.wave_wide(b, when).map_err(|w| unsupported(offset, w))?;
                        (c, taken, not_taken)
                    }
                    Some((atom, Bool::TRUE, Bool::FALSE)) => {
                        let a = self
                            .atom(atom, self.cur)
                            .map_err(|w| unsupported(offset, w))?;
                        (a, not_taken, taken)
                    }
                    _ => {
                        let c = self
                            .boolean(when, self.cur)
                            .map_err(|w| unsupported(offset, w))?;
                        (c, taken, not_taken)
                    }
                };
                // A back edge is taken only below the iteration limit.
                let back =
                    |l: &Self, to: usize| l.counters.contains_key(&to) && l.rpo[to] <= l.rpo[b];
                // (No `xor` of a compare: a loop exit testing one hung the
                // AMD driver.)
                let cond = if back(self, taken) {
                    let ok = self.count_iteration(taken, pred::IULT);
                    self.s.m.bin(self.cur, Bin::And, cond, ok)
                } else if back(self, not_taken) {
                    let stop = self.count_iteration(not_taken, pred::IUGE);
                    self.s.m.bin(self.cur, Bin::Or, cond, stop)
                } else {
                    cond
                };
                // Critical edges get a block of their own, so loops have
                // dedicated exits and preheaders as DXC emits them.
                let (t, f) = (self.edge(b, taken), self.edge(b, not_taken));
                for (to, via) in [(taken, t), (not_taken, f)] {
                    if !back(self, to) {
                        // From an edge block, or from here.
                        let from = if Some(via) == self.block[to] {
                            self.cur
                        } else {
                            via
                        };
                        self.enter_loop(b, to, from);
                    }
                }
                Term::CondBr(cond, t, f)
            }
            LaneExit::End => {
                if self.s.pixel && !self.exported[b] && !self.has_done_export(b) {
                    // A lane leaving without its final export was killed.
                    let t = self.s.m.bool(true);
                    self.s
                        .op(self.cur, "discard", Attr::NoUnwind, self.s.t.void, 82, &[t]);
                }
                Term::Ret
            }
            LaneExit::Indirect => return Err(unsupported(offset, "an indirect jump")),
        };
        let _ = Exit::End;
        // (the exit's own code may have moved on to a new block: the halves of a console wave
        // meeting for a wave-wide branch, [`Self::meet`]; the edges out leave from there)
        self.tail[b] = Some(self.cur);
        self.s.m.terminate(self.cur, term);
        Ok(())
    }

    /// A forward edge into loop header `to` (from DXIL block `via`) starts
    /// its count at 0.
    fn enter_loop(&mut self, _from: usize, to: usize, via: usize) {
        if let Some((_, incoming)) = self.counters.get_mut(&to) {
            let z = self.s.m.i32(0);
            incoming.push((z, via));
        }
    }

    /// A back edge to header `to` (a back edge keeps its block, no
    /// critical-edge block): the count goes up; the result compares it with
    /// [`LOOP_LIMIT`] by `p` (below: go on; at or above: stop).
    fn count_iteration(&mut self, to: usize, p: u8) -> V {
        let c = self.cur;
        let (phi, _) = self.counters[&to];
        let one = self.s.m.i32(1);
        let next = self.s.m.bin(c, Bin::Add, phi, one);
        self.s.m.tag(phi, Tag::Counter);
        self.s.m.tag(next, Tag::Counter);
        // Per stage unless the switch names one: a loop that never meets its
        // exit (a count read from a buffer the host has not got yet, say)
        // runs to the limit in every lane. A million iterations a pixel
        // hung the GPU for seconds a draw until Windows reset it
        // (a textured pixel program, 2026-11-24).
        // shortcut: a pixel loop past 128 iterations, a vertex or mesh loop
        // past 256 or a compute loop past 4,096 is cut short. (They were
        // 1,024, 4,096 and 65,536: the opening cutscene then lost the card
        // 14-25 frames in, in a minimap or shadow mesh draw; with every
        // loop cut at 64 it ran 90 frames. Raise them again once shaders
        // stop reading data that is not there yet.)
        let limit = match super::super::loop_limit() {
            // (the walk's own cap bounds the query loop: [`Lower::ray_proceed`])
            _ if self.query_loops.capped.contains(&to) => u32::MAX,
            LOOP_LIMIT if self.s.pixel => 1 << 7,
            LOOP_LIMIT if self.s.mesh.is_some() || self.s.threads.is_none() => 1 << 8,
            LOOP_LIMIT => 1 << 12,
            named => named,
        };
        let limit = self.s.m.i32(limit);
        self.counters
            .get_mut(&to)
            .expect("header")
            .1
            .push((next, c));
        let over = self.s.m.cmp(c, p, next, limit);
        self.s.m.tag(over, Tag::Counter);
        over
    }

    /// The block a lane stopped by [`LOOP_LIMIT`] leaves through.
    pub(super) fn abort_block(&mut self) -> usize {
        if let Some(a) = self.abort {
            return a;
        }
        let a = self.s.m.new_block();
        if self.s.pixel {
            let t = self.s.m.bool(true);
            self.s
                .op(a, "discard", Attr::NoUnwind, self.s.t.void, 82, &[t]);
        }
        self.s.m.terminate(a, Term::Ret);
        self.s.m.aborts.push(a);
        self.abort = Some(a);
        a
    }

    /// The DXIL block a branch from IR block `from` to `to` goes to.
    pub(super) fn edge(&mut self, from: usize, to: usize) -> usize {
        let target = self.block[to].expect("reachable");
        let preds = self.x.p.blocks[to]
            .preds
            .iter()
            .filter(|&&q| self.block[q].is_some())
            .count();
        // Back edges stay as they are: the exiting block is the latch.
        if preds < 2 || self.rpo[to] <= self.rpo[from] {
            return target;
        }
        let e = self.s.m.new_block();
        self.s.m.terminate(e, Term::Br(target));
        self.edges.insert((from, to), e);
        e
    }

    pub(super) fn fill_phis(&mut self) -> Result<(), Stop> {
        let p = self.x.p;
        // Lane-mask joins first (what an edge brings may ask for more joins,
        // of masks and of numbers): each edge's mask as the structure
        // tracked it, a constant or a scalar-built one included.
        let st = self.x.st;
        while let Some((v, b, i)) = self.pending_masks.pop() {
            let phi = &p.blocks[b].phis[i];
            let offset = p.blocks[b].offset;
            let args = st
                .phi_masks
                .get(&phi.value)
                .ok_or_else(|| unsupported(offset, "a lane-mask join of an untracked mask"))?;
            let mut incoming = Vec::new();
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                let Some(qb) = self.tail[q] else { continue };
                let qb = self.edges.get(&(q, b)).copied().unwrap_or(qb);
                let x = self.boolean(args[n], qb).map_err(|w| unsupported(offset, w))?;
                incoming.push((x, qb));
            }
            self.s.m.set_phi(v, incoming);
        }
        // A join that only another join reads is read wherever that one is. Left
        // unmarked, a value without a DXIL form coming into it became zero without a
        // word (the looked-up tint of the material resolve programs, whose size
        // computation had no value, was zero in every lane that way).
        // shortcut: only with `VICTORY_STRICT_JOINS` set (the offline pack
        // listing sets it to count them): 40 programs that translate today
        // stop by name with it (vehicle paint pixel shaders at "the first
        // half of an interpolation", foliage mesh shaders); until those are
        // lowered they keep drawing with that zero.
        static STRICT: crate::asked::Memo<bool> = crate::asked::Memo::new();
        let strict = *STRICT.get(|| crate::asked::var_os("VICTORY_STRICT_JOINS").is_some());
        let mut work: Vec<Value> = if strict {
            self.read_phis.iter().copied().collect()
        } else {
            Vec::new()
        };
        while let Some(v) = work.pop() {
            let Some(&(b, i)) = self.phi_at.get(&v) else {
                continue;
            };
            for &a in &p.blocks[b].phis[i].args {
                if self.phi_at.contains_key(&a) && self.read_phis.insert(a) {
                    work.push(a);
                }
            }
        }
        for (v, b, i) in std::mem::take(&mut self.data_phis) {
            let phi = &p.blocks[b].phis[i];
            let bit = phi.reg == Reg::Scc;
            // A join of numbers with dead registers (`dead`): the paths that bring those
            // never read the result, so they bring zero. Not for a join that is itself a
            // lane mask (a ballot gives that one as data).
            let st = self.x.st;
            let numbers = !bit
                && !st.masks.contains_key(&phi.value)
                && !st.highs.contains_key(&phi.value)
                && phi
                    .args
                    .iter()
                    .any(|a| matches!(self.vals.get(a), Some(Val::I32(_))));
            let mut incoming = Vec::new();
            for (n, &q) in p.blocks[b].preds.iter().enumerate() {
                let Some(qb) = self.tail[q] else { continue };
                let qb = self.edges.get(&(q, b)).copied().unwrap_or(qb);
                let arg = phi.args[n];
                if self.read_phis.contains(&phi.value) && !self.vals.contains_key(&arg) {
                    let _ = self.lazy_barycentric(arg);
                    // A root parameter nothing read before the join (user
                    // data is loaded on first use, in the entry block).
                    if !self.vals.contains_key(&arg)
                        && let Some(&(param, dword)) = self.params.get(&arg)
                    {
                        let val = self.user(param, dword);
                        self.vals.insert(arg, val);
                    }
                }
                let x = match (self.vals.get(&arg).copied(), bit) {
                    (Some(Val::I32(x)), false) | (Some(Val::Bit(x)), true) => x,
                    (Some(Val::Missing(_)) | None, false)
                        if numbers && self.dead(arg, &mut Vec::new()) =>
                    {
                        self.s.m.i32(0)
                    }
                    // A lane mask joined with numbers (a traversal that keeps its lanes' masks on
                    // a stack with its node numbers): the mask comes as the number it is, the
                    // ballot of its lanes where it is written.
                    (Some(Val::Missing(_)) | None, false)
                        if self.read_phis.contains(&phi.value)
                            && self.mask_data == MaskData::Console
                            && (st.masks.contains_key(&arg) || st.highs.contains_key(&arg)) =>
                    {
                        match self.mask_dword(arg) {
                            Ok(x) => x,
                            Err(why) => return Err(Stop::Retry(phi.value, why)),
                        }
                    }
                    // SCC of a mask operation ("some lane is left") joined with a scalar test:
                    // the compiler branches around code that sets SCC and tests SCC after it,
                    // the skip bringing "no lane" along. As data it is "some lane of the wave
                    // has the bit" - right only if the wave took that skip together, as the
                    // console does: a lane that skipped alone would bring "some lane" where the
                    // console has the skipped code's SCC. So the branch must be one the wave
                    // takes together; else its region is named for `emit`'s retry to widen it.
                    (Some(Val::Missing(_)) | None, true)
                        if self.read_phis.contains(&phi.value)
                            && self.mask_data == MaskData::Console
                            && st.scc_some.contains_key(&arg) =>
                    {
                        let per_lane = !st.wide.contains(&q)
                            && matches!(st.exits[q], LaneExit::Branch { when, .. }
                                if !st.bools.support(when).iter().all(|a| matches!(a, Atom::Uniform(_))));
                        if per_lane {
                            for &other in p.blocks[b].preds.iter().filter(|&&o| o != q) {
                                need(other);
                            }
                            return Err(Stop::Retry(phi.value, LANE_MASK));
                        }
                        match self.scc_some(arg) {
                            Ok(x) => x,
                            Err(why) => return Err(Stop::Retry(phi.value, why)),
                        }
                    }
                    (Some(Val::Bit(_)), false) if self.read_phis.contains(&phi.value) => {
                        return Err(Stop::Retry(phi.value, "an SCC joined with SGPR values"));
                    }
                    (Some(Val::Missing(why)), _) if self.read_phis.contains(&phi.value) => {
                        return Err(Stop::Retry(phi.value, why));
                    }
                    _ if self.read_phis.contains(&phi.value) => {
                        return Err(Stop::Retry(phi.value, "a join of mismatched values"));
                    }
                    _ if bit => self.s.m.bool(false),
                    _ => self.s.m.i32(0),
                };
                incoming.push((x, qb));
            }
            self.s.m.set_phi(v, incoming);
        }
        for (phi, incoming) in std::mem::take(&mut self.counters).into_values() {
            self.s.m.set_phi(phi, incoming);
        }
        Ok(())
    }
}
