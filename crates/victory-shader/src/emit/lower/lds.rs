//! What a compute program's group memory needs of the order its lanes run in: which accesses no
//! other lane can meet, and where two host waves of one console wave have to meet.

use super::*;

// An intent repair, not a generic instruction rewrite. Only the externally
// identified direct containers/sites may elect a different initialization lane.
pub(in crate::emit) fn water_init_sites(digest: &[u8; 16]) -> &'static [usize] {
    if host_max_wave() != 32 { return &[] }
    // (the list is asked about this program, and the switch only if it is in it)
    if crate::asked::by_digest("emit.water_init", digest).is_empty() || !crate::asked::is_one("VICTORY_WATER_INIT") {
        return &[];
    }
    static SITES: crate::asked::Memo<HashMap<[u8; 16], Vec<usize>>> = crate::asked::Memo::new();
    // (of the whole list only this program's entries are used, asked above)
    let sites = crate::asked::covered(|| SITES.get(|| {
        let mut sites: HashMap<[u8; 16], Vec<usize>> = HashMap::new();
        for fact in crate::asked::list("emit.water_init") {
            let mut fields = fact.split_whitespace();
            let Some(digest) = fields.next().and_then(crate::asked::hex).and_then(|v| <[u8; 16]>::try_from(v).ok()) else { continue };
            let Some(site) = fields.next().and_then(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16).ok()) else { continue };
            if fields.next().is_none() && site % 4 == 0 {
                sites.entry(digest).or_default().push(site);
            }
        }
        for offsets in sites.values_mut() {
            offsets.sort_unstable();
            offsets.dedup();
        }
        sites
    }));
    sites.get(digest).map_or(&[], Vec::as_slice)
}

thread_local! {
    static WATER_INIT: std::cell::Cell<&'static [usize]> = const { std::cell::Cell::new(&[]) };
}

pub(in crate::emit) fn with_water_init<R>(sites: &'static [usize], f: impl FnOnce() -> R) -> R {
    struct Restore(&'static [usize]);
    impl Drop for Restore {
        fn drop(&mut self) {
            WATER_INIT.set(self.0);
        }
    }
    let _restore = Restore(WATER_INIT.replace(sites));
    f()
}

const WATER_INIT_SHAPE: Why = "selected water LDS initialization does not match its proved shape";
const WATER_INIT_MISSING: Why = "selected water LDS initialization site is missing";

pub(super) fn check_water_init_sites(p: &Program, counted: bool) -> Result<(), ShaderError> {
    for &offset in WATER_INIT.get() {
        if counted || !p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.machine.offset == offset && i.name() == "ds_write2_b32") {
            return Err(ShaderError::Unsupported { offset, what: WATER_INIT_MISSING });
        }
    }
    Ok(())
}

pub(super) fn check_water_init_seen(seen: &HashSet<usize>) -> Result<(), Stop> {
    for &offset in WATER_INIT.get() {
        if !seen.contains(&offset) {
            return Err(Stop::Fail(ShaderError::Unsupported { offset, what: WATER_INIT_MISSING }));
        }
    }
    Ok(())
}

fn plain_valu(v: &crate::gfx10::Valu) -> bool {
    v.abs == 0 && v.neg == 0 && v.neg_hi == 0 && !v.clamp && v.omod == 0 && v.sdwa.is_none() && v.dpp.is_none()
}

