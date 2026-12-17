//! Preserve a console EXECZ bypass if executing its skipped region with
//! an empty mask provably enters a nonterminating control-flow cycle.
use super::*;
use std::collections::BTreeSet;

/// VICTORY_EMPTY_EXEC_SKIP=1 preserves proved empty-EXEC stall bypasses.
/// Off by default; the setting is part of the translation cache key.
pub(super) fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_EMPTY_EXEC_SKIP").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

type Zeros = BTreeSet<Value>;

fn mask_zero(inst: &Inst, zeros: &Zeros, low: u8, wide: bool) -> bool {
    (0..1 + u8::from(wide)).all(|d| {
        inst.read(Reg::S(low + d))
            .is_some_and(|v| zeros.contains(&v))
    })
}

fn operand_zero(inst: &Inst, zeros: &Zeros, op: Operand, d: u8) -> bool {
    match op {
        Operand::Const(128) | Operand::Literal(0) => true,
        Operand::Scalar { code, dwords } if d < dwords => code
            .checked_add(d)
            .and_then(|r| inst.read(Reg::S(r)))
            .is_some_and(|v| zeros.contains(&v)),
        _ => false,
    }
}

/// Only exact zero facts are propagated. A write not covered by a rule kills
/// the old fact even when its SSA identity is revisited on a loop iteration.
fn transfer(inst: &Inst, zeros: &mut Zeros, wide: bool) {
    let name = inst.name();
    let exec_zero = mask_zero(inst, zeros, EXEC, wide);
    let mut known = Vec::new();
    match &inst.fields {
        Fields::Sop {
            dst: Some(Operand::Scalar { code, dwords }),
            src,
            ..
        } if matches!(name, "s_mov_b32" | "s_mov_b64") && src.len() == 1 => {
            for d in 0..*dwords {
                if operand_zero(inst, zeros, src[0], d)
                    && let Some(v) = code.checked_add(d).and_then(|r| inst.write(Reg::S(r)))
                {
                    known.push(v);
                }
            }
        }
        Fields::Sop {
            dst: Some(Operand::Scalar { code, dwords }),
            src,
            ..
        } if matches!(name, "s_and_b32" | "s_and_b64") && src.len() == 2 => {
            let mut all = true;
            for d in 0..*dwords {
                if src.iter().any(|&s| operand_zero(inst, zeros, s, d)) {
                    if let Some(v) = code.checked_add(d).and_then(|r| inst.write(Reg::S(r))) {
                        known.push(v);
                    }
                } else {
                    all = false;
                }
            }
            if all {
                known.extend(inst.write(Reg::Scc));
            }
        }
        Fields::Sop { .. }
            if exec_zero && matches!(name, "s_and_saveexec_b32" | "s_and_saveexec_b64") =>
        {
            // The saved mask and the AND result are both zero. Only a
            // width-matched saveexec establishes a complete wave mask.
            if wide == (name == "s_and_saveexec_b64") {
                known.extend(inst.writes.iter().map(|w| w.1));
            }
        }
        Fields::Valu(v)
            if exec_zero && name.starts_with("v_cmp") && v.dpp.is_none() && v.sdwa.is_none() =>
        {
            // GFX10 compares clear inactive bits of their result mask.
            // Do not infer anything from a partial or lane-permuted form.
            known.extend(
                inst.writes
                    .iter()
                    .filter_map(|&(r, v)| matches!(r, Reg::S(_)).then_some(v)),
            );
        }
        _ => {}
    }
    for &(_, v) in &inst.writes {
        zeros.remove(&v);
    }
    zeros.extend(known);
}

