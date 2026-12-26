//! Exact first-lane reads in the common, acyclic prefix of a mesh group.
//! Other control flow keeps its existing translation and coverage.

use super::*;

const MAX_SHARED_DWORDS: u32 = 28 * 1024 / 4;

pub(super) struct Plan {
    first: u32,
    common: Vec<bool>,
    alike: HashSet<Value>,
}

fn enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ENABLED.get() {
        return on;
    }
    // Translation option, default off; also included in the shader-cache key.
    static ON: crate::asked::Memo<bool> = crate::asked::Memo::new();
    *ON.get(|| crate::asked::is_one("VICTORY_MESH_FIRSTLANE"))
}

#[cfg(test)]
thread_local! {
    static TEST_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::emit) fn with_test<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_ENABLED.set(self.0);
        }
    }
    let _restore = Restore(TEST_ENABLED.replace(Some(on)));
    f()
}

fn successors(exit: LaneExit) -> Option<Vec<usize>> {
    Some(match exit {
        LaneExit::Jump(to) => vec![to],
        LaneExit::Branch {
            taken, not_taken, ..
        } => vec![taken, not_taken],
        LaneExit::End => Vec::new(),
        LaneExit::Indirect => return None,
    })
}

/// Every path from entry reaches `target`, without a loop on its way, and
/// no path after it can return there. Scalar and wave-wide branches count
/// too: those need not agree across different console waves of one group.
fn common_once(exits: &[LaneExit], target: usize) -> bool {
    if target >= exits.len() {
        return false;
    }
    let mut state = vec![0u8; exits.len()];
    let mut work = vec![(0, false)];
    while let Some((at, finished)) = work.pop() {
        if at == target {
            continue;
        }
        if at >= exits.len() {
            return false;
        }
        if finished {
            state[at] = 2;
            continue;
        }
        match state[at] {
            1 => return false,
            2 => continue,
            _ => {}
        }
        let Some(next) = successors(exits[at]).filter(|next| !next.is_empty()) else {
            return false;
        };
        state[at] = 1;
        work.push((at, true));
        work.extend(next.into_iter().map(|to| (to, false)));
    }
    let Some(mut after) = successors(exits[target]) else {
        return false;
    };
    let mut seen = vec![false; exits.len()];
    while let Some(at) = after.pop() {
        if at == target || at >= exits.len() {
            return false;
        }
        if seen[at] {
            continue;
        }
        seen[at] = true;
        let Some(next) = successors(exits[at]) else {
            return false;
        };
        after.extend(next);
    }
    true
}

fn scratch_end(first: u32, threads: u32) -> Option<u32> {
    if threads == 0 || threads > 128 {
        return None;
    }
    first
        .checked_add(threads)
        .filter(|&end| end <= MAX_SHARED_DWORDS)
}

fn unknown_first(inst: &Inst, alike: &HashSet<Value>) -> bool {
    if inst.name() != "v_readfirstlane_b32" {
        return false;
    }
    let Fields::Valu(v) = &inst.fields else {
        return false;
    };
    let Some(Operand::Vector { reg, .. }) = v.src.first() else {
        return false;
    };
    inst.read(Reg::V(*reg))
        .is_some_and(|value| !alike.contains(&value))
}

impl Plan {
    pub(super) fn new(x: &Parts<'_>, shader: &mut Shader) -> Option<Self> {
        let StageIo::Ms(mesh) = &x.native.io else {
            return None;
        };
        if !enabled() || !x.native.wave64 || mesh.threads <= 32 {
            return None;
        }
        let first = shader.lds_dwords;
        let end = scratch_end(first, mesh.threads)?;
        // Keep existing scalar/constant-derived values on their cheaper path.
        // This proof is per console wave; it is not the group-arrival proof.
        let all = all_lane_blocks(x.st).unwrap_or_else(|| vec![false; x.p.blocks.len()]);
        let mut alike = lane_uniform(x.p, x.st, &all, false, &HashSet::new());
        alike.extend(
            x.io.inputs
                .iter()
                .filter_map(|(value, input)| matches!(input, Input::MeshGroup).then_some(*value)),
        );
        let common: Vec<bool> =
            x.p.blocks
                .iter()
                .enumerate()
                .map(|(b, block)| {
                    block
                        .insts
                        .iter()
                        .enumerate()
                        .any(|(i, inst)| {
                            unknown_first(inst, &alike)
                                && x.st.guards[b][i].is_none()
                                && !inst.writes.first().is_some_and(|w| {
                                    x.res.waterfall.reads.contains(&w.1)
                                })
                        })
                        && common_once(&x.st.exits, b)
                })
                .collect();
        if !common.iter().any(|&ok| ok) {
            return None;
        }
        // Reserve after the title's LDS, before Shader::lds creates its array.
        // Shader::finish reports this same total in the mesh PSV0 shared size.
        shader.lds_dwords = end;
        Some(Self {
            first,
            common,
            alike,
        })
    }

