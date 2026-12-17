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

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{FINISHED, Host, fail, retire_resource, transition};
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

/// `VICTORY_MIPS_RETIRE_UNIQUE=1` (off, fixed for the run): retain one
/// resource reference per upload buffer in this drain, not one per op.
/// Do not clone duplicate references while recording: the ops keep every
/// buffer alive until retirement is installed. Each
/// pooled piece has its own lease and must still retire independently.
fn unique_uploads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIPS_RETIRE_UNIQUE").is_some_and(|v| v == "1"))
}

/// VICTORY_MIP_UPLOAD_OVERWRITE=1 (off): only an immediately following full upload into the same not-yet-drained
/// read-only 2D texture may make a preceding transfer dead. Both ops remain
/// in the drain, retaining their upload buffer, pool piece and destination.
/// No Copy/Shows operation (or other target) may be crossed.
fn overwrite_uploads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_MIP_UPLOAD_OVERWRITE").is_some_and(|v| v == "1");
        crate::flight::read("VICTORY_MIP_UPLOAD_OVERWRITE", if on { "on" } else { "off" });
        on
    })
}

fn private_upload_target(desc: &D3D12_RESOURCE_DESC, ready: bool) -> bool {
    !ready && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Flags == D3D12_RESOURCE_FLAG_NONE
        && desc.SampleDesc.Count == 1 && desc.SampleDesc.Quality == 0
}

type UploadPart = (u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT);

fn replacement<'a, T>(
    into: &Arc<T>, next: &Arc<T>, private: bool, copies: &'a [UploadPart],
) -> Option<&'a [UploadPart]> {
    // Bound the extra linear search. Both Arcs are held by ops, so this is
    // allocation identity, not a recycled title handle or resource address.
    (private && Arc::ptr_eq(into, next) && copies.len() <= 64).then_some(copies)
}

fn fully_replaced(part: &UploadPart, next: &[UploadPart]) -> bool {
    // mips::detile constructs complete subresources using the exact host
    // description and GetCopyableFootprints. The drain copies them at
    // (0,0,0), without a source box. Offset names different upload bytes;
    // we don't require their contents to match: the later write wins.
    next.iter().any(|n| n.0 == part.0 && n.1.Footprint == part.1.Footprint)
}