/// Start on the path the original EXECZ branch skips. Follow only branches
/// whose actual choice is known under the zero facts. Repetition of the
/// complete abstract state on a deterministic path proves a cycle. Unknown
/// decisions, unsupported forms or budget exhaustion are not proof.
pub(super) fn stalls(p: &Program, b: usize, target: usize, first: usize, inside: &[bool]) -> bool {
    let Some(branch) = p.blocks[b].insts.last() else {
        return false;
    };
    if branch.name() != "s_cbranch_execz" {
        return false;
    }
    let mut zeros = Zeros::new();
    for d in 0..1 + u8::from(p.wave64) {
        let Some(v) = branch.read(Reg::S(EXEC + d)) else {
            return false;
        };
        zeros.insert(v);
    }
    let mut seen = HashSet::new();
    let (mut at, mut from) = (first, b);
    // Bound the translation cost as well as the number of states retained.
    // Hitting either bound does not change the old skip decision.
    for _ in 0..256 {
        if at == target || !inside.get(at).copied().unwrap_or(false) || zeros.len() > 256 {
            return false;
        }
        if !seen.insert((at, from, zeros.clone())) {
            return true;
        }
        let block = &p.blocks[at];
        let Some(edge) = block.preds.iter().position(|&q| q == from) else {
            return false;
        };
        let incoming: Vec<_> = block
            .phis
            .iter()
            .map(|phi| {
                let Some(arg) = phi.args.get(edge) else {
                    return (phi.value, false);
                };
                (phi.value, zeros.contains(arg))
            })
            .collect();
        // All phi inputs come from the incoming edge, before any phi write.
        for (v, zero) in incoming {
            if zero {
                zeros.insert(v);
            } else {
                zeros.remove(&v);
            }
        }
        for inst in &block.insts {
            transfer(inst, &mut zeros, p.wave64);
        }
        let next = match block.exit {
            Exit::Jump(t) => t,
            Exit::Branch { taken, not_taken } => {
                let Some(last) = block.insts.last() else {
                    return false;
                };
                match last.name() {
                    "s_cbranch_execz" if mask_zero(last, &zeros, EXEC, p.wave64) => taken,
                    "s_cbranch_execnz" if mask_zero(last, &zeros, EXEC, p.wave64) => not_taken,
                    "s_cbranch_vccz" if mask_zero(last, &zeros, VCC, p.wave64) => taken,
                    "s_cbranch_vccnz" if mask_zero(last, &zeros, VCC, p.wave64) => not_taken,
                    "s_cbranch_scc0" if last.read(Reg::Scc).is_some_and(|v| zeros.contains(&v)) => {
                        taken
                    }
                    "s_cbranch_scc1" if last.read(Reg::Scc).is_some_and(|v| zeros.contains(&v)) => {
                        not_taken
                    }
                    _ => return false,
                }
            }
            Exit::End | Exit::Indirect => return false,
        };
        from = at;
        at = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(words: &[u32], wide: bool) -> Program {
        let bytes: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        build(&bytes, wide, 8).unwrap()
    }

    fn first_skip_stalls(p: &Program) -> bool {
        let Exit::Branch { taken, not_taken } = p.blocks[0].exit else {
            panic!("expected outer EXECZ branch");
        };
        stalls(p, 0, taken, not_taken, &vec![true; p.blocks.len()])
    }

    #[test]
    fn empty_exec_backedge_is_a_proved_stall_but_an_exit_is_not() {
        for wide in [false, true] {
            // Original bypass skips a self-loop taken exactly when EXEC=0.
            let prefix = 0xBF88_0001;
            let tail = [0xBE82_0380, 0xBF81_0000]; // nonempty join, then end
            let words = |branch| [prefix, branch, tail[0], tail[1]];
            assert!(first_skip_stalls(&program(&words(0xBF88_FFFF), wide)));
            assert!(!first_skip_stalls(&program(&words(0xBF89_FFFF), wide)));
            // An unknown SCC decision does not prove that the loop stalls.
            assert!(!first_skip_stalls(&program(&words(0xBF84_FFFF), wide)));
        }
    }

    #[test]
    fn restoring_an_unknown_exec_invalidates_the_proof() {
        let p = program(
            &[
                0xBF88_0002, // skip past the body
                0xBEFE_0400, // s_mov_b64 exec, s[0:1]
                0xBF88_FFFE, // loop back to restore if EXEC=0
                0xBE82_0380,
                0xBF81_0000,
            ],
            true,
        );
        assert!(!first_skip_stalls(&p));
    }

    #[test]
    fn copied_empty_exec_through_loop_phi_is_still_empty() {
        let p = program(
            &[
                0xBF88_0003, // outer EXECZ skips all three body words
                0xBE84_047E, // s_mov_b64 s[4:5], exec
                0xBEFE_0404, // s_mov_b64 exec, s[4:5]
                0xBF88_FFFD, // loop back to the copy, reading the header's EXEC phi
                0xBE82_0380,
                0xBF81_0000,
            ],
            true,
        );
        assert!(first_skip_stalls(&p));
    }

    #[test]
    fn guard_keeps_only_the_stalling_bypass_in_both_skip_forms() {
        let make = |branch| program(&[0xBF88_0001, branch, 0xBE82_0380, 0xBF81_0000], true);
        let looping = make(0xBF88_FFFF);
        let leaving = make(0xBF89_FFFF);
        for deep in [false, true] {
            let without = |p, on| {
                let was = TEST_ENABLED.replace(Some(on));
                let result = without_skips(p, deep);
                TEST_ENABLED.set(was);
                result
            };
            assert!(without(&looping, false).is_some());
            assert!(without(&looping, true).is_none());
            assert_eq!(without(&leaving, false), without(&leaving, true));
        }
    }

    #[test]
    fn empty_exec_compare_decides_vcc_branch() {
        let cmp = 0x7C00_0000 | (0xC2 << 17) | (1 << 9) | 129;
        for wide in [false, true] {
            let make =
                |branch| program(&[0xBF88_0002, cmp, branch, 0xBE82_0380, 0xBF81_0000], wide);
            assert!(first_skip_stalls(&make(0xBF86_FFFE)));
            assert!(!first_skip_stalls(&make(0xBF87_FFFE)));
        }
    }
}
