//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand. Float arithmetic is
//!   left alone: `x + 0.0` and `x * 1.0` are not `x` for every `x`.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//!
//! Which passes run is `emit::shader_opt()` (`VICTORY_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.
//!
//! Two more passes are not in that set but in `emit::shader_hot()`
//! (`VICTORY_SHADER_HOT`), off unless asked for, also part of the key:
//!
//! - [`HOIST`]: heap handles (and what their index is made of) that blocks
//!   neither of which dominates the other make again, made once at the lowest
//!   block that dominates them all and that every path leaves through one of
//!   them (so no path makes one it would not have made).
//! - [`TRAIL`]: the group barrier that ends an exchange between the two host
//!   waves of a console wave64 program (the slots are free to write again) is
//!   left out where another barrier follows in the block before the next write
//!   of the same slots.
//! - [`SELECTS`] and [`RUNS`]: a run of stores to shared memory (clearing it, say)
//!   with a group barrier between each two is a run of stores of constants to
//!   constant dwords once what a branch taken says is carried through the selects
//!   that were made before it ([`SELECTS`]); the barriers between stores that
//!   cannot make each other's result depend on their order are left out
//!   ([`RUNS`]).
//! - [`GUARDS`]: a select whose uses all reach the same arm of another select
//!   on its condition through pure arithmetic gives that arm. A register's old
//!   value still stays wherever memory, control flow or another lane can read it.
//! - [`VOTES`]: a literal-false `waveAnyTrue` becomes false. Ordinary folding then
//!   removes an impossible backedge without moving the body or changing its effects.

use crate::fast::Map as HashMap;

use super::{
    Attr, Bin, Cast, Const, Exchange, Func, Inst, MdDef, Module, Op, Term, Ty, TypeDef, V,
    for_each_operand, pred, successors,
};

mod exact;
mod pair_eq;
mod loop_handles;

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// Not a pass over the module either: the lowering reads the dwords of one
/// console load (`s_buffer_load_dwordx2` to `x16` from an SRV, a
/// `global_load_dwordx2` to `x4`) by one call for every four of them, not
/// by a call each (`lower.rs`, `raw_dwords`). The same bytes are read.
/// From fxceless/victory-fork c36971b2. On an RX 7900 XTX it is worth nothing:
/// the yard's frame replayed turn by turn, dispatches and draws 18.47 -> 18.45
/// ms (12 loops) and 18.23 -> 18.16 (5 loops): the driver joins the loads.
pub const WIDE: u32 = 64;
/// The passes over the module.
pub const MODULE: u32 = DEAD | FOLD | REUSE | FACTS | LOADS;
/// Not in [`ALL`] (`VICTORY_SHADER_HOT` asks for it, `emit::hot`): a handle made
/// in blocks that do not dominate each other is made once, above them.
pub const HOIST: u32 = 128;
/// Not in [`ALL`] (`VICTORY_SHADER_HOT`, `emit::hot`): barriers that end an exchange
/// of the host waves, where another follows before the slots are written again.
pub const TRAIL: u32 = 256;
/// Not in [`ALL`] (`VICTORY_SHADER_HOT`, `emit::hot`): with [`FACTS`], what a branch taken says
/// of its condition reaches the select that was made with it before the branch (in a block
/// where the condition is known, the select's operand is the arm that the condition picks).
pub const SELECTS: u32 = 512;
/// Not in [`ALL`] (`VICTORY_SHADER_HOT`, `emit::hot`): a group barrier between stores to
/// shared memory that all write constants to constant dwords (the same value where two hit the
/// same dword) and nothing else touches shared memory between the barriers around is left out.
pub const RUNS: u32 = 1024;
/// Not in [`ALL`] (`VICTORY_SHADER_HOT`): a select observed only through pure
/// arithmetic under one value of its condition gives that condition's arm.
pub const GUARDS: u32 = 2048;
/// Not in [`ALL`] (`VICTORY_SHADER_HOT`): fold only the exact DXIL
/// `waveAnyTrue(i32 113, i1 false)` declaration and its constant result.
pub const VOTES: u32 = 4096;
/// Opt-in: fold only branches with identical destinations or empty private diamonds.
pub const CFG: u32 = 8192;
/// Opt-in exact integer idioms and nonwrapping raw reads adapted from VODKA.
pub const EXACT: u32 = 16384;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST | WIDE;
/// The passes that run when nothing says which: every one but [`WIDE`],
/// which no card has shown a gain for yet (`VICTORY_SHADER_OPT=127` asks
/// for it).
pub const DEFAULT: u32 = ALL & !WIDE;

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A rasterizer ordered view.
    pub rovs: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
}

/// What makes two instructions without an effect the same value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Bin(u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    Gep(Ty, V, Vec<V>),
    Load(V),
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// Predicate for `b p' a` with the same truth value as `a p b`.
/// In floating comparisons the ordered/unordered bit is unchanged: even
/// with NaNs or signed zero the comparison's one-bit result is symmetric
/// under this reversal. This is only a CSE key, never a new instruction.
fn reversed_compare(p: u8) -> Option<u8> {
    Some(match p {
        pred::FALSE | pred::OEQ | pred::ONE | pred::ORD | pred::UNO
        | pred::UEQ | pred::UNE | pred::TRUE | pred::EQ | pred::NE => p,
        pred::OGT => pred::OLT,
        pred::OLT => pred::OGT,
        pred::OGE => pred::OLE,
        pred::OLE => pred::OGE,
        pred::UGT => pred::ULT,
        pred::ULT => pred::UGT,
        pred::UGE => pred::ULE,
        pred::ULE => pred::UGE,
        pred::IUGT => pred::IULT,
        pred::IULT => pred::IUGT,
        pred::IUGE => pred::IULE,
        pred::IULE => pred::IUGE,
        pred::SGT => pred::SLT,
        pred::SLT => pred::SGT,
        pred::SGE => pred::SLE,
        pred::SLE => pred::SGE,
        _ => return None,
    })
}

/// What holds in the block being walked: values that are a known bit there,
/// and comparisons (by their operands) with a known outcome.
#[derive(Default)]
struct Facts {
    bits: HashMap<V, bool>,
    compares: HashMap<(u8, V, V), bool>,
}