/// Verify the two literal stores, the thread-zero predicate (OR of the
/// two input coordinates), and the saved/restored precompare EXEC pair.
/// No VGPR writes or other instructions are changed by the repair.
fn water_init_mask(p: &Program, b: usize, i: usize) -> Option<(Value, Value)> {
    let body = &p.blocks.get(b)?.insts;
    let start = i.checked_sub(3)?;
    let [cmp, zero, ones, store, restore] = body.get(start..=i.checked_add(1)?)? else { return None };
    if !matches!(cmp.name(), "v_cmpx_eq_u32" | "v_cmpx_eq_i32") || store.name() != "ds_write2_b32" || restore.name() != "s_mov_b64" {
        return None;
    }
    let Fields::Valu(c) = &cmp.fields else { return None };
    if !plain_valu(c) { return None }
    let reg = match c.src.as_slice() {
        [Operand::Const(128), Operand::Vector { reg, dwords: 1 }]
        | [Operand::Vector { reg, dwords: 1 }, Operand::Const(128)] => *reg,
        _ => return None,
    };
    let tested = cmp.read(Reg::V(reg))?;
    let or = body[..start].iter().rev().find(|a| a.write(Reg::V(reg)) == Some(tested))?;
    let Fields::Valu(v) = &or.fields else { return None };
    if or.name() != "v_or_b32" || !plain_valu(v) { return None }
    let [Operand::Vector { reg: a, dwords: 1 }, Operand::Vector { reg: z, dwords: 1 }] = v.src.as_slice() else { return None };
    if !matches!((*a, *z), (0, 1) | (1, 0)) { return None }
    for r in [0, 1] {
        let r = Reg::V(r);
        if or.read(r)? != p.inputs.iter().find(|(reg, _)| *reg == r)?.1 { return None }
    }
    let Fields::Ds { dst: None, addr: Some(Operand::Vector { reg: addr, dwords: 1 }), data, offset0: 0, offset1: 1, gds: false } = &store.fields else { return None };
    let [Operand::Vector { reg: lo, dwords: 1 }, Operand::Vector { reg: hi, dwords: 1 }] = data.as_slice() else { return None };
    if addr != lo || lo == hi { return None }
    for (mov, r, literal) in [(zero, *lo, 128), (ones, *hi, 193)] {
        let Fields::Valu(v) = &mov.fields else { return None };
        if mov.name() != "v_mov_b32" || !plain_valu(v) || v.src.as_slice() != [Operand::Const(literal)]
            || v.dst != Some(Operand::Vector { reg: r, dwords: 1 }) || store.read(Reg::V(r))? != mov.write(Reg::V(r))? {
            return None;
        }
    }
    let Fields::Sop { dst: Some(Operand::Scalar { code: EXEC, dwords: 2 }), src, .. } = &restore.fields else { return None };
    let [Operand::Scalar { code: saved, dwords: 2 }] = src.as_slice() else { return None };
    let saved_hi = saved.checked_add(1)?;
    let saved_lo_value = restore.read(Reg::S(*saved))?;
    let saved_hi_value = restore.read(Reg::S(saved_hi))?;
    let save = body[..start].iter().rev().find(|a| a.write(Reg::S(*saved)) == Some(saved_lo_value))?;
    let Fields::Sop { src, .. } = &save.fields else { return None };
    let (lo, hi) = (cmp.read(Reg::S(EXEC))?, cmp.read(Reg::S(EXEC + 1))?);
    if save.name() != "s_mov_b64" || src.as_slice() != [Operand::Scalar { code: EXEC, dwords: 2 }]
        || save.write(Reg::S(saved_hi)) != Some(saved_hi_value)
        || save.read(Reg::S(EXEC)) != Some(lo) || save.read(Reg::S(EXEC + 1)) != Some(hi) {
        return None;
    }
    Some((lo, hi))
}

/// No loop on a path to the initialization: a dynamic loop-limit exit must
/// not leave only part of the group to reach the added rendezvous.
fn acyclic_before(p: &Program, b: usize) -> bool {
    let mut state = vec![0u8; p.blocks.len()];
    let mut work = vec![(b, false)];
    while let Some((b, leave)) = work.pop() {
        if leave {
            state[b] = 2;
        } else {
            match state[b] {
                1 => return false,
                2 => continue,
                _ => {}
            }
            state[b] = 1;
            work.push((b, true));
            work.extend(p.blocks[b].preds.iter().map(|&q| (q, false)));
        }
    }
    true
}

