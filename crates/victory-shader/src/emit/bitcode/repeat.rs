//! How many group barriers a thread of a translated module passes, as far as the code says:
//! each barrier once, times the rounds of every loop around it whose count is a constant. What
//! [`super::paired::sync_barriers`] counts is the barriers in the text; a split form with a dozen
//! of those can stand at them two thousand times a dispatch.
//!
//! The count picks the paired form (`emit::paired_for_repeats`). A loop without a constant
//! count (a lane loop, a waterfall, a count read from memory, a loop with a second way out) is
//! taken as one round: nothing is known of it, and the form in use stays.

use super::*;

/// A loop of more rounds than this is not counted (the simulation stops).
const MOST_ROUNDS: u64 = 4096;

/// The barrier counts `n` times the rounds around it, never above this.
const MOST: u64 = u32::MAX as u64;

fn is_sync(m: &Module, i: u32) -> bool {
    let Op::Call(_, args) = &m.insts[i as usize].op else { return false };
    args.first().and_then(|&a| m.int_value(a)) == Some(80)
        && args.get(1).and_then(|&a| m.int_value(a)).is_none_or(|mode| mode & 1 != 0)
}

/// The strongly connected parts of the blocks in `members`, ways into `cut` not counted.
fn parts(m: &Module, members: &[usize], cut: Option<usize>) -> Vec<Vec<usize>> {
    let n = m.blocks.len();
    let mut inside = vec![false; n];
    for &b in members {
        inside[b] = true;
    }
    let ways = |b: usize| -> Vec<usize> {
        successors(m.blocks[b].term)
            .iter()
            .copied()
            .filter(|&t| inside[t] && Some(t) != cut)
            .collect()
    };
    // Tarjan, without recursion
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut open = vec![false; n];
    let mut path = Vec::new();
    let mut out = Vec::new();
    let mut next = 0;
    for &root in members {
        if index[root] != usize::MAX {
            continue;
        }
        let mut stack = vec![(root, ways(root), 0usize)];
        (index[root], low[root], open[root]) = (next, next, true);
        next += 1;
        path.push(root);
        while let Some(top) = stack.last_mut() {
            let v = top.0;
            if let Some(&w) = top.1.get(top.2) {
                top.2 += 1;
                if index[w] == usize::MAX {
                    (index[w], low[w], open[w]) = (next, next, true);
                    next += 1;
                    path.push(w);
                    stack.push((w, ways(w), 0));
                } else if open[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                stack.pop();
                if let Some(&(u, ..)) = stack.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut part = Vec::new();
                    while let Some(w) = path.pop() {
                        open[w] = false;
                        part.push(w);
                        if w == v {
                            break;
                        }
                    }
                    out.push(part);
                }
            }
        }
    }
    out
}

/// The rounds of the loop `blocks`, when every way out of it compares a value that goes up by a
/// constant from a constant: `i = phi [from], [i + step]; leave when (i + step) ? bound`. A loop
/// with another way out (an early exit on what was read) has no count: its bound says how many
/// rounds it may make, not how many it makes.
fn rounds(m: &Module, blocks: &[usize]) -> Option<u64> {
    let inst = |v: V| match v {
        V::Inst(k) => Some(&m.insts[k as usize].op),
        _ => None,
    };
    let int = |v: V| m.int_value(v).map(|x| x as u32 as i32);
    let mut best: Option<u64> = None;
    for &b in blocks {
        // (a way to a loop's abort is the translator's limit, not the program's count)
        let leaves = |t: usize| !blocks.contains(&t) && !m.aborts.contains(&t);
        if !successors(m.blocks[b].term).iter().any(|&t| leaves(t)) {
            continue;
        }
        let Some(Term::CondBr(cond, t, _)) = m.blocks[b].term else { return None };
        let stays_on_true = blocks.contains(&t);
        let &Op::Cmp(test, x, bound) = inst(cond)? else { return None };
        let bound = int(bound)?;
        let &Op::Bin(Bin::Add, phi, step) = inst(x)? else { return None };
        let step = int(step)?;
        let Op::Phi(edges) = inst(phi)? else { return None };
        let mut from = edges.iter().filter(|e| e.0 != x).map(|e| int(e.0));
        let start = from.next()??;
        if from.any(|other| other != Some(start)) || step <= 0 {
            return None;
        }
        let holds = |v: i32| {
            let (u, k) = (v as u32, bound as u32);
            Some(match test {
                pred::EQ => v == bound,
                pred::NE => v != bound,
                pred::IUGT => u > k,
                pred::IUGE => u >= k,
                pred::IULT => u < k,
                pred::IULE => u <= k,
                pred::SGT => v > bound,
                pred::SGE => v >= bound,
                pred::SLT => v < bound,
                pred::SLE => v <= bound,
                _ => return None,
            })
        };
        let mut v = start;
        let mut left = None;
        for round in 1..MOST_ROUNDS {
            v = v.wrapping_add(step);
            if holds(v)? != stays_on_true {
                left = Some(round);
                break;
            }
        }
        let left: u64 = left?;
        best = Some(best.map_or(left, |best| best.min(left)));
    }
    best
}

