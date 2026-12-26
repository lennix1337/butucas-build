//! `VICTORY_REPLAY_X=latefill` (replay only): a capture made without `VICTORY_CARD_FILL_ORDER` holds the layer's copy
//! of some constants in front of a list that itself writes their source, so the list's first dispatches read what stood
//! there before. Each such copy whose read stands behind a write of its source is moved behind the last such write, as
//! the layer records it since: what a frame of an older capture costs and writes without that fault. One read before the
//! list's first write stays in front: the layer records it there too.

use super::super::wire::{Barrier, Cmd, Va};
use std::collections::{HashMap, HashSet};

/// The lists changed (their place in `commands`) and the copies moved. `order`: the lists as they run; `scratch`: the
/// buffers the layer's copies in front of a list go to.
pub(super) fn moved(commands: &[Vec<Cmd>], order: &[usize], scratch: &HashSet<u32>) -> (HashMap<usize, Vec<Cmd>>, u32) {
    let (mut changed, mut n) = (HashMap::new(), 0);
    for pair in order.windows(2) {
        let (front, main) = (&commands[pair[0]], &commands[pair[1]]);
        let copies = |c: &Cmd| matches!(c, Cmd::CopyBuffer { dst, .. } if scratch.contains(dst));
        if !front.iter().any(copies) || !front.iter().all(|c| copies(c) || matches!(c, Cmd::Barriers { .. })) {
            continue;
        }
        // The read states the barrier in front leaves each destination in.
        let read: HashMap<u32, i32> = front
            .iter()
            .filter_map(|c| if let Cmd::Barriers { all } = c { Some(all) } else { None })
            .flatten()
            .filter_map(|b| if let Barrier::Transition { res, after, .. } = b { Some((*res, *after)) } else { None })
            .collect();
        let (mut kept, mut late) = (Vec::new(), Vec::new());
        for c in front {
            let Cmd::CopyBuffer { dst, dst_at, src, src_at, len } = *c else {
                kept.push(c.clone());
                continue;
            };
            // Where the list reads the copy's place: its first root view of it (a copy no root view names is taken
            // to be read behind every write).
            let bound = main
                .iter()
                .position(|w| matches!(*w, Cmd::RootView { va: Va::At { res, offset }, .. } if res == dst && offset == dst_at))
                .unwrap_or(main.len());
            // The last write of the source before that read: a list writes some twice.
            let write = main[..bound].iter().rposition(|w| {
                matches!(*w, Cmd::CopyBuffer { dst, dst_at, len: m, .. } if dst == src && dst_at < src_at + len && src_at < dst_at + m)
            });
            // (Behind the wait that follows the write.)
            let at = write.and_then(|w| main[w..].iter().position(|c| matches!(c, Cmd::EnhancedBarriers { .. })).map(|k| w + k + 1));
            match (at, read.get(&dst)) {
                (Some(at), Some(&state)) => late.push((at, c.clone(), dst, src, state)),
                _ => kept.push(c.clone()),
            }
        }
        if late.is_empty() {
            continue;
        }
        n += late.len() as u32;
        let turn = |res, before, after| Barrier::Transition { flags: 0, res, sub: u32::MAX, before, after };
        let mut new = main.clone();
        late.sort_by_key(|l| l.0);
        for (at, copy, dst, src, state) in late.into_iter().rev() {
            // 1024: copy destination; 2048: copy source.
            let after = Cmd::Barriers { all: vec![turn(dst, 1024, state), turn(src, 2048, 0)] };
            new.splice(at..at, [Cmd::Barriers { all: vec![turn(dst, state, 1024)] }, copy, after]);
        }
        changed.insert(pair[0], kept);
        changed.insert(pair[1], new);
    }
    (changed, n)
}