fn retain_unique<T>(items: &mut Vec<T>, key: impl Fn(&T) -> usize) {
    if items.len() < 2 {
        return;
    }
    let mut seen = HashSet::with_capacity(items.len());
    items.retain(|item| seen.insert(key(item)));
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
    let unique = unique_uploads();
    // The direct queue alone orders all observers after this private drain.
    let overwrite = overwrite_uploads() && !crate::host::async_compute::tracking();
    let mut checked = 0usize;
    let mut omitted = 0usize;
    let mut upload_refs = Vec::new();
    let mut pieces = Vec::new();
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
            for (op_index, op) in ops.iter().enumerate() {
                match op {
                    Op::Upload { into, buffer, piece, copies } => {
                        if unique {
                            upload_refs.push(buffer);
                        } else {
                            buffers.push(buffer.clone());
                        }
                        let Some(i) = find(&mut seen, into) else { continue };
                        if let Some(piece) = piece {
                            pieces.push(Arc::clone(piece));
                        }
                        move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                        if !barriers.is_empty() {
                            list.ResourceBarrier(&barriers);
                            barriers.clear();
                        }
                        let later = if overwrite {
                            checked += copies.len();
                            match ops.get(op_index + 1) {
                                Some(Op::Upload { into: next, copies: next_copies, .. }) => replacement(
                                    into, next, private_upload_target(into.desc(), into.ready()), next_copies,
                                ),
                                _ => None,
                            }
                        } else { None };
                        for part in copies {
                            if later.is_some_and(|next| fully_replaced(part, next)) {
                                omitted += 1;
                                continue;
                            }
                            let &(subresource, footprint) = part;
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
                            list.ResourceBarrier(&barriers);
                            barriers.clear();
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
    if overwrite {
        crate::texevents::mip_upload_overwrite_counts(checked, omitted);
    }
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
    if unique {
        let before = upload_refs.len();
        // Every entry is the same ID3D12Resource interface; ops still hold
        // the live resources, so pointer reuse is impossible in this set.
        // Clone only unique owners, outside LISTS, at the original retire
        // callsite. Piece leases and retirement stamps stay independent.
        retain_unique(&mut upload_refs, |buffer| buffer.as_raw() as usize);
        crate::texevents::mip_upload_refs(before, upload_refs.len());
        for buffer in upload_refs {
            retire_resource(buffer.clone());
        }
    }
    for buffer in buffers {
        retire_resource(buffer);
    }
    // The resource reference alone cannot reserve its pooled byte range.
    // The current submission was counted started before this drain; use
    // its existing burial boundary, once for the batch, outside LISTS.
    if !pieces.is_empty() {
        crate::texevents::mip_pool_retired(pieces.len());
        super::retire(pieces);
    }
    drop(seen);
    drop(ops);
    sent
}

#[cfg(test)]
mod tests {
    use super::retain_unique;

    #[test]
    fn only_same_private_generation_and_full_subresource_can_replace_upload() {
        use super::{UploadPart, fully_replaced, private_upload_target, replacement};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(private_upload_target(&desc, false));
        assert!(!private_upload_target(&desc, true));
        let writable = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..desc };
        assert!(!private_upload_target(&writable, false));
        let volume = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..desc };
        assert!(!private_upload_target(&volume, false));
        let a = std::sync::Arc::new(1);
        let b = std::sync::Arc::new(1);
        let part: UploadPart = (2, D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 512,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 16, Height: 16, Depth: 1, RowPitch: 256,
            },
        });
        let next = [(2, D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 4096, ..part.1 })];
        assert!(fully_replaced(&part, replacement(&a, &a, true, &next).unwrap()));
        assert!(replacement(&a, &b, true, &next).is_none());
        assert!(replacement(&a, &a, false, &next).is_none());
        assert!(replacement(&a, &a, true, &[part; 65]).is_none());
        assert!(!fully_replaced(&part, &[(3, part.1)]));
        let partial = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Width: 8, ..part.1.Footprint },
            ..part.1
        };
        assert!(!fully_replaced(&part, &[(2, partial)]));
        let unlike = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_UINT, ..part.1.Footprint },
            ..part.1
        };
        assert!(!fully_replaced(&part, &[(2, unlike)]));
    }

    #[test]
    fn retire_one_buffer_owner_per_drain_but_keep_distinct_resources() {
        let a = std::sync::Arc::new(1);
        let b = std::sync::Arc::new(1); // equal contents, different allocation
        let c = std::sync::Arc::new(2);
        let mut buffers = vec![a.clone(), b.clone(), a.clone(), c.clone(), b.clone()];
        retain_unique(&mut buffers, |v| std::sync::Arc::as_ptr(v) as usize);
        assert_eq!(buffers.len(), 3);
        assert!(std::sync::Arc::ptr_eq(&buffers[0], &a));
        assert!(std::sync::Arc::ptr_eq(&buffers[1], &b));
        assert!(std::sync::Arc::ptr_eq(&buffers[2], &c));
        assert_eq!(std::sync::Arc::strong_count(&a), 2);
        assert_eq!(std::sync::Arc::strong_count(&b), 2);
        let mut empty: Vec<usize> = Vec::new();
        retain_unique(&mut empty, |_| panic!("no entries"));
        assert!(empty.is_empty());
    }

    #[test]
    fn dedup_before_cloning_does_not_take_duplicate_owners() {
        let a = std::sync::Arc::new(1);
        let b = std::sync::Arc::new(1);
        let mut refs = vec![&a, &b, &a, &a, &b];
        retain_unique(&mut refs, |v| std::sync::Arc::as_ptr(v) as usize);
        assert_eq!(std::sync::Arc::strong_count(&a), 1);
        assert_eq!(std::sync::Arc::strong_count(&b), 1);
        let retired: Vec<_> = refs.into_iter().cloned().collect();
        assert_eq!(retired.len(), 2);
        assert_eq!(std::sync::Arc::strong_count(&a), 2);
        assert_eq!(std::sync::Arc::strong_count(&b), 2);
    }
}