impl Lower<'_> {
    pub(super) fn water_init(&mut self, inst: &Inst, b: usize, i: usize) -> Result<bool, Why> {
        if !WATER_INIT.get().contains(&inst.machine.offset) { return Ok(false) }
        let (lo, hi) = water_init_mask(self.x.p, b, i).ok_or(WATER_INIT_SHAPE)?;
        let pre = self.x.st.mask_bits(lo, Some(hi)).ok_or("selected water LDS initialization has no tracked EXEC pair")?;
        let StageIo::Cs(cs) = self.x.native.io else { return Err(WATER_INIT_SHAPE) };
        if cs.threads != [8, 8, 1] || cs.lds_bytes() < 8 || !self.x.native.wave64 || host_max_wave() != 32 {
            return Err(WATER_INIT_SHAPE);
        }
        if !acyclic_before(self.x.p, b) { return Err("selected water LDS initialization follows a potentially divergent loop exit") }
        if !self.fixed.whole_blocks(self.x.st).is_some_and(|all| all.get(b) == Some(&true)) {
            need(b);
            return Err(DIVERGENT_MASK_EXCHANGE);
        }
        if self.s.wave_size != Some(32) || self.local || self.pairs.is_some() || !self.split_lds || super::meeting_mode() != 9 {
            return Err("selected water LDS initialization needs the split LDS host form");
        }
        let Some((slot, false, _)) = self.exchange.as_ref() else { return Err("selected water LDS initialization needs a private exchange pair") };
        let slot = *slot;
        let active = self.boolean(pre, self.cur)?;
        let c = self.cur;
        let i32t = self.s.t.i32;
        let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let ballot = self.s.op(c, "waveActiveBallot", Attr::NoUnwind, four, 116, &[active]);
        self.s.flags |= flags::WAVE_OPS;
        let mine = self.s.m.extract(c, ballot, 0);
        // The exchange's existing private pair is reserved outside guest LDS.
        // Write it with exactly one host lane per half, not identical racing stores.
        let pair = self.exchange_pair(slot);
        let (color, offset) = self.next_slots(firstlane_fuse());
        let pair = self.slots_of(c, pair, color, offset);
        let lane = self.console_lane();
        let five = self.s.m.i32(5);
        let half = self.s.m.bin(c, Bin::LShr, lane, five);
        let index = self.s.m.bin(c, Bin::Add, pair, half);
        let lds = self.s.lds();
        let own = self.s.m.element(c, lds, index);
        let first = self.s.op(c, "waveIsFirstLane", Attr::NoUnwind, self.s.t.i1, 110, &[]);
        let at = self.begin_guarded(Some(first));
        self.s.m.store(self.cur, own, mine);
        self.writes_exchange(color);
        self.end_guarded(at, &[]);
        let c = self.cur;
        self.group_sync(c);
        let one = self.s.m.i32(1);
        let index1 = self.s.m.bin(c, Bin::Add, pair, one);
        let p0 = self.s.m.element(c, lds, pair);
        let p1 = self.s.m.element(c, lds, index1);
        let lo = self.s.m.load(c, p0);
        let hi = self.s.m.load(c, p1);
        // Keep this barrier: it also orders guest memory before initialization.
        self.group_sync(c);
        let zero = self.s.m.i32(0);
        let k32 = self.s.m.i32(32);
        let low_first = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[lo]);
        let high_first = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[hi]);
        let high_first = self.s.m.bin(c, Bin::Add, high_first, k32);
        let low_nonempty = self.s.m.cmp(c, pred::NE, lo, zero);
        let leader = self.s.m.select(c, low_nonempty, low_first, high_first);
        let is_leader = self.s.m.cmp(c, pred::EQ, lane, leader);
        // Also require the original precompare predicate: with empty EXEC
        // the first-bit result is irrelevant and no lane may initialize.
        let elected = self.s.m.bin(c, Bin::And, active, is_leader);
        let at = self.begin_guarded(Some(elected));
        let p0 = self.s.m.element(self.cur, lds, zero);
        let p1 = self.s.m.element(self.cur, lds, one);
        let ones = self.s.m.i32(u32::MAX);
        self.s.m.store(self.cur, p0, zero);
        self.s.m.store(self.cur, p1, ones);
        self.end_guarded(at, &[]);
        // All 64 lanes arrive: the initialization is complete before any
        // following guest atomic or read (even if it is in a divergent region).
        self.group_sync(self.cur);
        self.water_init_seen.insert(inst.machine.offset);
        Ok(true)
    }
}

