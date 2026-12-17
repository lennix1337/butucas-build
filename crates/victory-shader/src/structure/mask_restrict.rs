//! Restrict only the masks read as lane booleans by select, divide and carry.
use super::*;

/// VICTORY_MASK_RESTRICT=1: simplify these masks under block reachability.
/// Off by default; the switch belongs to the shader cache key.
fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MASK_RESTRICT").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(super) type MaskAt = Map<(usize, Key), Bool>;

fn mask_code(inst: &Inst) -> Option<u8> {
    let Fields::Valu(v) = &inst.fields else {
        return None;
    };
    match inst.name() {
        "v_div_fmas_f32" => Some(VCC),
        "v_cndmask_b32" | "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32" => {
            match v.src.get(2) {
                Some(&Operand::Scalar { code, .. }) if code != NULL => Some(code),
                _ => None,
            }
        }
        _ => None,
    }
}

fn key(inst: &Inst, code: u8, wide: bool) -> Option<Key> {
    let lo = inst.read(Reg::S(code))?;
    let hi = if wide {
        inst.read(Reg::S(code.checked_add(1)?))?
    } else {
        lo
    };
    Some((lo, hi))
}

// A separate bounded operation avoids setting Bools::overflow or caching a
// false result when the optional simplification runs out of room.
const PER_MASK: usize = 512;
const PER_PROGRAM: usize = 16_384;
const DEPTH: usize = 128;

struct Restrict<'a> {
    b: &'a mut Bools,
    remaining: usize,
    restricted: Map<(Bool, Bool), Bool>,
    unions: Map<(Bool, Bool), Bool>,
}

impl Restrict<'_> {
    fn step(&mut self, depth: usize) -> Option<()> {
        if depth >= DEPTH || self.b.overflow || self.b.nodes.len() >= MAX_NODES {
            return None;
        }
        self.remaining = self.remaining.checked_sub(1)?;
        Some(())
    }

    /// Existentially project a care-only variable by unioning its two
    /// cofactors. Use the existing canonical node table with a local budget.
    fn union(&mut self, a: Bool, b: Bool, depth: usize) -> Option<Bool> {
        self.step(depth)?;
        if a == Bool::TRUE || b == Bool::FALSE || a == b {
            return Some(a);
        }
        if b == Bool::TRUE || a == Bool::FALSE {
            return Some(b);
        }
        let k = if a < b { (a, b) } else { (b, a) };
        if let Some(&r) = self.unions.get(&k) {
            return Some(r);
        }
        let v = self.b.nodes[a.0 as usize]
            .0
            .min(self.b.nodes[b.0 as usize].0);
        let (a0, a1) = self.b.split(a, v);
        let (b0, b1) = self.b.split(b, v);
        let lo = self.union(a0, b0, depth + 1)?;
        let hi = self.union(a1, b1, depth + 1)?;
        self.step(depth)?;
        let r = self.b.mk(v, lo, hi);
        self.unions.insert(k, r);
        Some(r)
    }

    /// Generalized cofactor (Coudert-Madre restrict). Where care holds,
    /// the result agrees with f and contains only variables of f.
    fn go(&mut self, f: Bool, care: Bool, depth: usize) -> Option<Bool> {
        self.step(depth)?;
        if matches!(f, Bool::FALSE | Bool::TRUE) || matches!(care, Bool::FALSE | Bool::TRUE) {
            return Some(f);
        }
        if f == care {
            return Some(Bool::TRUE);
        }
        if let Some(&r) = self.restricted.get(&(f, care)) {
            return Some(r);
        }
        let (fv, f0, f1) = self.b.nodes[f.0 as usize];
        let (kv, k0, k1) = self.b.nodes[care.0 as usize];
        let r = if kv < fv {
            let projected = self.union(k0, k1, depth + 1)?;
            self.go(f, projected, depth + 1)?
        } else {
            let (k0, k1) = self.b.split(care, fv);
            if k0 == Bool::FALSE {
                self.go(f1, k1, depth + 1)?
            } else if k1 == Bool::FALSE {
                self.go(f0, k0, depth + 1)?
            } else {
                let lo = self.go(f0, k0, depth + 1)?;
                let hi = self.go(f1, k1, depth + 1)?;
                self.step(depth)?;
                self.b.mk(fv, lo, hi)
            }
        };
        self.restricted.insert((f, care), r);
        Some(r)
    }
}

fn restrict(b: &mut Bools, f: Bool, care: Bool, budget: &mut usize) -> Bool {
    let cap = (*budget).min(PER_MASK);
    if cap == 0 || matches!(care, Bool::TRUE | Bool::FALSE) {
        return f;
    }
    let mut r = Restrict {
        b,
        remaining: cap,
        restricted: Map::default(),
        unions: Map::default(),
    };
    let result = r.go(f, care, 0).unwrap_or(f);
    *budget -= cap - r.remaining;
    result
}

pub(super) fn collect(
    p: &Program,
    reach: &[Bool],
    masks: &Map<Key, Bool>,
    b: &mut Bools,
) -> Option<MaskAt> {
    if !enabled() {
        return None;
    }
    let mut at = MaskAt::default();
    let mut budget = PER_PROGRAM;
    for (n, block) in p.blocks.iter().enumerate() {
        if budget == 0 {
            break;
        }
        for inst in &block.insts {
            let Some(k) = mask_code(inst).and_then(|code| key(inst, code, p.wave64)) else {
                continue;
            };
            // Use only the masks retained by finish after ambiguous low
            // dwords have been discarded. Never infer another high half.
            if let Some(&f) = masks.get(&k) {
                at.entry((n, k))
                    .or_insert_with(|| restrict(b, f, reach[n], &mut budget));
            }
        }
    }
    Some(at)
}

