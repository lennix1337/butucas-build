//! The legacy multiply's zero guard, taken out of a finished module where the module itself proves the card's own
//! multiply gives the console's result. The guard is `select(a == 0 || b == 0, +0, a * b)`: 0 times anything is +0.
//! The card's `a * b` differs from it in two cases only:
//!
//! - the value: a factor is 0 and the other an infinity or a NaN (NaN for +0);
//! - the sign of a zero: a factor is 0 and the product -0.
//!
//! So a test of a factor `x` may go where `x` is never 0, or where the other factor is proven finite and the sign is
//! settled: every factor that can be 0 gives +0 by itself, or nothing that is done with the result can tell -0 from +0.
//! Where the sign is seen the guard stays: the card's multiply-add with a +0 the driver cannot prove
//! (`lower::Lower::hidden_zero`) gives the console's sign, but in one compute program of the recorded frame it did not
//! write the textures the multiply writes, even with every guard still in place (24/12, replay).
//!
//! **Finite** ([`Class`]) is a forward proof over the whole module: constants, conversions of integers, saturate and
//! the clamps, and arithmetic of bounded values whose magnitude cannot overflow. Nothing is assumed of what a buffer, a
//! texture, a stage input, group memory or an undefined value holds. For a program the caller trusts, what is loaded
//! from a buffer, a texture, a stage input or group memory, and the half floats in it, is taken as finite, below
//! 2^[`TRUSTED_LOG2`]: that is not a proof (the live watch is what looks, over the sites it lets go).
//!
//! **Who sees the sign of a zero** is a backward walk ([`Proof::seen`]). Seen: a divisor (reciprocals, and so atan2),
//! a reciprocal square root, the bits of the value once an integer operation reads bit 31 (integer comparisons, right
//! shifts, widening, conversion to float), packs it to 16 bits, or puts it together with other bits (`or`, `xor`, a
//! sum or a difference with anything but a zero's bits: the sign of the zero lands on a number), the number of a lane,
//! every write (buffer, texture, render target, depth, stage output, payload, group memory, atomic), sample and gather
//! coordinates, and every operation without a rule here. Carried into the result, and looked for there: products, sums
//! and differences (but beside a value that is never a zero of the sign that would matter), multiply-adds, dot
//! products, square root, sine, tangent and the other odd functions, roundings, fract, saturate, minimum and maximum,
//! derivatives, lane reads, a sum, product, minimum or maximum of floats over the lanes (of integers it is seen: bit 31
//! is a bit of the number there), selects, joins, bitcasts, and `and` and the integer product, which leave a zero's sign
//! a zero's. Hidden: float comparisons, `x * x`, absolute value, cosine, exponential, logarithm, conversion to integer,
//! the tests for infinities and NaNs, and integer operations that drop bit 31.

use super::{Bin, Cast, Const, Module, Op, Term, Ty, TypeDef, V, for_each_operand, opt, pred};

/// The conditions of the live watch of a trusted program before the proof says which tests would go: calls of this
/// name with one of the two codes and the guard's condition. [`Module::legacy_guards`] replaces every one; none is
/// written.
pub(crate) const WATCH_GATE: &str = "victory.watch.gate";
/// The tests of the guard that the trusted form would take out.
#[cfg(feature = "diagnostics")]
pub(crate) const WATCH_TESTS: u32 = 0;
/// Whether this is the program's first guard with a test that rests on the trust (the exact proof keeps it): reaching
/// it is what `ran` of the watch says.
pub(crate) const WATCH_RAN: u32 = 1;

/// A trusted load is taken as finite and below two to this power: far above any value of a picture, and low enough that
/// a few such values multiply without reaching infinity in the proof.
const TRUSTED_LOG2: i32 = 24;

/// Bits of [`Class::signs`]: below zero, -0, +0, above zero. A value that may be a negative denormal has `NZ` too (it
/// is flushed to -0), a positive one `PZ`.
const NEG: u8 = 1;
const NZ: u8 = 2;
const PZ: u8 = 4;
const POS: u8 = 8;
const ZEROS: u8 = NZ | PZ;

/// The exponent bounds: [`Class::lo`] of a value that may be 0, and of one with no number at all.
const ZERO: i32 = -1000;
const NONE: i32 = 1000;
/// Every finite float is below two to this power; a result whose bound reaches it may have rounded to infinity.
const OVER: i32 = 128;
/// Below this exponent a value may be a denormal, which the card may flush to zero.
const NORMAL: i32 = -126;

/// What a float (or the float an integer's bits are) may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Class {
    nan: bool,
    pinf: bool,
    ninf: bool,
    signs: u8,
    /// Every finite value's magnitude is at most 2^hi.
    hi: i32,
    /// Every number's magnitude is at least 2^lo; [`ZERO`]: it may be 0.
    lo: i32,
}

const TOP: Class = Class { nan: true, pinf: true, ninf: true, signs: NEG | ZEROS | POS, hi: OVER, lo: ZERO };

impl Class {
    fn finite_of(signs: u8, lo: i32, hi: i32) -> Class {
        Class { nan: false, pinf: false, ninf: false, signs, hi, lo }.tidy()
    }

    fn of(k: f32) -> Class {
        if k.is_nan() {
            return Class { nan: true, pinf: false, ninf: false, signs: 0, hi: ZERO, lo: NONE };
        }
        if k.is_infinite() {
            let neg = k < 0.0;
            return Class { nan: false, pinf: !neg, ninf: neg, signs: if neg { NEG } else { POS }, hi: ZERO, lo: NONE };
        }
        let negative = k.is_sign_negative();
        if k == 0.0 {
            return Class::finite_of(if negative { NZ } else { PZ }, ZERO, -200);
        }
        let log = f64::from(k.abs()).log2();
        let signs = match (negative, k.is_subnormal()) {
            (false, false) => POS,
            (true, false) => NEG,
            (false, true) => POS | PZ,
            (true, true) => NEG | NZ,
        };
        Class::finite_of(signs, log.floor() as i32, log.ceil() as i32)
    }

    /// Bounds kept in range: a magnitude that may reach infinity is one, one below the normal range may be 0.
    fn tidy(mut self) -> Class {
        if self.hi >= OVER {
            self.hi = OVER;
            self.pinf |= self.signs & POS != 0;
            self.ninf |= self.signs & NEG != 0;
        }
        self.hi = self.hi.max(ZERO);
        if self.lo < NORMAL {
            self.lo = ZERO;
        } else {
            self.lo = self.lo.min(NONE);
        }
        self
    }

    fn inf(self) -> bool {
        self.pinf || self.ninf
    }

    fn finite(self) -> bool {
        !self.nan && !self.inf()
    }

    /// May compare equal to 0.
    fn may_be_zero(self) -> bool {
        self.lo < NORMAL
    }

    /// Never -0 and never below zero.
    fn nonneg(self) -> bool {
        self.signs & (NEG | NZ) == 0
    }

    /// A number above zero.
    fn surely_pos(self) -> bool {
        self.signs == POS && !self.nan && !self.may_be_zero()
    }

    fn join(self, o: Class) -> Class {
        Class {
            nan: self.nan || o.nan,
            pinf: self.pinf || o.pinf,
            ninf: self.ninf || o.ninf,
            signs: self.signs | o.signs,
            hi: self.hi.max(o.hi),
            lo: self.lo.min(o.lo),
        }
    }

    fn negated(self) -> Class {
        let s = self.signs;
        let signs = (s & NEG) << 3 | (s & POS) >> 3 | (s & NZ) << 1 | (s & PZ) >> 1;
        Class { pinf: self.ninf, ninf: self.pinf, signs, ..self }
    }

    fn absolute(self) -> Class {
        let s = self.signs;
        let signs = (s & (POS | PZ)) | (s & NEG) << 3 | (s & NZ) << 1;
        Class { pinf: self.inf(), ninf: false, signs, ..self }
    }
}

/// The classes a set of signs holds, one bit each.
fn each(signs: u8) -> impl Iterator<Item = u8> {
    [NEG, NZ, PZ, POS].into_iter().filter(move |c| signs & c != 0)
}

fn mul(a: Class, b: Class) -> Class {
    let lo = if a.may_be_zero() || b.may_be_zero() { ZERO } else { a.lo + b.lo };
    let tiny = a.lo + b.lo < NORMAL;
    let mut signs = 0;
    for x in each(a.signs) {
        for y in each(b.signs) {
            let negative = (x & (NEG | NZ) != 0) != (y & (NEG | NZ) != 0);
            let (zero, rest) = if negative { (NZ, NEG) } else { (PZ, POS) };
            if x & ZEROS != 0 || y & ZEROS != 0 {
                signs |= zero;
            } else {
                signs |= rest | if tiny { zero } else { 0 };
            }
        }
    }
    let inf = a.inf() || b.inf() || a.hi + b.hi >= OVER;
    Class {
        nan: a.nan || b.nan || a.inf() && b.may_be_zero() || b.inf() && a.may_be_zero(),
        pinf: inf && signs & POS != 0,
        ninf: inf && signs & NEG != 0,
        signs,
        hi: a.hi + b.hi,
        lo,
    }
    .tidy()
}

/// `x * x`: never below zero, and +0 where `x` is a zero.
fn square(a: Class) -> Class {
    let mut signs = 0;
    for x in each(a.signs) {
        signs |= if x & ZEROS != 0 { PZ } else { POS | if 2 * a.lo < NORMAL { PZ } else { 0 } };
    }
    let lo = if a.may_be_zero() { ZERO } else { 2 * a.lo };
    Class { nan: a.nan, pinf: a.inf() || 2 * a.hi >= OVER, ninf: false, signs, hi: 2 * a.hi, lo }.tidy()
}

fn add(a: Class, b: Class) -> Class {
    // (A sum of two numbers below 2^-60 may be a denormal; beside a larger one it is 0 or above its last place.)
    let small = a.lo < -60 && b.lo < -60;
    let mut signs = 0;
    for x in each(a.signs) {
        for y in each(b.signs) {
            signs |= match (x & ZEROS != 0, y & ZEROS != 0) {
                (true, true) => if x == NZ && y == NZ { NZ } else { PZ },
                (true, false) => y,
                (false, true) => x,
                _ if x == y => x,
                _ => NEG | POS | PZ | if small { NZ } else { 0 },
            };
        }
    }
    // (Of one sign, a sum is at least as large as either term.)
    let one_sign = a.nonneg() && b.nonneg() || a.signs & (POS | PZ) == 0 && b.signs & (POS | PZ) == 0;
    let lo = if one_sign { a.lo.max(b.lo).min(NONE) } else { ZERO };
    let hi = a.hi.max(b.hi) + 1;
    let over = hi >= OVER;
    Class {
        nan: a.nan || b.nan || a.pinf && b.ninf || a.ninf && b.pinf,
        pinf: a.pinf || b.pinf || over && signs & POS != 0,
        ninf: a.ninf || b.ninf || over && signs & NEG != 0,
        signs,
        hi,
        lo,
    }
    .tidy()
}