/// The facts a block added, to forget when its part of the tree is done.
#[derive(Default)]
struct Learned {
    bits: Vec<V>,
    compares: Vec<(u8, V, V)>,
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
pub(super) fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

/// What an instruction does to shared memory ([`RUNS`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lds {
    /// A group barrier that waits and fences shared memory.
    Barrier,
    /// Nothing.
    Nothing,
    /// A store: the dword and the value, when constants.
    Store(Option<u64>, Option<u64>),
    /// A read, an atomic, a store that is not to shared memory by a constant gep.
    Other,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one).
    pub(crate) fn optimise(&mut self, passes: u32) {
        let mut passes = passes;
        if passes & EXACT != 0 {
            passes |= FOLD | DEAD;
            self.exact_bitfields();
        }
        if passes & (SELECTS | GUARDS) != 0 {
            // (what the facts fold is folded further, and what is left is dropped)
            passes |= FACTS | FOLD | DEAD;
        }
        if passes & VOTES != 0 {
            passes |= FOLD | DEAD;
        }
        if passes & (FOLD | DEAD) == (FOLD | DEAD) && pair_eq::enabled() {
            self.split_packed_pair_eq();
        }
        if passes & (FOLD | REUSE | FACTS | LOADS) != 0 {
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            for _ in 0..4 {
                let mut changed = self.merge(passes);
                if passes & FOLD != 0 {
                    changed |= self.prune();
                }
                if !changed {
                    break;
                }
            }
        }
        if passes & HOIST != 0 {
            // (what the clones leave behind is dead, and the merge is what points the
            // handles that stood in other blocks at them)
            passes |= DEAD | REUSE;
            for _ in 0..2 {
                if !self.hoist() {
                    break;
                }
                self.merge(passes);
            }
        }
        if passes & GUARDS != 0 {
            self.drop_dead();
            if self.simplify_guarded_values() {
                self.merge(passes);
            }
        }
        if passes & EXACT != 0 {
            self.exact_raw_reads();
        }
        if loop_handles::enabled() {
            self.move_mandatory_loop_handles();
        }
        if passes & DEAD != 0 {
            self.drop_dead();
        }
        if passes & CFG != 0 && self.fold_empty_branches() {
            // The old condition may have been the last use of its computation.
            self.drop_dead();
        }
        if passes & RUNS != 0 {
            self.drop_run_barriers();
        }
        if passes & TRAIL != 0 {
            self.drop_trailing_barriers();
        }
    }

    /// All uses of a value must be hidden by the same arm of its condition.
    /// The walk never crosses a phi or a read of another lane: an inactive
    /// lane's saved VGPR may still be the source of a later READLANE.
    fn simplify_guarded_values(&mut self) -> bool {
        #[derive(Clone, Copy)]
        enum Use {
            Pure(u32),
            Arm(u32, V, bool),
            Escape,
        }

        fn demand(
            i: u32,
            condition: V,
            uses: &[Vec<Use>],
            known: &mut HashMap<u32, Option<bool>>,
            left: &mut usize,
            depth: usize,
        ) -> Option<bool> {
            if let Some(&answer) = known.get(&i) {
                return answer;
            }
            // Large or cyclic graphs keep their selects. This is a proof
            // budget, not a limit on the translated program's execution.
            if depth >= 64 || *left == 0 {
                return None;
            }
            *left -= 1;
            let answer = (|| {
                let mut wanted = None;
                for &used in &uses[i as usize] {
                    let arm = match used {
                        Use::Arm(_, c, arm) if c == condition => arm,
                        Use::Pure(next) | Use::Arm(next, ..) => {
                            demand(next, condition, uses, known, left, depth + 1)?
                        }
                        Use::Escape => return None,
                    };
                    if wanted.is_some_and(|previous| previous != arm) {
                        return None;
                    }
                    wanted = Some(arm);
                }
                wanted
            })();
            known.insert(i, answer);
            answer
        }

        let math = |f: u32, args: &[V]| {
            let f = &self.funcs[f as usize];
            if !matches!(f.attr, Some(Attr::ReadNone)) {
                return false;
            }
            let Some((32, opcode)) = args.first().and_then(|&v| self.int_k(v)) else {
                return false;
            };
            let family = f.name.strip_prefix("dx.op.").and_then(|n| n.split('.').next());
            // Derivatives 83..86 are also unary + ReadNone, but read other
            // lanes. Only these known opcode contracts are local to a lane.
            matches!((family, opcode, args.len()),
                (Some("unary"), 6 | 7 | 12..=30, 2)
                | (Some("unaryBits"), 31..=34, 2)
                | (Some("isSpecialFloat"), 8..=11, 2)
                | (Some("binary"), 35..=40, 3)
                | (Some("tertiary"), 46..=52, 4)
                | (Some("quaternary"), 53, 5)
                | (Some("dot2"), 54, 5)
                | (Some("dot3"), 55, 7)
                | (Some("dot4"), 56, 9)
                | (Some("legacyF32ToF16"), 130, 2)
                | (Some("legacyF16ToF32"), 131, 2)
            )
        };
        let mut uses = vec![Vec::new(); self.insts.len()];
        let mut selects = Vec::new();
        let mut add = |v: V, used: Use| {
            if let V::Inst(i) = v {
                uses[i as usize].push(used);
            }
        };
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                match &self.insts[i as usize].op {
                    Op::Select(c, t, f) => {
                        // Even a pure expression used to decide a select
                        // escapes; only its two value operands may be hidden.
                        add(*c, Use::Escape);
                        add(*t, Use::Arm(i, *c, true));
                        add(*f, Use::Arm(i, *c, false));
                        if matches!(c, V::Inst(_)) {
                            selects.push((i, *c, *t, *f));
                        }
                    }
                    op => {
                        let pure = match op {
                            // A hidden result does not make an integer division
                            // by zero safe. Only operations defined for either
                            // arm may lose the select that supplied their input.
                            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::Shl
                                | Bin::LShr | Bin::AShr | Bin::And | Bin::Or | Bin::Xor, ..)
                            | Op::Cast(Cast::Bitcast | Cast::Trunc | Cast::ZExt | Cast::SExt, _)
                            | Op::Cmp(..) | Op::Extract(..) => true,
                            Op::Call(f, args) => math(*f, args),
                            _ => false,
                        };
                        let used = if pure { Use::Pure(i) } else { Use::Escape };
                        for_each_operand(op, |v| add(v, used));
                    }
                }
            }
            match blk.term {
                Some(Term::CondBr(c, ..)) => add(c, Use::Escape),
                // Ret is void: CondBr is this IR's only terminator operand.
                None | Some(Term::Br(_) | Term::Ret) => {}
            }
        }
        let mut repl = vec![None; self.insts.len()];
        let mut changed = false;
        for (i, c, t, f) in selects {
            let mut known = HashMap::default();
            let mut left = 256;
            if let Some(arm) = demand(i, c, &uses, &mut known, &mut left, 0) {
                repl[i as usize] = Some(if arm { t } else { f });
                changed = true;
            }
        }
        if changed {
            let (blocks, insts) = (&mut self.blocks, &mut self.insts);
            for blk in blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }
        changed
    }

    /// What `i` does to shared memory, for [`RUNS`].
    fn lds_effect(&self, i: u32) -> Lds {
        // The dword a pointer into shared memory is to (`Some(None)`: not a constant one);
        // `None`: not a pointer into shared memory at all.
        let dword = |p: V| -> Option<Option<u64>> {
            let V::Inst(g) = p else { return None };
            let Op::Gep(_, V::Global(base), idx) = &self.insts[g as usize].op else {
                return None;
            };
            (self.globals[*base as usize].space == 3)
                .then(|| idx.last().and_then(|&k| self.int_k(k)).map(|k| k.1))
        };
        match &self.insts[i as usize].op {
            Op::Store(p, v) => match dword(*p) {
                Some(at) => Lds::Store(at, self.int_k(*v).map(|k| k.1)),
                None => Lds::Other,
            },
            Op::AtomicRmw(..) | Op::CmpXchg(..) => Lds::Other,
            Op::Load(p) => {
                // (a constant table is no shared memory)
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Lds::Nothing,
                    _ => Lds::Other,
                }
            }
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.barrier" => {
                let mode = args.get(1).and_then(|&m| self.int_k(m)).map(|k| k.1);
                if mode.is_some_and(|m| m & 9 == 9) {
                    Lds::Barrier
                } else {
                    Lds::Nothing
                }
            }
            _ => Lds::Nothing,
        }
    }

    /// The stores to shared memory between the barrier at (`block`, `at`) and the nearest barriers
    /// of the group before it (`forward` false) or after it, along every path, as (dword, value)
    /// of each when constants; `None` when anything else touches shared memory there, or there
    /// are too many.
    fn lds_run(
        &self,
        tree: &Tree,
        (block, at): (usize, usize),
        forward: bool,
    ) -> Option<Vec<(Option<u64>, Option<u64>)>> {
        let n = self.blocks.len();
        let mut out = Vec::new();
        let mut seen = vec![false; n];
        let mut todo: Vec<usize> = Vec::new();
        // the instructions of `b` from `from` on (or before it, backwards); whether a barrier
        // stopped the walk
        let walk = |b: usize, from: Option<usize>, out: &mut Vec<(Option<u64>, Option<u64>)>| {
            let body = &self.blocks[b].body;
            let order: Vec<u32> = match (forward, from) {
                (true, Some(k)) => body[k + 1..].to_vec(),
                (true, None) => body.clone(),
                (false, Some(k)) => body[..k].iter().rev().copied().collect(),
                (false, None) => body.iter().rev().copied().collect(),
            };
            for i in order {
                match self.lds_effect(i) {
                    Lds::Barrier => return Some(true),
                    Lds::Nothing => {}
                    Lds::Store(a, v) => {
                        out.push((a, v));
                        if out.len() > 4096 {
                            return None;
                        }
                    }
                    Lds::Other => return None,
                }
            }
            Some(false)
        };
        if !walk(block, Some(at), &mut out)? {
            if forward {
                todo.extend(successors(self.blocks[block].term).iter());
            } else {
                todo.extend(tree.preds[block].iter());
            }
        }
        while let Some(b) = todo.pop() {
            if std::mem::replace(&mut seen[b], true) {
                continue;
            }
            if !walk(b, None, &mut out)? {
                if forward {
                    todo.extend(successors(self.blocks[b].term).iter());
                } else {
                    todo.extend(tree.preds[b].iter());
                }
            }
        }
        Some(out)
    }

    /// [`RUNS`]: the group barriers (waiting for the group, fencing shared memory) between two
    /// runs of stores to shared memory, each of a constant to a constant dword, where no store
    /// of the one before and store of the one after hit the same dword with different values,
    /// and nothing but such stores stands between the barriers around. What a barrier between
    /// them would order is the stores' results where they meet at a dword, and the order of
    /// stores of one value to a dword gives that value either way. Thread: the stores are the
    /// lanes' own, whichever lane stores first.
    fn drop_run_barriers(&mut self) {
        let tree = self.dominator_tree();
        let mut barriers: Vec<(usize, u32)> = Vec::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                // (those that wait and fence shared memory and nothing else: one that also
                // fences unordered views orders more than shared memory)
                if let Op::Call(_, args) = &self.insts[i as usize].op
                    && self.lds_effect(i) == Lds::Barrier
                    && args.get(1).and_then(|&m| self.int_k(m)).is_some_and(|k| k.1 == 9)
                {
                    barriers.push((b, i));
                }
            }
        }
        for (b, i) in barriers {
            let Some(at) = self.blocks[b].body.iter().position(|&x| x == i) else {
                continue;
            };
            let Some(before) = self.lds_run(&tree, (b, at), false) else {
                continue;
            };
            if before.is_empty() {
                continue;
            }
            let Some(after) = self.lds_run(&tree, (b, at), true) else {
                continue;
            };
            let apart = |&(a1, v1): &(Option<u64>, Option<u64>), &(a2, v2): &(Option<u64>, Option<u64>)| {
                match (a1, a2) {
                    (Some(x), Some(y)) => x != y || (v1.is_some() && v1 == v2),
                    _ => false,
                }
            };
            if after.is_empty() || !before.iter().all(|w| after.iter().all(|x| apart(w, x))) {
                continue;
            }
            self.blocks[b].body.remove(at);
        }
    }

    /// [`TRAIL`]: the barriers that only end an exchange of the host waves ([`Exchange::Ends`])
    /// are left out where, after them in the same block, a barrier that waits for the group and
    /// fences shared memory stands before any store that may write the exchange's slots again.
    ///
    /// Why that keeps the exchange: the barrier is there so that no thread writes the slots
    /// again while another has still to read them. A thread writes them again only after the
    /// stores that follow it in its own order; a later barrier of the group that stands before
    /// those stores is passed by a thread only when every thread has got there, and so has
    /// read the slots (its loads came before its barrier, in the same block that no thread
    /// leaves in between). The stores that the scan stops at are every store and atomic to
    /// shared memory but the exchanges' own to the other set of slots; the barriers it does not
    /// count are those that end an exchange (they may go themselves) and those that do not wait
    /// or do not fence shared memory.
    fn drop_trailing_barriers(&mut self) {
        if self.exchanges.is_empty() {
            return;
        }
        let mut gone: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for (k, &i) in blk.body.iter().enumerate() {
                let Some(&Exchange::Ends(set)) = self.exchanges.get(&i) else {
                    continue;
                };
                for &j in &blk.body[k + 1..] {
                    match self.exchanges.get(&j) {
                        Some(Exchange::Ends(_)) => continue,
                        Some(&Exchange::Writes(other)) if other != set => continue,
                        Some(Exchange::Writes(_)) => break,
                        None => {}
                    }
                    match &self.insts[j as usize].op {
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => break,
                        Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.barrier" => {
                            // (waits for the group, fences shared memory: modes 1 and 8)
                            // (the opcode comes first, then the mode)
                            let mode = args.get(1).and_then(|&m| self.int_k(m)).map(|k| k.1);
                            if mode.is_some_and(|m| m & 9 == 9) {
                                gone.push(i);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if gone.is_empty() {
            return;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|i| !gone.contains(i));
        }
        for i in gone {
            self.exchanges.remove(&i);
        }
    }

    /// The blocks from which every path leaves through one of `members`, or through
    /// a block that every path from it does: where something that `members` make is
    /// made on every path that goes on.
    fn anticipated(&self, tree: &Tree, members: &[usize]) -> Vec<bool> {
        let n = self.blocks.len();
        let mut makes = vec![false; n];
        for &b in members {
            makes[b] = true;
        }
        let mut ant = vec![false; n];
        for &b in &tree.order {
            ant[b] = true;
        }
        let mut changed = true;
        while changed {
            changed = false;
            for &b in tree.order.iter().rev() {
                if !ant[b] {
                    continue;
                }
                let next = successors(self.blocks[b].term);
                if !(makes[b] || !next.is_empty() && next.iter().all(|&s| ant[s])) {
                    ant[b] = false;
                    changed = true;
                }
            }
        }
        ant
    }

    /// [`HOIST`]: a heap handle (`annotateHandle` of a `createHandleFromHeap`) that is made again
    /// in blocks none of which dominates another is made once, at the end of the lowest block
    /// that dominates them all, when every path from there makes it anyway
    /// ([`Self::anticipated`]). Nothing is made on a path that did not make it, and where
    /// a path made it twice or more it makes it once. What the handle is made of (the index,
    /// the constant buffer words that it adds up) is copied there with it, unless it stands
    /// above already; only instructions without an effect whose value does not depend on the
    /// lanes are copied (the copies are what [`Self::merge`] then finds in the blocks below, and
    /// the originals are left dead). A handle that is made in blocks that no block above them
    /// is on every path to is left as it is, or split between the subtrees where it is.
    /// Returns whether anything was added.
    fn hoist(&mut self) -> bool {
        let n = self.blocks.len();
        if n < 3 {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let mut def = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def[i as usize] = b;
            }
        }
        let mut parent = vec![usize::MAX; n];
        for &b in &tree.order {
            for &c in &tree.children[b] {
                parent[c] = b;
            }
        }
        // the dominator tree's numbering: `a` dominates `b` when `b` is inside `a`
        let (mut tin, mut tout) = (vec![0usize; n], vec![0usize; n]);
        let mut clock = 0;
        let mut stack = vec![(0usize, 0usize)];
        tin[0] = 0;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match tree.children[b].get(k) {
                Some(&c) => {
                    clock += 1;
                    tin[c] = clock;
                    stack.push((c, 0));
                }
                None => {
                    tout[b] = clock;
                    stack.pop();
                }
            }
        }
        let dom = |a: usize, b: usize| tin[a] <= tin[b] && tout[b] <= tout[a];
        // what an instruction without an effect is, by the classes of what it reads: the
        // same class is the same value wherever it is made
        #[derive(Clone, PartialEq, Eq, Hash)]
        enum A {
            Class(u32),
            Val(V),
        }
        #[derive(PartialEq, Eq, Hash)]
        enum S {
            Bin(u8, A, A),
            Cast(u8, Ty, A),
            Cmp(u8, A, A),
            Select(A, A, A),
            Extract(A, u32),
            Call(u32, Vec<A>),
            Gep(Ty, A, Vec<A>),
        }
        let mut ids: HashMap<S, u32> = HashMap::default();
        let mut cls: Vec<Option<u32>> = vec![None; self.insts.len()];
        let mut roots: Vec<u32> = Vec::new();
        let named = |m: &Module, f: u32, name: &str| m.funcs[f as usize].name == name;
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                let a = |v: V| match v {
                    V::Inst(j) => cls[j as usize].map_or(A::Val(v), A::Class),
                    _ => A::Val(v),
                };
                let inst = &self.insts[i as usize];
                let key = match &inst.op {
                    Op::Bin(op, x, y) => S::Bin(*op as u8, a(*x), a(*y)),
                    Op::Cast(op, x) => S::Cast(*op as u8, inst.ty, a(*x)),
                    Op::Cmp(p, x, y) => S::Cmp(*p, a(*x), a(*y)),
                    Op::Select(c, x, y) => S::Select(a(*c), a(*x), a(*y)),
                    Op::Extract(x, k) => S::Extract(a(*x), *k),
                    Op::Call(f, args) if effects[*f as usize] == Effect::Pure => {
                        S::Call(*f, args.iter().map(|&x| a(x)).collect())
                    }
                    Op::Gep(t, p, idx) => S::Gep(*t, a(*p), idx.iter().map(|&x| a(x)).collect()),
                    _ => continue,
                };
                let next = ids.len() as u32;
                cls[i as usize] = Some(*ids.entry(key).or_insert(next));
                if let Op::Call(f, args) = &inst.op
                    && named(self, *f, "dx.op.annotateHandle")
                    && let Some(&V::Inst(h)) = args.get(1)
                    && let Op::Call(g, _) = &self.insts[h as usize].op
                    && named(self, *g, "dx.op.createHandleFromHeap")
                {
                    roots.push(i);
                }
            }
        }
        let mut groups: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
        for r in roots {
            if let Some(c) = cls[r as usize] {
                groups.entry(c).or_default().push(r);
            }
        }
        let mut changed = false;
        for (_, members) in groups {
            let mut work = vec![members];
            while let Some(ms) = work.pop() {
                if ms.len() < 2 {
                    continue;
                }
                let at: Vec<usize> = ms.iter().map(|&i| def[i as usize]).collect();
                let mut lowest = at[0];
                for &b in &at[1..] {
                    while !dom(lowest, b) {
                        lowest = parent[lowest];
                    }
                }
                // (one of them stands where the others are below: the merge takes them)
                if at.contains(&lowest) {
                    continue;
                }
                if self.anticipated(&tree, &at)[lowest] {
                    let (insts, body) = (self.insts.len(), self.blocks[lowest].body.len());
                    let mut made = HashMap::default();
                    let mut budget = 64u32;
                    if self
                        .copy_above(V::Inst(ms[0]), lowest, &def, &dom, &cls, &mut made, &mut budget)
                        .is_some()
                    {
                        changed = true;
                    } else {
                        self.insts.truncate(insts);
                        self.blocks[lowest].body.truncate(body);
                    }
                } else {
                    // not on every path from there: each subtree of it on its own
                    let mut by: std::collections::BTreeMap<usize, Vec<u32>> = std::collections::BTreeMap::new();
                    for (&m, &b) in ms.iter().zip(&at) {
                        let mut c = b;
                        while parent[c] != lowest {
                            c = parent[c];
                        }
                        by.entry(c).or_default().push(m);
                    }
                    work.extend(by.into_values());
                }
            }
        }
        changed
    }

    /// The value `v` made again at the end of block `d`: itself where it stands above (`dom`)
    /// or is not made from anything with an effect (`cls`: the instructions without), else a
    /// copy of it made of copies of what it reads; `made` keeps a copy for each class. `None`
    /// when something it is made of cannot be copied or there are more than `budget` of them
    /// (what was added is the caller's to take back).
    #[allow(clippy::too_many_arguments)]
    fn copy_above(
        &mut self,
        v: V,
        d: usize,
        def: &[usize],
        dom: &dyn Fn(usize, usize) -> bool,
        cls: &[Option<u32>],
        made: &mut HashMap<u32, V>,
        budget: &mut u32,
    ) -> Option<V> {
        let V::Inst(i) = v else { return Some(v) };
        let at = def[i as usize];
        if at != usize::MAX && dom(at, d) {
            return Some(v);
        }
        let class = cls[i as usize]?;
        if let Some(&copy) = made.get(&class) {
            return Some(copy);
        }
        *budget = budget.checked_sub(1)?;
        let Inst { ty, op } = self.insts[i as usize].clone();
        let mut op = op;
        let mut ok = true;
        map_operands(&mut op, |x| {
            if !ok {
                return x;
            }
            match self.copy_above(x, d, def, dom, cls, made, budget) {
                Some(y) => y,
                None => {
                    ok = false;
                    x
                }
            }
        });
        if !ok {
            return None;
        }
        let new = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        self.blocks[d].body.push(new);
        made.insert(class, V::Inst(new));
        Some(V::Inst(new))
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, learned: &mut Learned, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits.contains_key(&v) {
            return;
        }
        facts.bits.insert(v, holds);
        learned.bits.push(v);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(a, true, facts, learned, depth - 1);
                self.learn(b, true, facts, learned, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(a, false, facts, learned, depth - 1);
                self.learn(b, false, facts, learned, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, learned, depth - 1);
            }
            // The opposite comparison of the same operands.
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    learned.compares.push(key);
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    /// Bounded proof that an integer byte offset is defined in every lane
    /// that reaches its use. Only literal i32, exact compute IDs and total
    /// i32 operations are admitted. No undef, load, phi, division, unknown
    /// DXIL call, or variable/out-of-width shift participates in a mark vote.
    pub(crate) fn defined_mark_offset(&self, value: V) -> bool {
        fn known(m: &Module, v: V, left: &mut u32, depth: u32) -> bool {
            if depth == 0 || *left == 0 || m.int_bits(m.type_of(v)) != Some(32) {
                return false;
            }
            *left -= 1;
            if m.int_k(v).is_some() {
                return true;
            }
            let V::Inst(i) = v else { return false; };
            match &m.insts[i as usize].op {
                Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, a, b) =>
                    known(m, *a, left, depth - 1) && known(m, *b, left, depth - 1),
                Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, a, b) =>
                    m.int_k(*b).is_some_and(|(bits, n)| bits == 32 && n < 32)
                        && known(m, *a, left, depth - 1),
                Op::Call(f, args) => {
                    let f = &m.funcs[*f as usize];
                    if f.body || f.attr != Some(Attr::ReadNone) { return false; }
                    match (f.name.as_str(), args.as_slice()) {
                        ("dx.op.flattenedThreadIdInGroup.i32", [op]) =>
                            m.int_k(*op) == Some((32, 96)),
                        (name, [op, component]) => {
                            let opcode = match name {
                                "dx.op.threadId.i32" => 93,
                                "dx.op.groupId.i32" => 94,
                                "dx.op.threadIdInGroup.i32" => 95,
                                _ => return false,
                            };
                            m.int_k(*op) == Some((32, opcode))
                                && m.int_k(*component).is_some_and(|(bits, n)| bits == 32 && n < 3)
                        }
                        _ => false,
                    }
                }
                _ => false,
            }
        }
        known(self, value, &mut 64, 16)
    }

    /// The bits of a 32-bit float that is a constant, given as one or as a
    /// cast of an integer constant.
    pub(crate) fn float_k(&self, v: V) -> Option<f32> {
        let (v, cast) = match v {
            V::Inst(i) => match self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, x) => (x, true),
                _ => return None,
            },
            _ => (v, false),
        };
        let V::Const(i) = v else { return None };
        match &self.consts[i as usize].1 {
            Const::Float(bits) if !cast => Some(f32::from_bits(*bits)),
            Const::Int(_) if cast => {
                let (bits, x) = self.int_k(v)?;
                (bits == 32).then_some(f32::from_bits(x as u32))
            }
            _ => None,
        }
    }

    /// For a float that is a number and not an infinity whatever the program
    /// reads: a power of two its magnitude does not pass.
    pub(crate) fn bounded(&self, v: V, depth: u32) -> Option<f32> {
        if let Some(k) = self.float_k(v) {
            return k.is_finite().then(|| k.abs().max(1e-30).log2().ceil());
        }
        let V::Inst(i) = v else { return None };
        let depth = depth.checked_sub(1)?;
        let of = |v: V| self.bounded(v, depth);
        // (A power that overflows, or might with rounding, is no bound.)
        let held = |b: f32| (b < 126.0).then_some(b);
        match &self.insts[i as usize].op {
            Op::Cast(Cast::UiToFp | Cast::SiToFp, _) => Some(32.0),
            Op::Cast(Cast::Bitcast, x) => match *x {
                V::Inst(j) => match self.insts[j as usize].op {
                    Op::Cast(Cast::Bitcast, y) if self.type_of(y) == self.type_of(v) => of(y),
                    _ => None,
                },
                _ => None,
            },
            Op::Bin(Bin::Mul, a, b) => held(of(*a)? + of(*b)?),
            Op::Bin(Bin::Add | Bin::Sub, a, b) => held(of(*a)?.max(of(*b)?) + 1.0),
            Op::Select(_, a, b) => Some(of(*a)?.max(of(*b)?)),
            Op::Call(_, args) => {
                let (_, code) = self.int_k(*args.first()?)?;
                match (code, &args[1..]) {
                    // Saturated, a fraction, a cosine or sine (of a number).
                    (7, [_]) => Some(0.0),
                    (6, [x]) => of(*x),
                    (22 | 12 | 13, [x]) => of(*x).map(|_| 0.0),
                    (26..=29, [x]) => held(of(*x)? + 1.0),
                    // Of two numbers; or one of them the other way round: the
                    // minimum (36) of a constant and a maximum of another.
                    (35 | 36, [a, b]) => match (of(*a), of(*b)) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        _ => {
                            let other = if code == 35 { 36 } else { 35 };
                            let (inner, k) = if self.float_k(*b).is_some() { (*a, *b) } else { (*b, *a) };
                            let k = self.float_k(k).and_then(|_| of(k))?;
                            let V::Inst(j) = inner else { return None };
                            let Op::Call(_, inner) = &self.insts[j as usize].op else { return None };
                            let (_, code) = self.int_k(*inner.first()?)?;
                            let low = inner[1..].iter().find(|x| self.float_k(**x).is_some())?;
                            (code == other).then_some(())?;
                            Some(k.max(of(*low)?))
                        }
                    },
                    (46, [a, b, c]) => held((of(*a)? + of(*b)?).max(of(*c)?) + 1.0),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// A removed backedge can leave a select's saved value literally undef.
    /// Choose zero only for that arm: selecting the other value instead could
    /// expose its poison in lanes where the original select did not choose it.
    fn define_select_undef(&mut self, i: u32) -> bool {
        let ty = self.insts[i as usize].ty;
        let Op::Select(c, t, f) = self.insts[i as usize].op else {
            return false;
        };
        if self.int_bits(self.type_of(c)) != Some(1)
            || self.type_of(t) != ty
            || self.type_of(f) != ty
        {
            return false;
        }
        let absent = |v| matches!(v, V::Const(k)
            if self.consts[k as usize] == (ty, Const::Undef));
        let (t_absent, f_absent) = (absent(t), absent(f));
        if !t_absent && !f_absent {
            return false;
        }
        let zero = match self.types[ty.0 as usize] {
            TypeDef::Int(1 | 8 | 16 | 32 | 64) => self.int_const(ty, 0),
            TypeDef::Float => self.f32(0),
            _ => return false,
        };
        self.insts[i as usize].op =
            Op::Select(c, if t_absent { zero } else { t }, if f_absent { zero } else { f });
        true
    }

    /// A vote of literal false cannot find a participating lane whose expression
    /// is true. Match the emitted DXIL declaration, not a function's attribute or
    /// an inferred uniform value; the body's stores and barriers still execute.
    fn false_vote(&self, i: u32) -> Option<V> {
        let inst = &self.insts[i as usize];
        let Op::Call(f, args) = &inst.op else { return None };
        let f = &self.funcs[*f as usize];
        if f.name != "dx.op.waveAnyTrue" || f.body || f.attr != Some(Attr::NoUnwind) {
            return None;
        }
        let TypeDef::Func(ret, params) = &self.types[f.ty.0 as usize] else {
            return None;
        };
        let [opcode_ty, predicate_ty] = params.as_slice() else { return None };
        let [V::Const(opcode), V::Const(predicate)] = args.as_slice() else {
            return None;
        };
        if *ret != inst.ty
            || self.int_bits(*ret) != Some(1)
            || self.int_bits(*opcode_ty) != Some(32)
            || self.int_bits(*predicate_ty) != Some(1)
            || self.consts[*opcode as usize] != (*opcode_ty, Const::Int(113))
            || self.consts[*predicate as usize] != (*predicate_ty, Const::Int(0))
        {
            return None;
        }
        Some(args[1])
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    _ => None,
                }
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                None
            }
            Op::Select(c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                let mut inner = false;
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1)
                    && self.int_k(t).is_some_and(|k| k.1 == 1)
                    && self.int_k(f).is_some_and(|k| k.1 == 0)
                {
                    return Some(c);
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        let V::Const(c) = x else { return None };
                        let to_float = matches!(self.types[ty.0 as usize], TypeDef::Float);
                        match self.consts[c as usize].1 {
                            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                                Some(self.f32(bits as u32))
                            }
                            Const::Float(bits) if self.int_bits(ty) == Some(32) => {
                                Some(self.int_const(ty, i64::from(bits as i32)))
                            }
                            _ => None,
                        }
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// What kind of instruction `i` is for merging.
    pub(super) fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    fn key(&self, i: u32, exact: bool) -> Option<Key> {
        let inst = &self.insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                // Integer sums, products and bit operations whichever way
                // round; float ones as written (which NaN an operation of
                // two NaNs gives is the hardware's choice by operand).
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                let (a, b) = if commutes && b < a {
                    (*b, *a)
                } else {
                    (*a, *b)
                };
                Key::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => Key::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => {
                if exact && b < a && let Some(reverse) = reversed_compare(*p) {
                    Key::Cmp(reverse, *b, *a)
                } else {
                    Key::Cmp(*p, *a, *b)
                }
            }
            Op::Select(c, t, f) => Key::Select(*c, *t, *f),
            Op::Extract(a, n) => Key::Extract(*a, *n),
            Op::Call(f, args) => Key::Call(*f, args.clone()),
            Op::Gep(ty, p, idx) => Key::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => Key::Load(*p),
            _ => return None,
        })
    }

    /// Preserve separately computed heap indices with different non-uniform
    /// flags. Merging these can crash the AMD compiler (Clancy 1719c2c).
    fn heap_index_kinds(&self) -> Vec<u8> {
        let mut kinds = vec![0; self.insts.len()];
        for &i in self.blocks.iter().flat_map(|b| &b.body) {
            let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
            if !self.funcs[*f as usize].name.starts_with("dx.op.createHandleFromHeap") { continue }
            let (Some(&V::Inst(index)), Some(&flag)) = (args.get(1), args.get(3)) else { continue };
            kinds[index as usize] |= match self.int_k(flag) {
                Some((_, 0)) => 1,
                _ => 2,
            };
        }
        kinds
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`] and [`LOADS`]: one walk over the
    /// dominator tree. Returns whether anything changed.
    fn merge(&mut self, passes: u32) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut index_kinds = self.heap_index_kinds();
        let merge_index = |kinds: &mut [u8], i: u32, first: V| {
            let V::Inst(f) = first else { return true };
            let (a, b) = (kinds[i as usize], kinds[f as usize]);
            if a != 0 && b != 0 && a != b { return false }
            kinds[f as usize] |= a;
            true
        };
        let effects = self.effects();
        let tree = self.dominator_tree();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one)
                            && merge_index(&mut index_kinds, p, v)
                        {
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known: HashMap<Key, V> = HashMap::default();
        // The reads of the block being walked since its last store.
        let mut read: HashMap<Key, V> = HashMap::default();
        let mut facts = Facts::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        // (the selects of the program, for [`SELECTS`])
        let mut selects: HashMap<u32, (V, V, V)> = HashMap::default();
        // Keep a select around an unresolved join: VOTES may remove its
        // backedge later, exposing undef that must first become a defined arm.
        let phi_values = (passes & (VOTES | SELECTS) == (VOTES | SELECTS)).then(|| {
            self.blocks.iter().flat_map(|blk| blk.phis.iter().copied())
                .collect::<std::collections::HashSet<_>>()
        });
        if passes & SELECTS != 0 {
            for blk in &self.blocks {
                for &i in &blk.body {
                    if let Op::Select(c, t, f) = self.insts[i as usize].op {
                        selects.insert(i, (c, t, f));
                    }
                }
            }
        }
        enum Step {
            Enter(usize),
            Leave(Vec<Key>, Learned),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(keys, learned) => {
                    for k in keys {
                        known.remove(&k);
                    }
                    for v in learned.bits {
                        facts.bits.remove(&v);
                    }
                    for k in learned.compares {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            let mut added = Vec::new();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            let mut learned = Learned::default();
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&repl, c), b == t, &mut facts, &mut learned, 8);
            }
            let known_bit = |facts: &Facts, v: V| match facts.bits.get(&v) {
                Some(true) => yes,
                Some(false) => no,
                None => v,
            };
            read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                let mut joins: HashMap<Vec<(usize, V)>, V> = HashMap::default();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = incoming
                        .iter()
                        .map(|&(v, from)| (from, resolve(&repl, v)))
                        .collect();
                    key.sort();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&key) {
                        Some(&first) if merge_index(&mut index_kinds, p, first) => {
                            repl[p as usize] = Some(first);
                            changed = true;
                        }
                        Some(_) => {}
                        None => {
                            joins.insert(key, V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    let mut now = known_bit(&facts, v);
                    // A select made before the branch whose condition the branch settles: the
                    // arm that it picks (what the select was made of stands above it, and so
                    // above here).
                    if passes & SELECTS != 0 {
                        for _ in 0..4 {
                            let V::Inst(s) = now else { break };
                            let Some(&(c, t, f)) = selects.get(&s) else { break };
                            let next = match facts.bits.get(&resolve(&repl, c)) {
                                Some(true) => known_bit(&facts, resolve(&repl, t)),
                                Some(false) => known_bit(&facts, resolve(&repl, f)),
                                None => break,
                            };
                            if let V::Inst(p) = next
                                && phi_values.as_ref().is_some_and(|phis| phis.contains(&p))
                            {
                                break;
                            }
                            now = next;
                        }
                    }
                    changed |= now != v;
                    now
                });
                if let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                // Before simplify can choose a literal condition's undef arm.
                if passes & VOTES != 0 && self.define_select_undef(i) {
                    changed = true;
                    // Later blocks must see the defined arm, not the snapshot
                    // from before this walk resolved the loop's joins.
                    if let Some(arms) = selects.get_mut(&i)
                        && let Op::Select(c, t, f) = self.insts[i as usize].op
                    {
                        *arms = (c, t, f);
                    }
                }
                if passes & VOTES != 0
                    && let Some(v) = self.false_vote(i)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if passes & EXACT != 0
                    && let Some(v) = self.exact_integer(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(&effects, i);
                if passes & REUSE != 0
                    && class == Effect::Pure
                    && let Some(key) = self.key(i, passes & EXACT != 0)
                {
                    if let Some(&first) = known.get(&key) {
                        if merge_index(&mut index_kinds, i, first) {
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                    } else {
                        known.insert(key.clone(), V::Inst(i));
                        added.push(key);
                    }
                }
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                if passes & LOADS != 0
                    && matches!(class, Effect::Reads | Effect::Lanes)
                    && let Some(key) = self.key(i, passes & EXACT != 0)
                {
                    if let Some(&first) = read.get(&key) {
                        if merge_index(&mut index_kinds, i, first) {
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                    } else {
                        read.insert(key, V::Inst(i));
                    }
                }
                if class == Effect::Writes {
                    read.clear();
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = known_bit(&facts, resolve(&repl, c));
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(added, learned));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// Fold branches without moving instructions across a control-flow boundary.
    /// In particular, do not thread loop exits or merge blocks containing wave
    /// operations or barriers. An empty diamond has private arms and a phi-free
    /// join reached only through those arms.
    fn fold_empty_branches(&mut self) -> bool {
        let reached = self.reached();
        let mut preds = vec![0usize; self.blocks.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            if reached[b] {
                for &s in successors(block.term).iter() {
                    preds[s] += 1;
                }
            }
        }
        let mut changed = false;
        for b in 0..self.blocks.len() {
            if !reached[b] || self.aborts.contains(&b) {
                continue;
            }
            let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else { continue };
            if t == 0 || f == 0 || t == b || f == b || self.aborts.contains(&t) || self.aborts.contains(&f) {
                continue;
            }
            if t == f {
                // A duplicate edge is removable only if all phi values for
                // that predecessor agree. Keep every other predecessor intact.
                let agrees = self.blocks[t].phis.iter().all(|&p| {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else { return false };
                    let mut values = incoming.iter().filter(|&&(_, from)| from == b).map(|&(v, _)| v);
                    let Some(first) = values.next() else { return false };
                    values.next().is_none_or(|v| v == first) && values.next().is_none()
                });
                if !agrees {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut seen = false;
                        incoming.retain(|&(_, from)| from != b || !std::mem::replace(&mut seen, true));
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
            } else {
                let arm = |a: usize| match &self.blocks[a] {
                    block if preds[a] == 1 && block.body.is_empty() && block.phis.is_empty() => {
                        match block.term { Some(Term::Br(j)) => Some(j), _ => None }
                    }
                    _ => None,
                };
                let Some(join) = arm(t) else { continue };
                if arm(f) != Some(join) || [0, b, t, f].contains(&join)
                    || self.aborts.contains(&join) || preds[join] != 2 || !self.blocks[join].phis.is_empty()
                {
                    continue;
                }
                self.blocks[b].term = Some(Term::Br(join));
                self.blocks[t].term = None;
                self.blocks[f].term = None;
            }
            changed = true;
        }
        changed
    }

    /// Whether instruction `i` must stay whatever reads it.
    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    fn drop_dead(&mut self) {
        let effects = self.effects();
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(&effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                for_each_operand(&inst.op, |v| u.int64 |= wide(self.type_of(v)));
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                if name.starts_with("wave") || name.starts_with("quad") {
                    u.wave_ops = true;
                } else if name == "createHandleFromHeap" {
                    match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    }
                } else if name == "annotateHandle" {
                    u.rovs |= annotation(V::Inst(i)).is_some_and(|(kind, _)| kind & 0x2000 != 0);
                } else if name.starts_with("atomic") && name.ends_with(".i64") {
                    u.atomic64 = true;
                } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                    u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                        |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                    );
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        // Dead instructions can still name a global removed by an earlier
        // cleanup. Only the surviving instructions use the current indices.
        for block in &self.blocks {
            for &i in block.phis.iter().chain(&block.body) {
                map_operands(&mut self.insts[i as usize].op, renumber);
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    pub(super) fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // Instructions that left their block keep a stale number: nothing
        // reads them again.
        // Remap only instructions still in blocks. A second cleanup can see
        // a dead call's stale function index from before the first cleanup.
        // Adapted from VODKA 2bfa923 (GPL-3.0-or-later).
        for block in &self.blocks {
            for &i in block.phis.iter().chain(&block.body) {
                if let Op::Call(f, _) = &mut self.insts[i as usize].op {
                    *f = new[*f as usize];
                }
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod vote_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// `main` with one block and a function of each kind of effect.
    struct Kit {
        m: Module,
        b: usize,
        pure: V,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let pure = m.function("dx.op.binary.i32", fty, Some(Attr::ReadNone), false);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            pure,
            reads,
            writes,
        }
    }

    fn body(m: &Module, b: usize) -> usize {
        m.blocks[b].body.len()
    }

    struct GuardedValues {
        k: Kit,
        condition: V,
        other: V,
        old: V,
        saved: V,
    }

    fn guarded_values() -> GuardedValues {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let input = k.m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadOnly), false);
        let zero = k.m.i32(0);
        let values: Vec<_> = (0..4).map(|i| {
            let at = k.m.i32(i);
            k.m.call(k.b, input, vec![at, zero])
        }).collect();
        let condition = k.m.cmp(k.b, pred::NE, values[0], zero);
        let other = k.m.cmp(k.b, pred::NE, values[3], zero);
        let old = values[2];
        let saved = k.m.select(k.b, condition, values[1], old);
        GuardedValues { k, condition, other, old, saved }
    }

    #[test]
    fn guards_preserve_float_bits_and_integer_results() {
        fn program(false_arm: bool) -> Module {
            let GuardedValues { mut k, condition, old, saved, .. } = guarded_values();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (one, negative_zero) = (k.m.i32(1), k.m.f32(0x8000_0000));
            let unary_ty = k.m.func_ty(i32t, vec![i32t, i32t]);
            k.m.ptr(unary_ty);
            let unary = k.m.function("dx.op.unary.i32", unary_ty, Some(Attr::ReadNone), false);
            let reverse = k.m.i32(30);
            let integer = k.m.bin(k.b, Bin::Add, saved, one);
            let integer = k.m.call(k.b, unary, vec![reverse, integer]);
            let float = k.m.cast(k.b, Cast::Bitcast, saved, f32t);
            let negative = k.m.bin(k.b, Bin::Sub, negative_zero, float);
            let bits = k.m.cast(k.b, Cast::Bitcast, negative, i32t);
            for (slot, value) in [integer, bits].into_iter().enumerate() {
                let (yes, no) = if false_arm { (old, value) } else { (value, old) };
                let observed = k.m.select(k.b, condition, yes, no);
                let at = k.m.i32(slot as u32);
                k.m.call(k.b, k.writes, vec![at, observed]);
            }
            k.m.terminate(k.b, Term::Ret);
            k.m
        }
        let bits = [
            0, 0x8000_0000, 1, 0x8000_0001, 0x007f_ffff, 0x807f_ffff,
            0x0080_0000, 0x8080_0000, 0x3f80_0000, 0xbf80_0000,
            0x7f80_0000, 0xff80_0000, 0x7fc0_1234, 0xffc0_4321, 0x7f80_0001, u32::MAX,
        ];
        for false_arm in [false, true] {
            let original = program(false_arm);
            let mut reduced = program(false_arm);
            reduced.optimise(MODULE | GUARDS);
            let selects = reduced.blocks.iter().flat_map(|b| &b.body)
                .filter(|&&i| matches!(reduced.insts[i as usize].op, Op::Select(..))).count();
            assert_eq!(selects, 2, "only the two observable register guards remain");
            for condition in [0, 1] {
                for new in bits {
                    for old in bits {
                        let inputs = [condition, new, old, 1];
                        assert_eq!(run(&reduced, &inputs), run(&original, &inputs),
                            "false_arm={false_arm}, inputs={inputs:08x?}");
                    }
                }
            }
            reduced.write();
        }
    }

    #[test]
    fn guards_keep_quad_derivatives_with_same_lane_guards() {
        // A four-lane oracle for this straight-line IR. Derivatives read
        // neighbouring lanes even when that neighbour's output is hidden.
        fn quad(m: &Module, v: V, inputs: &[[u32; 4]; 4]) -> [u32; 4] {
            let V::Inst(i) = v else {
                let V::Const(k) = v else { panic!("a fixture value") };
                return match m.consts[k as usize].1 {
                    Const::Int(x) => [x as u32; 4],
                    Const::Float(x) => [x; 4],
                    _ => panic!("the oracle uses only defined scalar constants"),
                };
            };
            match &m.insts[i as usize].op {
                Op::Cmp(pred::NE, a, b) => {
                    let (a, b) = (quad(m, *a, inputs), quad(m, *b, inputs));
                    std::array::from_fn(|lane| u32::from(a[lane] != b[lane]))
                }
                Op::Select(c, t, f) => {
                    let (c, t, f) = (quad(m, *c, inputs), quad(m, *t, inputs), quad(m, *f, inputs));
                    std::array::from_fn(|lane| if c[lane] != 0 { t[lane] } else { f[lane] })
                }
                Op::Cast(Cast::Bitcast, x) => quad(m, *x, inputs),
                Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                    "dx.op.loadInput.i32" => {
                        let (a, b) = (quad(m, args[0], inputs), quad(m, args[1], inputs));
                        std::array::from_fn(|lane| inputs[(a[lane] ^ b[lane]) as usize][lane])
                    }
                    "dx.op.unary.f32" => {
                        let opcode = quad(m, args[0], inputs);
                        assert!(opcode.iter().all(|&op| op == opcode[0]));
                        let x = quad(m, args[1], inputs).map(f32::from_bits);
                        // Top-row/left-column differences are a permitted
                        // coarse implementation; fine differences use each pair.
                        let d = match opcode[0] {
                            83 => [x[1] - x[0]; 4],
                            84 => [x[2] - x[0]; 4],
                            85 => [x[1] - x[0], x[1] - x[0], x[3] - x[2], x[3] - x[2]],
                            86 => [x[2] - x[0], x[3] - x[1], x[2] - x[0], x[3] - x[1]],
                            _ => panic!("a derivative opcode"),
                        };
                        d.map(f32::to_bits)
                    }
                    _ => panic!("a fixture call"),
                },
                _ => panic!("a fixture operation"),
            }
        }

        let inputs = [
            [1, 0, 0, 0],
            [10.0f32, 20.0, 30.0, 40.0].map(f32::to_bits),
            [100.0f32, 200.0, 300.0, 400.0].map(f32::to_bits),
            [0; 4],
        ];
        let mut observed = Vec::new();
        let mut expected = Vec::new();
        for opcode in 83..=86 {
            let GuardedValues { mut k, condition, saved, .. } = guarded_values();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let fty = k.m.func_ty(f32t, vec![i32t, f32t]);
            k.m.ptr(fty);
            let derivative = k.m.function("dx.op.unary.f32", fty, Some(Attr::ReadNone), false);
            let op = k.m.i32(opcode);
            let value = k.m.cast(k.b, Cast::Bitcast, saved, f32t);
            let value = k.m.call(k.b, derivative, vec![op, value]);
            let bits = k.m.cast(k.b, Cast::Bitcast, value, i32t);
            let zero = k.m.i32(0);
            let output = k.m.select(k.b, condition, bits, zero);
            k.m.call(k.b, k.writes, vec![zero, output]);
            k.m.terminate(k.b, Term::Ret);

            let want = [if opcode == 83 || opcode == 85 { 190.0f32 } else { 290.0 }, 0.0, 0.0, 0.0];
            assert_eq!(quad(&k.m, output, &inputs), want.map(f32::to_bits), "opcode={opcode}: oracle");
            let changed = k.m.simplify_guarded_values();
            observed.push((opcode, quad(&k.m, output, &inputs).map(f32::from_bits), changed));
            expected.push((opcode, want, false));
            k.m.write();
        }
        // Removing the saved-value select makes these 10/20 instead of
        // 190/290 in the only lane whose output remains observable.
        assert_eq!(observed, expected);
    }

    #[test]
    fn guards_keep_values_with_escaping_uses() {
        #[derive(Clone, Copy, Debug)]
        enum Escape {
            Store,
            Memory,
            Wave,
            Handle,
            Phi,
            Branch,
            SelectCondition,
            OtherCondition,
            OtherArm,
            Division(Bin),
            Conversion(Cast),
        }
        for escape in [
            Escape::Store, Escape::Memory, Escape::Wave, Escape::Handle,
            Escape::Phi, Escape::Branch, Escape::SelectCondition,
            Escape::OtherCondition, Escape::OtherArm,
            Escape::Division(Bin::UDiv), Escape::Division(Bin::SDiv), Escape::Division(Bin::URem),
            Escape::Conversion(Cast::FpToUi), Escape::Conversion(Cast::FpToSi),
        ] {
            let GuardedValues { mut k, condition, other, old, saved } = guarded_values();
            let (zero, one) = (k.m.i32(0), k.m.i32(1));
            // A valid observation is not enough: every other use must agree.
            let sum = k.m.bin(k.b, Bin::Add, saved, one);
            let observed = k.m.select(k.b, condition, sum, old);
            k.m.call(k.b, k.writes, vec![zero, observed]);
            let escaped = k.m.bin(k.b, Bin::Xor, saved, one);
            let output = match escape {
                Escape::Store => {
                    k.m.call(k.b, k.writes, vec![one, escaped]);
                    k.m.terminate(k.b, Term::Ret);
                    None
                }
                Escape::Memory => {
                    let read = k.m.call(k.b, k.reads, vec![escaped, zero]);
                    Some((k.b, condition, read, true))
                }
                Escape::Wave | Escape::Handle => {
                    let i32t = k.m.int(32);
                    let fty = k.m.func_ty(i32t, vec![i32t, i32t, i32t]);
                    k.m.ptr(fty);
                    let (name, opcode) = if matches!(escape, Escape::Wave) {
                        ("dx.op.waveReadLaneAt.i32", 117)
                    } else {
                        ("dx.op.createHandleFromHeap", 218)
                    };
                    // Even a ReadNone declaration is not a math operation.
                    let f = k.m.function(name, fty, Some(Attr::ReadNone), false);
                    let op = k.m.i32(opcode);
                    let value = k.m.call(k.b, f, vec![op, escaped, zero]);
                    Some((k.b, condition, value, true))
                }
                Escape::Phi => {
                    let (left, right, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
                    k.m.terminate(k.b, Term::CondBr(other, left, right));
                    k.m.terminate(left, Term::Br(join));
                    k.m.terminate(right, Term::Br(join));
                    let i32t = k.m.int(32);
                    let value = k.m.phi(join, i32t);
                    k.m.set_phi(value, vec![(escaped, left), (old, right)]);
                    Some((join, condition, value, true))
                }
                Escape::Branch => {
                    let c = k.m.cmp(k.b, pred::NE, escaped, zero);
                    let (left, right) = (k.m.new_block(), k.m.new_block());
                    k.m.terminate(k.b, Term::CondBr(c, left, right));
                    for (block, value) in [(left, one), (right, zero)] {
                        k.m.call(block, k.writes, vec![one, value]);
                        k.m.terminate(block, Term::Ret);
                    }
                    None
                }
                Escape::SelectCondition => {
                    let c = k.m.cmp(k.b, pred::NE, escaped, zero);
                    let value = k.m.select(k.b, c, one, zero);
                    Some((k.b, condition, value, true))
                }
                Escape::OtherCondition => Some((k.b, other, escaped, true)),
                Escape::OtherArm => Some((k.b, condition, escaped, false)),
                Escape::Division(op) => {
                    let value = k.m.bin(k.b, op, one, escaped);
                    Some((k.b, condition, value, true))
                }
                Escape::Conversion(op) => {
                    let (i32t, f32t) = (k.m.int(32), k.m.float());
                    let value = k.m.cast(k.b, Cast::Bitcast, escaped, f32t);
                    let value = k.m.cast(k.b, op, value, i32t);
                    Some((k.b, condition, value, true))
                }
            };
            if let Some((block, c, value, arm)) = output {
                let (yes, no) = if arm { (value, old) } else { (old, value) };
                let observed = k.m.select(block, c, yes, no);
                k.m.call(block, k.writes, vec![one, observed]);
                k.m.terminate(block, Term::Ret);
            }
            let before = k.m.write();
            assert!(!k.m.simplify_guarded_values(), "{escape:?}");
            assert_eq!(k.m.write(), before, "{escape:?}: the unproved graph changed");
        }
    }

    #[test]
    fn guards_leave_graphs_beyond_the_proof_budget() {
        for wide in [false, true] {
            let GuardedValues { mut k, condition, old, saved, .. } = guarded_values();
            let one = k.m.i32(1);
            let mut value = saved;
            for i in 0..if wide { 300 } else { 70 } {
                value = k.m.bin(k.b, Bin::Add, if wide { saved } else { value }, one);
                if wide || i == 69 {
                    let observed = k.m.select(k.b, condition, value, old);
                    let at = k.m.i32(i);
                    k.m.call(k.b, k.writes, vec![at, observed]);
                }
            }
            k.m.terminate(k.b, Term::Ret);
            let before = k.m.write();
            assert!(!k.m.simplify_guarded_values(), "wide={wide}");
            assert_eq!(k.m.write(), before);
        }
    }

    #[test]
    fn unread_results_without_effect_are_dropped() {
        let Kit {
            mut m,
            b,
            pure,
            reads,
            writes,
        } = kit();
        let (one, two) = (m.i32(1), m.i32(2));
        let used = m.call(b, reads, vec![one, two]);
        let dead = m.call(b, reads, vec![two, one]);
        let chain = m.bin(b, Bin::Add, dead, one);
        let _unread = m.call(b, pure, vec![chain, two]);
        // A store's result is unread and stays, with what it reads.
        let kept = m.bin(b, Bin::Add, used, two);
        m.call(b, writes, vec![kept, one]);
        m.terminate(b, Term::Ret);
        m.optimise(DEAD);
        assert_eq!(body(&m, b), 3, "the load, the add and the store");
        m.write();
    }

    #[test]
    fn branch_conditions_and_phi_cycles() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let (zero, one) = (m.i32(0), m.i32(1));
        let (head, exit) = (m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        // A counter that decides the branch, and a register that only
        // feeds itself round the loop.
        let count = m.phi(head, i32t);
        let idle = m.phi(head, i32t);
        let next = m.bin(head, Bin::Add, count, one);
        let idle_next = m.call(head, reads, vec![idle, one]);
        let more = m.cmp(head, pred::IULT, next, one);
        m.terminate(head, Term::CondBr(more, head, exit));
        m.set_phi(count, vec![(zero, b), (next, head)]);
        m.set_phi(idle, vec![(zero, b), (idle_next, head)]);
        m.call(exit, writes, vec![zero, one]);
        m.terminate(exit, Term::Ret);
        m.optimise(DEAD);
        assert_eq!(m.blocks[head].phis.len(), 1, "the counter");
        assert_eq!(body(&m, head), 2, "the step and the test");
        assert_eq!(body(&m, exit), 1);
        m.write();
    }

    #[test]
    fn wave_operations_have_no_effect_of_their_own() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let first = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let barrier =
            k.m.function("dx.op.barrier", fty, Some(Attr::NoDuplicate), false);
        let one = k.m.i32(1);
        k.m.call(k.b, first, vec![one, one]);
        k.m.call(k.b, barrier, vec![one, one]);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(DEAD);
        assert_eq!(body(&k.m, k.b), 1, "the barrier");
        // The declarations nothing calls any more are gone, and the call
        // that stayed names its function by the new number.
        let names: Vec<&str> = k.m.funcs.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["main", "dx.op.barrier"]);
        let Op::Call(f, _) = k.m.insts[k.m.blocks[k.b].body[0] as usize].op else {
            panic!("a call");
        };
        assert_eq!(k.m.funcs[f as usize].name, "dx.op.barrier");
        k.m.write();
    }

    /// The operands of each store left in block `b`.
    fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn constants_and_identities_fold() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
            ..
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (zero, one, all) = (m.i32(0), m.i32(1), m.i32(u32::MAX));
        let x = m.call(b, reads, vec![one, one]);
        // x + 0, -1 & x, x >> 0, x * 1, x | x: all x.
        let a = m.bin(b, Bin::Add, x, zero);
        let a = m.bin(b, Bin::And, all, a);
        let a = m.bin(b, Bin::LShr, a, zero);
        let a = m.bin(b, Bin::Mul, a, one);
        let a = m.bin(b, Bin::Or, a, a);
        // There and back.
        let f = m.cast(b, Cast::Bitcast, a, f32t);
        let a = m.cast(b, Cast::Bitcast, f, i32t);
        // Constants: (262168 >> 16) & 127 = 4, 7 & 31 = 7, -8 >>s 1 = -4.
        let k = m.i32(262168);
        let sixteen = m.i32(16);
        let k = m.bin(b, Bin::LShr, k, sixteen);
        let k127 = m.i32(127);
        let k = m.bin(b, Bin::And, k, k127);
        let minus8 = m.i32(-8i32 as u32);
        let s = m.bin(b, Bin::AShr, minus8, one);
        // A shift by the width is left alone.
        let k32 = m.i32(32);
        let wide = m.bin(b, Bin::Shl, one, k32);
        // A select between a value and itself, and on a constant.
        let c = m.cmp(b, pred::IULT, zero, one);
        let sel = m.select(b, c, a, wide);
        let same = m.select(b, c, sel, sel);
        m.call(b, writes, vec![same, k]);
        m.call(b, writes, vec![s, wide]);
        m.terminate(b, Term::Ret);
        m.optimise(FOLD | DEAD);
        assert_eq!(body(&m, b), 4, "the read, the wide shift and two stores");
        let four = m.i32(4);
        let minus4 = m.i32(-4i32 as u32);
        let stores = stores(&m, b);
        assert_eq!(stores, [vec![x, four], vec![minus4, wide]]);
        m.write();
    }

    #[test]
    fn float_arithmetic_is_not_folded() {
        let Kit {
            mut m, b, writes, ..
        } = kit();
        let f32t = m.float();
        let fty = m.func_ty(f32t, vec![f32t, f32t]);
        let input = m.function("dx.op.loadInput.f32", fty, Some(Attr::ReadNone), false);
        let (zero, one, two) = (m.f32(0), m.f32(1.0f32.to_bits()), m.f32(2.0f32.to_bits()));
        let x = m.call(b, input, vec![zero, zero]);
        let y = m.call(b, input, vec![one, one]);
        let a = m.bin(b, Bin::Add, x, zero);
        let p = m.bin(b, Bin::Mul, a, one);
        // The same sum the other way round is another instruction.
        let xy = m.bin(b, Bin::Add, x, y);
        let yx = m.bin(b, Bin::Add, y, x);
        // Constants compare here: 1 < 2, and nothing equals a NaN.
        let nan = m.f32(f32::NAN.to_bits());
        let lt = m.cmp(b, pred::OLT, one, two);
        let eq = m.cmp(b, pred::OEQ, nan, nan);
        let une = m.cmp(b, pred::UNE, nan, one);
        let sel = m.select(b, lt, xy, yx);
        let sel = m.select(b, eq, p, sel);
        let sel = m.select(b, une, sel, p);
        m.call(b, writes, vec![sel, p]);
        m.terminate(b, Term::Ret);
        m.optimise(ALL);
        // Two inputs, x + 0.0, * 1.0, x + y and the store: y + x and the
        // selects are gone.
        assert_eq!(body(&m, b), 6);
        assert_eq!(stores(&m, b), [[xy, p]]);
        m.write();
    }

    /// entry: `c = x < y`, branch to `then` or `other`, which join.
    struct Diamond {
        k: Kit,
        x: V,
        y: V,
        c: V,
        then: usize,
        other: usize,
        join: usize,
    }

    fn diamond() -> Diamond {
        let mut k = kit();
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, one]);
        let y = k.m.call(k.b, k.reads, vec![two, two]);
        let c = k.m.cmp(k.b, pred::IULT, x, y);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, other));
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        Diamond {
            k,
            x,
            y,
            c,
            then,
            other,
            join,
        }
    }

    #[test]
    fn cfg_folds_only_empty_private_diamonds() {
        let Diamond { mut k, x, y, then, other, join, .. } = diamond();
        k.m.call(join, k.writes, vec![x, y]);
        // Without the opt-in, a dead condition still belongs to its branch.
        k.m.optimise(DEAD);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(..))));
        k.m.optimise(DEAD | CFG);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Br(j)) if j == join));
        assert!(!k.m.reached()[then] && !k.m.reached()[other]);
        assert_eq!(stores(&k.m, join), [[x, y]]);
        assert_eq!(body(&k.m, k.b), 2, "only the two values used by the store");
        assert!(!k.m.fold_empty_branches());
        k.m.write();

        for effect in [true, false] {
            let Diamond { mut k, x, y, then, other, join, .. } = diamond();
            if effect {
                k.m.call(then, k.writes, vec![x, y]);
            } else {
                let ty = k.m.int(32);
                let p = k.m.phi(join, ty);
                k.m.set_phi(p, vec![(x, then), (y, other)]);
                k.m.call(join, k.writes, vec![p, y]);
            }
            k.m.optimise(DEAD | CFG);
            assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(..))));
            k.m.write();
        }
    }

    #[test]
    fn cfg_duplicate_branch_requires_agreeing_phi_edges() {
        for agree in [true, false] {
            let mut k = kit();
            let (one, two) = (k.m.i32(1), k.m.i32(2));
            let x = k.m.call(k.b, k.reads, vec![one, two]);
            let c = k.m.cmp(k.b, pred::NE, x, one);
            let join = k.m.new_block();
            k.m.terminate(k.b, Term::CondBr(c, join, join));
            let ty = k.m.int(32);
            let p = k.m.phi(join, ty);
            k.m.set_phi(p, vec![(one, k.b), (if agree { one } else { two }, k.b)]);
            k.m.call(join, k.writes, vec![p, two]);
            k.m.terminate(join, Term::Ret);
            assert_eq!(k.m.fold_empty_branches(), agree);
            let V::Inst(p) = p else { panic!() };
            let Op::Phi(incoming) = &k.m.insts[p as usize].op else { panic!() };
            assert_eq!(incoming.len(), if agree { 1 } else { 2 });
            if agree {
                assert!(matches!(k.m.blocks[k.b].term, Some(Term::Br(j)) if j == join));
                k.m.write();
            } else {
                assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(..))));
            }
        }
    }

    #[test]
    fn cfg_keeps_shared_arms_and_abort_targets() {
        for abort in [true, false] {
            let Diamond { mut k, then, other, join, .. } = diamond();
            if abort {
                k.m.aborts.push(join);
            } else {
                // The other arm is also a predecessor of the first arm.
                k.m.blocks[other].term = Some(Term::Br(then));
            }
            assert!(!k.m.fold_empty_branches());
            assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(..))));
        }
    }

    #[test]
    fn a_value_is_reused_below_its_block_and_not_beside_it() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    pure,
                    writes,
                    ..
                },
            x,
            y,
            then,
            other,
            join,
            ..
        } = diamond();
        // The entry's value again in a branch; a branch's value again in
        // the other branch and in the join (neither is on every path).
        let top = m.call(b, pure, vec![x, y]);
        m.call(b, writes, vec![top, top]);
        let again = m.call(then, pure, vec![x, y]);
        let side = m.bin(then, Bin::Add, y, x);
        m.call(then, writes, vec![again, side]);
        let beside = m.bin(other, Bin::Add, x, y);
        m.call(other, writes, vec![beside, beside]);
        let after = m.bin(join, Bin::Add, x, y);
        m.call(join, writes, vec![after, after]);
        m.optimise(REUSE);
        assert_eq!(stores(&m, then), [[top, side]]);
        assert_eq!(body(&m, then), 2);
        assert_eq!(body(&m, other), 2);
        assert_eq!(body(&m, join), 2);
        m.write();
    }

    #[test]
    fn reversed_comparison_predicates_preserve_edge_truth_values() {
        use std::cmp::Ordering::{Equal, Greater, Less};
        // DXIL's float predicate bits select equal, greater, less,
        // and unordered respectively. Include both signed zeros, NaN
        // payloads (including signalling NaN), infinities and subnormals.
        let floats = [0, 0x8000_0000, 1, 0x8000_0001, 0x3f80_0000,
            0xbf80_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0123, 0x7f80_0001];
        let relation = |a: u32, b: u32| match f32::from_bits(a).partial_cmp(&f32::from_bits(b)) {
            Some(Equal) => 1, Some(Greater) => 2, Some(Less) => 4, None => 8,
        };
        for p in 0..=15 {
            let reverse = reversed_compare(p).unwrap();
            assert_eq!(reversed_compare(reverse), Some(p));
            for a in floats {
                for b in floats {
                    assert_eq!(p & relation(a, b) != 0, reverse & relation(b, a) != 0);
                }
            }
        }
        let integers = [0u32, 1, 2, 0x7fff_ffff, 0x8000_0000, u32::MAX];
        let holds = |p, a: u32, b: u32| match p {
            pred::EQ => a == b, pred::NE => a != b,
            pred::IUGT => a > b, pred::IUGE => a >= b,
            pred::IULT => a < b, pred::IULE => a <= b,
            pred::SGT => (a as i32) > (b as i32), pred::SGE => (a as i32) >= (b as i32),
            pred::SLT => (a as i32) < (b as i32), pred::SLE => (a as i32) <= (b as i32),
            _ => unreachable!(),
        };
        for p in pred::EQ..=pred::SLE {
            let reverse = reversed_compare(p).unwrap();
            assert_eq!(reversed_compare(reverse), Some(p));
            for a in integers {
                for b in integers {
                    assert_eq!(holds(p, a, b), holds(reverse, b, a));
                }
            }
        }
        assert_eq!(reversed_compare(16), None);
        assert_eq!(reversed_compare(255), None);
    }

    #[test]
    fn exact_comparison_cse_reuses_reversed_operands_only_when_enabled() {
        for exact in [false, true] {
            let Kit { mut m, b, reads, writes, .. } = kit();
            let (zero, one) = (m.i32(0), m.i32(1));
            let x = m.call(b, reads, vec![one, one]);
            let ty = m.float();
            let x = m.cast(b, Cast::Bitcast, x, ty);
            let z = m.f32(0);
            // Same zero comparison, as emitted by consecutive legacy
            // multiply and another use of the same value.
            let first = m.cmp(b, pred::OEQ, x, z);
            let second = m.cmp(b, pred::OEQ, z, x);
            let gt = m.cmp(b, pred::OGT, x, z);
            let lt_reversed = m.cmp(b, pred::OLT, z, x);
            let gt_reversed = m.cmp(b, pred::OGT, z, x);
            let unordered = m.cmp(b, pred::UEQ, x, z);
            for c in [first, second, gt, lt_reversed, gt_reversed, unordered] {
                let v = m.select(b, c, one, zero);
                m.call(b, writes, vec![v, zero]);
            }
            m.terminate(b, Term::Ret);
            m.optimise(REUSE | DEAD | if exact { EXACT } else { 0 });
            let comparisons = m.blocks[b].body.iter().filter(|&&i| matches!(m.insts[i as usize].op, Op::Cmp(..))).count();
            assert_eq!(comparisons, if exact { 4 } else { 6 });
            let stored = stores(&m, b);
            assert_eq!(stored[0] == stored[1], exact);
            assert_eq!(stored[2] == stored[3], exact);
            assert_ne!(stored[2], stored[4]);
            assert_ne!(stored[0], stored[5]);
            m.write();
        }
    }

    #[test]
    fn exact_comparison_cse_does_not_cross_sibling_blocks() {
        let Diamond { mut k, x, y, then, other, join, .. } = diamond();
        let (zero, one) = (k.m.i32(0), k.m.i32(1));
        let (a, b, c) = (k.m.cmp(then, pred::EQ, x, y), k.m.cmp(other, pred::EQ, y, x), k.m.cmp(join, pred::EQ, y, x));
        for (block, c) in [(then, a), (other, b), (join, c)] {
            let v = k.m.select(block, c, one, zero);
            k.m.call(block, k.writes, vec![v, zero]);
        }
        k.m.optimise(REUSE | EXACT | DEAD);
        for block in [then, other, join] {
            assert_eq!(body(&k.m, block), 3, "each block needs its own comparison");
        }
        k.m.write();
    }

    #[test]
    fn a_branch_taken_says_what_its_condition_is() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            c,
            then,
            other,
            join,
        } = diamond();
        let three = m.i32(3);
        let d = m.call(b, reads, vec![three, three]);
        let d = m.cmp(b, pred::NE, d, three);
        let both = m.bin(b, Bin::And, c, d);
        // Behind the branch: the condition again (a guard), its opposite
        // comparison, and a guarded write.
        let guard = m.bin(then, Bin::And, c, d);
        let old = m.select(then, guard, x, y);
        let not = m.cmp(then, pred::IUGE, x, y);
        let new = m.select(then, not, y, old);
        m.call(then, writes, vec![new, new]);
        let kept = m.select(other, c, x, y);
        m.call(other, writes, vec![kept, kept]);
        // After the join nothing is known.
        let open = m.select(join, c, x, y);
        m.call(join, writes, vec![open, open]);
        m.optimise(FOLD | FACTS);
        // then: select(d, x, y) and the store; other: y is stored.
        assert_eq!(body(&m, then), 2);
        let V::Inst(sel) = stores(&m, then)[0][0] else {
            panic!()
        };
        assert!(matches!(m.insts[sel as usize].op, Op::Select(g, a, z) if (g, a, z) == (d, x, y)));
        assert_eq!(stores(&m, other), [[y, y]]);
        assert_eq!(body(&m, join), 2);
        let _ = both;
        m.write();

        // Both terms of an `and` that held hold behind it.
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            c,
            ..
        } = diamond();
        let three = m.i32(3);
        let d = m.call(b, reads, vec![three, three]);
        let d = m.cmp(b, pred::NE, d, three);
        let both = m.bin(b, Bin::And, c, d);
        let (inner, out) = (m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(both, inner, out));
        let a = m.select(inner, c, x, y);
        let z = m.select(inner, d, a, y);
        m.call(inner, writes, vec![z, z]);
        m.terminate(inner, Term::Br(out));
        // Where the `and` did not hold either term may.
        let w = m.select(out, d, x, y);
        m.call(out, writes, vec![w, w]);
        m.terminate(out, Term::Ret);
        m.optimise(FOLD | FACTS);
        assert_eq!(stores(&m, inner), [[x, x]]);
        assert_eq!(body(&m, out), 2);
        m.write();
    }

    #[test]
    fn a_branch_on_a_constant_goes_one_way() {
        let Diamond {
            k: Kit {
                mut m, b, writes, ..
            },
            x,
            y,
            c,
            then,
            other,
            join,
        } = diamond();
        let i32t = m.int(32);
        // Behind the branch the same test again: its other side is never
        // run, and the join behind it has one value.
        let (deep, never, meet) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(then, Term::CondBr(c, deep, never));
        m.terminate(deep, Term::Br(meet));
        m.call(never, writes, vec![y, y]);
        m.terminate(never, Term::Br(meet));
        let p = m.phi(meet, i32t);
        m.set_phi(p, vec![(x, deep), (y, never)]);
        m.call(meet, writes, vec![p, p]);
        m.terminate(meet, Term::Br(join));
        let q = m.phi(join, i32t);
        m.set_phi(q, vec![(p, meet), (y, other)]);
        m.call(join, writes, vec![q, q]);
        m.optimise(ALL);
        assert!(matches!(m.blocks[then].term, Some(Term::Br(t)) if t == deep));
        assert_eq!(stores(&m, meet), [[x, x]]);
        assert!(m.blocks[meet].phis.is_empty());
        assert_eq!(body(&m, never), 0, "emptied: nothing reaches it");
        let Op::Phi(incoming) = &m.insts[m.blocks[join].phis[0] as usize].op else {
            panic!()
        };
        assert_eq!(incoming, &vec![(x, meet), (y, other)]);
        let _ = b;
        m.write();
    }

    #[test]
    fn a_read_is_reused_within_its_block_until_a_store() {
        let Diamond {
            k:
                Kit {
                    mut m,
                    b,
                    reads,
                    writes,
                    ..
                },
            x,
            y,
            then,
            ..
        } = diamond();
        let i32t = m.int(32);
        // The entry reads (1, 1) for x: again in the entry it is x; in the
        // next block it is read again.
        let one = m.i32(1);
        let again = m.call(b, reads, vec![one, one]);
        m.call(b, writes, vec![again, y]);
        let after = m.call(b, reads, vec![one, one]);
        let twice = m.call(b, reads, vec![one, one]);
        let sum = m.bin(b, Bin::Add, after, twice);
        m.call(b, writes, vec![sum, sum]);
        let below = m.call(then, reads, vec![one, one]);
        m.call(then, writes, vec![below, below]);
        // A constant buffer cannot change: one load for the function.
        let cfty = m.func_ty(i32t, vec![i32t, i32t]);
        let cb = m.function(
            "dx.op.cbufferLoadLegacy.i32",
            cfty,
            Some(Attr::ReadOnly),
            false,
        );
        let top = m.call(b, cb, vec![one, one]);
        m.call(b, writes, vec![top, top]);
        let under = m.call(then, cb, vec![one, one]);
        m.call(then, writes, vec![under, under]);
        m.optimise(REUSE | LOADS);
        let stores = stores(&m, b);
        assert_eq!(stores[0], [x, y], "the second read is the first");
        let V::Inst(sum) = stores[1][0] else { panic!() };
        assert!(
            matches!(m.insts[sum as usize].op, Op::Bin(Bin::Add, a, z) if a == after && z == after),
            "read again after the store, once"
        );
        assert_eq!(stores[2], [top, top]);
        assert_eq!(
            super::tests::stores(&m, then),
            [vec![below, below], vec![top, top]]
        );
        m.write();
    }

    #[test]
    fn a_join_of_one_value_and_two_equal_joins() {
        let Diamond {
            k: Kit { mut m, writes, .. },
            x,
            y,
            then,
            other,
            join,
            ..
        } = diamond();
        let i32t = m.int(32);
        let one = m.phi(join, i32t);
        m.set_phi(one, vec![(x, then), (x, other)]);
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, then), (y, other)]);
        let q = m.phi(join, i32t);
        m.set_phi(q, vec![(y, other), (x, then)]);
        m.call(join, writes, vec![one, p]);
        let sum = m.bin(join, Bin::Add, p, q);
        m.call(join, writes, vec![sum, q]);
        m.optimise(FOLD | REUSE);
        assert_eq!(
            m.blocks[join].phis,
            [match p {
                V::Inst(i) => i,
                _ => unreachable!(),
            }]
        );
        let stores = stores(&m, join);
        assert_eq!(stores[0], [x, p]);
        assert_eq!(stores[1][1], p);
        m.write();
    }

    // ---- TRAIL: the barriers that end an exchange of the host waves ----

    /// `main` with shared memory and the functions of an exchange: a barrier, and stores to
    /// the slots.
    struct Slots {
        m: Module,
        b: usize,
        barrier: V,
        lds: V,
    }

    fn slots() -> Slots {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let bty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(bty);
        let barrier = m.function("dx.op.barrier", bty, Some(Attr::NoDuplicate), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let arr = m.array(16, i32t);
        let lds = m.global("lds", arr, 3);
        let b = m.new_block();
        Slots { m, b, barrier, lds }
    }

    impl Slots {
        /// A group barrier of `mode` (9: waits for the group and fences shared memory).
        fn sync(&mut self, mode: u32) -> V {
            let (op, mode) = (self.m.i32(80), self.m.i32(mode));
            self.m.call(self.b, self.barrier, vec![op, mode])
        }
        /// A store to dword `at`.
        fn store(&mut self, at: u32) -> V {
            let (i, v) = (self.m.i32(at), self.m.i32(7));
            let p = self.m.element(self.b, self.lds, i);
            self.m.store(self.b, p, v);
            self.m.last_inst()
        }
        fn barriers(&self) -> usize {
            self.m.blocks[self.b]
                .body
                .iter()
                .filter(|&&i| matches!(&self.m.insts[i as usize].op, Op::Call(f, _) if self.m.funcs[*f as usize].name == "dx.op.barrier"))
                .count()
        }
    }

    /// An exchange of `set`: write, meet, read, and the barrier that ends it.
    fn exchange(k: &mut Slots, set: u8, at: u32) -> V {
        let w = k.store(at);
        k.m.mark_exchange(w, Exchange::Writes(set));
        k.sync(9);
        let i = k.m.i32(at);
        let p = k.m.element(k.b, k.lds, i);
        k.m.load(k.b, p);
        let end = k.sync(9);
        k.m.mark_exchange(end, Exchange::Ends(set));
        end
    }

    #[test]
    fn exchanges_that_take_their_slots_in_turn_share_a_barrier() {
        let mut k = slots();
        let first = exchange(&mut k, 0, 0);
        let second = exchange(&mut k, 1, 4);
        let third = exchange(&mut k, 0, 0);
        k.m.terminate(k.b, Term::Ret);
        assert_eq!(k.barriers(), 6);
        k.m.optimise(TRAIL);
        // The first one's end: the second exchange writes the other set and meets before the
        // first set is written again. The second's: the same by the third. The last stays
        // (nothing in its block follows it).
        let left: Vec<V> = k.m.blocks[k.b].body.iter().map(|&i| V::Inst(i)).collect();
        assert!(!left.contains(&first) && !left.contains(&second) && left.contains(&third));
        assert_eq!(k.barriers(), 4);
        k.m.write();
    }

    #[test]
    fn a_barrier_stays_where_the_next_write_is_to_its_own_slots() {
        let mut k = slots();
        let first = exchange(&mut k, 0, 0);
        // the same set again: the end of the first is what keeps its slots from being
        // written while the other half still reads them
        let second = exchange(&mut k, 0, 0);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(TRAIL);
        let left: Vec<V> = k.m.blocks[k.b].body.iter().map(|&i| V::Inst(i)).collect();
        assert!(left.contains(&first) && left.contains(&second));
        assert_eq!(k.barriers(), 4);
        k.m.write();
    }

    #[test]
    fn a_store_the_pass_cannot_place_or_a_barrier_that_does_not_wait_keeps_the_end() {
        // a store of no exchange (it may be to the slots)
        let mut k = slots();
        let end = exchange(&mut k, 0, 0);
        k.store(2);
        k.sync(9);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(TRAIL);
        assert!(k.m.blocks[k.b].body.contains(&match end {
            V::Inst(i) => i,
            _ => unreachable!(),
        }));
        // a barrier that fences and does not wait, one that waits and does not fence
        for mode in [8, 1] {
            let mut k = slots();
            let end = exchange(&mut k, 0, 0);
            k.sync(mode);
            k.m.terminate(k.b, Term::Ret);
            k.m.optimise(TRAIL);
            assert!(k.m.blocks[k.b].body.contains(&match end {
                V::Inst(i) => i,
                _ => unreachable!(),
            }));
        }
        // the end of an exchange with another end after it, and nothing else: both stay
        let mut k = slots();
        exchange(&mut k, 0, 0);
        exchange(&mut k, 1, 4);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(TRAIL);
        assert_eq!(k.barriers(), 3, "the first end goes (the second's meeting follows), the last stays");
    }

    // ---- SELECTS and RUNS: clearing shared memory with a barrier between the stores ----

    fn barrier_count(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.barrier"))
            .count()
    }

    /// A barrier, a lane-guarded region of one store of `value` to `dword` and a barrier
    /// after it, for each of `stores`; a read of shared memory at the end if `read`. (How a
    /// program that clears shared memory in guarded regions is lowered.) `select` makes the
    /// dword and the value selects above the first branch, picked there by its guard, as the
    /// lowering makes them, instead of constants.
    fn regions(stores: &[(u32, u32)], read: bool, select: bool) -> Slots {
        let mut k = slots();
        let i32t = k.m.int(32);
        let f2 = k.m.func_ty(i32t, vec![i32t, i32t]);
        k.m.ptr(f2);
        let input = k.m.function("dx.op.loadInput.i32", f2, Some(Attr::ReadNone), false);
        let (a, b) = (k.m.i32(0), k.m.i32(1));
        let lane = k.m.call(k.b, input, vec![a, b]);
        let guard = k.m.cmp(k.b, pred::EQ, lane, a);
        let spare = k.m.call(k.b, input, vec![b, b]);
        k.sync(9);
        let mut cur = k.b;
        for &(dword, value) in stores {
            let (region, join) = (k.m.new_block(), k.m.new_block());
            k.m.terminate(cur, Term::CondBr(guard, region, join));
            let (at, val) = if select {
                let (d, v) = (k.m.i32(dword), k.m.i32(value));
                (k.m.select(k.b, guard, d, spare), k.m.select(k.b, guard, v, spare))
            } else {
                (k.m.i32(dword), k.m.i32(value))
            };
            let zero = k.m.i32(0);
            let index = if select { k.m.bin(region, Bin::Add, at, zero) } else { at };
            let p = k.m.element(region, k.lds, index);
            k.m.store(region, p, val);
            k.m.terminate(region, Term::Br(join));
            cur = join;
            let (op, mode) = (k.m.i32(80), k.m.i32(9));
            k.m.call(cur, k.barrier, vec![op, mode]);
        }
        if read {
            let i = k.m.i32(9);
            let p = k.m.element(cur, k.lds, i);
            k.m.load(cur, p);
        }
        k.m.terminate(cur, Term::Ret);
        k
    }

    #[test]
    fn the_barriers_between_stores_of_constants_to_other_dwords_go() {
        let mut k = regions(&[(1, 0), (2, 0), (3, 0)], false, false);
        assert_eq!(barrier_count(&k.m), 4);
        k.m.optimise(RUNS);
        // The first has no store before it, the last none after it; the two between do.
        assert_eq!(barrier_count(&k.m), 2);
        k.m.write();
        // a read after the last store: its barrier stays, and so does the last one before it
        let mut k = regions(&[(1, 0), (2, 0)], true, false);
        k.m.optimise(RUNS);
        assert_eq!(barrier_count(&k.m), 2);
        k.m.write();
    }

    #[test]
    fn a_barrier_stays_between_stores_that_may_disagree_about_a_dword() {
        // one dword, two values
        let mut k = regions(&[(1, 0), (1, 5)], false, false);
        k.m.optimise(RUNS);
        assert_eq!(barrier_count(&k.m), 3);
        // one dword, one value: the order does not matter
        let mut k = regions(&[(1, 7), (1, 7)], false, false);
        k.m.optimise(RUNS);
        assert_eq!(barrier_count(&k.m), 2);
        // a dword that is not a constant
        let mut k = regions(&[(1, 0), (2, 0)], false, true);
        k.m.optimise(RUNS);
        assert_eq!(barrier_count(&k.m), 3, "selects are not constants without the facts");
        k.m.write();
    }

    #[test]
    fn what_a_branch_says_reaches_the_selects_made_before_it() {
        let mut k = regions(&[(1, 0), (2, 0), (3, 0)], false, true);
        k.m.optimise(ALL | RUNS);
        assert_eq!(barrier_count(&k.m), 4, "the selects hide the constants");
        k.m.optimise(ALL | SELECTS | RUNS);
        assert_eq!(barrier_count(&k.m), 2);
        k.m.write();
    }

    #[test]
    fn a_select_in_a_branch_is_the_arm_its_condition_picks() {
        let Diamond {
            k: Kit { mut m, b, writes, .. },
            x,
            y,
            c,
            then,
            other,
            ..
        } = diamond();
        let (five, six) = (m.i32(5), m.i32(6));
        let s = m.select(b, c, five, six);
        let t = m.bin(b, Bin::Add, x, y);
        m.call(then, writes, vec![s, t]);
        m.call(other, writes, vec![s, t]);
        m.optimise(FACTS);
        assert_eq!(stores(&m, then), [[s, t]], "without the pass the select stays");
        m.optimise(SELECTS);
        assert_eq!(stores(&m, then), [[five, t]]);
        assert_eq!(stores(&m, other), [[six, t]]);
        m.write();
    }

    // ---- HOIST: a handle made in blocks that do not dominate each other ----

    #[test]
    fn equal_heap_indices_keep_different_nonuniform_kinds() {
        for second_nonuniform in [false, true] {
            let Kit { mut m, b, reads, writes, .. } = kit();
            let i32t = m.int(32);
            let i1t = m.int(1);
            let ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
            m.ptr(ty);
            let heap = m.function("dx.op.createHandleFromHeap", ty, Some(Attr::ReadNone), false);
            let (one, op) = (m.i32(1), m.i32(218));
            let (no, yes) = (m.bool(false), m.bool(true));
            let x = m.call(b, reads, vec![one, one]);
            let a = m.bin(b, Bin::Add, x, one);
            let first = m.call(b, heap, vec![op, a, no, yes]);
            let a = m.bin(b, Bin::Add, x, one);
            let flag = m.bool(second_nonuniform);
            let second = m.call(b, heap, vec![op, a, no, flag]);
            m.call(b, writes, vec![first, second]);
            m.terminate(b, Term::Ret);
            m.optimise(REUSE | LOADS | DEAD);
            let stores = stores(&m, b);
            let index = |h: V| {
                let V::Inst(i) = h else { panic!("handle") };
                let Op::Call(_, args) = &m.insts[i as usize].op else { panic!("call") };
                args[1]
            };
            assert_eq!(index(stores[0][0]) == index(stores[0][1]), second_nonuniform);
        }
    }

    /// `main`; the entry reads a value, and the functions that make and annotate a heap handle.
    struct Handles {
        m: Module,
        entry: usize,
        x: V,
        make: V,
        annotate: V,
        writes: V,
    }

    fn handles() -> Handles {
        let mut k = kit();
        let i32t = k.m.int(32);
        let f2 = k.m.func_ty(i32t, vec![i32t, i32t]);
        let f3 = k.m.func_ty(i32t, vec![i32t, i32t, i32t]);
        k.m.ptr(f2);
        k.m.ptr(f3);
        let make = k.m.function("dx.op.createHandleFromHeap", f3, Some(Attr::ReadNone), false);
        let annotate = k.m.function("dx.op.annotateHandle", f3, Some(Attr::ReadNone), false);
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, two]);
        Handles {
            m: k.m,
            entry: k.b,
            x,
            make,
            annotate,
            writes: k.writes,
        }
    }

    impl Handles {
        /// The handle of heap index `x + 5` in `block`, used by a store.
        fn use_in(&mut self, block: usize) {
            let (five, op, flag) = (self.m.i32(5), self.m.i32(218), self.m.i32(0));
            let index = self.m.bin(block, Bin::Add, self.x, five);
            let made = self.m.call(block, self.make, vec![op, index, flag]);
            let (op, props) = (self.m.i32(216), self.m.i32(11));
            let handle = self.m.call(block, self.annotate, vec![op, made, props]);
            self.m.call(block, self.writes, vec![handle, handle]);
        }

        fn made(&self) -> usize {
            self.m
                .blocks
                .iter()
                .flat_map(|b| &b.body)
                .filter(|&&i| matches!(&self.m.insts[i as usize].op, Op::Call(f, _) if self.m.funcs[*f as usize].name == "dx.op.createHandleFromHeap"))
                .count()
        }

        fn made_in(&self, block: usize) -> usize {
            self.m.blocks[block]
                .body
                .iter()
                .filter(|&&i| matches!(&self.m.insts[i as usize].op, Op::Call(f, _) if self.m.funcs[*f as usize].name == "dx.op.createHandleFromHeap"))
                .count()
        }
    }

    #[test]
    fn a_handle_both_branches_make_is_made_above_them() {
        let mut h = handles();
        let (then, other, join) = (h.m.new_block(), h.m.new_block(), h.m.new_block());
        let c = h.m.cmp(h.entry, pred::IULT, h.x, h.x);
        h.m.terminate(h.entry, Term::CondBr(c, then, other));
        h.use_in(then);
        h.use_in(other);
        h.m.terminate(then, Term::Br(join));
        h.m.terminate(other, Term::Br(join));
        h.m.terminate(join, Term::Ret);
        assert_eq!(h.made(), 2);
        h.m.optimise(DEAD | REUSE);
        assert_eq!(h.made(), 2, "neither dominates the other: the clean-up as it was keeps both");
        h.m.optimise(HOIST);
        assert_eq!((h.made(), h.made_in(h.entry)), (1, 1), "once, in the entry");
        assert_eq!((h.made_in(then), h.made_in(other)), (0, 0));
        h.m.write();
    }

    #[test]
    fn a_handle_made_in_a_branch_and_after_it_is_made_once() {
        let mut h = handles();
        let (then, other, join) = (h.m.new_block(), h.m.new_block(), h.m.new_block());
        let c = h.m.cmp(h.entry, pred::IULT, h.x, h.x);
        h.m.terminate(h.entry, Term::CondBr(c, then, other));
        h.use_in(then);
        h.use_in(join);
        h.m.terminate(then, Term::Br(join));
        h.m.terminate(other, Term::Br(join));
        h.m.terminate(join, Term::Ret);
        h.m.optimise(HOIST);
        // (the path through `then` made it twice)
        assert_eq!((h.made(), h.made_in(h.entry)), (1, 1));
        h.m.write();
    }

    #[test]
    fn a_handle_is_not_made_on_a_path_that_did_not_make_it() {
        // entry -> (side | skip); side -> (a | b) -> join. `a` and `b` make it, `skip` does not:
        // it goes below `side`, not into the entry.
        let mut h = handles();
        let (side, skip, a, b, join) = (
            h.m.new_block(),
            h.m.new_block(),
            h.m.new_block(),
            h.m.new_block(),
            h.m.new_block(),
        );
        let c = h.m.cmp(h.entry, pred::IULT, h.x, h.x);
        h.m.terminate(h.entry, Term::CondBr(c, side, skip));
        h.m.terminate(skip, Term::Br(join));
        let d = h.m.cmp(side, pred::IUGT, h.x, h.x);
        h.m.terminate(side, Term::CondBr(d, a, b));
        h.use_in(a);
        h.use_in(b);
        h.m.terminate(a, Term::Br(join));
        h.m.terminate(b, Term::Br(join));
        h.m.terminate(join, Term::Ret);
        h.m.optimise(HOIST);
        assert_eq!((h.made(), h.made_in(side)), (1, 1));
        assert_eq!(h.made_in(h.entry), 0);
        h.m.write();
        // and where the branches that make it have a path that does not, it stays as it was
        let mut h = handles();
        let (then, other, more, none, join) = (
            h.m.new_block(),
            h.m.new_block(),
            h.m.new_block(),
            h.m.new_block(),
            h.m.new_block(),
        );
        let c = h.m.cmp(h.entry, pred::IULT, h.x, h.x);
        h.m.terminate(h.entry, Term::CondBr(c, then, other));
        h.use_in(then);
        h.m.terminate(then, Term::Br(join));
        let d = h.m.cmp(other, pred::IUGT, h.x, h.x);
        h.m.terminate(other, Term::CondBr(d, more, none));
        h.use_in(more);
        h.m.terminate(more, Term::Br(join));
        h.m.terminate(none, Term::Br(join));
        h.m.terminate(join, Term::Ret);
        h.m.optimise(HOIST);
        assert_eq!((h.made(), h.made_in(h.entry)), (2, 0));
        h.m.write();
    }

    // ---- the passes against an interpreter, on random programs ----

    /// Runs `m` on `inputs`: the stores it makes, in order (and how it
    /// ended). Reads a value before its definition ran: a panic.
    fn run(m: &Module, inputs: &[u32]) -> Vec<(String, Vec<u64>)> {
        let mut vals: Vec<Option<u64>> = vec![None; m.insts.len()];
        let mut memory = [0u64; 16];
        let mut trace = Vec::new();
        let eval = |vals: &[Option<u64>], v: V| -> u64 {
            match v {
                V::Inst(i) => vals[i as usize].expect("a value defined before its use"),
                V::Const(c) => {
                    match (&m.consts[c as usize].1, m.int_bits(m.consts[c as usize].0)) {
                        (Const::Int(x), Some(bits)) => *x as u64 & mask(bits),
                        (Const::Float(bits), _) => u64::from(*bits),
                        _ => 0,
                    }
                }
                _ => panic!("a global or function as a value"),
            }
        };
        let (mut b, mut from) = (0usize, usize::MAX);
        for _ in 0..4000 {
            let blk = &m.blocks[b];
            // Joins take their values together, before any is assigned.
            let joined: Vec<(u32, u64)> = blk
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        panic!("a join")
                    };
                    let v = incoming
                        .iter()
                        .find(|x| x.1 == from)
                        .expect("a value for the edge taken");
                    (p, eval(&vals, v.0))
                })
                .collect();
            for (p, x) in joined {
                vals[p as usize] = Some(x);
            }
            for &i in &blk.body {
                let inst = &m.insts[i as usize];
                let bits = m.int_bits(inst.ty);
                let float = |x: u64| f32::from_bits(x as u32);
                let r = match &inst.op {
                    Op::Bin(op, x, y) => {
                        let (x, y) = (eval(&vals, *x), eval(&vals, *y));
                        match bits {
                            Some(bits) => {
                                let r = match op {
                                    Bin::Add => x.wrapping_add(y),
                                    Bin::Sub => x.wrapping_sub(y),
                                    Bin::Mul => x.wrapping_mul(y),
                                    Bin::And => x & y,
                                    Bin::Or => x | y,
                                    Bin::Xor => x ^ y,
                                    Bin::Shl => x << y,
                                    Bin::LShr => x >> y,
                                    Bin::AShr => (signed(bits, x) >> y) as u64,
                                    _ => panic!("no divisions here"),
                                };
                                r & mask(bits)
                            }
                            None => {
                                let (x, y) = (float(x), float(y));
                                let r = match op {
                                    Bin::Add => x + y,
                                    Bin::Sub => x - y,
                                    _ => x * y,
                                };
                                u64::from(r.to_bits())
                            }
                        }
                    }
                    Op::Cmp(p, x, y) => {
                        let wide = m.int_bits(m.type_of(*x));
                        let (x, y) = (eval(&vals, *x), eval(&vals, *y));
                        let holds = match wide {
                            Some(bits) => {
                                let (sx, sy) = (signed(bits, x), signed(bits, y));
                                match *p {
                                    pred::EQ => x == y,
                                    pred::NE => x != y,
                                    pred::IUGT => x > y,
                                    pred::IUGE => x >= y,
                                    pred::IULT => x < y,
                                    pred::IULE => x <= y,
                                    pred::SGT => sx > sy,
                                    pred::SGE => sx >= sy,
                                    pred::SLT => sx < sy,
                                    _ => sx <= sy,
                                }
                            }
                            None => {
                                let (x, y) = (float(x), float(y));
                                if x.is_nan() || y.is_nan() {
                                    p & 8 != 0
                                } else {
                                    (p & 1 != 0 && x == y)
                                        || (p & 2 != 0 && x > y)
                                        || (p & 4 != 0 && x < y)
                                }
                            }
                        };
                        u64::from(holds)
                    }
                    Op::Select(c, t, f) => {
                        if eval(&vals, *c) != 0 {
                            eval(&vals, *t)
                        } else {
                            eval(&vals, *f)
                        }
                    }
                    Op::Cast(op, x) => {
                        let from_bits = m.int_bits(m.type_of(*x));
                        let x = eval(&vals, *x);
                        match (op, from_bits, bits) {
                            (Cast::Bitcast, _, _) => x,
                            (Cast::ZExt, _, _) => x,
                            (Cast::SExt, Some(f), Some(t)) => signed(f, x) as u64 & mask(t),
                            (Cast::Trunc, _, Some(t)) => x & mask(t),
                            _ => panic!("a cast the generator does not make"),
                        }
                    }
                    Op::Call(f, args) => {
                        let a: Vec<u64> = args.iter().map(|&v| eval(&vals, v)).collect();
                        let name = m.funcs[*f as usize].name.as_str();
                        match name {
                            "dx.op.loadInput.i32" => {
                                u64::from(inputs[(a[0] ^ a[1]) as usize % inputs.len()])
                            }
                            "dx.op.binary.i32" => a[0].min(a[1]),
                            "dx.op.unary.i32" => {
                                assert_eq!(a[0], 30, "the fixture only emits Bfrev");
                                u64::from((a[1] as u32).reverse_bits())
                            }
                            "dx.op.cbufferLoadLegacy.i32" => u64::from(
                                inputs[a[0] as usize % inputs.len()].rotate_left(a[1] as u32 & 31),
                            ),
                            "dx.op.bufferLoad.i32" => memory[(a[0] ^ a[1]) as usize % 16],
                            "dx.op.waveReadLaneFirst.i32" => a[0] ^ a[1],
                            "dx.op.createHandleFromHeap" => (a[1].wrapping_mul(3) ^ a[2]) & 0xffff_ffff,
                            "dx.op.annotateHandle" => (a[1] ^ a[2].wrapping_mul(7)) & 0xffff_ffff,
                            _ => {
                                memory[a[0] as usize % 16] = a[1];
                                trace.push((name.to_owned(), a));
                                0
                            }
                        }
                    }
                    _ => panic!("an instruction the generator does not make"),
                };
                vals[i as usize] = Some(r);
            }
            from = b;
            b = match blk.term.expect("a terminator") {
                Term::Ret => {
                    trace.push(("ret".into(), Vec::new()));
                    return trace;
                }
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => {
                    if eval(&vals, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
            };
        }
        trace.push(("still running".into(), Vec::new()));
        trace
    }

    /// A random structured program over a few registers, as the lowering
    /// makes them: every register joined at every join, conditions tested
    /// again behind their branch, values computed again.
    struct Gen {
        k: Kit,
        rng: u64,
        regs: Vec<V>,
        conds: Vec<V>,
        cur: usize,
        input: V,
        table: V,
        wave: V,
        make: V,
        annotate: V,
        /// The operands of the block's last read (to read the place again,
        /// and to store to it).
        last: Option<(V, V)>,
    }

    impl Gen {
        fn next(&mut self, n: u64) -> u64 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            (self.rng >> 11) % n
        }

        fn reg(&mut self) -> V {
            let n = self.next(self.regs.len() as u64) as usize;
            self.regs[n]
        }

        /// A register or a small constant.
        fn value(&mut self) -> V {
            match self.next(4) {
                0 => {
                    let k = [0u32, 1, 2, 31, u32::MAX, 0x8000_0000, 7][self.next(7) as usize];
                    self.k.m.i32(k)
                }
                _ => self.reg(),
            }
        }

        fn cond(&mut self) -> V {
            let c = self.cur;
            let made = match self.next(6) {
                0 if !self.conds.is_empty() => {
                    let n = self.next(self.conds.len() as u64) as usize;
                    return self.conds[n];
                }
                1 if self.conds.len() > 1 => {
                    let (a, b) = (
                        self.next(self.conds.len() as u64),
                        self.next(self.conds.len() as u64),
                    );
                    let op = [Bin::And, Bin::Or, Bin::Xor][self.next(3) as usize];
                    self.k
                        .m
                        .bin(c, op, self.conds[a as usize], self.conds[b as usize])
                }
                2 if !self.conds.is_empty() => {
                    let n = self.next(self.conds.len() as u64) as usize;
                    let t = self.k.m.bool(true);
                    self.k.m.bin(c, Bin::Xor, self.conds[n], t)
                }
                _ => {
                    let p = pred::EQ + self.next(10) as u8;
                    let (x, y) = (self.reg(), self.value());
                    self.k.m.cmp(c, p, x, y)
                }
            };
            self.conds.push(made);
            made
        }

        fn statement(&mut self) {
            let c = self.cur;
            let d = self.next(self.regs.len() as u64) as usize;
            let i32t = self.k.m.int(32);
            let f32t = self.k.m.float();
            let r = match self.next(15) {
                0..=3 => {
                    let op = [Bin::Add, Bin::Sub, Bin::Mul, Bin::And, Bin::Or, Bin::Xor]
                        [self.next(6) as usize];
                    let (x, y) = (self.value(), self.value());
                    self.k.m.bin(c, op, x, y)
                }
                4 => {
                    let op = [Bin::Shl, Bin::LShr, Bin::AShr][self.next(3) as usize];
                    let x = self.value();
                    let by = self.next(32) as u32;
                    let by = self.k.m.i32(by);
                    self.k.m.bin(c, op, x, by)
                }
                5 | 6 => {
                    // A guarded write: the old value where the guard fails.
                    let g = self.cond();
                    let x = self.value();
                    self.k.m.select(self.cur, g, x, self.regs[d])
                }
                7 => {
                    let (x, y) = (self.value(), self.value());
                    let f = [self.k.pure, self.input, self.table, self.wave][self.next(4) as usize];
                    self.k.m.call(c, f, vec![x, y])
                }
                8 | 9 => {
                    let again = self.next(2) == 0;
                    let (x, y) = match self.last {
                        Some(last) if again => last,
                        _ => (self.value(), self.value()),
                    };
                    self.last = Some((x, y));
                    self.k.m.call(c, self.k.reads, vec![x, y])
                }
                10 => {
                    // A store, half the time to the place read last.
                    let (mut x, y) = (self.value(), self.value());
                    let there = self.next(2) == 0;
                    if let Some((a, b)) = self.last
                        && there
                    {
                        x = self.k.m.bin(c, Bin::Xor, a, b);
                    }
                    self.k.m.call(c, self.k.writes, vec![x, y]);
                    return;
                }
                11 => {
                    // Float arithmetic, read back as bits.
                    let (x, y) = (self.value(), self.value());
                    let (x, y) = (
                        self.k.m.cast(c, Cast::Bitcast, x, f32t),
                        self.k.m.cast(c, Cast::Bitcast, y, f32t),
                    );
                    let op = [Bin::Add, Bin::Sub, Bin::Mul][self.next(3) as usize];
                    let f = self.k.m.bin(c, op, x, y);
                    if self.next(2) == 0 {
                        let p = self.next(16) as u8;
                        let t = self.k.m.cmp(c, p, f, y);
                        self.conds.push(t);
                    }
                    self.k.m.cast(c, Cast::Bitcast, f, i32t)
                }
                12 => {
                    let g = self.cond();
                    self.k.m.cast(self.cur, Cast::ZExt, g, i32t)
                }
                13 => {
                    // A heap handle, made and annotated (the same one again in the
                    // other branches, as the lowering makes them).
                    let (x, y) = (self.value(), self.value());
                    let (op, props) = (self.k.m.i32(218), self.k.m.i32(11));
                    let made = self.k.m.call(c, self.make, vec![op, x, y]);
                    self.k.m.call(c, self.annotate, vec![op, made, props])
                }
                _ => {
                    let x = self.value();
                    let f = self.k.m.cast(c, Cast::Bitcast, x, f32t);
                    self.k.m.cast(c, Cast::Bitcast, f, i32t)
                }
            };
            self.regs[d] = r;
        }

        fn code(&mut self, depth: u32) {
            for _ in 0..1 + self.next(6) {
                match self.next(8) {
                    0 | 1 if depth > 0 => self.branch(depth - 1),
                    2 if depth > 0 => self.repeat(depth - 1),
                    _ => self.statement(),
                }
            }
        }

        /// if / else, every register joined.
        fn branch(&mut self, depth: u32) {
            let c = self.cond();
            let i32t = self.k.m.int(32);
            let (then, other, join) = (
                self.k.m.new_block(),
                self.k.m.new_block(),
                self.k.m.new_block(),
            );
            self.k.m.terminate(self.cur, Term::CondBr(c, then, other));
            let (before, known) = (self.regs.clone(), self.conds.len());
            self.cur = then;
            self.last = None;
            self.code(depth);
            let (then_regs, then_end) = (std::mem::replace(&mut self.regs, before), self.cur);
            self.k.m.terminate(then_end, Term::Br(join));
            self.conds.truncate(known);
            self.cur = other;
            self.last = None;
            if self.next(3) != 0 {
                self.code(depth);
            }
            let other_end = self.cur;
            self.k.m.terminate(other_end, Term::Br(join));
            self.conds.truncate(known);
            for (r, &t) in then_regs.iter().enumerate() {
                let p = self.k.m.phi(join, i32t);
                self.k
                    .m
                    .set_phi(p, vec![(t, then_end), (self.regs[r], other_end)]);
                self.regs[r] = p;
            }
            self.cur = join;
            self.last = None;
        }

        /// A loop that runs at most a few times, every register joined at
        /// its head.
        fn repeat(&mut self, depth: u32) {
            let i32t = self.k.m.int(32);
            let (head, exit) = (self.k.m.new_block(), self.k.m.new_block());
            let before = self.cur;
            self.k.m.terminate(before, Term::Br(head));
            let entering = self.regs.clone();
            let joins: Vec<V> = (0..self.regs.len())
                .map(|_| self.k.m.phi(head, i32t))
                .collect();
            let count = self.k.m.phi(head, i32t);
            self.regs = joins.clone();
            let known = self.conds.len();
            self.cur = head;
            self.last = None;
            self.code(depth);
            let one = self.k.m.i32(1);
            let next = self.k.m.bin(self.cur, Bin::Add, count, one);
            let limit = 1 + self.next(3) as u32;
            let limit = self.k.m.i32(limit);
            let mut more = self.k.m.cmp(self.cur, pred::IULT, next, limit);
            if self.next(2) == 0 {
                let c = self.cond();
                more = self.k.m.bin(self.cur, Bin::And, more, c);
            }
            let latch = self.cur;
            self.k.m.terminate(latch, Term::CondBr(more, head, exit));
            for (r, &p) in joins.iter().enumerate() {
                self.k
                    .m
                    .set_phi(p, vec![(entering[r], before), (self.regs[r], latch)]);
            }
            let zero = self.k.m.i32(0);
            self.k.m.set_phi(count, vec![(zero, before), (next, latch)]);
            self.conds.truncate(known);
            self.cur = exit;
            self.last = None;
        }
    }

    fn random_program(seed: u64) -> Module {
        let mut k = kit();
        let i32t = k.m.int(32);
        let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
        let input =
            k.m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
        let table = k.m.function(
            "dx.op.cbufferLoadLegacy.i32",
            fty,
            Some(Attr::ReadOnly),
            false,
        );
        let wave = k.m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let f3 = k.m.func_ty(i32t, vec![i32t, i32t, i32t]);
        k.m.ptr(f3);
        let make = k.m.function("dx.op.createHandleFromHeap", f3, Some(Attr::ReadNone), false);
        let annotate = k.m.function("dx.op.annotateHandle", f3, Some(Attr::ReadNone), false);
        let b = k.b;
        let mut g = Gen {
            k,
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            regs: Vec::new(),
            conds: Vec::new(),
            cur: b,
            input,
            table,
            wave,
            make,
            annotate,
            last: None,
        };
        for r in 0..5 {
            let (x, y) = (g.k.m.i32(r), g.k.m.i32(r * 3));
            let v = g.k.m.call(b, input, vec![x, y]);
            g.regs.push(v);
        }
        g.code(3);
        g.code(2);
        // Every register is read at the end.
        for r in 0..g.regs.len() {
            let at = g.k.m.i32(r as u32);
            g.k.m.call(g.cur, g.k.writes, vec![at, g.regs[r]]);
        }
        g.k.m.terminate(g.cur, Term::Ret);
        g.k.m
    }

    #[test]
    fn guards_preserve_random_programs() {
        for seed in 1..=64 {
            let original = random_program(seed);
            let mut reduced = random_program(seed);
            reduced.optimise(MODULE | GUARDS);
            for inputs in [
                [0; 7], [u32::MAX; 7],
                [0, 1, 2, 31, 0x8000_0000, 0x7f80_0000, 0x7fc0_1234],
                std::array::from_fn(|i| (seed as u32).wrapping_mul(0x9e37_79b9).rotate_left(i as u32 * 5)),
            ] {
                assert_eq!(run(&reduced, &inputs), run(&original, &inputs), "seed={seed}, inputs={inputs:08x?}");
            }
            reduced.write();
        }
    }

    #[test]
    fn every_pass_leaves_what_random_programs_store() {
        let mut removed = 0;
        for seed in 1..=400u64 {
            let plain = random_program(seed);
            let inputs: Vec<Vec<u32>> = (0..6u32)
                .map(|n| {
                    (0..7u32)
                        .map(|i| match n {
                            0 => 0,
                            1 => i,
                            2 => u32::MAX - i,
                            _ => {
                                (seed as u32 ^ n)
                                    .wrapping_mul(0x9E37_79B9)
                                    .rotate_left(i * 5)
                                    ^ (i << 28)
                            }
                        })
                        .collect()
                })
                .collect();
            let expected: Vec<_> = inputs.iter().map(|i| run(&plain, i)).collect();
            let written: usize = plain
                .blocks
                .iter()
                .map(|b| b.body.len() + b.phis.len())
                .sum();
            for passes in [
                DEAD,
                FOLD,
                REUSE,
                FACTS,
                LOADS,
                FOLD | FACTS,
                FOLD | REUSE | DEAD,
                ALL,
                HOIST,
                ALL | HOIST,
                ALL | SELECTS,
                ALL | HOIST | SELECTS,
            ] {
                let mut m = random_program(seed);
                m.optimise(passes);
                for (i, want) in inputs.iter().zip(&expected) {
                    assert_eq!(&run(&m, i), want, "seed {seed}, passes {passes}");
                }
                if passes == ALL {
                    let left: usize = m.blocks.iter().map(|b| b.body.len() + b.phis.len()).sum();
                    removed += written - left;
                }
                m.write();
            }
        }
        // The programs are of the wasteful kind: the passes find work.
        assert!(removed > 4000, "{removed} instructions removed");
    }
}