fn walk(m: &Module, members: &[usize], cut: Option<usize>, preds: &[Vec<usize>]) -> u64 {
    let mut total = 0u64;
    for part in parts(m, members, cut) {
        let looped = part.len() > 1
            || cut != Some(part[0]) && successors(m.blocks[part[0]].term).contains(&part[0]);
        let n = if looped {
            // (entered from outside: the header; the inner loops are what is left without the
            // ways back to it)
            let header = part
                .iter()
                .copied()
                .find(|&b| preds[b].iter().any(|p| !part.contains(p)))
                .unwrap_or(part[0]);
            let inner = walk(m, &part, Some(header), preds);
            inner.saturating_mul(if inner == 0 { 0 } else { rounds(m, &part).unwrap_or(1) })
        } else {
            m.blocks[part[0]].body.iter().filter(|&&i| is_sync(m, i)).count() as u64
        };
        total = total.saturating_add(n).min(MOST);
    }
    total
}

/// The group barriers a thread passes in one run of the module's first function, each times the
/// constant rounds of the loops around it.
pub(crate) fn repeated_syncs(m: &Module) -> u32 {
    let mut preds = vec![Vec::new(); m.blocks.len()];
    for (b, block) in m.blocks.iter().enumerate() {
        for &t in successors(block.term).iter() {
            preds[t].push(b);
        }
    }
    let all: Vec<usize> = (0..m.blocks.len()).collect();
    walk(m, &all, None, &preds) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `for i in 0..outer { for j in 0..16 { barrier } }`, both exits as the lowering makes
    /// them: a compare of the counter raised by one.
    fn nest(outer: Option<u32>, early: bool) -> Module {
        let mut m = Module::default();
        let (int, void) = (m.int(32), m.void());
        let of = m.func_ty(void, vec![int, int]);
        let barrier = m.function("dx.op.barrier", of, None, false);
        let (entry, out, inner, latch, end) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let (zero, one) = (m.i32(0), m.i32(1));
        m.terminate(entry, Term::Br(out));
        let i = m.phi(out, int);
        m.terminate(out, Term::Br(inner));
        let j = m.phi(inner, int);
        let (code, mode) = (m.i32(80), m.i32(9));
        m.call(inner, barrier, vec![code, mode]);
        let fence = m.i32(8);
        m.call(inner, barrier, vec![code, fence]);
        // (with `early`: the inner loop also leaves on a value that is not its counter)
        let body = if early {
            let body = m.new_block();
            let stop = m.cmp(inner, pred::EQ, i, j);
            m.terminate(inner, Term::CondBr(stop, latch, body));
            body
        } else {
            inner
        };
        let next_j = m.bin(body, Bin::Add, j, one);
        let last = m.i32(15);
        let done = m.cmp(body, pred::IUGT, next_j, last);
        m.set_phi(j, vec![(zero, out), (next_j, body)]);
        m.terminate(body, Term::CondBr(done, latch, inner));
        let next_i = m.bin(latch, Bin::Add, i, one);
        // (a count that is not constant: the same value the counter holds)
        let bound = outer.map_or(i, |n| m.i32(n));
        let done = m.cmp(latch, pred::EQ, next_i, bound);
        m.set_phi(i, vec![(zero, entry), (next_i, latch)]);
        m.terminate(latch, Term::CondBr(done, end, out));
        m.terminate(end, Term::Ret);
        m
    }

    #[test]
    fn barriers_times_the_constant_rounds_around_them() {
        assert_eq!(repeated_syncs(&nest(Some(25), false)), 25 * 16);
        // a loop with no constant count is one round
        assert_eq!(repeated_syncs(&nest(None, false)), 16);
        // and so is one with a constant bound that it may leave before
        assert_eq!(repeated_syncs(&nest(Some(25), true)), 25);
    }
}
