//! Scoped reciprocal rounding for quantized values, adapted from upstream PR #3251.
use super::*;

/// VICTORY_RCP_QUANTIZED=1 corrects regular f32 reciprocals near integer
/// quantization. Off by default; the switch belongs to the shader cache key.
fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RCP_QUANTIZED").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

const QUANTIZERS: &[&str] = &[
    "v_ceil_f32",
    "v_floor_f32",
    "v_trunc_f32",
    "v_rndne_f32",
    "v_fract_f32",
    "v_cvt_u32_f32",
    "v_cvt_i32_f32",
    "v_cvt_flr_i32_f32",
    "v_cvt_rpi_i32_f32",
];
const CARRIERS: &[&str] = &[
    "v_mul_f32",
    "v_mul_legacy_f32",
    "v_mac_f32",
    "v_mac_legacy_f32",
    "v_fmac_f32",
    "v_fmac_legacy_f32",
    "v_mad_f32",
    "v_madak_f32",
    "v_madmk_f32",
    "v_mad_legacy_f32",
    "v_fma_f32",
    "v_fmaak_f32",
    "v_fmamk_f32",
    "v_fma_legacy_f32",
    "v_add_f32",
    "v_sub_f32",
    "v_subrev_f32",
];

/// Two passes cover the D3D divide error, including the change of ULP size
/// at a power of two.
const STEPS: [u32; 2] = [3, 2];

fn operand_has(op: &Operand, reg: Reg) -> bool {
    match (*op, reg) {
        (Operand::Scalar { code, dwords }, Reg::S(r)) => {
            r.checked_sub(code).is_some_and(|n| n < dwords)
        }
        (Operand::Vector { reg, dwords }, Reg::V(r)) => {
            r.checked_sub(reg).is_some_and(|n| n < dwords)
        }
        _ => false,
    }
}

/// Only data sources of true moves/selects, never a condition or lane index.
/// Modified or partial-word moves are not bit-preserving.
fn passthrough(inst: &Inst) -> Option<&[Operand]> {
    match &inst.fields {
        Fields::Valu(v)
            if v.abs == 0
                && v.neg == 0
                && v.neg_hi == 0
                && !v.clamp
                && v.omod == 0
                && v.sdwa.is_none()
                && v.dpp.is_none() =>
        {
            match inst.name() {
                "v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32" => v.src.get(..1),
                "v_cndmask_b32" => v.src.get(..2),
                _ => None,
            }
        }
        Fields::Sop { src, .. } if matches!(inst.name(), "s_mov_b32" | "s_cselect_b32") => {
            Some(src)
        }
        _ => None,
    }
}