    fn permits(&self, block: usize, full_exec: bool) -> bool {
        full_exec && self.common.get(block).copied().unwrap_or(false)
    }
}

/// All threads reach both barriers. Every slot has one writer, and reuse
/// waits until all readers of the previous value have finished.
fn exchange(shader: &mut Shader, block: usize, first: u32, flat: V, value: V) -> V {
    let lds = shader.lds();
    let start = shader.m.i32(first);
    let at = shader.m.bin(block, Bin::Add, start, flat);
    let ptr = shader.m.element(block, lds, at);
    shader.m.store(block, ptr, value);
    // This correctness barrier is independent of the optional compute
    // meeting modes, and is not a native s_barrier filtered by no_barrier.
    let mode = shader.m.i32(1 | 8);
    shader.op(
        block,
        "barrier",
        Attr::NoDuplicate,
        shader.t.void,
        80,
        &[mode],
    );
    let mask = shader.m.i32(!63u32);
    let leader = shader.m.bin(block, Bin::And, flat, mask);
    let at = shader.m.bin(block, Bin::Add, start, leader);
    let ptr = shader.m.element(block, lds, at);
    let result = shader.m.load(block, ptr);
    shader.op(
        block,
        "barrier",
        Attr::NoDuplicate,
        shader.t.void,
        80,
        &[mode],
    );
    result
}

impl Lower<'_> {
    pub(super) fn mesh_first_lane(&mut self, inst: &Inst, value: V, guard: Option<V>) -> Option<V> {
        let plan = self.mesh_first.as_ref()?;
        if !plan.permits(self.cur_ir, guard.is_none()) || !unknown_first(inst, &plan.alike) {
            return None;
        }
        if matches!(value, V::Const(_)) {
            return Some(value);
        }
        let first = plan.first;
        let flat = self.mesh_thread();
        Some(exchange(&mut self.s, self.cur, first, flat, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(a: usize, b: usize) -> LaneExit {
        LaneExit::Branch {
            when: Bool::TRUE,
            taken: a,
            not_taken: b,
        }
    }

    #[test]
    fn mesh_first_common_prefix_requires_every_path_once() {
        use LaneExit::{End, Indirect, Jump};
        let diamond = [branch(1, 2), Jump(3), Jump(3), End];
        assert!(common_once(&diamond, 0));
        assert!(common_once(&diamond, 3));
        assert!(!common_once(&diamond, 1));
        assert!(!common_once(&[branch(1, 2), End, End], 1));
        assert!(!common_once(&[Jump(1), branch(1, 2), End], 1));
        assert!(!common_once(&[Jump(1), branch(1, 2), End], 2));
        assert!(!common_once(&[Jump(1), Jump(2), branch(1, 3), End], 1));
        assert!(common_once(&[Jump(1), Jump(2), branch(2, 3), End], 1));
        assert!(!common_once(&[branch(1, 2), End, Indirect], 1));
        assert!(!common_once(&[Jump(1), Indirect], 0));
        assert!(!common_once(&[End, End], 1));
        let plan = Plan {
            first: 0,
            common: vec![true],
            alike: HashSet::new(),
        };
        assert!(plan.permits(0, true));
        assert!(
            !plan.permits(0, false),
            "partial EXEC cannot meet the whole group"
        );
    }

    #[test]
    fn mesh_first_scratch_preserves_title_lds_and_mesh_limit() {
        for first in [0, 128, 1024, MAX_SHARED_DWORDS - 128] {
            assert_eq!(scratch_end(first, 128), Some(first + 128));
        }
        assert_eq!(scratch_end(MAX_SHARED_DWORDS - 127, 128), None);
        assert_eq!(scratch_end(u32::MAX, 128), None);
        assert_eq!(scratch_end(0, 0), None);
        assert_eq!(scratch_end(0, 129), None);
    }

    #[test]
    fn mesh_first_exchange_barriers_survive_cleanup_and_slot_reuse() {
        use crate::emit::bitcode::{opt, paired};
        for passes in [
            opt::ALL,
            opt::ALL | opt::HOIST | opt::TRAIL | opt::RUNS | opt::SELECTS | opt::GUARDS,
        ] {
            let mut shader = Shader::new(false);
            shader.lds_dwords = 128;
            let b = shader.entry;
            let flat = shader.op(
                b,
                "flattenedThreadIdInGroup.i32",
                Attr::ReadNone,
                shader.t.i32,
                96,
                &[],
            );
            let sink = shader.m.global("sink", shader.t.i32, 1);
            let first = exchange(&mut shader, b, 0, flat, flat);
            shader.m.store(b, sink, first);
            let seven = shader.m.i32(7);
            let value = shader.m.bin(b, Bin::Add, flat, seven);
            let second = exchange(&mut shader, b, 0, flat, value);
            shader.m.store(b, sink, second);
            shader.m.terminate(b, Term::Ret);
            assert_eq!(paired::sync_barriers(&shader.m), 4);
            shader.m.optimise(passes);
            assert_eq!(paired::sync_barriers(&shader.m), 4, "passes={passes}");
        }
    }
}