/// A multiply-add, which the card may round once: a product too small for the card, added to a +0 before any
/// rounding, then gives -0, where the two rounded apart give +0.
fn fused_add(product: Class, z: Class) -> Class {
    let mut r = add(product, z);
    if r.signs & NEG != 0 && product.lo < -60 && z.lo < -60 {
        r.signs |= NZ;
    }
    r
}

fn divide(a: Class, b: Class) -> Class {
    // (A reciprocal and a product: each may round, so one power of two is left beside the bound.)
    let inverse = if b.may_be_zero() {
        let mut signs = 0;
        for y in each(b.signs) {
            signs |= match y {
                NZ => NEG,
                PZ => POS,
                other => other | if b.inf() || b.hi >= 125 { if other == NEG { NZ } else { PZ } } else { 0 },
            };
        }
        Class { nan: b.nan, pinf: signs & POS != 0, ninf: signs & NEG != 0, signs, hi: OVER, lo: ZERO }
    } else {
        let mut signs = b.signs;
        if b.inf() || b.hi >= 125 {
            signs |= if signs & NEG != 0 { NZ } else { 0 } | if signs & POS != 0 { PZ } else { 0 };
        }
        Class { nan: b.nan, pinf: false, ninf: false, signs, hi: 1 - b.lo, lo: if b.inf() { ZERO } else { -b.hi - 1 } }.tidy()
    };
    let mut q = mul(a, inverse);
    // (Where the divisor may be a denormal that the card keeps, the quotient has no bound, however small `a` is.)
    if b.may_be_zero() {
        q.hi = OVER;
    }
    // (0 / 0 and infinity over infinity.)
    q.nan |= a.may_be_zero() && b.may_be_zero() || a.inf() && b.inf();
    q
}

/// The card's maximum (`max`) or minimum: of a number and a NaN, the number; of two zeros, either.
fn min_max(max: bool, a: Class, b: Class) -> Class {
    if !max {
        return min_max(true, a.negated(), b.negated()).negated();
    }
    let mut r = a.join(b);
    r.nan = a.nan && b.nan;
    // (-infinity only where neither is a number above it.)
    r.ninf = (a.ninf || a.nan) && (b.ninf || b.nan) && (a.ninf || b.ninf);
    if a.surely_pos() || b.surely_pos() {
        r.signs = POS;
        r.lo = match (a.surely_pos(), b.surely_pos()) {
            (true, true) => a.lo.max(b.lo),
            (true, false) => a.lo,
            _ => b.lo,
        };
    } else if a.nonneg() && !a.nan || b.nonneg() && !b.nan {
        r.signs &= !NEG;
    }
    // Above zero the maximum is as large as the larger that may be there; below zero it is no larger than either of
    // two numbers. A side of bounded numbers bounds the result below zero, and one that is never above zero adds
    // nothing above it.
    let above = [a, b].iter().filter(|x| x.signs & POS != 0).map(|x| x.hi).max().unwrap_or(ZERO);
    let below = if r.signs & (NEG | NZ) == 0 {
        ZERO
    } else {
        [a, b].iter().filter(|x| !x.nan && !x.ninf).map(|x| x.hi).min().unwrap_or(r.hi)
    };
    r.hi = above.max(below);
    r
}

/// `dx.op.unary`.
fn unary(code: i64, a: Class) -> Class {
    let nan = |signs, hi| Class { nan: true, pinf: false, ninf: false, signs, hi, lo: ZERO };
    match code {
        6 => a.absolute(),
        // Saturate: 0 for NaN.
        7 => {
            let lo = if !a.nan && a.nonneg() { a.lo.min(0) } else { ZERO };
            Class::finite_of(PZ | POS | a.signs & NZ, lo, 0)
        }
        // Cosine and sine of a number (and no more than a last place over 1).
        12 | 13 if a.finite() => Class::finite_of(NEG | ZEROS | POS, ZERO, 1),
        12 | 13 => nan(NEG | ZEROS | POS, 1),
        // Exponential: finite where the argument is at most 64, or never above 0.
        21 => {
            let below = a.signs & POS == 0;
            if !a.nan && (below || !a.pinf && a.hi <= 6) {
                let reach = if a.hi <= 6 { (2f64.powi(a.hi.max(0)) * std::f64::consts::LOG2_E).ceil() as i32 + 1 } else { NONE };
                let lo = if !a.ninf && reach < NONE { -reach } else { ZERO };
                Class::finite_of(POS | if lo < NORMAL { PZ } else { 0 }, lo, if below { 1 } else { reach })
            } else {
                Class { nan: a.nan, pinf: true, ninf: false, signs: PZ | POS, hi: OVER, lo: ZERO }
            }
        }
        // Fraction.
        22 if a.finite() => Class::finite_of(PZ | POS | a.signs & NZ, ZERO, 0),
        22 => nan(PZ | POS | a.signs & NZ, 0),
        // Logarithm of a finite number above zero.
        23 if a.surely_pos() && a.finite() => {
            let most = f64::from(a.hi.abs().max(a.lo.abs()).max(1));
            Class::finite_of(NEG | ZEROS | POS, ZERO, most.log2().ceil() as i32 + 1)
        }
        // Square root of a number that is not below zero.
        24 if a.signs & NEG == 0 => {
            let lo = if a.may_be_zero() { ZERO } else { a.lo.div_euclid(2) };
            Class { nan: a.nan, pinf: a.pinf, ninf: false, signs: a.signs, hi: (a.hi + 1).div_euclid(2), lo }.tidy()
        }
        // Reciprocal square root of a number above zero.
        25 if a.surely_pos() => {
            let lo = if !a.pinf && a.hi < OVER { -((a.hi + 1).div_euclid(2)) - 1 } else { ZERO };
            Class::finite_of(POS | if lo < NORMAL { PZ } else { 0 }, lo, (1 - a.lo).div_euclid(2) + 1)
        }
        // The roundings.
        26..=29 => {
            let mut signs = a.signs;
            if a.signs & NEG != 0 {
                signs |= NZ;
            }
            if a.signs & POS != 0 {
                signs |= PZ;
            }
            // (the ceiling of the smallest number above zero is 1: no rounding's bound is below that)
            Class { signs, hi: a.hi.max(0) + 1, lo: if a.lo >= 0 { a.lo } else { ZERO }, ..a }.tidy()
        }
        _ => TOP,
    }
}

/// Whether a `dx.op` reads a buffer, a texture or a stage input.
fn is_load(name: &str) -> bool {
    const LOADS: [&str; 7] = ["dx.op.bufferLoad.", "dx.op.rawBufferLoad.", "dx.op.textureLoad.", "dx.op.cbufferLoad",
        "dx.op.sample", "dx.op.textureGather", "dx.op.loadInput."];
    LOADS.iter().any(|p| name.starts_with(p)) && !name.starts_with("dx.op.sampleIndex")
}

const ID_OPS: [&str; 5] = ["dx.op.threadId.", "dx.op.groupId.", "dx.op.threadIdInGroup.",
    "dx.op.flattenedThreadIdInGroup.", "dx.op.waveGetLaneIndex"];

/// What a trusted load is taken to be.
const LOADED: Class =
    Class { nan: false, pinf: false, ninf: false, signs: NEG | ZEROS | POS, hi: TRUSTED_LOG2, lo: ZERO };

/// A select that reads as the console's legacy multiply.
struct Site {
    select: u32,
    a: V,
    b: V,
    /// The factors compared with 0, each with its comparison.
    tests: Vec<(V, V)>,
    /// Its condition as it stands.
    condition: V,
}

/// The module's sites, and by instruction which one it is.
struct Sites {
    by_inst: Vec<Option<u32>>,
    all: Vec<Site>,
}

impl Sites {
    fn of(&self, i: u32) -> Option<&Site> {
        self.by_inst[i as usize].map(|n| &self.all[n as usize])
    }
}

struct Proof {
    /// By instruction: what its value may be (`None`: not reached).
    class: Vec<Option<Class>>,
    /// By instruction: something tells a -0 of its value from a +0.
    seen: Vec<bool>,
    /// The `or`s of bits that are read only where both are zeros ([`Module::or_of_zeros`]).
    zero_ors: std::collections::HashSet<u32>,
}

impl Module {
    fn name_of(&self, f: u32) -> &str {
        &self.funcs[f as usize].name
    }