/// `VICTORY_LDS_MEET_ALL=1`: keep all cross-half LDS meetings in split wave64
/// shaders instead of omitting unordered accesses (fixes RT dark-area glow on
/// NVIDIA; ported from larpcity/larp#5531).
pub(in crate::emit) fn lds_meet_all_enabled() -> bool {
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_LDS_MEET_ALL"))
}

/// [`LdsOrder`] of `p`: the program cut at its `s_barrier`s into pieces joined by the edges
/// between blocks; an access is ordered when a plain write stands in a piece it can reach or
/// be reached from (or it is a plain write that can reach itself or another access).
pub(in crate::emit) fn lds_order(p: &crate::ir::Program, st: &Structured) -> LdsOrder {
    if lds_meet_all_enabled() {
        return LdsOrder::default();
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Read,
        Write,
        Atomic,
    }
    let n = st.exits.len().min(p.blocks.len());
    // pieces: per block, the barriers' places; piece k of block b lies after its k-th barrier
    let mut first = vec![0usize; n + 1];
    for b in 0..n {
        let barriers = p.blocks[b].insts.iter().filter(|i| i.name() == "s_barrier").count();
        first[b + 1] = first[b] + barriers + 1;
    }
    let pieces = first[n];
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); pieces];
    let mut accesses: Vec<Vec<(usize, usize, Kind)>> = vec![Vec::new(); pieces];
    for b in 0..n {
        let mut k = first[b];
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            let name = inst.name();
            if name == "s_barrier" {
                k += 1;
                continue;
            }
            if !matches!(inst.fields, Fields::Ds { gds: false, .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            let kind = if name.starts_with("ds_read") {
                Kind::Read
            } else if name.starts_with("ds_write") {
                Kind::Write
            } else {
                Kind::Atomic
            };
            accesses[k].push((b, i, kind));
        }
        let last = first[b + 1] - 1;
        let to: Vec<usize> = match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End => Vec::new(),
            // (anywhere: every access stays ordered)
            LaneExit::Indirect => return LdsOrder::default(),
        };
        succ[last].extend(to.into_iter().filter(|&t| t < n).map(|t| first[t]));
    }
    let mut pred: Vec<Vec<usize>> = vec![Vec::new(); pieces];
    for (a, s) in succ.iter().enumerate() {
        for &t in s {
            pred[t].push(a);
        }
    }
    // the pieces reachable from each (`next`) and reaching it, itself only on a cycle
    let reach = |edges: &Vec<Vec<usize>>, from: usize| -> Vec<bool> {
        let mut seen = vec![false; pieces];
        let mut stack = edges[from].clone();
        while let Some(x) = stack.pop() {
            if !seen[x] {
                seen[x] = true;
                stack.extend(edges[x].iter().copied());
            }
        }
        seen
    };
    let mut out = LdsOrder::default();
    for k in 0..pieces {
        if accesses[k].is_empty() {
            continue;
        }
        let (fwd, bwd) = (reach(&succ, k), reach(&pred, k));
        let near: Vec<&(usize, usize, Kind)> = (0..pieces)
            .filter(|&x| x == k || fwd[x] || bwd[x])
            .flat_map(|x| accesses[x].iter())
            .collect();
        let writes = near.iter().any(|a| a.2 == Kind::Write);
        let atomics = near.iter().any(|a| a.2 == Kind::Atomic);
        for &(b, i, kind) in &accesses[k] {
            let ordered = match kind {
                Kind::Read | Kind::Atomic => writes,
                Kind::Write => fwd[k] || near.iter().any(|a| (a.0, a.1) != (b, i)),
            };
            if !ordered {
                out.unordered.insert((b, i));
                if kind == Kind::Read && atomics {
                    out.unstable.insert((b, i));
                }
            }
        }
    }
    out
}

