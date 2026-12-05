//! The mip handles' copies (`crate::mips`, `VICTORY_STREAM_PAGER`), ported from the fork CNF-Larp by recklessfish (its
//! `Host::mips_send`).
//!
//! Ahead of a submission, under the submission lock: one direct list makes the handles' queued uploads and card
//! copies in the order they were queued, each texture moved to the copy state it needs (destination, or source for
//! a card copy) from the state the last op left it in (one never drained is in the copy-destination state, one
//! drained in its resting state, `crate::texevents::Hosted::rest`), and every texture of the list to its resting
//! state at its end. The list goes first among the submission's lists, so the send thread puts it on the queue in
//! the submission's order. A texture that became a handle's is recorded as copied ahead of this submission and
//! becomes the handle's entry if it waited behind it (`crate::texevents::handle_sent`); the slots of a handle whose
//! texture every list that can read a slot is now ordered after are made again (`crate::texevents::due`).
//!
//! The fork sent the list on the graphics queue at once; here it is carried with the submission's lists instead,
//! since this layer's lists go to the queue on the send thread and a list put on it from here would run ahead of
//! lists of earlier submissions still waiting there.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{FINISHED, Host, fail, retire, transition};
use crate::mips::Op;
use crate::texevents::Hosted;

struct List {
    /// The submission it went ahead of.
    number: u64,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
}

// SAFETY: free-threaded D3D12 objects, used under the lock.
unsafe impl Send for List {}

static LISTS: Mutex<Vec<List>> = Mutex::new(Vec::new());

/// A texture of the list, and the state the ops so far left it in.
struct Seen {
    hosted: Arc<Hosted>,
    texture: ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
}

/// `hosted`'s place in `seen`, added if it is not there; `None` for a texture the host had no memory for (no copy
/// and no state).
fn find(seen: &mut Vec<Seen>, hosted: &Arc<Hosted>) -> Option<usize> {
    if let Some(i) = seen.iter().position(|s| Arc::ptr_eq(&s.hosted, hosted)) {
        return Some(i);
    }
    let texture = hosted.texture(crate::texevents::Maker::Drain)?.clone();
    let state = if hosted.ready() { hosted.rest() } else { D3D12_RESOURCE_STATE_COPY_DEST };
    seen.push(Seen { hosted: hosted.clone(), texture, state });
    Some(seen.len() - 1)
}

fn move_to(seen: &mut [Seen], i: usize, state: D3D12_RESOURCE_STATES, barriers: &mut Vec<D3D12_RESOURCE_BARRIER>) {
    if seen[i].state != state {
        barriers.push(transition(&seen[i].texture, seen[i].state, state));
        seen[i].state = state;
    }
}

/// Ahead of submission `number`'s lists, under the submission lock: the list of the handles' copies, to go first
/// among the submission's lists; none with nothing queued.
pub(super) fn send(host: &Host, number: u64) -> Option<ID3D12CommandList> {
    if !crate::mips::on() {
        return None;
    }
    // The kept textures' look at the card's memory, once a submission.
    crate::mips::submission();
    let list = record(host, number);
    // Slots of handles whose texture is now safe to show: made again (the previous texture is let go).
    let slots = crate::texevents::due();
    crate::mips::remade(slots.len() as u64);
    for slot in slots {
        crate::descriptor::remake(slot);
    }
    list
}

fn record(host: &Host, number: u64) -> Option<ID3D12CommandList> {
    let ops = crate::mips::take();
    if ops.is_empty() {
        return None;
    }
    let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    let finished = FINISHED.load(Ordering::Acquire);
    let kept = lists.iter().position(|l| l.number <= finished).map(|i| lists.swap_remove(i));
    let mut seen: Vec<Seen> = Vec::new();
    let mut shows = Vec::new();
    let mut buffers = Vec::new();
    let made = (|| -> windows::core::Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
        // SAFETY: a list whose submission finished (its allocator may be reset), or new objects; live textures and
        // upload buffers (retired below, held until this submission has finished), footprints and subresources
        // inside them.
        unsafe {
            let (allocator, list) = match kept {
                Some(l) => {
                    l.allocator.Reset()?;
                    l.list.Reset(&l.allocator, None)?;
                    (l.allocator, l.list)
                }
                None => {
                    let allocator: ID3D12CommandAllocator =
                        host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList =
                        host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                    crate::host::name(&list, || "mip handles' copies".into());
                    (allocator, list)
                }
            };
            let mut barriers = Vec::new();
            for op in &ops {
                match op {
                    Op::Upload { into, buffer, copies } => {
                        buffers.push(buffer.clone());
                        let Some(i) = find(&mut seen, into) else { continue };
                        move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                        if !barriers.is_empty() {
                            list.ResourceBarrier(&std::mem::take(&mut barriers));
                        }
                        for &(subresource, footprint) in copies {
                            let to = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&seen[i].texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                            };
                            let from = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(buffer),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        }
                    }
                    Op::Copy { from, into, subresources } => {
                        let (Some(f), Some(i)) = (find(&mut seen, from), find(&mut seen, into)) else {
                            continue;
                        };
                        move_to(&mut seen, f, D3D12_RESOURCE_STATE_COPY_SOURCE, &mut barriers);
                        move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                        if !barriers.is_empty() {
                            list.ResourceBarrier(&std::mem::take(&mut barriers));
                        }
                        for &(source, destination) in subresources {
                            let to = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&seen[i].texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: destination },
                            };
                            let from = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&seen[f].texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: source },
                            };
                            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        }
                    }
                    Op::Shows { handle, hosted } => {
                        let _ = find(&mut seen, hosted);
                        shows.push((*handle, hosted.clone()));
                    }
                }
            }
            for i in 0..seen.len() {
                let rest = seen[i].hosted.rest();
                move_to(&mut seen, i, rest, &mut barriers);
            }
            if !barriers.is_empty() {
                list.ResourceBarrier(&barriers);
            }
            list.Close()?;
            Ok((allocator, list))
        }
    })();
    let (allocator, list) = match made {
        Ok(made) => made,
        Err(e) => fail(format_args!("the mip handles' copies could not be recorded ({e})")),
    };
    for s in &seen {
        s.hosted.drained();
    }
    for (handle, hosted) in &shows {
        hosted.set_sent(number);
        // A loaded handle's levels are read on the card once this submission has finished (`crate::mips::level_image`).
        crate::mips::sent(*handle, number);
        // One exchanged with no drain's copies behind it waited behind the handle's entry: it is the entry from
        // here on (shown once every submission up to this one has finished, `crate::texevents::lookup`).
        crate::texevents::handle_sent(*handle, hosted);
    }
    let sent = list.cast::<ID3D12CommandList>().ok();
    lists.push(List { number, allocator, list });
    drop(lists);
    // Until this submission has finished (it is counted started): the textures the ops name are held by the ops
    // and `seen` till here, and a texture's last holder retires it (`crate::texevents::Hosted`'s drop).
    for buffer in buffers {
        retire(buffer);
    }
    drop(seen);
    drop(ops);
    sent
}