/// Walk backwards once per IR form from quantizers, through data moves,
/// selects and phis, and at most one float arithmetic operation. The walk
/// stops at other instructions (including bit manipulation and integer-divide
/// estimates). A minimum depth per SSA value makes loops finite.
fn quantized(p: &Program) -> HashSet<Value> {
    let mut defs: HashMap<Value, (u8, Vec<Value>)> = HashMap::new();
    let mut reciprocals = HashSet::new();
    let mut work = Vec::new();
    for block in &p.blocks {
        for phi in &block.phis {
            if matches!(phi.reg, Reg::V(_) | Reg::S(_)) {
                defs.insert(phi.value, (0, phi.args.clone()));
            }
        }
        for inst in &block.insts {
            let name = inst.name();
            if name == "v_rcp_f32" {
                if matches!(&inst.fields, Fields::Valu(v) if v.sdwa.is_none() && v.dpp.is_none()) {
                    reciprocals.extend(
                        inst.writes
                            .iter()
                            .filter_map(|&(r, w)| matches!(r, Reg::V(_)).then_some(w)),
                    );
                }
                continue;
            }
            if (QUANTIZERS.contains(&name) || CARRIERS.contains(&name))
                && matches!(&inst.fields, Fields::Valu(v) if v.sdwa.is_none() && v.dpp.is_none())
            {
                let mut operands = crate::ir::operand_reads(p, inst);
                // Unlike a masked overwrite, a MAC's previous destination is
                // an arithmetic input, explicitly read by the local lowering.
                if matches!(name, "v_mac_f32" | "v_fmac_f32" | "v_fmac_legacy_f32")
                    && let Fields::Valu(v) = &inst.fields
                    && let Some(Operand::Vector { reg, .. }) = v.dst
                {
                    operands.push(Reg::V(reg));
                }
                let inputs = inst
                    .reads
                    .iter()
                    .filter_map(|&(r, v)| operands.contains(&r).then_some(v));
                if QUANTIZERS.contains(&name) {
                    work.extend(inputs.map(|v| (v, 0)));
                } else {
                    let inputs: Vec<_> = inputs.collect();
                    for &(r, w) in &inst.writes {
                        if matches!(r, Reg::V(_) | Reg::S(_)) {
                            defs.insert(w, (1, inputs.clone()));
                        }
                    }
                }
            } else if let Some(src) = passthrough(inst) {
                let inputs: Vec<_> = inst
                    .reads
                    .iter()
                    .filter_map(|&(r, v)| src.iter().any(|s| operand_has(s, r)).then_some(v))
                    .collect();
                for &(r, w) in &inst.writes {
                    if matches!(r, Reg::V(_) | Reg::S(_)) {
                        defs.insert(w, (0, inputs.clone()));
                    }
                }
            }
        }
    }
    let mut best = HashMap::new();
    let mut found = HashSet::new();
    while let Some((v, depth)) = work.pop() {
        if best.get(&v).is_some_and(|&d| d <= depth) {
            continue;
        }
        best.insert(v, depth);
        if reciprocals.contains(&v) {
            found.insert(v);
        } else if let Some((cost, args)) = defs.get(&v) {
            let next = depth + cost;
            if next <= 1 {
                work.extend(args.iter().map(|&arg| (arg, next)));
            }
        }
    }
    found
}