impl Structured {
    /// The mask for one of the three supported VALU reads, in its IR block.
    /// With the switch off, the old low-dword lookup is unchanged. On, the
    /// exact pair is required even when the local simplification did nothing.
    pub(crate) fn valu_mask(&self, block: usize, inst: &Inst, wide: bool) -> Option<Bool> {
        let code = mask_code(inst)?;
        let lo = inst.read(Reg::S(code))?;
        let Some(at) = &self.mask_at else {
            return self.masks.get(&lo).copied();
        };
        let k = key(inst, code, wide)?;
        at.get(&(block, k))
            .copied()
            .or_else(|| self.mask_bits(lo, wide.then_some(k.1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(b: &Bools, mut f: Bool, input: u32) -> bool {
        loop {
            let (v, lo, hi) = b.nodes[f.0 as usize];
            if v == TERMINAL {
                return f == Bool::TRUE;
            }
            f = if input & (1 << v) == 0 { lo } else { hi };
        }
    }

    fn function(b: &mut Bools, table: u32, n: u32, input: u32) -> Bool {
        if n == 3 {
            return if table & (1 << input) == 0 {
                Bool::FALSE
            } else {
                Bool::TRUE
            };
        }
        let lo = function(b, table, n + 1, input);
        let hi = function(b, table, n + 1, input | (1 << n));
        b.mk(n, lo, hi)
    }

    #[test]
    fn restrict_agrees_under_every_three_variable_care_table() {
        let mut b = Bools::new();
        for i in 0..3 {
            b.atom(Atom::Lane(Value(i)), i as usize);
        }
        let funcs: Vec<_> = (0..256).map(|t| function(&mut b, t, 0, 0)).collect();
        for &f in &funcs {
            let support = b.support(f);
            for &care in &funcs {
                let mut budget = PER_PROGRAM;
                let g = restrict(&mut b, f, care, &mut budget);
                assert!(b.support(g).iter().all(|a| support.contains(a)));
                for input in 0..8 {
                    if eval(&b, care, input) {
                        assert_eq!(eval(&b, f, input), eval(&b, g, input));
                    }
                }
            }
        }
        assert!(!b.overflow);
    }

    #[test]
    fn disjunctive_reach_and_care_only_atoms_are_removed() {
        let mut b = Bools::new();
        let a = b.atom(Atom::Uniform(Value(0)), 0);
        let c = b.atom(Atom::Uniform(Value(1)), 1);
        let m = b.atom(Atom::Lane(Value(2)), 2);
        let reach = b.or(a, c);
        let f = b.and(reach, m);
        let mut budget = PER_PROGRAM;
        assert_eq!(restrict(&mut b, f, reach, &mut budget), m);
        let care = b.and(a, m);
        assert_eq!(restrict(&mut b, m, care, &mut budget), Bool::TRUE);
        assert_eq!(restrict(&mut b, f, reach, &mut 0), f);
        assert!(!b.overflow);
    }

    fn build(words: &[u32], wide: bool) -> Program {
        let bytes: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        crate::ir::build(&bytes, wide, 8).unwrap()
    }

    fn structured(p: &Program, on: bool) -> Structured {
        let was = TEST_ENABLED.replace(Some(on));
        let result = structure(p);
        TEST_ENABLED.set(was);
        result.unwrap()
    }

    #[test]
    fn select_mask_is_local_and_split_high_half_is_never_reused() {
        let p = build(
            &[
                0x7C00_0000 | (0xD2 << 17) | 128,
                0xBF88_0002,
                0x7C00_0000 | (0xC2 << 17) | (1 << 9) | 129,
                (0x01 << 25) | (2 << 17) | (1 << 9) | 256,
                0xBF81_0000,
            ],
            false,
        );
        let (block, select) = p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(n, b)| {
                b.insts
                    .iter()
                    .find(|i| i.name() == "v_cndmask_b32")
                    .map(|i| (n, i))
            })
            .unwrap();
        let on = structured(&p, true);
        let off = structured(&p, false);
        let raw = on.masks[&select.read(Reg::S(VCC)).unwrap()];
        let reduced = on.valu_mask(block, select, false).unwrap();
        assert_eq!(off.valu_mask(block, select, false), Some(raw));
        assert_ne!(raw, reduced);
        assert_eq!(on.bools.support(reduced).len(), 1);
        for reader in [0x0202_0480, 0x5002_0480] {
            let p = build(&[0x7D84_0080, 0xBEEB_0380, reader, 0xBF81_0000], true);
            let on = structured(&p, true);
            let off = structured(&p, false);
            let compare = &p.blocks[0].insts[0];
            let reader = &p.blocks[0].insts[2];
            let read = key(reader, VCC, true).unwrap();
            assert_eq!(compare.write(Reg::S(VCC)), Some(read.0));
            assert_ne!(compare.write(Reg::S(VCC + 1)), Some(read.1));
            assert_eq!(
                on.valu_mask(0, reader, true),
                off.valu_mask(0, reader, true)
            );
            assert!(!on.mask_at.as_ref().unwrap().contains_key(&(0, read)));
        }
    }
}