/// The LDS accesses (block, instruction) that one thread of the group makes, with no access
/// by another thread between the barriers around them: the lanes of the same console wave in
/// the other host wave have nothing to be ordered against, so they need no meeting. A block is
/// one thread's when every lane that enters it passes a compare of the thread number (the
/// group's `v0`, in a one-dimensional group) with an inline constant; the accesses of a
/// stretch of the program that no `s_barrier` cuts all have to be that one thread's.
/// (The thread-0 block of a reduction: read the total, write the cleared counter, wait.)
pub(in crate::emit) fn single_thread_lds(p: &Program, st: &Structured, threads: [u32; 3]) -> HashSet<(usize, usize)> {
    if threads[1] != 1 || threads[2] != 1 {
        return HashSet::new();
    }
    let Some(&(_, id)) = p.inputs.iter().find(|(r, _)| *r == Reg::V(0)) else {
        return HashSet::new();
    };
    // the compares of the thread number with an inline constant: the mask value, and which thread
    let mut is: HashMap<Value, u8> = HashMap::new();
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        let Fields::Valu(v) = &inst.fields else { continue };
        // (nor a byte select of it, which several threads of a group over 256 pass)
        if !matches!(inst.name(), "v_cmp_eq_u32" | "v_cmp_eq_i32") || !plain_valu(v) {
            continue;
        }
        let [a, b] = v.src.as_slice() else { continue };
        let k = match (a, b) {
            (&Operand::Const(k @ 128..=192), Operand::Vector { reg, .. })
            | (Operand::Vector { reg, .. }, &Operand::Const(k @ 128..=192))
                if inst.read(Reg::V(*reg)) == Some(id) =>
            {
                k
            }
            _ => continue,
        };
        if let Some(Operand::Scalar { code, .. }) = v.dst
            && let Some(m) = inst.write(Reg::S(code))
        {
            is.insert(m, k);
        }
    }
    if is.is_empty() {
        return HashSet::new();
    }
    // per block: the thread that runs it, if it is one
    let n = st.exits.len();
    let who: Vec<Option<u8>> = (0..n)
        .map(|b| {
            let ks: HashSet<u8> = is
                .iter()
                .filter(|(m, _)| st.bools.requires(st.reach[b], Atom::Lane(**m)))
                .map(|(_, k)| *k)
                .collect();
            if ks.len() == 1 { ks.into_iter().next() } else { None }
        })
        .collect();
    // stretches between barriers: nodes `b` (a block's start) and `b + n` (its end, a node of
    // its own only in a block with a barrier), joined along the edges between blocks
    let has_barrier: Vec<bool> = p.blocks.iter().map(|b| b.insts.iter().any(|i| i.name() == "s_barrier")).collect();
    let mut piece: Vec<usize> = (0..2 * n).collect();
    fn find(piece: &mut [usize], mut x: usize) -> usize {
        while piece[x] != x {
            piece[x] = piece[piece[x]];
            x = piece[x];
        }
        x
    }
    for b in 0..n {
        let end = if has_barrier[b] { b + n } else { b };
        piece[b + n] = end;
        let to = match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End => Vec::new(),
            LaneExit::Indirect => return HashSet::new(),
        };
        for t in to.into_iter().filter(|&t| t < n) {
            let (x, y) = (find(&mut piece, end), find(&mut piece, t));
            piece[x] = y;
        }
    }
    // per stretch: the one thread all its accesses are by, `None` once another comes
    let mut by: HashMap<usize, Option<u8>> = HashMap::new();
    let mut accesses: Vec<(usize, usize, usize)> = Vec::new();
    for (b, block) in p.blocks.iter().enumerate() {
        let barriers: Vec<usize> =
            block.insts.iter().enumerate().filter(|(_, i)| i.name() == "s_barrier").map(|(k, _)| k).collect();
        for (k, inst) in block.insts.iter().enumerate() {
            let name = inst.name();
            if !matches!(inst.fields, Fields::Ds { .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            let node = match (barriers.first(), barriers.last()) {
                (None, _) => b,
                (Some(&first), _) if k < first => b,
                (_, Some(&last)) if k > last => b + n,
                // (between two barriers of one block: not looked at)
                _ => return HashSet::new(),
            };
            let x = find(&mut piece, node);
            match by.get(&x) {
                None => {
                    by.insert(x, who[b]);
                }
                Some(&cur) if cur != who[b] => {
                    by.insert(x, None);
                }
                Some(_) => {}
            }
            accesses.push((b, k, x));
        }
    }
    accesses.into_iter().filter(|(_, _, x)| matches!(by.get(x), Some(Some(_)))).map(|(b, k, _)| (b, k)).collect()
}

/// `VICTORY_LDS_MIXED_GUARD=selected` checks only the externally selected
/// idle-LDS programs. `1` retains the unrestricted diagnostic policy.
fn mixed_guard() -> bool {
    static MODE: crate::asked::Memo<u8> = crate::asked::Memo::new();
    match *MODE.get(|| match crate::asked::var("VICTORY_LDS_MIXED_GUARD").as_deref() {
        Ok("1") => 2,
        Ok("selected") => 1,
        _ => 0,
    }) {
        2 => true,
        1 => is_idle_lds_reads(),
        _ => false,
    }
}

fn conflicts(read: bool, plain: bool, atomic: bool, mixed: bool) -> bool {
    read && (plain || atomic) || mixed && plain && atomic
}

/// there: before the exit of an all-lane block into a region with LDS accesses, and at the
/// start of an all-lane block entered from one. Accesses in all-lane blocks get their own
/// barrier as before. A read and a write inside one region (blocks joined without an
/// all-lane block between them) cannot be ordered there: refused. With the mixed guard,
/// the same holds for a plain write and an atomic.
/// shortcut: two plain writes in one region are taken not to hit the same dword from both halves.
pub(super) fn lds_meetings(
    p: &crate::ir::Program,
    st: &Structured,
    all: &[bool],
    unordered: &HashSet<(usize, usize)>,
) -> Option<Vec<(bool, bool)>> {
    lds_meetings_with_guard(p, st, all, unordered, mixed_guard())
}

fn lds_meetings_with_guard(
    p: &crate::ir::Program,
    st: &Structured,
    all: &[bool],
    unordered: &HashSet<(usize, usize)>,
    mixed: bool,
) -> Option<Vec<(bool, bool)>> {
    let n = st.exits.len();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    // regions: blocks not every lane runs, joined by the edges between them
    let mut region: Vec<usize> = (0..n).collect();
    fn find(region: &mut [usize], mut b: usize) -> usize {
        while region[b] != b {
            region[b] = region[region[b]];
            b = region[b];
        }
        b
    }
    for b in 0..n {
        for t in succ(b) {
            if !all[b] && !all[t] {
                let (x, y) = (find(&mut region, b), find(&mut region, t));
                region[x] = y;
            }
        }
    }
    // a plain store and an atomic cannot pass each other across the two host waves either
    let mut reads = vec![false; n];
    let mut plain = vec![false; n];
    let mut atomic = vec![false; n];
    for (b, block) in p.blocks.iter().enumerate().take(n) {
        if all[b] {
            continue;
        }
        let r = find(&mut region, b);
        for (k, i) in block.insts.iter().enumerate() {
            let name = i.name();
            if !matches!(i.fields, Fields::Ds { .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            if unordered.contains(&(b, k)) {
                continue; // (no meeting: [`LdsOrder`])
            }
            if name.starts_with("ds_read") {
                reads[r] = true;
            } else if name.starts_with("ds_write") {
                plain[r] = true;
            } else {
                atomic[r] = true;
            }
        }
    }
    if (0..n).any(|r| conflicts(reads[r], plain[r], atomic[r], mixed)) {
        return None;
    }
    let access = |r: usize| reads[r] || plain[r] || atomic[r];
    let mut meet = vec![(false, false); n];
    for b in 0..n {
        for t in succ(b) {
            if all[b] && !all[t] {
                let r = find(&mut region, t);
                meet[b].1 |= access(r);
            } else if !all[b] && all[t] {
                let r = find(&mut region, b);
                meet[t].0 |= access(r);
            }
        }
    }
    Some(meet)
}

/// For `VICTORY_WAVE_WHY`: the regions [`lds_meetings`] refuses, each as the byte offsets of the
/// blocks and the names of the LDS accesses in them that count.
pub(super) fn lds_conflicts(
    p: &crate::ir::Program,
    st: &Structured,
    all: &[bool],
    unordered: &HashSet<(usize, usize)>,
) -> Vec<String> {
    lds_conflicts_with_guard(p, st, all, unordered, mixed_guard())
}

fn lds_conflicts_with_guard(
    p: &crate::ir::Program,
    st: &Structured,
    all: &[bool],
    unordered: &HashSet<(usize, usize)>,
    mixed: bool,
) -> Vec<String> {
    let n = st.exits.len();
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let mut region: Vec<usize> = (0..n).collect();
    fn find(region: &mut [usize], mut b: usize) -> usize {
        while region[b] != b {
            region[b] = region[region[b]];
            b = region[b];
        }
        b
    }
    for b in 0..n {
        for t in succ(b) {
            if !all[b] && !all[t] {
                let (x, y) = (find(&mut region, b), find(&mut region, t));
                region[x] = y;
            }
        }
    }
    let mut seen: Vec<Vec<(usize, usize, &'static str, bool)>> = vec![Vec::new(); n];
    for (b, block) in p.blocks.iter().enumerate().take(n) {
        if all[b] {
            continue;
        }
        let r = find(&mut region, b);
        for (k, i) in block.insts.iter().enumerate() {
            let name = i.name();
            if !matches!(i.fields, Fields::Ds { .. }) || name.starts_with("ds_swizzle") || name.contains("permute") {
                continue;
            }
            if unordered.contains(&(b, k)) {
                continue;
            }
            seen[r].push((b, block.offset, name, name.starts_with("ds_read")));
        }
    }
    seen.iter()
        .enumerate()
        .filter(|(_, v)| {
            let read = v.iter().any(|a| a.3);
            let plain = v.iter().any(|a| a.2.starts_with("ds_write"));
            let atomic = v.iter().any(|a| !a.3 && !a.2.starts_with("ds_write"));
            conflicts(read, plain, atomic, mixed)
        })
        .map(|(r, v)| {
            let list: Vec<String> = v.iter().map(|a| format!("B{}@{:#x} {}", a.0, a.1, a.2)).collect();
            format!("region {r}: {}", list.join("; "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn water_init_matches_ssa_shape_and_requires_every_selected_site() {
        // Synthetic register choices, unrelated to the external title rules.
        let words = [
            0x3806_0101u32, // v_or_b32 v3, v1, v0
            0xBE84_047E, // s_mov_b64 s[4:5], exec
            0x7DA4_0680, // v_cmpx_eq_u32 exec, 0, v3
            0x7E08_0280, // v_mov_b32 v4, 0
            0x7E0A_02C1, // v_mov_b32 v5, -1
            0xD838_0100, 0x0005_0404, // ds_write2_b32 v4, v4, v5 offset1:1
            0xBEFE_0404, // s_mov_b64 exec, s[4:5]
            0xBF81_0000,
        ];
        let build = |words: &[u32]| {
            let bytes: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            crate::ir::build(&bytes, true, 8).expect("IR")
        };
        let p = build(&words);
        let (b, i) = p.blocks.iter().enumerate().find_map(|(b, block)| {
            block.insts.iter().position(|i| i.name() == "ds_write2_b32").map(|i| (b, i))
        }).expect("store");
        assert!(water_init_mask(&p, b, i).is_some());
        let mut wrong = words;
        wrong[4] = 0x7E0A_0281; // wrong constant
        assert!(water_init_mask(&build(&wrong), b, i).is_none());
        let mut wrong = words;
        wrong[7] = 0xBEFE_0406; // not the saved EXEC pair
        assert!(water_init_mask(&build(&wrong), b, i).is_none());
        with_water_init(&[20], || {
            assert!(check_water_init_sites(&p, false).is_ok());
            assert!(check_water_init_sites(&p, true).is_err());
            assert!(check_water_init_seen(&HashSet::new()).is_err());
            assert!(check_water_init_seen(&HashSet::from([20])).is_ok());
        });
        with_water_init(&[20, 24], || assert!(check_water_init_sites(&p, false).is_err()));
        assert!(acyclic_before(&p, b));
        let mut cyclic = p.clone();
        cyclic.blocks[b].preds.push(b);
        assert!(!acyclic_before(&cyclic, b));
        assert!(WATER_INIT.get().is_empty());
    }

    #[test]
    fn water_init_elects_one_preguard_lane_across_both_halves() {
        // Model the emitted first-bit selection, including empty EXEC and
        // a lane excluded by the thread-zero predicate in either half.
        for mask in [0, 1, 2, 1 << 31, 1 << 32, 1 << 63, 0x8000_0000_0000_0020, u64::MAX] {
            let lo = mask as u32;
            let hi = (mask >> 32) as u32;
            let first = if lo != 0 { lo.trailing_zeros() } else { 32 + hi.trailing_zeros() };
            let elected: Vec<_> = (0..64).filter(|&lane| mask & (1u64 << lane) != 0 && lane == first).collect();
            assert_eq!(elected.len(), usize::from(mask != 0));
            if mask != 0 { assert_eq!(elected[0], mask.trailing_zeros()); }
        }
    }

    #[test]
    fn mixed_plain_and_atomic_lds_needs_an_all_lane_meeting() {
        // a plain store followed by an atomic to the same address, in the
        // region where the two halves of a wave can run independently.
        let words = [
            0xD834_0000u32, 0x0000_0001, // ds_write_b32 v1, v0
            0xD800_0000, 0x0000_0001, // ds_add_u32 v1, v0
            0xBF81_0000, // s_endpgm
        ];
        let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let p = crate::ir::build(&code, true, 8).expect("ir::build");
        let st = crate::structure::structure(&p).expect("structure");
        let order = lds_order(&p, &st);
        assert!(order.unordered.is_empty());
        let all = vec![false; st.exits.len()];
        assert!(lds_meetings_with_guard(&p, &st, &all, &order.unordered, false).is_some());
        assert!(lds_conflicts_with_guard(&p, &st, &all, &order.unordered, false).is_empty());
        assert!(lds_meetings_with_guard(&p, &st, &all, &order.unordered, true).is_none());
        let conflicts = lds_conflicts_with_guard(&p, &st, &all, &order.unordered, true);
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].contains("ds_write_b32") && conflicts[0].contains("ds_add_u32"));
        let all = vec![true; st.exits.len()];
        assert!(lds_meetings_with_guard(&p, &st, &all, &order.unordered, true).is_some());
        assert!(lds_conflicts_with_guard(&p, &st, &all, &order.unordered, true).is_empty());
    }
}