impl Lower<'_> {
    pub(super) fn rcp_quantized(&self, inst: &Inst) -> bool {
        enabled() && {
            let selected = self.fixed.rcp_quantized.get_or_init(|| quantized(self.x.p));
            inst.writes.iter().any(|&(_, w)| selected.contains(&w))
        }
    }

    /// Correct the host's normal reciprocal within its 2.5 ULP error bound.
    /// The low 32 bits of the product of the 24-bit mantissas are its signed
    /// distance from 2^46 or 2^47. One quotient ULP changes it by the input
    /// mantissa, so the thresholds are odd multiples of that mantissa
    /// compared against twice the distance. No floating arithmetic in this
    /// correction, and the original result is kept for exceptional inputs
    /// or non-normal host results (including host denormal flushing).
    pub(super) fn rcp_rounded(&mut self, a: V, r: V) -> V {
        let c = self.cur;
        let ab = self.as_int(a);
        let r0 = self.as_int(r);
        let frac = self.s.m.i32(0x7F_FFFF);
        let hidden = self.s.m.i32(0x80_0000);
        let zero = self.s.m.i32(0);
        let one = self.s.m.i32(1);
        let k23 = self.s.m.i32(23);
        let k255 = self.s.m.i32(255);
        let k251 = self.s.m.i32(251);
        let k253 = self.s.m.i32(253);
        let ma = self.s.m.bin(c, Bin::And, ab, frac);
        let ma = self.s.m.bin(c, Bin::Or, ma, hidden);
        let e = self.s.m.bin(c, Bin::LShr, ab, k23);
        let e = self.s.m.bin(c, Bin::And, e, k255);
        let e1 = self.s.m.bin(c, Bin::Sub, e, one);
        let normal_a = self.s.m.cmp(c, pred::IULE, e1, k251);
        let re = self.s.m.bin(c, Bin::LShr, r0, k23);
        let re = self.s.m.bin(c, Bin::And, re, k255);
        let re1 = self.s.m.bin(c, Bin::Sub, re, one);
        let normal_r = self.s.m.cmp(c, pred::IULE, re1, k253);
        let normal = self.s.m.bin(c, Bin::And, normal_a, normal_r);
        let mut rb = r0;
        for steps in STEPS {
            let mr = self.s.m.bin(c, Bin::And, rb, frac);
            let mr = self.s.m.bin(c, Bin::Or, mr, hidden);
            let d = self.s.m.bin(c, Bin::Mul, ma, mr);
            let d2 = self.s.m.bin(c, Bin::Shl, d, one);
            for j in 0..steps {
                let odd = self.s.m.i32(2 * j + 1);
                let t = self.s.m.bin(c, Bin::Mul, ma, odd);
                let nt = self.s.m.bin(c, Bin::Sub, zero, t);
                let high = self.s.m.cmp(c, pred::SGT, d2, t);
                let down = self.s.m.select(c, high, one, zero);
                rb = self.s.m.bin(c, Bin::Sub, rb, down);
                let low = self.s.m.cmp(c, pred::SLT, d2, nt);
                let up = self.s.m.select(c, low, one, zero);
                rb = self.s.m.bin(c, Bin::Add, rb, up);
            }
        }
        let rb = self.s.m.select(c, normal, rb, r0);
        self.as_float(rb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rounded_bits(a: u32, r: u32) -> u32 {
        let e = a >> 23 & 255;
        let re = r >> 23 & 255;
        if !(1..=252).contains(&e) || !(1..=254).contains(&re) {
            return r;
        }
        let ma = a & 0x7F_FFFF | 0x80_0000;
        let mut rb = r;
        for steps in STEPS {
            let mr = rb & 0x7F_FFFF | 0x80_0000;
            let d2 = (ma.wrapping_mul(mr) << 1) as i32;
            for j in 0..steps {
                let t = (ma * (2 * j + 1)) as i32;
                rb = rb
                    .wrapping_sub(u32::from(d2 > t))
                    .wrapping_add(u32::from(d2 < -t));
            }
        }
        rb
    }

    #[test]
    fn normal_quotients_within_divide_error_round_correctly() {
        let mut inputs = vec![
            984.0f32,
            1.0,
            2.0,
            0.5,
            3.0,
            0.1,
            -7.3,
            1.0f32.next_up(),
            2.0f32.next_down(),
            2.0f32.next_up(),
            f32::MIN_POSITIVE,
            f32::MIN_POSITIVE * 1.5,
            2.0f32.powi(125) * 1.7,
            f32::from_bits(0x7E7F_FFFF),
        ];
        let mut rng = 0x1234_5678u32;
        for _ in 0..20_000 {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            inputs.push(f32::from_bits(rng & 0x807F_FFFF | (1 + rng % 252) << 23));
        }
        for a in inputs {
            let exact = 1.0 / f64::from(a);
            let want = (exact as f32).to_bits();
            let ulp = f64::from_bits(exact.abs().to_bits() >> 52 << 52) / f64::from(1 << 23);
            for off in -6..=6 {
                let r = want.wrapping_add_signed(off);
                let quotient = f32::from_bits(r);
                if quotient.is_normal() && (f64::from(quotient) - exact).abs() <= 2.5 * ulp {
                    assert_eq!(rounded_bits(a.to_bits(), r), want, "1/{a:e}, {off} off");
                }
            }
        }
        // Synthetic even-size binning, with a one-ULP-high host estimate.
        let a = 984.0f32;
        let exact = (1.0f64 / f64::from(a)) as f32;
        let wrong = exact.next_up();
        assert_eq!((2.0 * a * wrong).ceil(), 3.0);
        let corrected = f32::from_bits(rounded_bits(a.to_bits(), wrong.to_bits()));
        assert_eq!((2.0 * a * corrected).ceil(), 2.0);
    }

    #[test]
    fn exceptional_inputs_and_non_normal_results_keep_original_bits() {
        for a in [
            0.0f32,
            -0.0,
            1e-40,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            2.0f32.powi(126),
            f32::MAX,
        ] {
            let r = (1.0 / a).to_bits();
            assert_eq!(rounded_bits(a.to_bits(), r), r, "1/{a:e}");
        }
        for r in [0, 0x8000_0000, 1, 0x7F80_0000, 0x7FC0_1234] {
            assert_eq!(rounded_bits(2.0f32.powi(125).to_bits(), r), r);
        }
    }

    fn vop1(op: u32, dst: u32, src: u32) -> u32 {
        0x7E00_0000 | dst << 17 | op << 9 | src
    }

    fn vop2(op: u32, dst: u32, src0: u32, src1: u32) -> u32 {
        op << 25 | dst << 17 | src1 << 9 | src0
    }

    fn selected(body: &[u32]) -> bool {
        let bytes: Vec<_> = body
            .iter()
            .chain(&[0xBF81_0000])
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let p = crate::ir::build(&bytes, false, 32).unwrap();
        !quantized(&p).is_empty()
    }

    #[test]
    fn only_regular_reciprocals_near_quantization_are_selected() {
        let rcp = vop1(0x2A, 6, 257);
        let iflag = vop1(0x2B, 6, 257);
        let mul = vop2(0x08, 6, 262, 2);
        let mov = vop1(0x01, 6, 262);
        let ceil = vop1(0x22, 0, 262);
        let mac = vop2(0x1F, 6, 257, 2);
        let madak = vop2(0x21, 6, 262, 2);
        let select = vop2(0x01, 6, 262, 2);
        assert!(selected(&[rcp, ceil]));
        assert!(selected(&[rcp, mov, mul, mov, ceil]));
        assert!(selected(&[rcp, mac, ceil]));
        assert!(selected(&[rcp, madak, 0x3F00_0000, ceil]));
        assert!(selected(&[rcp, select, mul, select, ceil]));
        assert!(!selected(&[iflag, mul, ceil]));
        assert!(!selected(&[rcp, mul, mul, ceil]));
        assert!(!selected(&[rcp, mul, mov]));
        assert!(!selected(&[rcp, vop1(0x22, 0, 259)]));
        assert!(!selected(&[rcp, vop1(0x01, 6, 259), ceil]));
    }

    #[test]
    fn lowering_switch_changes_only_selected_programs() {
        use crate::native::{ComputeIo, RootParam, UsedResource};
        let emit = |body: &[u32], on: bool| {
            let mut words = vec![0xBE85_0380u32, 0xF408_0202, 0xFA00_0000];
            words.extend((0..4).map(|i| vop1(1, i + 1, i)));
            words.extend_from_slice(body);
            words.extend([0xE070_0000, 0x8002_0000, 0xBF81_0000]);
            let root = |root, user_data, slot, sgprs| RootParam {
                root,
                table_offset_dwords: 0,
                sgprs,
                base_register: 0,
                user_data,
                slot,
            };
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 8,
                layout: vec![
                    root(RootType::Constants, 0, 0, 4),
                    root(RootType::Table, 4, 1, 1),
                ],
                used: vec![UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                }],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [1, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = crate::ir::build(&native.code, false, 8).unwrap();
            let st = crate::structure::structure(&p).unwrap();
            let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = crate::io::raise(&p, &native).unwrap();
            let was = TEST_ENABLED.replace(Some(on));
            let result = lower(&Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &io,
                res: &res,
                inputs: vec![],
                outputs: vec![],
                prims: vec![],
                mesh_stride: 0,
            });
            TEST_ENABLED.set(was);
            result.unwrap().dxil.len()
        };
        let rcp = vop1(0x2A, 6, 257);
        let iflag = vop1(0x2B, 6, 257);
        let mul = vop2(0x08, 6, 262, 2);
        let ceil = vop1(0x22, 0, 262);
        let mov = vop1(0x01, 0, 262);
        let selected = [rcp, mul, ceil];
        assert!(emit(&selected, true) > emit(&selected, false));
        for body in [
            &[iflag, mul, ceil][..],
            &[rcp, mul, mul, ceil],
            &[rcp, mul, mov],
        ] {
            assert_eq!(emit(body, true), emit(body, false));
        }
    }
}