    /// The `dx.op` code and the arguments after it.
    fn dx_op<'a>(&'a self, args: &'a [V]) -> Option<(i64, &'a [V])> {
        Some((self.int_value(*args.first()?)?, &args[1..]))
    }

    /// The bits of an integer value's type.
    fn width(&self, v: V) -> Option<u32> {
        match self.types[self.type_of(v).0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    fn is_float(&self, ty: Ty) -> bool {
        self.types[ty.0 as usize] == TypeDef::Float
    }

    /// A float, or an integer of 32 bits that may hold one's bits.
    fn carries(&self, ty: Ty) -> bool {
        matches!(self.types[ty.0 as usize], TypeDef::Float | TypeDef::Int(32))
    }

    fn zero_k(&self, v: V) -> bool {
        self.float_k(v).is_some_and(|k| k == 0.0)
    }

    /// `x` of a comparison `x == 0`.
    fn tested(&self, c: V) -> Option<V> {
        let V::Inst(i) = c else { return None };
        match self.insts[i as usize].op {
            Op::Cmp(pred::OEQ, x, k) if self.zero_k(k) => Some(x),
            Op::Cmp(pred::OEQ, k, x) if self.zero_k(k) => Some(x),
            _ => None,
        }
    }

    fn site(&self, i: u32) -> Option<Site> {
        let Op::Select(condition, zero, product) = self.insts[i as usize].op else { return None };
        if !self.is_float(self.insts[i as usize].ty) || self.float_k(zero).map(f32::to_bits) != Some(0) {
            return None;
        }
        let V::Inst(m) = product else { return None };
        let Op::Bin(Bin::Mul, a, b) = self.insts[m as usize].op else { return None };
        let mut tests = Vec::new();
        match self.tested(condition) {
            Some(x) => tests.push((x, condition)),
            None => {
                let V::Inst(c) = condition else { return None };
                let Op::Bin(Bin::Or, p, q) = self.insts[c as usize].op else { return None };
                tests.push((self.tested(p)?, p));
                tests.push((self.tested(q)?, q));
            }
        }
        // Each test is of a factor, and two tests are of both.
        let of_both = tests.len() < 2 || tests[0].0 == a && tests[1].0 == b || tests[0].0 == b && tests[1].0 == a;
        (of_both && tests.iter().all(|&(x, _)| x == a || x == b)).then_some(Site { select: i, a, b, tests, condition })
    }

    fn constant_class(&self, i: u32) -> Class {
        let (ty, c) = &self.consts[i as usize];
        match c {
            Const::Float(bits) => Class::of(f32::from_bits(*bits)),
            Const::Int(x) if self.types[ty.0 as usize] == TypeDef::Int(32) => Class::of(f32::from_bits(*x as u32)),
            _ => TOP,
        }
    }

    /// `None`: an instruction not reached yet.
    fn class_of(&self, class: &[Option<Class>], v: V) -> Option<Class> {
        match v {
            V::Inst(i) => class[i as usize],
            V::Const(i) => Some(self.constant_class(i)),
            _ => Some(TOP),
        }
    }

    /// Whether the integer `v` is a part of what a load gave: a word of it, shifted or masked.
    fn part_of_load(&self, v: V) -> bool {
        let V::Inst(i) = v else { return false };
        match &self.insts[i as usize].op {
            Op::Extract(v, _) => self.part_of_load(*v),
            Op::Cast(Cast::Bitcast | Cast::Trunc, v) => self.part_of_load(*v),
            Op::Bin(Bin::And | Bin::LShr, v, k) if self.int_value(*k).is_some() => self.part_of_load(*v),
            Op::Load(_) => true,
            Op::Call(f, _) => is_load(self.name_of(*f)),
            _ => false,
        }
    }

    /// The two terms of the integer maximum's and minimum's test for two zeros (`lower::Lower::max_min`):
    /// `(or(a, b) & 0x7FFFFFFF) == 0`, `a` and `b` the floats' bits.
    fn both_zero_test(&self, c: V) -> Option<Vec<V>> {
        let V::Inst(c) = c else { return None };
        let Op::Cmp(pred::EQ, masked, zero) = self.insts[c as usize].op else { return None };
        if self.int_value(zero) != Some(0) {
            return None;
        }
        let V::Inst(m) = masked else { return None };
        let Op::Bin(Bin::And, either, magnitude) = self.insts[m as usize].op else { return None };
        if self.int_value(magnitude).map(|k| k as u32) != Some(0x7FFF_FFFF) {
            return None;
        }
        let float_of = |v: V| match v {
            V::Inst(i) => match self.insts[i as usize].op {
                Op::Cast(Cast::Bitcast, x) if self.is_float(self.type_of(x)) => Some(x),
                _ => None,
            },
            _ => None,
        };
        if let V::Inst(e) = either
            && let Op::Bin(Bin::Or, a, b) = self.insts[e as usize].op
            && let (Some(a), Some(b)) = (float_of(a), float_of(b))
        {
            return Some(vec![a, b]);
        }
        float_of(either).map(|a| vec![a])
    }

    /// Whether `v` is a zero wherever every one of `zeros` is: a constant 0, one of them, or bit operations on them.
    fn zero_of(&self, v: V, zeros: &[V]) -> bool {
        if zeros.contains(&v) || self.zero_k(v) || self.int_value(v) == Some(0) {
            return true;
        }
        let V::Inst(i) = v else { return false };
        match self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, x) => self.zero_of(x, zeros),
            Op::Bin(Bin::And | Bin::Or, a, b) => self.zero_of(a, zeros) && self.zero_of(b, zeros),
            _ => false,
        }
    }

    /// The class of the maximum's or minimum's select of a signed zero: a zero in the one arm, the card's own in the
    /// other. (The arm of bit operations on unknown values would say nothing of the zero it is.)
    fn signed_zero_select(&self, class: &[Option<Class>], c: V, arm: V, other: V) -> Option<Option<Class>> {
        let zeros = self.both_zero_test(c)?;
        if !self.zero_of(arm, &zeros) {
            return None;
        }
        let V::Inst(r) = other else { return None };
        let Op::Call(f, args) = &self.insts[r as usize].op else { return None };
        if !self.name_of(*f).starts_with("dx.op.binary.") {
            return None;
        }
        let (code @ (35 | 36), &[x, y]) = self.dx_op(args)? else { return None };
        // (each of the two is one the test speaks of, or a constant 0 whose test was folded away)
        if !zeros.iter().all(|z| *z == x || *z == y) || ![x, y].iter().all(|v| zeros.contains(v) || self.zero_k(*v)) {
            return None;
        }
        let (Some(a), Some(b)) = (self.class_of(class, x), self.class_of(class, y)) else { return Some(None) };
        let signs = (a.signs | b.signs) & ZEROS;
        let zero = Class::finite_of(if signs == 0 { ZEROS } else { signs }, ZERO, -200);
        Some(Some(zero.join(min_max(code == 35, a, b))))
    }

    fn transfer(&self, class: &[Option<Class>], sites: &Sites, trusted: bool, i: u32) -> Option<Class> {
        let inst = &self.insts[i as usize];
        let get = |v: V| self.class_of(class, v);
        // (A join of what is reached.)
        let join = |all: &mut dyn Iterator<Item = V>| all.filter_map(get).reduce(Class::join);
        match &inst.op {
            Op::Phi(incoming) => join(&mut incoming.iter().map(|x| x.0)),
            Op::Select(c, t, f) => {
                if !self.carries(inst.ty) {
                    return Some(TOP);
                }
                if let Some(site) = sites.of(i) {
                    // Guarded or not: the product, which may be -0 where the guard is gone, or the guard's +0. A test
                    // goes only where the other factor is finite, so 0 times infinity is a NaN here only for a factor
                    // the guard never tested.
                    let (x, y) = (get(site.a)?, get(site.b)?);
                    let mut r = if site.a == site.b { square(x) } else { mul(x, y) };
                    let untested = |v: V| !site.tests.iter().any(|t| t.0 == v);
                    r.nan = x.nan
                        || y.nan
                        || x.inf() && y.may_be_zero() && untested(site.b)
                        || y.inf() && x.may_be_zero() && untested(site.a);
                    r.signs |= PZ;
                    r.lo = ZERO;
                    return Some(r);
                }
                if let Some(class) = self.signed_zero_select(class, *c, *t, *f) {
                    return class;
                }
                join(&mut [*t, *f].into_iter())
            }
            Op::Cast(cast, x) => Some(match cast {
                Cast::Bitcast if self.carries(inst.ty) && self.carries(self.type_of(*x)) => get(*x)?,
                Cast::UiToFp | Cast::SiToFp if self.is_float(inst.ty) => {
                    let Some(bits) = self.width(*x) else { return Some(TOP) };
                    let signs = match (cast, bits) {
                        (Cast::SiToFp, _) => NEG | PZ | POS,
                        _ => PZ | POS,
                    };
                    Class::finite_of(signs, ZERO, bits as i32)
                }
                // A widened bool or half word: a denormal's bits, or 0.
                Cast::ZExt if self.width(*x).is_some_and(|n| n <= 16) => {
                    Class::finite_of(PZ | POS, ZERO, -130)
                }
                _ => TOP,
            }),
            Op::Bin(op, a, b) if self.is_float(inst.ty) => {
                let (x, y) = (get(*a)?, get(*b)?);
                Some(match op {
                    Bin::Mul if a == b => square(x),
                    Bin::Mul => mul(x, y),
                    Bin::Add => add(x, y),
                    Bin::Sub => add(x, y.negated()),
                    Bin::SDiv => divide(x, y),
                    _ => TOP,
                })
            }
            Op::Bin(op, a, b) if self.carries(inst.ty) => {
                let k = self.int_value(*b).map(|k| k as u32);
                Some(match (op, k) {
                    // A mask that keeps the exponent below that of an infinity bounds what it lets through.
                    (Bin::And, Some(k)) if k & 0x7F80_0000 != 0x7F80_0000 => {
                        let hi = (k >> 23 & 0xFF) as i32 - 126;
                        let signs = if k >> 31 == 0 { PZ | POS } else { NEG | ZEROS | POS };
                        Class::finite_of(signs, ZERO, hi)
                    }
                    (Bin::And, Some(0x7FFF_FFFF)) => get(*a)?.absolute(),
                    (Bin::Xor, Some(0x8000_0000)) => get(*a)?.negated(),
                    (Bin::LShr, Some(n)) if n % 32 >= 2 => Class::finite_of(PZ | POS, ZERO, 1),
                    _ => TOP,
                })
            }
            Op::Call(f, args) => {
                let name = self.name_of(*f);
                if is_load(name) {
                    return Some(if trusted { LOADED } else { TOP });
                }
                // Thread, group and lane numbers: integers far below the bits of an infinity.
                if ID_OPS.iter().any(|p| name.starts_with(p)) {
                    return Some(Class::finite_of(PZ | POS, ZERO, -100));
                }
                let Some((code, args)) = self.dx_op(args) else { return Some(TOP) };
                Some(match (code, args) {
                    (6..=29, &[x]) if name.starts_with("dx.op.unary.") && self.is_float(inst.ty) => unary(code, get(x)?),
                    (35 | 36, &[x, y]) if name.starts_with("dx.op.binary.") && self.is_float(inst.ty) => {
                        min_max(code == 35, get(x)?, get(y)?)
                    }
                    (46 | 47, &[x, y, z]) if self.is_float(inst.ty) => {
                        let product = if x == y { square(get(x)?) } else { mul(get(x)?, get(y)?) };
                        fused_add(product, get(z)?)
                    }
                    (54..=56, args) if self.is_float(inst.ty) && args.len() % 2 == 0 => {
                        let half = args.len() / 2;
                        let mut sum: Option<Class> = None;
                        for k in 0..half {
                            let (x, y) = (args[k], args[k + half]);
                            let term = if x == y { square(get(x)?) } else { mul(get(x)?, get(y)?) };
                            sum = Some(sum.map_or(term, |s| add(s, term)));
                        }
                        sum.unwrap_or(TOP)
                    }
                    // A half float out of a loaded word is what was loaded.
                    (131, &[x]) if trusted && name.starts_with("dx.op.legacyF16ToF32") && self.part_of_load(x) => LOADED,
                    // Lane reads give a lane's value.
                    (118 | 122 | 123, [x, ..]) if self.carries(inst.ty) => get(*x)?,
                    _ => TOP,
                })
            }
            // Group memory is loaded too.
            Op::Load(_) => Some(if trusted && self.carries(inst.ty) { LOADED } else { TOP }),
            // A part of a load is what the load is.
            Op::Extract(v, _) => Some(match *v {
                V::Inst(j) if matches!(self.insts[j as usize].op, Op::Call(..)) => get(*v)?,
                _ => TOP,
            }),
            _ => Some(TOP),
        }
    }

    /// The least fixed point of [`Module::transfer`] over `live`. A value that goes on changing (a loop's) is taken to
    /// the ends of its bounds.
    fn classes(&self, live: &[u32], users: &[Vec<u32>], sites: &Sites, trusted: bool) -> Vec<Option<Class>> {
        let mut class: Vec<Option<Class>> = vec![None; self.insts.len()];
        let mut changes = vec![0u8; self.insts.len()];
        let mut queued = vec![false; self.insts.len()];
        let mut work: std::collections::VecDeque<u32> = live.iter().copied().collect();
        for &i in live {
            queued[i as usize] = true;
        }
        while let Some(i) = work.pop_front() {
            queued[i as usize] = false;
            let Some(mut new) = self.transfer(&class, sites, trusted, i) else { continue };
            if let Some(old) = class[i as usize] {
                new = old.join(new);
                if new == old {
                    continue;
                }
                changes[i as usize] = changes[i as usize].saturating_add(1);
                if changes[i as usize] > 6 {
                    if new.hi > old.hi {
                        new.hi = OVER;
                        new.nan = true;
                    }
                    if new.lo < old.lo {
                        new.lo = ZERO;
                    }
                    new = new.tidy();
                }
            }
            class[i as usize] = Some(new);
            for &u in &users[i as usize] {
                if !queued[u as usize] {
                    queued[u as usize] = true;
                    work.push_back(u);
                }
            }
        }
        class
    }

    /// Whether a -0 and a +0 in operand `v` of instruction `i` can give different effects: `Ok(true)` here, `Err` where
    /// it goes on into the result of `i`, `Ok(false)` not at all.
    fn use_of(&self, proof: &Proof, sites: &Sites, i: u32, v: V) -> Result<bool, ()> {
        const SEEN: Result<bool, ()> = Ok(true);
        const HIDDEN: Result<bool, ()> = Ok(false);
        const ON: Result<bool, ()> = Err(());
        let inst = &self.insts[i as usize];
        let class = |x: V| self.class_of(&proof.class, x).unwrap_or(TOP);
        let never_nz = |x: V| class(x).signs & NZ == 0;
        let never_pz = |x: V| class(x).signs & PZ == 0;
        match &inst.op {
            Op::Phi(_) => ON,
            Op::Select(c, _, f) => {
                if *c == v {
                    return SEEN;
                }
                // The product of a site shows no factor's zero where every factor that may be 0 is tested: the guard
                // gives +0, and a plain product is taken only where its sign is unseen or is +0 by itself (then, and
                // only then, a factor's sign is what makes it so).
                if *f == v
                    && let Some(s) = sites.of(i)
                    && self.covered(&proof.class, s)
                    && !self.same_sign(&proof.class, s.a, s.b)
                {
                    return HIDDEN;
                }
                ON
            }
            Op::Cmp(p, ..) => Ok(*p >= pred::EQ),
            Op::Cast(cast, _) => match cast {
                Cast::Bitcast => ON,
                Cast::FpToSi | Cast::FpToUi | Cast::Trunc => HIDDEN,
                _ => SEEN,
            },
            Op::Bin(op, a, b) if self.is_float(inst.ty) => match op {
                Bin::Mul if a == b => HIDDEN,
                Bin::Mul => ON,
                Bin::Add if a == b => ON,
                Bin::Add => {
                    let other = if *a == v { *b } else { *a };
                    if never_nz(other) { HIDDEN } else { ON }
                }
                Bin::Sub if a == b => HIDDEN,
                Bin::Sub if *a == v => {
                    if never_pz(*b) { HIDDEN } else { ON }
                }
                Bin::Sub => {
                    if never_nz(*a) { HIDDEN } else { ON }
                }
                Bin::SDiv if a == b => HIDDEN,
                Bin::SDiv if *b != v => ON,
                _ => SEEN,
            },
            // Integer operations on a float's bits. The sign of a zero is bit 31 alone: it stays that only where the
            // result is a zero too. Beside other bits it becomes the sign of a number, which everything sees.
            Op::Bin(op, a, b) => {
                let other = if *a == v { *b } else { *a };
                let k = self.int_value(other).map(|k| k as u32);
                match op {
                    Bin::And if k.is_some_and(|k| k >> 31 == 0) => HIDDEN,
                    Bin::Or if k.is_some_and(|k| k >> 31 == 1) => HIDDEN,
                    Bin::And | Bin::Mul => ON,
                    Bin::Or | Bin::Xor | Bin::Add | Bin::Sub if a == b || k.is_some_and(|k| k << 1 == 0) => ON,
                    Bin::Or if proof.zero_ors.contains(&i) => ON,
                    Bin::Shl if *a == v && k.is_some_and(|k| k % 32 != 0) => HIDDEN,
                    _ => SEEN,
                }
            }
            Op::Extract(..) => ON,
            Op::Call(f, args) => {
                let name = self.name_of(*f);
                let Some((code, args)) = self.dx_op(args) else { return SEEN };
                if name.starts_with("dx.op.unary.") {
                    return match code {
                        6 | 12 | 15 | 18 | 21 | 23 => HIDDEN,
                        7 | 13 | 14 | 16 | 17 | 19 | 20 | 22 | 24 | 26..=29 | 83..=86 => ON,
                        _ => SEEN,
                    };
                }
                if name.starts_with("dx.op.isSpecialFloat.") || name.starts_with("dx.op.legacyF16ToF32") {
                    return HIDDEN;
                }
                match (code, args) {
                    (35 | 36, _) if name.starts_with("dx.op.binary.") => ON,
                    (46 | 47, &[x, y, z]) if name.starts_with("dx.op.tertiary.") => {
                        if (v == x || v == y) && v != z && never_nz(z) { HIDDEN } else { ON }
                    }
                    (54..=56, _) => ON,
                    // (a lane's value, not the number of the lane)
                    (117 | 118 | 122 | 123, [x, ..]) if *x == v => ON,
                    // (a sum, a product, a minimum or a maximum over the lanes: of floats. Of integers bit 31 is a bit of
                    // the number and the answer turns on it)
                    (119, [x, ..]) if *x == v && self.is_float(inst.ty) => ON,
                    _ => SEEN,
                }
            }
            _ => SEEN,
        }
    }

    /// Whether the `or` of bits at `i` is read only where both are zeros, or with the sign masked away: the signed
    /// zero of the maximum and minimum (`lower::Lower::max_min`), whose test it may share.
    fn or_of_zeros(&self, class: &[Option<Class>], users: &[Vec<u32>], i: u32) -> bool {
        let selects_the_zero = |u: u32, s: u32| match self.insts[s as usize].op {
            Op::Select(c, t, f) => {
                t == V::Inst(u) && c != t && f != t && self.signed_zero_select(class, c, t, f).is_some()
            }
            _ => false,
        };
        users[i as usize].iter().all(|&u| match self.insts[u as usize].op {
            Op::Bin(Bin::And, a, b) => [a, b].iter().any(|&k| self.int_value(k).is_some_and(|k| (k as u32) >> 31 == 0)),
            Op::Cast(Cast::Bitcast, _) => users[u as usize].iter().all(|&s| selects_the_zero(u, s)),
            _ => false,
        })
    }

    /// Every factor that may be 0 is tested by the guard.
    fn covered(&self, class: &[Option<Class>], site: &Site) -> bool {
        [site.a, site.b]
            .iter()
            .all(|&x| !self.class_of(class, x).unwrap_or(TOP).may_be_zero() || site.tests.iter().any(|t| t.0 == x))
    }

    /// Whenever a factor of the two is a zero and the other finite, their product is +0.
    fn same_sign(&self, class: &[Option<Class>], a: V, b: V) -> bool {
        if a == b {
            return true;
        }
        let (Some(x), Some(y)) = (self.class_of(class, a), self.class_of(class, b)) else { return false };
        x.nonneg() && y.nonneg() || x.surely_pos() && y.signs & NZ == 0 || y.surely_pos() && x.signs & NZ == 0
    }

    fn prove(&self, live: &[u32], sites: &Sites, trusted: bool) -> Proof {
        let mut users: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        for &i in live {
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(j) = v {
                    users[j as usize].push(i);
                }
            });
        }
        // (a select's class is also made of what is one step behind its operands: a site's factors, and the two of
        // the maximum or minimum beside a signed zero. It is asked again when those change.)
        let mut behind = users.clone();
        for &i in live {
            let Op::Select(_, _, other) = self.insts[i as usize].op else { continue };
            let mut ask = |v: V| {
                if let V::Inst(j) = v {
                    behind[j as usize].push(i);
                }
            };
            if let Some(site) = sites.of(i) {
                ask(site.a);
                ask(site.b);
            } else if let V::Inst(r) = other {
                for_each_operand(&self.insts[r as usize].op, ask);
            }
        }
        let class = self.classes(live, &behind, sites, trusted);
        let zero_ors = live
            .iter()
            .copied()
            .filter(|&i| matches!(self.insts[i as usize].op, Op::Bin(Bin::Or, ..)))
            .filter(|&i| self.or_of_zeros(&class, &users, i))
            .collect();
        let mut proof = Proof { class, seen: vec![false; self.insts.len()], zero_ors };
        // Seen: from every operand something sees, back through what carries a zero's sign into its result.
        let mut work = Vec::new();
        let mut carried: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        let mut seen = vec![false; self.insts.len()];
        for &i in live {
            for_each_operand(&self.insts[i as usize].op, |v| {
                let V::Inst(j) = v else { return };
                match self.use_of(&proof, sites, i, v) {
                    Ok(true) if !seen[j as usize] => {
                        seen[j as usize] = true;
                        work.push(j);
                    }
                    Err(()) => carried[i as usize].push(j),
                    _ => {}
                }
            });
        }
        while let Some(i) = work.pop() {
            for &j in &carried[i as usize] {
                if !seen[j as usize] {
                    seen[j as usize] = true;
                    work.push(j);
                }
            }
        }
        proof.seen = seen;
        proof
    }

    /// The comparisons of the site's guard that stay.
    fn tests_kept(&self, proof: &Proof, site: &Site) -> Vec<V> {
        let class = |x: V| self.class_of(&proof.class, x).unwrap_or(TOP);
        let other = |x: V| if x == site.a { site.b } else { site.a };
        // A test of a value that is never 0 never holds: it goes whatever else is true.
        let fires: Vec<(V, V)> = site.tests.iter().copied().filter(|&(x, _)| class(x).may_be_zero()).collect();
        // Without the sign settled, every test that can hold stays. With it, those do whose other factor may be an
        // infinity or a NaN.
        let settled = self.same_sign(&proof.class, site.a, site.b) || !proof.seen[site.select as usize];
        fires
            .iter()
            .filter(|&&(x, _)| !settled || site.a != site.b && !class(other(x)).finite())
            .map(|&(_, c)| c)
            .collect()
    }

    /// Takes out of every legacy multiply's guard what is proven (the module's head), and sets the conditions of the
    /// live watch ([`WATCH_GATE`]). `rewrite` (whether guards go at all) and `trusted` are asked only of a module with
    /// such a multiply. A module with a watch's condition keeps every guard: the conditions say what the trust would
    /// take.
    pub(crate) fn legacy_guards(&mut self, rewrite: impl FnOnce() -> bool, trusted: impl FnOnce() -> bool) {
        let (live, sites) = self.legacy_sites();
        let mut gates = Vec::new();
        for &i in &live {
            if let Op::Call(f, args) = &self.insts[i as usize].op
                && self.name_of(*f) == WATCH_GATE
            {
                gates.push((i, self.int_value(args[0]) == Some(i64::from(WATCH_RAN)), args[1]));
            }
        }
        if gates.is_empty() && (sites.all.is_empty() || !rewrite()) {
            return;
        }
        let trusted = !sites.all.is_empty() && trusted();
        let proof = self.prove(&live, &sites, trusted);
        let kept: Vec<Vec<V>> = sites.all.iter().map(|s| self.tests_kept(&proof, s)).collect();
        if !gates.is_empty() {
            // The guards where a test rests on the trust: the exact proof keeps it.
            let exact = self.prove(&live, &sites, false);
            let on_trust: Vec<bool> = sites
                .all
                .iter()
                .zip(&kept)
                .map(|(site, kept)| self.tests_kept(&exact, site).iter().any(|c| !kept.contains(c)))
                .collect();
            self.open_gates(&sites.all, &kept, &on_trust, &gates);
            return;
        }
        for (site, tests) in sites.all.iter().zip(&kept) {
            let i = site.select as usize;
            if tests.len() == site.tests.len() {
                continue;
            }
            let Op::Select(_, no, product) = self.insts[i].op else { unreachable!("a site is a select") };
            self.insts[i].op = match tests.first() {
                // (the product again, where the select stood)
                None => Op::Bin(Bin::Mul, site.a, site.b),
                // One test stays, of the two.
                Some(&test) => Op::Select(test, no, product),
            };
        }
        self.optimise(opt::DEAD);
    }

    /// The instructions of the blocks that are reached, and the legacy multiplies among them.
    fn legacy_sites(&self) -> (Vec<u32>, Sites) {
        let reached = self.reached();
        let live: Vec<u32> = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(b, _)| reached[*b])
            .flat_map(|(_, block)| block.phis.iter().chain(&block.body))
            .copied()
            .collect();
        let mut sites = Sites { by_inst: vec![None; self.insts.len()], all: Vec::new() };
        for &i in &live {
            if let Some(site) = self.site(i) {
                sites.by_inst[i as usize] = Some(sites.all.len() as u32);
                sites.all.push(site);
            }
        }
        (live, sites)
    }

    /// Each watch's condition of tests becomes the tests that would go from the guards with its condition: the watch
    /// notes a NaN of the product where one of them holds, which is all the trusted form would change. Of the
    /// conditions of `ran`, the first at a guard with a test that rests on the trust holds, the others never: one store
    /// a program, so that hundreds can be watched. It errs to the side of leaving the list (a program whose first such
    /// guard lies in a branch not taken reads as never run), and says nothing of the program's other guards.
    fn open_gates(&mut self, sites: &[Site], kept: &[Vec<V>], on_trust: &[bool], gates: &[(u32, bool, V)]) {
        let mut gone: crate::fast::Map<V, V> = Default::default();
        for (site, kept) in sites.iter().zip(kept) {
            let removed: Vec<V> = site.tests.iter().map(|t| t.1).filter(|c| !kept.contains(c)).collect();
            let all = removed.len() == site.tests.len();
            let condition = match removed.first() {
                None => continue,
                Some(_) if all => site.condition,
                Some(&one) => one,
            };
            let entry = gone.entry(site.condition).or_insert(condition);
            if all {
                *entry = condition;
            }
        }
        let never = self.bool(false);
        let is_site: std::collections::HashSet<V> = sites.iter().map(|s| s.condition).collect();
        let trusting: std::collections::HashSet<V> =
            sites.iter().zip(on_trust).filter(|(_, on)| **on).map(|(s, _)| s.condition).collect();
        let mut ran = false;
        for &(gate, ran_gate, condition) in gates {
            let with = if ran_gate {
                let here = !ran && trusting.contains(&condition);
                ran |= here;
                self.bool(here)
            } else {
                // (a guard that no longer reads as one is watched whole)
                gone.get(&condition).copied().unwrap_or(if is_site.contains(&condition) { never } else { condition })
            };
            let gate = V::Inst(gate);
            for inst in &mut self.insts {
                opt::map_operands(&mut inst.op, |v| if v == gate { with } else { v });
            }
            for block in &mut self.blocks {
                if let Some(Term::CondBr(c, ..)) = &mut block.term
                    && *c == gate
                {
                    *c = with;
                }
            }
        }
        let gates: std::collections::HashSet<u32> = gates.iter().map(|g| g.0).collect();
        for block in &mut self.blocks {
            block.body.retain(|i| !gates.contains(i));
        }
        self.optimise(opt::FOLD | opt::DEAD);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Attr;

    // The guard taken out wrongly is a picture fault no frame's replay has to show (0 times an infinity or a NaN, or a
    // -0 that reaches a divisor, may be rare): so random programs of the shapes the proof reasons about are run before
    // and after it on the values that tell the two apart, on a wave of a few lanes (a reduction over the lanes of bits
    // with a -0 among them is another number).

    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    const SPECIAL: [u32; 22] = [
        0, 0x8000_0000, 0x3F80_0000, 0xBF80_0000, 0x3F00_0000, 0x4040_0000, 0xC040_0000, 0x4280_0000, 0xC2C8_0000,
        0x0000_0001, 0x8000_0001, 0x0080_0000, 0x8080_0000, 0x0D80_0000, 0x7180_0000, 0x4B7F_FFFF, 0x7F7F_FFFF,
        0xFF7F_FFFF, 0x7F80_0000, 0xFF80_0000, 0x7FC0_0000, 0x1E3C_E508,
    ];
    const INPUTS: usize = 5;
    /// A quad, and the whole wave of the test.
    const LANES: usize = 4;
    type Loads = [[u32; INPUTS]; LANES];

    struct Kit {
        m: Module,
        float: Ty,
        int: Ty,
        floats: Vec<V>,
        /// Group memory, an array of `INPUTS` floats and one of words.
        shared: [V; 2],
        /// The block operations go to.
        cur: usize,
    }

    impl Kit {
        fn call(&mut self, name: &str, ret: Ty, code: u32, args: &[V]) -> V {
            let mut params = vec![self.int];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            let f = self.m.function(name, fty, Some(Attr::ReadOnly), false);
            let mut all = vec![self.m.i32(code)];
            all.extend(args);
            self.m.call(self.cur, f, all)
        }

        fn store(&mut self, v: V) {
            let void = self.m.void();
            let fty = self.m.func_ty(void, vec![self.int, self.float]);
            self.m.ptr(fty);
            let f = self.m.function("dx.op.storeOutput.f32", fty, Some(Attr::NoUnwind), false);
            let code = self.m.i32(5);
            self.m.call(self.cur, f, vec![code, v]);
        }

        fn test(&mut self, x: V) -> V {
            let zero = self.m.f32(0);
            self.m.cmp(self.cur, pred::OEQ, x, zero)
        }

        fn legacy(&mut self, a: V, b: V) -> V {
            let m = self.m.bin(self.cur, Bin::Mul, a, b);
            let (p, q) = (self.test(a), self.test(b));
            let z = self.m.bin(self.cur, Bin::Or, p, q);
            let zero = self.m.f32(0);
            self.m.select(self.cur, z, zero, m)
        }

        /// One of the values so far, the later ones the more often.
        fn pick(&self, r: &mut Rng) -> V {
            let n = self.floats.len();
            self.floats[if r.next(2) == 0 { n - 1 - r.next(n.min(4)) } else { r.next(n) }]
        }

        fn bits(&mut self, v: V) -> V {
            self.m.cast(self.cur, Cast::Bitcast, v, self.int)
        }

        fn float_of(&mut self, v: V) -> V {
            self.m.cast(self.cur, Cast::Bitcast, v, self.float)
        }

        fn special(&mut self, r: &mut Rng) -> V {
            self.m.f32(SPECIAL[r.next(SPECIAL.len())])
        }

        /// A comparison with a constant and one of two values by it: what hides a zero's sign, and shows any other
        /// difference.
        fn observe(&mut self, r: &mut Rng, v: V) -> V {
            let k = if r.next(2) == 0 { self.m.f32(0x3DCC_CCCD) } else { self.special(r) };
            let p = [pred::OEQ, pred::OGT, pred::OGE, pred::OLT, pred::OLE, pred::ORD, pred::UNO, pred::UNE][r.next(8)];
            let c = self.m.cmp(self.cur, p, v, k);
            let (a, b) = (self.pick(r), self.pick(r));
            self.m.select(self.cur, c, a, b)
        }

        /// A struct of four that a load gives, and one of its parts.
        fn struct_load(&mut self, r: &mut Rng, of: Ty) -> V {
            let (name, code, suffix) = [("rawBufferLoad", 139, "ResRet"), ("bufferLoad", 68, "ResRet"),
                ("cbufferLoadLegacy", 59, "CBufRet"), ("textureLoad", 66, "ResRet"), ("sample", 60, "ResRet"),
                ("textureGather", 73, "ResRet")][r.next(6)];
            let kind = if of == self.float { "f32" } else { "i32" };
            let ret = self.m.named_struct(&format!("dx.types.{suffix}.{kind}"), vec![of; 4]);
            let at = self.m.i32(r.next(INPUTS) as u32);
            // (its own name: the plain `rawBufferLoad` of the other shapes gives a scalar)
            let got = self.call(&format!("dx.op.{name}.four.{kind}"), ret, code, &[at]);
            self.m.extract(self.cur, got, r.next(4) as u32)
        }

        /// A word as a program gets one: loaded, a part of a load, or the bits of a value.
        fn word(&mut self, r: &mut Rng) -> V {
            let int = self.int;
            match r.next(4) {
                0 => {
                    let at = self.m.i32(r.next(INPUTS) as u32);
                    self.call("dx.op.rawBufferLoad.i32", int, 139, &[at])
                }
                1 => self.struct_load(r, int),
                2 => {
                    let at = self.m.i32(r.next(INPUTS) as u32);
                    let ptr = self.m.element(self.cur, self.shared[1], at);
                    self.m.load(self.cur, ptr)
                }
                _ => {
                    let a = self.pick(r);
                    self.bits(a)
                }
            }
        }

        /// One random operation on the values so far.
        fn operation(&mut self, r: &mut Rng) {
            let (a, b) = (self.pick(r), self.pick(r));
            let (float, int, cur) = (self.float, self.int, self.cur);
            let v = match r.next(40) {
                0 => self.special(r),
                // an integer, loaded and converted: finite, and often a zero
                1 => {
                    let word = self.word(r);
                    let op = if r.next(2) == 0 { Cast::UiToFp } else { Cast::SiToFp };
                    self.m.cast(cur, op, word, float)
                }
                2 => {
                    let code = [6, 7, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29][r.next(20)];
                    self.call("dx.op.unary.f32", float, code, &[a])
                }
                3 => {
                    let code = 35 + r.next(2) as u32;
                    let b = if r.next(2) == 0 { self.special(r) } else { b };
                    self.call("dx.op.binary.f32", float, code, &[a, b])
                }
                4 => self.m.bin(cur, [Bin::Mul, Bin::Add, Bin::Sub, Bin::SDiv][r.next(4)], a, b),
                5 => {
                    let c = self.pick(r);
                    self.call("dx.op.tertiary.f32", float, 46 + r.next(2) as u32, &[a, b, c])
                }
                6 => {
                    let p = [pred::OEQ, pred::OGT, pred::OGE, pred::OLT, pred::OLE, pred::ORD, pred::UNE][r.next(7)];
                    let t = self.m.cmp(cur, p, a, b);
                    let c = self.pick(r);
                    self.m.select(cur, t, c, b)
                }
                // bits of one value against a constant or themselves, either way round
                7 => {
                    let bits = self.bits(a);
                    let op = [Bin::Add, Bin::Sub, Bin::Mul, Bin::And, Bin::Or, Bin::Xor, Bin::Shl, Bin::LShr,
                        Bin::AShr][r.next(9)];
                    let k = self.m.i32([0, 0x8000_0000, 0x7FFF_FFFF, 0x3FFF_FFFF, 0x3F80_0000, 0xBF80_0000, 1, 3, 16, 31,
                        32, 0xFFFF][r.next(12)]);
                    let (x, y) = match r.next(4) {
                        0 => (k, bits),
                        1 => (bits, bits),
                        _ => (bits, k),
                    };
                    let out = self.m.bin(cur, op, x, y);
                    self.float_of(out)
                }
                8 => {
                    let a = if r.next(3) == 0 { self.special(r) } else { a };
                    self.legacy(a, b)
                }
                9 => self.legacy(a, a),
                10..=18 => self.legacy(a, b),
                // the bits of two values together (a sign taken from one of them onto a number)
                19 => {
                    let (x, y) = (self.bits(a), self.bits(b));
                    let out = self.m.bin(cur, [Bin::And, Bin::Or, Bin::Xor, Bin::Add, Bin::Sub, Bin::Mul][r.next(6)], x, y);
                    self.float_of(out)
                }
                // a sign moved onto 1, then asked for by a comparison
                20 => {
                    let bits = self.bits(a);
                    let top = self.m.i32(0x8000_0000);
                    let sign = self.m.bin(cur, Bin::And, bits, top);
                    let one = self.m.i32(0x3F80_0000);
                    let one = self.m.bin(cur, Bin::Or, sign, one);
                    let one = self.float_of(one);
                    let zero = self.m.f32(0);
                    let above = self.m.cmp(cur, pred::OGE, one, zero);
                    self.m.select(cur, above, b, one)
                }
                // the signed zero maximum and minimum of `lower::Lower::max_min`, one side now and then a constant 0
                // whose test was folded away
                21 => {
                    let max = r.next(2) == 0;
                    let alone = r.next(4) == 0;
                    let b = if alone { self.m.f32(0) } else { b };
                    let got = self.call("dx.op.binary.f32", float, if max { 35 } else { 36 }, &[a, b]);
                    let x = self.bits(a);
                    let either = if alone {
                        x
                    } else {
                        let y = self.bits(b);
                        self.m.bin(cur, Bin::Or, x, y)
                    };
                    let magnitude = self.m.i32(0x7FFF_FFFF);
                    let masked = self.m.bin(cur, Bin::And, either, magnitude);
                    let zero = self.m.i32(0);
                    let zeros = self.m.cmp(cur, pred::EQ, masked, zero);
                    // (the minimum's `or` is the test's own, as the clean-up leaves it)
                    let sign = if max && !alone {
                        let y = self.bits(b);
                        self.m.bin(cur, Bin::And, x, y)
                    } else {
                        either
                    };
                    let sign = self.float_of(sign);
                    self.m.select(cur, zeros, sign, got)
                }
                22 => {
                    let n = 2 + r.next(3);
                    let mut args = vec![a, b];
                    while args.len() < 2 * n {
                        args.push(self.pick(r));
                    }
                    self.call(&format!("dx.op.dot{n}.f32"), float, 52 + n as u32, &args)
                }
                23 => {
                    let (to, back) = if r.next(2) == 0 { (Cast::FpToSi, Cast::SiToFp) } else { (Cast::FpToUi, Cast::UiToFp) };
                    let n = self.m.cast(cur, to, a, int);
                    self.m.cast(cur, back, n, float)
                }
                // loads of the other kinds: a part of a struct, group memory, a stage input
                24 => match r.next(3) {
                    0 => self.struct_load(r, float),
                    1 => {
                        let at = self.m.i32(r.next(INPUTS) as u32);
                        let ptr = self.m.element(cur, self.shared[0], at);
                        self.m.load(cur, ptr)
                    }
                    _ => {
                        let at = self.m.i32(r.next(INPUTS) as u32);
                        self.call("dx.op.loadInput.f32", float, 4, &[at])
                    }
                },
                // a half float out of a word: all of it, the low half or the high one
                25 | 26 => {
                    let word = self.word(r);
                    let half = match r.next(3) {
                        0 => word,
                        1 => {
                            let k = self.m.i32(0xFFFF);
                            self.m.bin(cur, Bin::And, word, k)
                        }
                        _ => {
                            let k = self.m.i32(16);
                            self.m.bin(cur, Bin::LShr, word, k)
                        }
                    };
                    self.call("dx.op.legacyF16ToF32", float, 131, &[half])
                }
                // packed to 16 bits, and read as a half float or as bits
                27 => {
                    let packed = self.call("dx.op.legacyF32ToF16", int, 130, &[a]);
                    if r.next(2) == 0 {
                        self.call("dx.op.legacyF16ToF32", float, 131, &[packed])
                    } else {
                        let k = self.m.i32(16);
                        let high = self.m.bin(cur, Bin::Shl, packed, k);
                        self.float_of(high)
                    }
                }
                28 => {
                    let bit = self.m.int(1);
                    let is = self.call("dx.op.isSpecialFloat.f32", bit, 8 + r.next(4) as u32, &[a]);
                    let c = self.pick(r);
                    self.m.select(cur, is, b, c)
                }
                // a value of another lane
                29 => {
                    let words = r.next(3) == 0;
                    let (ty, kind, x) = if words { (int, "i32", self.bits(a)) } else { (float, "f32", a) };
                    let lane = self.m.i32(r.next(LANES) as u32);
                    let got = match r.next(4) {
                        0 => self.call(&format!("dx.op.waveReadLaneAt.{kind}"), ty, 117, &[x, lane]),
                        1 => self.call(&format!("dx.op.waveReadLaneFirst.{kind}"), ty, 118, &[x]),
                        2 => self.call(&format!("dx.op.quadReadLaneAt.{kind}"), ty, 122, &[x, lane]),
                        _ => {
                            let way = self.m.i8(r.next(3) as u8);
                            self.call(&format!("dx.op.quadOp.{kind}"), ty, 123, &[x, way])
                        }
                    };
                    if words { self.float_of(got) } else { got }
                }
                // a sum, product, minimum or maximum over the lanes, of floats or of their bits
                30 | 31 => {
                    let words = r.next(2) == 0;
                    let (ty, kind, x) = if words { (int, "i32", self.bits(a)) } else { (float, "f32", a) };
                    let (op, sign) = (self.m.i8(r.next(4) as u8), self.m.i8(r.next(2) as u8));
                    let got = self.call(&format!("dx.op.waveActiveOp.{kind}"), ty, 119, &[x, op, sign]);
                    let got = if words { self.float_of(got) } else { got };
                    // (stored as it is, any difference shows: the sign that must not be hidden is one a comparison
                    // takes further)
                    if r.next(2) == 0 { got } else { self.observe(r, got) }
                }
                // a lane's and a thread's numbers, as bits or converted
                32 => {
                    let n = if r.next(5) == 0 {
                        self.call("dx.op.waveGetLaneIndex", int, 111, &[])
                    } else {
                        let (name, code) = [("threadId", 93), ("groupId", 94), ("threadIdInGroup", 95),
                            ("flattenedThreadIdInGroup", 96)][r.next(4)];
                        let at = self.m.i32(r.next(3) as u32);
                        self.call(&format!("dx.op.{name}.i32"), int, code, &[at])
                    };
                    if r.next(2) == 0 { self.float_of(n) } else { self.m.cast(cur, Cast::UiToFp, n, float) }
                }
                33 => self.call("dx.op.unary.f32", float, 83 + r.next(4) as u32, &[a]),
                // an integer comparison of bits, widened, converted or selected by
                34 => {
                    let (x, y) = (self.bits(a), self.bits(b));
                    let p = [pred::EQ, pred::NE, pred::IUGT, pred::IULT, pred::SGT, pred::SLT][r.next(6)];
                    let c = self.m.cmp(cur, p, x, y);
                    let wide = self.m.cast(cur, if r.next(2) == 0 { Cast::ZExt } else { Cast::SExt }, c, int);
                    match r.next(3) {
                        0 => self.float_of(wide),
                        1 => self.m.cast(cur, if r.next(2) == 0 { Cast::UiToFp } else { Cast::SiToFp }, c, float),
                        _ => self.m.select(cur, c, a, b),
                    }
                }
                35 => {
                    let half = self.m.int(16);
                    let bits = self.bits(a);
                    let cut = self.m.cast(cur, Cast::Trunc, bits, half);
                    if r.next(3) == 0 {
                        self.m.cast(cur, if r.next(2) == 0 { Cast::UiToFp } else { Cast::SiToFp }, cut, float)
                    } else {
                        let wide = self.m.cast(cur, if r.next(2) == 0 { Cast::ZExt } else { Cast::SExt }, cut, int);
                        self.float_of(wide)
                    }
                }
                _ => self.observe(r, a),
            };
            self.floats.push(v);
        }

        /// `steps` operations, some of them in a branch or a loop, and a store here and there.
        fn body(&mut self, r: &mut Rng, steps: usize, depth: usize) {
            for _ in 0..steps {
                match r.next(24) {
                    0 | 1 if depth < 2 => self.branch(r, depth + 1),
                    2 if depth < 2 => self.looped(r, depth + 1),
                    3 => {
                        let v = self.pick(r);
                        self.store(v);
                    }
                    _ => self.operation(r),
                }
            }
        }

        /// Two ways and their join: what comes out of them is a phi.
        fn branch(&mut self, r: &mut Rng, depth: usize) {
            let (a, b) = (self.pick(r), self.pick(r));
            let c = self.m.cmp(self.cur, [pred::OEQ, pred::OLT, pred::OGE, pred::UNE][r.next(4)], a, b);
            let ways = [self.m.new_block(), self.m.new_block()];
            let join = self.m.new_block();
            self.m.terminate(self.cur, Term::CondBr(c, ways[0], ways[1]));
            let (before, joined) = (self.floats.len(), 1 + r.next(2));
            let out = ways.map(|way| {
                self.cur = way;
                let steps = r.next(5);
                self.body(r, steps, depth);
                let made: Vec<V> = (0..joined).map(|_| self.pick(r)).collect();
                self.floats.truncate(before);
                self.m.terminate(self.cur, Term::Br(join));
                (made, self.cur)
            });
            self.cur = join;
            for n in 0..joined {
                let phi = self.m.phi(join, self.float);
                self.m.set_phi(phi, vec![(out[0].0[n], out[0].1), (out[1].0[n], out[1].1)]);
                self.floats.push(phi);
            }
        }

        /// A loop of a counted number of rounds with values carried round it, now and then long enough for a
        /// product of the carried ones to reach infinity or 0.
        fn looped(&mut self, r: &mut Rng, depth: usize) {
            let pre = self.cur;
            let (head, float, int) = (self.m.new_block(), self.float, self.int);
            self.m.terminate(pre, Term::Br(head));
            let rounds = self.m.i32(if r.next(4) == 0 { 40 } else { 1 + r.next(4) as u32 });
            let count = self.m.phi(head, int);
            let carried: Vec<(V, V)> = (0..1 + r.next(3))
                .map(|_| {
                    let start = self.pick(r);
                    (self.m.phi(head, float), start)
                })
                .collect();
            self.floats.extend(carried.iter().map(|c| c.0));
            self.cur = head;
            let steps = 1 + r.next(7);
            self.body(r, steps, depth);
            let one = self.m.i32(1);
            let next = self.m.bin(self.cur, Bin::Add, count, one);
            let again = self.m.cmp(self.cur, pred::IULT, next, rounds);
            let (latch, after) = (self.cur, self.m.new_block());
            self.m.terminate(latch, Term::CondBr(again, head, after));
            let zero = self.m.i32(0);
            self.m.set_phi(count, vec![(zero, pre), (next, latch)]);
            for (phi, start) in carried {
                // (now and then a plain recurrence, whose bounds move every round: 1/2, 64, 3)
                let back = if r.next(3) == 0 {
                    let by = self.m.f32([0x3F00_0000, 0x4280_0000, 0x4040_0000][r.next(3)]);
                    self.m.bin(latch, Bin::Mul, phi, by)
                } else {
                    self.pick(r)
                };
                self.m.set_phi(phi, vec![(start, pre), (back, latch)]);
            }
            self.cur = after;
        }
    }

    /// A program of a few blocks, some of them in loops; the same seed, the same program.
    fn program(seed: u64) -> Module {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut m = Module::default();
        m.new_block();
        let (float, int) = (m.float(), m.int(32));
        let shared = [float, int].map(|of| {
            let array = m.array(INPUTS as u32, of);
            m.global(if of == float { "floats" } else { "words" }, array, 3)
        });
        let mut k = Kit { m, float, int, floats: Vec::new(), shared, cur: 0 };
        for i in 0..INPUTS {
            let at = k.m.i32(i as u32);
            let load = k.call("dx.op.rawBufferLoad.f32", float, 139, &[at]);
            k.floats.push(load);
        }
        let steps = 3 + r.next(22);
        k.body(&mut r, steps, 0);
        for _ in 0..1 + r.next(3) {
            let n = k.floats.len();
            let v = k.floats[n - 1 - r.next(n.min(6))];
            k.store(v);
        }
        k.m.terminate(k.cur, Term::Ret);
        k.m
    }

    /// The card's freedoms, each fixed for a run.
    #[derive(Clone, Copy)]
    struct Card {
        flush: bool,
        max_zero_negative: bool,
        saturate_keeps_sign: bool,
        fused: bool,
    }

    fn from_half(h: u32) -> f32 {
        let (e, m) = ((h >> 10) & 31, (h & 1023) as f32);
        let v = match e {
            0 => m * 2f32.powi(-24),
            31 if m == 0.0 => f32::INFINITY,
            31 => f32::NAN,
            _ => (1024.0 + m) * 2f32.powi(e as i32 - 25),
        };
        if h & 0x8000 != 0 { -v } else { v }
    }

    /// Cut towards zero; the sign stays, of a zero too.
    fn to_half(x: f32) -> u32 {
        let sign = (x.to_bits() >> 16) & 0x8000;
        let a = x.abs();
        let magnitude = if a.is_nan() {
            0x7E00
        } else if a >= 65536.0 {
            0x7C00
        } else if a < 2f32.powi(-14) {
            (a * 2f32.powi(24)) as u32
        } else {
            let bits = a.to_bits();
            ((bits >> 23) - 112) << 10 | (bits >> 13 & 1023)
        };
        sign | magnitude
    }

    /// What the stores of the program write on `loads`, lane by lane in the order they are reached; `computed` hears
    /// of every value of every instruction on every lane, each time it is computed. A branch goes the way of lane 0.
    fn run(m: &Module, card: Card, loads: &Loads, mut computed: impl FnMut(u32, u32)) -> Vec<u32> {
        let flush = |x: f32| if card.flush && x.is_subnormal() { 0f32.copysign(x) } else { x };
        let made = |x: f32| flush(x).to_bits();
        let least = |max: bool, x: f32, y: f32| {
            if x.is_nan() {
                y
            } else if y.is_nan() {
                x
            } else if x == 0.0 && y == 0.0 {
                if card.max_zero_negative == (x.is_sign_negative()) { x } else { y }
            } else if (x > y) == max {
                x
            } else {
                y
            }
        };
        let width = |ty: Ty| match m.types[ty.0 as usize] {
            TypeDef::Int(bits) => bits,
            _ => 32,
        };
        let mut values = vec![[0u32; LANES]; m.insts.len()];
        let mut out = Vec::new();
        let (mut block, mut from) = (0, usize::MAX);
        let of = |values: &[[u32; LANES]], v: V, lane: usize| match v {
            V::Inst(j) => values[j as usize][lane],
            V::Const(c) => match m.consts[c as usize].1 {
                Const::Float(b) => b,
                Const::Int(x) => x as u32,
                _ => panic!("a constant"),
            },
            _ => panic!("an operand"),
        };
        loop {
            // The joins all read what the block before left, then take it.
            let joined: Vec<(u32, [u32; LANES])> = m.blocks[block]
                .phis
                .iter()
                .map(|&i| {
                    let Op::Phi(edges) = &m.insts[i as usize].op else { panic!("a join") };
                    let v = edges.iter().find(|e| e.1 == from).expect("an edge").0;
                    (i, std::array::from_fn(|lane| of(&values, v, lane)))
                })
                .collect();
            for (i, v) in joined {
                values[i as usize] = v;
                v.iter().for_each(|&v| computed(i, v));
            }
            for &i in &m.blocks[block].body {
                let inst = &m.insts[i as usize];
                let mut new = [0u32; LANES];
                for (lane, new) in new.iter_mut().enumerate() {
                    let bits = |v: V| of(&values, v, lane);
                    let f = |v: V| flush(f32::from_bits(bits(v)));
                    let is_float = |v: V| m.is_float(m.type_of(v));
                    let loaded = |at: u32| loads[lane][at as usize % INPUTS];
                    *new = match &inst.op {
                        Op::Bin(op, a, b) if is_float(*a) => made(match op {
                            Bin::Mul => f(*a) * f(*b),
                            Bin::Add => f(*a) + f(*b),
                            Bin::Sub => f(*a) - f(*b),
                            Bin::SDiv => f(*a) / f(*b),
                            _ => panic!("a float operation"),
                        }),
                        Op::Bin(op, a, b) => {
                            let (x, y) = (bits(*a), bits(*b));
                            match op {
                                Bin::Add => x.wrapping_add(y),
                                Bin::Sub => x.wrapping_sub(y),
                                Bin::Mul => x.wrapping_mul(y),
                                Bin::And => x & y,
                                Bin::Or => x | y,
                                Bin::Xor => x ^ y,
                                Bin::Shl => x << (y & 31),
                                Bin::LShr => x >> (y & 31),
                                Bin::AShr => ((x as i32) >> (y & 31)) as u32,
                                _ => panic!("an integer operation"),
                            }
                        }
                        Op::Cast(cast, a) => {
                            let from = width(m.type_of(*a));
                            match cast {
                                Cast::Bitcast => bits(*a),
                                Cast::UiToFp => made((bits(*a) & (u32::MAX >> (32 - from))) as f32),
                                Cast::SiToFp => made((((bits(*a) << (32 - from)) as i32) >> (32 - from)) as f32),
                                Cast::FpToSi => f(*a) as i32 as u32,
                                Cast::FpToUi => f(*a) as u32,
                                Cast::ZExt => bits(*a) & (u32::MAX >> (32 - from)),
                                Cast::SExt => (((bits(*a) << (32 - from)) as i32) >> (32 - from)) as u32,
                                Cast::Trunc => bits(*a) & (u32::MAX >> (32 - width(inst.ty))),
                            }
                        }
                        Op::Cmp(p, a, b) if *p >= pred::EQ => {
                            let (x, y) = (bits(*a), bits(*b));
                            u32::from(match *p {
                                pred::EQ => x == y,
                                pred::NE => x != y,
                                pred::IUGT => x > y,
                                pred::IULT => x < y,
                                pred::SGT => x as i32 > y as i32,
                                pred::SLT => (x as i32) < y as i32,
                                _ => panic!("a comparison"),
                            })
                        }
                        Op::Cmp(p, a, b) => {
                            // (the predicate's bits: equal, greater, less, unordered)
                            let (x, y) = (f(*a), f(*b));
                            let holds = if x.is_nan() || y.is_nan() {
                                8
                            } else if x == y {
                                1
                            } else if x > y {
                                2
                            } else {
                                4
                            };
                            u32::from(*p & holds != 0)
                        }
                        Op::Select(c, a, b) => bits(if bits(*c) != 0 { *a } else { *b }),
                        // (a struct a load gave: its value is where it was read from)
                        Op::Extract(v, k) => loaded(bits(*v) + k),
                        Op::Gep(_, _, at) => bits(at[1]),
                        Op::Load(p) => loaded(bits(*p)),
                        Op::Call(func, args) => {
                            let name = m.name_of(*func);
                            let code = m.int_value(args[0]).expect("a code");
                            let arg = |k: usize| f(args[k]);
                            // (of operand `k` on lane `l`)
                            let on = |k: usize, l: usize| of(&values, args[k], l);
                            if is_load(name) {
                                let whole = matches!(m.types[inst.ty.0 as usize], TypeDef::Struct(..));
                                if whole { bits(args[1]) } else { loaded(bits(args[1])) }
                            } else if name.starts_with("dx.op.storeOutput") {
                                out.push(bits(args[1]));
                                0
                            } else if name.starts_with("dx.op.waveGetLaneIndex") {
                                lane as u32
                            } else if ID_OPS.iter().any(|p| name.starts_with(p)) {
                                lane as u32 + 64 * (code as u32 - 93)
                            } else if name.starts_with("dx.op.isSpecialFloat") {
                                let x = arg(1);
                                u32::from(match code {
                                    8 => x.is_nan(),
                                    9 => x.is_infinite(),
                                    10 => x.is_finite(),
                                    _ => x.is_normal(),
                                })
                            } else if code == 130 {
                                to_half(arg(1))
                            } else if code == 131 {
                                made(from_half(bits(args[1])))
                            } else if code == 117 || code == 122 {
                                on(1, bits(args[2]) as usize % LANES)
                            } else if code == 118 {
                                on(1, 0)
                            } else if code == 123 {
                                on(1, lane ^ [1, 2, 3][bits(args[2]) as usize % 3])
                            } else if code == 119 {
                                let (op, unsigned) = (bits(args[2]), bits(args[3]) != 0);
                                let lanes = (1..LANES).map(|l| on(1, l));
                                if is_float(args[1]) {
                                    let value = |b: u32| flush(f32::from_bits(b));
                                    made(lanes.fold(value(on(1, 0)), |x, y| match op {
                                        0 => flush(x + value(y)),
                                        1 => flush(x * value(y)),
                                        _ => least(op == 3, x, value(y)),
                                    }))
                                } else {
                                    lanes.fold(on(1, 0), |x, y| match (op, unsigned) {
                                        (0, _) => x.wrapping_add(y),
                                        (1, _) => x.wrapping_mul(y),
                                        (2, false) => (x as i32).min(y as i32) as u32,
                                        (2, true) => x.min(y),
                                        (_, false) => (x as i32).max(y as i32) as u32,
                                        (_, true) => x.max(y),
                                    })
                                }
                            } else if (83..=86).contains(&code) {
                                // (lanes 0 1 above 2 3; coarse takes the first pair for the whole quad)
                                let across = if code % 2 == 1 { 1 } else { 2 };
                                let low = if code < 85 { 0 } else { lane & (3 ^ across) };
                                let at = |l: usize| flush(f32::from_bits(on(1, l)));
                                made(at(low + across) - at(low))
                            } else if code == 46 || code == 47 {
                                let (x, y, z) = (arg(1), arg(2), arg(3));
                                made(if card.fused { x.mul_add(y, z) } else { flush(x * y) + z })
                            } else if (54..=56).contains(&code) {
                                let n = (args.len() - 1) / 2;
                                let term = |k: usize| flush(arg(1 + k) * arg(1 + n + k));
                                made((1..n).fold(term(0), |sum, k| flush(sum + term(k))))
                            } else if code == 35 || code == 36 {
                                made(least(code == 35, arg(1), arg(2)))
                            } else {
                                let x = arg(1);
                                made(match code {
                                    6 => x.abs(),
                                    7 if x == 0.0 && card.saturate_keeps_sign => x,
                                    7 if x.is_nan() || x <= 0.0 => 0.0,
                                    7 => x.min(1.0),
                                    12 => x.cos(),
                                    13 => x.sin(),
                                    14 => x.tan(),
                                    15 => x.acos(),
                                    16 => x.asin(),
                                    17 => x.atan(),
                                    18 => x.cosh(),
                                    19 => x.sinh(),
                                    20 => x.tanh(),
                                    21 => x.exp(),
                                    22 => x - x.floor(),
                                    23 => x.ln(),
                                    24 => x.sqrt(),
                                    25 => 1.0 / x.sqrt(),
                                    26 => x.round_ties_even(),
                                    27 => x.floor(),
                                    28 => x.ceil(),
                                    29 => x.trunc(),
                                    _ => panic!("an operation"),
                                })
                            }
                        }
                        _ => panic!("an instruction"),
                    };
                }
                values[i as usize] = new;
                new.iter().for_each(|&v| computed(i, v));
            }
            let taken = |c: V| match c {
                V::Inst(j) => values[j as usize][0] != 0,
                _ => panic!("a condition"),
            };
            from = block;
            block = match m.blocks[block].term.expect("a terminator") {
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => if taken(c) { t } else { f },
                Term::Ret => return out,
            };
        }
    }

    /// Whether the float of `bits` is one of those the class says, on a card that does or does not take a denormal
    /// for the zero of its sign.
    fn holds(c: Class, bits: u32, flush: bool) -> bool {
        let x = f32::from_bits(bits);
        if x.is_nan() {
            return c.nan;
        }
        if x.is_infinite() {
            return if x > 0.0 { c.pinf } else { c.ninf };
        }
        let zero = x == 0.0 || flush && x.is_subnormal();
        let signs = match (x.is_sign_negative(), zero) {
            (true, true) => NZ,
            (false, true) => PZ,
            (true, false) => NEG,
            (false, false) => POS,
        };
        let size = f64::from(x.abs());
        let low = if x.is_normal() { c.may_be_zero() || size >= 2f64.powi(c.lo) } else { c.may_be_zero() };
        let high = x == 0.0 || c.hi >= OVER || size <= 2f64.powi(c.hi);
        c.signs & signs == signs && low && high
    }

    /// Whether a loaded word is one the trust speaks of.
    fn in_trust(word: u32) -> bool {
        let x = f32::from_bits(word);
        x.is_finite() && x.abs() < 2f32.powi(TRUSTED_LOG2) && [word, word >> 16].iter().all(|&h| h & 0x7C00 != 0x7C00)
    }

    #[test]
    fn a_guard_taken_out_changes_no_result() {
        let mut r = Rng(7);
        let (mut gone, mut reduced, mut loops) = (0, 0, 0);
        for seed in 0..20_000u64 {
            let trusted = seed % 5 == 0;
            let before = program(seed);
            let mut after = program(seed);
            after.legacy_guards(|| true, || trusted);
            // What the proof says of each value, to be held against what the values come to.
            let (live, sites) = before.legacy_sites();
            let proof = before.prove(&live, &sites, trusted);
            let count = |m: &Module, what: fn(&Module, &Op) -> bool| {
                m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| what(m, &m.insts[i as usize].op)).count()
            };
            let ors = |_: &Module, op: &Op| matches!(op, Op::Bin(Bin::Or, ..));
            gone += usize::from(count(&after, ors) < count(&before, ors));
            let tests = |m: &Module, op: &Op| matches!(op, Op::Select(c, ..) if m.tested(*c).is_some());
            reduced += usize::from(count(&after, tests) > count(&before, tests));
            loops += usize::from(before.blocks.iter().enumerate().any(|(b, block)| {
                matches!(block.term, Some(Term::CondBr(_, t, f)) if t <= b || f <= b)
            }));
            for turn in 0..16 {
                let mut loads: Loads = [[0; INPUTS]; LANES];
                for l in loads.iter_mut().flatten() {
                    *l = SPECIAL[r.next(SPECIAL.len())];
                    // (what a trusted program loads is finite and in bounds, and so are the two half floats in it)
                    while trusted && !in_trust(*l) {
                        *l = SPECIAL[r.next(SPECIAL.len())];
                    }
                }
                let card = Card {
                    flush: turn % 2 == 0,
                    max_zero_negative: turn % 4 < 2,
                    saturate_keeps_sign: turn % 8 < 4,
                    fused: turn % 16 < 8,
                };
                let x = run(&before, card, &loads, |i, v| {
                    let carried = before.carries(before.insts[i as usize].ty);
                    if let Some(c) = proof.class[i as usize].filter(|_| carried) {
                        assert!(holds(c, v, card.flush), "seed {seed} trusted {trusted} loads {loads:x?}: {i} {:?} is {v:#x}, proven {c:?}", before.insts[i as usize].op);
                    }
                });
                let y = run(&after, card, &loads, |_, _| {});
                let same = x.len() == y.len()
                    && x.iter().zip(&y).all(|(&p, &q)| p == q || f32::from_bits(p).is_nan() && f32::from_bits(q).is_nan());
                assert!(same, "seed {seed} trusted {trusted} loads {loads:x?} flush {}: {x:x?} {y:x?}", card.flush);
            }
        }
        // (the programs do reach every form)
        assert!(gone > 500 && reduced > 100 && loops > 5_000, "{gone} {reduced} {loops}");
    }
}
