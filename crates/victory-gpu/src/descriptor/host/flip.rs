//! Showing a slot after the title rewrote it: the flip and requeue rules for texture slots, the
//! neutral view a slot shows meanwhile, and the pending list flips taken at the submission.
//! Runs on the list threads (`victory-list-*`) and the submit thread (`take_pending_list_flips`).
//! Must not show a half-written slot: a flip waits until what it points at is on the card.
//! Neighbours: `texture_slots.rs`, `queue.rs`, `mirror.rs`, `crate::texture::ahead`.

use super::*;

/// Slots that show a placed texture from another level than the title's view
/// in them says now, and are made from that view when the upload it needs
/// has run ([`HostHeap::texture_slot_flip`]).
pub(super) struct Flip {
    /// The submission to wait for.
    pub(super) after: u64,
    /// The heap (its address), the slot, where its record is and which
    /// record it was.
    pub(super) heap: usize,
    pub(super) index: u32,
    pub(super) handle: u64,
    pub(super) key: u64,
    /// The frame it was asked in, of a slot that shows nothing of the
    /// texture until then ([`HostHeap::texture_slot_show_after`]).
    pub(super) late: Option<u64>,
}

/// Whether a title slot shows a texture that is new to it only once the
/// submission with its upload has finished (`VICTORY_SHOW_AFTER=1`; off).
/// Shown at once, the lists already on the card read it by index while it is
/// made: all three losses whose report had the address book (n08, n11, n15)
/// were page faults in a texture made and shown in the last tenth of a
/// second.
pub(crate) fn show_after() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHOW_AFTER").is_some_and(|v| v != "0"))
}

/// Whether a title slot that would show a texture made while submissions
/// begun before it may still run shows it only once those have finished
/// (`VICTORY_SHOW_NEW_LATER=1`; off: at once, as before). Also an A/B switch
/// in diag builds (`VICTORY_AB`).
///
/// Ported from Belobug/VIctory-Belobug-AMD 4cd2d13 and 91018a5, where it is
/// on by default: [`show_after`] leaves out slots made "at once" from a
/// draw's table, the texture pass's paths that are no upload of theirs, and
/// the heap's own look at buffer views; that fork's device losses with the
/// texture pool (steps-ab2, start-3, a user's play-1125-2107 without ray
/// tracing) were all page faults at the first byte of a texture in a block
/// made that millisecond, its slot changed "at once" while lists sent before
/// read that slot by index. `HostHeap::mirror` then holds such a slot on what
/// it showed (or the neutral texture) and flips it when every submission
/// begun before the texture was made has finished.
pub(crate) fn show_new_later() -> bool {
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_SHOW_NEW_LATER") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHOW_NEW_LATER").is_some_and(|v| v == "1"))
}

/// Slots [`show_new_later`] holds back now: heap, slot, record. (A slot
/// held back is held once, not again at each draw that reads it.)
pub(super) static NEW_PENDING: std::sync::LazyLock<Mutex<std::collections::HashSet<(usize, u32, u64)>>> =
    std::sync::LazyLock::new(Default::default);

/// Slots held back by [`show_new_later`] since the start.
pub(crate) static NEW_LATER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The submissions begun when the host texture `view` shows was made, if
/// one begun before that may still run (`crate::pool::begun_before`). The
/// host texture is made here if it is not yet, as [`make`] would.
pub(super) fn begun_before(view: &View) -> Option<u64> {
    // (Resolved first: the texture made here, a moment ago, is the case.)
    let shader = match view {
        View::Placed(false, resource, _) if resource[0] != 1 => placed_texture(view)?,
        View::Shader(..) => view.clone(),
        _ => return None,
    };
    let View::Shader(resource, _) = shader else {
        return None;
    };
    let texture = crate::resource::host_resource(resource as crate::object::This)?;
    crate::pool::begun_before(texture)
}

/// Slots shown late ([`show_after`]), the frames they waited, the longest;
/// those that were given the neutral texture meanwhile; those not shown any
/// more when their time came.
///
/// Slot 3 counts neutral episodes: a slot that goes from showing something
/// to the neutral texture, once, not once per draw that reads it. Slot 4:
/// dropped because its record changed, was made null or its view is gone.
/// Slot 5: dropped because the texture's memory was not mapped at flip time.
/// Slot 6: those of slot 5 asked again (`VICTORY_FLIP_REQUEUE=1`). Slot 7:
/// given up after [`REQUEUE_MAX`] asks. Slot 8: dropped as changed (slot 4)
/// with no newer flip of that slot pending (`VICTORY_FLIP_REQUEUE=1`).
/// Slot 9: slots dropped as changed that were made due in the texture queue
/// at once, to get the new record's texture ([`flip_changed_requeue`]). Slot
/// 10: dropped as changed, left alone because the new record had a flip
/// pending already or the slot shows it.
pub(super) static LATE: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Whether a late flip dropped because its slot's record changed makes the
/// slot due in the texture queue at once, as a slot just written
/// (`VICTORY_FLIP_CHANGED_REQUEUE=1`; off: the slot stays on the neutral
/// texture until the queue looks at it again, 16 to 256 frames later, since
/// the write that changed the record was queued before and has backed off
/// meanwhile; in run allon-1128-1156, 53,168 such drops, 52,995 with no newer
/// flip pending). The pass then does for the new record what it does for any
/// write: uploads what is not uploaded and flips the slot when that has run,
/// so a new record whose texture is not uploaded yet is no special case.
/// Read once; also an A/B switch in diag builds. With it off nothing below
/// is touched.
fn flip_changed_requeue() -> bool {
    crate::asked_for!("VICTORY_FLIP_CHANGED_REQUEUE")
}

/// Whether a late flip dropped because its texture's memory was not mapped
/// is asked again on the next frames (`VICTORY_FLIP_REQUEUE=1`; off: it is
/// dropped and the slot stays on the neutral texture until the texture pass
/// looks at it again, 16 to 256 frames later). Read once; also an A/B switch
/// in diag builds. With it off nothing below is touched.
fn flip_requeue() -> bool {
    crate::asked_for!("VICTORY_FLIP_REQUEUE")
}

/// Asks of one slot's late flip before it is left to the texture pass.
pub(super) const REQUEUE_MAX: u8 = 8;

type RequeueKey = (usize, u32, u64);

/// Late flips asked again: heap, slot and record, with the asks so far and
/// the frame of the last. Leaf lock; touched only with the switch on.
static REQUEUED: std::sync::LazyLock<Mutex<std::collections::HashMap<RequeueKey, (u8, u64)>>> =
    std::sync::LazyLock::new(Default::default);

/// What to do with a late flip whose memory is not mapped.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Requeue {
    Again,
    GiveUp,
}

/// Counts an ask of `key` at `frame` in `map`: again, or give up (and forget
/// it) when it was asked `max` times already.
pub(super) fn requeue_decide(
    map: &mut std::collections::HashMap<RequeueKey, (u8, u64)>,
    key: RequeueKey,
    frame: u64,
    max: u8,
) -> Requeue {
    let entry = map.entry(key).or_insert((0, frame));
    if entry.0 >= max {
        map.remove(&key);
        return Requeue::GiveUp;
    }
    *entry = (entry.0 + 1, frame);
    Requeue::Again
}

/// Late flips dropped because their record changed (`VICTORY_FLIP_REQUEUE=1`):
/// the newer write of that slot must have a flip of its own pending, or the
/// slot stays on the neutral texture until the texture pass finds it. Counts
/// those with none (`LATE[8]`) and warns of the first few. A flip still on
/// its way from a list (`PENDING_LIST_FLIPS`) counts as pending. Called
/// outside the slots' lock. With `VICTORY_FLIP_CHANGED_REQUEUE=1` each such
/// slot is made due in the texture queue right after ([`requeue_changed`]),
/// which uploads and flips what its new record shows, so nothing is lost and
/// only the count is kept; the warning is for the switch off, where the slot
/// really stays neutral until the queue looks at it again.
fn note_orphans(dropped: &[RequeueKey], lost: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
    let lists = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
    for &(heap, index, key) in dropped {
        let newer = flips.iter().any(|f| f.heap == heap && f.index == index && f.key != key)
            || lists.iter().any(|p| p.flip.heap == heap && p.flip.index == index && p.flip.key != key);
        if !newer {
            let n = LATE[8].fetch_add(1, Relaxed) + 1;
            if lost && n <= 5 {
                tracing::warn!(
                    id = "E-GPU-DESCRIPTOR-HOST-LATE-FLIP-SLOT-DROPPED",
                    "late flip of slot {index} dropped as changed, and no newer flip of it is pending (VICTORY_FLIP_REQUEUE=1), {n} so far"
                );
            }
        }
    }
}

/// What a texture slot showed before its last write: its record (0: null or
/// the neutral texture), when (ms), and the submissions begun and finished.
#[cfg(feature = "diagnostics")]
pub(super) static BEFORE: Mutex<std::collections::BTreeMap<u32, (u64, u64, (u64, u64), &'static str)>> =
    Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
pub(super) fn note_before(index: u32, was: u64, by: &'static str) {
    if crate::book::on() {
        let entry = (was, crate::host::now_ms(), crate::host::submissions(), by);
        BEFORE.lock().unwrap_or_else(|e| e.into_inner()).insert(index, entry);
    }
}

/// A 1x1 gray texture, in the place of one that is not there yet.
pub(super) fn neutral() -> Option<&'static ID3D12Resource> {
    static TEXTURE: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
    TEXTURE
        .get_or_init(|| {
            let host = host()?;
            let device = &host.device;
            let (from, data) = host.upload_buffer(256)?;
            // SAFETY: the buffer's mapping; plain creation and recording,
            // waited for before what it names goes.
            unsafe {
                std::ptr::write_bytes(data, 0x80, 256);
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: 1,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                    .ok()?;
                let made = made?;
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })
                    .ok()?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).ok()?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).ok()?;
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&made),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 1,
                        Height: 1,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&from),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
                list.Close().ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).ok()?)]);
                queue.Signal(&fence, 1).ok()?;
                // (Without an event: this waits.)
                fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).ok()?;
                Some(made)
            }
        })
        .as_ref()
}

/// Makes the descriptor of [`neutral`] for a slot of `view` at `at`, if the
/// view is a 2D texture's or an array's; else a null one of its kind.
pub(super) fn neutral_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    const TEXTURE2D: u32 = 4;
    const TEXTURE2D_ARRAY: u32 = 5;
    let dimension = match view {
        View::Shader(_, Some(desc)) => desc[1],
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        _ => 0,
    };
    let desc = match dimension {
        TEXTURE2D => D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        },
        TEXTURE2D_ARRAY => D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
            },
        },
        _ => {
            null_for(view, at);
            return None;
        }
    };
    let (Some(texture), Some(host)) = (neutral(), host()) else {
        null_for(view, at);
        return None;
    };
    // SAFETY: a slot of our heap, a live texture.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    Some(texture.clone())
}

pub(super) static FLIPS: Mutex<Vec<Flip>> = Mutex::new(Vec::new());

/// Deferred slot flips recorded into an open or not-yet-submitted command
/// list (`HostHeap::flip`), tracked so a one-shot decoration bake draw can
/// promote them out of the `neutral()` gray stand-in before sampling them.
pub(crate) struct PendingListFlip {
    id: u64,
    pub(crate) origin: (usize, u64),
    flip: Flip,
}

impl PendingListFlip {
    pub(crate) fn index(&self) -> u32 {
        self.flip.index
    }

    pub(crate) fn handle(&self) -> u64 {
        self.flip.handle
    }

    pub(crate) fn key(&self) -> u64 {
        self.flip.key
    }
}

static NEXT_PENDING_FLIP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static PENDING_LIST_FLIPS: Mutex<Vec<PendingListFlip>> = Mutex::new(Vec::new());
static PENDING_LIST_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn take_pending_list_flip(id: u64) -> Option<Flip> {
    if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return None;
    }
    let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
    let pos = pending.iter().position(|p| p.id == id)?;
    let entry = pending.swap_remove(pos);
    PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
    Some(entry.flip)
}

fn remove_pending_list_flip(id: u64) {
    let _ = take_pending_list_flip(id);
}

/// Makes the slots whose new texture's upload has run
/// ([`HostHeap::texture_slots_flip`]); on any thread. Not if the heap is at
/// something else: the next texture pass does.
pub(crate) fn flip_now() {
    let _ = super::super::with_view_heap(HostHeap::texture_slots_flip);
}

/// Since the start: slots made from their new view after its upload had run,
/// and those the title had written again by then.
pub(crate) static FLIPPED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl HostHeap {
    /// Whether host slot `index` shows the placed texture the title's record
    /// at `handle` views, by an earlier view of it.
    pub(crate) fn texture_slot_shows_other(&self, index: u32, handle: u64) -> bool {
        let key = record_key(handle);
        let Some(shown) = self.made.get(index) else {
            return false;
        };
        if key == 0 || shown == 0 || shown == key {
            return false;
        }
        let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
        matches!((view(shown), view(key)), (Some(a), Some(b)) if same_placed_texture(&a, &b))
    }

    /// Slot `index` is made from the record at `handle` (what it is now)
    /// when `list`, which holds the upload of what that view shows, has run:
    /// until then it shows what it showed. (Made at once, the frames on the
    /// card read the new view before its levels were filled.)
    pub(crate) fn texture_slot_flip(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        self.flip(list, index, handle, None);
    }

    /// The same of a slot that shows nothing of the texture the record at
    /// `handle` views, or something else: until then it shows the neutral
    /// texture ([`show_after`]).
    pub(crate) fn texture_slot_show_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if self.show_later(index, handle) {
            self.flip(list, index, handle, Some(crate::frame::current()));
        }
    }

    /// What slot `index` shows until the texture the record at `handle` views
    /// is shown. False: it shows it, or there is none.
    fn show_later(&self, index: u32, handle: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let key = record_key(handle);
        let view = view_at(key as u32, (key >> 32) as u32);
        let (true, Some(view)) = (key != 0, view) else {
            return false;
        };
        let stale = {
            let _made = self.made.lock_as(5, index);
            let Some(shown) = self.made.get(index) else {
                return false;
            };
            if shown == key {
                return false;
            }
            // (As `mirror`.)
            let stale = self.note_buffer(index, Some(&view), true);
            let old = view_at(shown as u32, (shown >> 32) as u32);
            let kept = old.is_some_and(|old| match kin(&old, &view) {
                Kin::Same => true,
                kin => kin.kept_for(keep_shown(), &old, &view),
            });
            if shown == 0 || !kept {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "neutral");
                self.quick_is(index, 0);
                self.made.set(index, 0);
                let kept = neutral_for(&view, self.at(index));
                self.put(index);
                self.clear_twin(index);
                // One episode per slot: a slot already null is not counted
                // again at each draw that reads it.
                LATE[3].fetch_add(u64::from(kept.is_some() && shown != 0), Relaxed);
                self.keep(index, kept);
            }
            stale
        };
        self.unmake_stale(index, stale);
        true
    }

    /// [`HostHeap::texture_slot_show_after`] of a texture whose upload `job`
    /// makes: shown when that has run.
    pub(crate) fn texture_slot_show_ahead(&self, job: &crate::texture::ahead::Job, index: u32, handle: u64) {
        if !self.show_later(index, handle) {
            return;
        }
        let (heap, key) = (std::ptr::from_ref(self) as usize, record_key(handle));
        let late = Some(crate::frame::current());
        job.then(move || {
            let flip = Flip { after: 0, heap, index, handle, key, late };
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    /// [`HostHeap::mirror`] of a slot whose table a draw read: a texture made
    /// a moment ago is shown after the draw's list ([`show_after`]; the draw
    /// reads the table's dynamic slots).
    pub(crate) fn mirror_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if show_after()
            && !crate::texture::BAKING.get()
            && index < self.count
            && !self.texture_slot_made_from(index, handle)
            && let Some(view) = super::super::view(handle)
            && let Some(View::Shader(resource, _)) = placed_texture(&view).or(Some(view))
            && crate::resource::buffer_bytes(resource as crate::object::This).is_none()
            && crate::resource::host_resource(resource as crate::object::This).is_some_and(crate::pool::fresh)
            && !crate::texture::ahead::there(resource as crate::object::This)
        {
            return self.texture_slot_show_after(list, index, handle);
        }
        self.mirror(index, handle, true);
    }

    fn flip(&self, list: &crate::host::HostList, index: u32, handle: u64, late: Option<u64>) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        let (heap, key) = (std::ptr::from_ref(self) as usize, record_key(handle));
        let id = NEXT_PENDING_FLIP.fetch_add(1, Relaxed);
        let origin = (std::ptr::from_ref(list) as usize, list.epoch());
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingListFlip {
                id,
                origin,
                flip: Flip { after: 0, heap, index, handle, key, late },
            });
            PENDING_LIST_COUNT.store(pending.len(), Release);
        }
        struct PendingGuard(u64);
        impl PendingGuard {
            fn id(&self) -> u64 {
                self.0
            }
        }
        impl Drop for PendingGuard {
            fn drop(&mut self) {
                remove_pending_list_flip(self.0);
            }
        }
        let guard = PendingGuard(id);
        list.defer_host(move || {
            // Call a `&self` method so Rust 2021+ moves the whole `guard`
            // into this closure rather than copying `guard.0` and dropping
            // `guard` immediately at the end of `flip()`.
            let Some(mut flip) = take_pending_list_flip(guard.id()) else {
                return;
            };
            flip.after = crate::host::submissions().0;
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    /// Whether a slot flip or view remake for this heap waits for a submission
    /// in the air, so that a settle before a decoration bake draw would apply
    /// it. A flip still in a list not yet submitted is not one: a settle
    /// sends nothing ([`HostHeap::take_pending_list_flips`] promotes those).
    pub(crate) fn needs_gpu_settle_for_bake(&self) -> bool {
        let own = std::ptr::from_ref(self) as usize;
        let finished = crate::host::submissions().1;
        {
            let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if flips.iter().any(|f| f.heap == own && f.after > finished) {
                return true;
            }
        }
        let after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
        after.iter().any(|&(at, _)| at > finished)
    }

    /// Slot `index` shows the record `key` once submission `after`, which
    /// uploads what it views, has run ([`HostHeap::texture_slots_flip`]):
    /// the lists on the queue before that upload keep what the slot shows.
    pub(crate) fn flip_after(&self, after: u64, index: u32, handle: u64, key: u64) {
        let heap = std::ptr::from_ref(self) as usize;
        FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(Flip { after, heap, index, handle, key, late: None });
    }

    /// Whether a flip of slot `index` to the record `key` waits in [`FLIPS`]:
    /// the upload of what it shows was submitted, or has run, and the slot
    /// does not show it yet. A wait for the line that starts after this lands
    /// that upload (the entry is made as its list is submitted, and the wait
    /// takes the submission lock to count the line). `FLIPS` is taken alone.
    pub(crate) fn flip_waits(&self, index: u32, key: u64) -> bool {
        let own = std::ptr::from_ref(self) as usize;
        let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        flips.iter().any(|f| f.heap == own && f.index == index && f.key == key)
    }

    /// The flips of this heap that wait for a submission after `finished`,
    /// that [`HostHeap::texture_slots_flip`] would still make. `FLIPS` is
    /// taken alone.
    pub(super) fn flips_after(&self, finished: u64) -> Vec<(u32, u64, u64)> {
        let own = std::ptr::from_ref(self) as usize;
        let waiting: Vec<(u32, u64, u64, bool)> = {
            let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            let ours = flips.iter().filter(|f| f.heap == own && f.after > finished);
            ours.map(|f| (f.index, f.handle, f.key, f.late.is_some())).collect()
        };
        // (A slot made null since is left: that write is in the queue.)
        let shows = |&(index, _, _, late): &(u32, u64, u64, bool)| late || self.made.get(index).is_some_and(|k| k != 0);
        waiting.into_iter().filter(shows).map(|(index, handle, key, _)| (index, handle, key)).collect()
    }

    /// Whether a view waits for submissions in the air to be made again
    /// (levels on demand; `RESHOWN_AFTER` is empty without it).
    pub(crate) fn remakes_wait(&self) -> bool {
        let finished = crate::host::submissions().1;
        let after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
        after.iter().any(|&(at, _)| at > finished)
    }

    /// Drains deferred flips still sitting in unsubmitted command lists for
    /// this heap so a decoration bake can mirror them out of `neutral()`.
    /// Entries that cannot be promoted yet (unmapped memory or deferred
    /// staging) must be returned via [`HostHeap::restore_pending_list_flip`].
    pub(crate) fn take_pending_list_flips(&self) -> Vec<PendingListFlip> {
        if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let own = std::ptr::from_ref(self) as usize;
        let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        let (mine, rest): (Vec<PendingListFlip>, Vec<PendingListFlip>) =
            pending.drain(..).partition(|p| p.flip.heap == own);
        *pending = rest;
        PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        mine
    }

    /// Re-queues an unpromoted deferred flip drained by
    /// [`HostHeap::take_pending_list_flips`] so its originating command list
    /// still flips it out of `neutral()` once submitted.
    pub(crate) fn restore_pending_list_flip(&self, item: PendingListFlip) {
        let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        pending.push(item);
        PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
    }

    /// Whether title descriptor slot `handle` still holds record `key`.
    pub(crate) fn slot_still_at(&self, handle: u64, key: u64) -> bool {
        key != 0 && record_key(handle) == key
    }

    /// Looks up `(view, key)` for slot `index` prior to a synchronous bake
    /// upload without replacing its current host descriptor with `neutral()`;
    /// [`HostHeap::publish_uploaded_slot`] exposes the real descriptor and
    /// updates `Spans`/stride tracking once the GPU copy finishes.
    pub(crate) fn prepare_bake_slot(&self, index: u32, handle: u64) -> Option<(View, u64)> {
        if index >= self.count {
            return None;
        }
        let key = record_key(handle);
        let view = (key != 0).then(|| view_at(key as u32, (key >> 32) as u32)).flatten()?;
        Some((view, key))
    }

    /// Exposes the real host descriptor for slot `index` after its synchronous
    /// bake upload has completed on the GPU, updating `Spans`/stride tracking
    /// without re-queuing the slot in `TextureQueue`.
    pub(crate) fn publish_uploaded_slot(&self, index: u32, handle: u64, key: u64) -> bool {
        if index >= self.count || key == 0 {
            return false;
        }
        let (published, stale) = {
            let _made = self.made.lock_as(6, index);
            if self.bake_slot_published(index, key) {
                return false;
            }
            if record_key(handle) != key {
                return false;
            }
            let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                return false;
            };
            let stale = self.note_buffer(index, Some(&view), true);
            if let Some(kept) = make(&view, self.at(index)) {
                self.put(index);
                self.quick_is(index, 0);
                self.clear_twin(index);
                self.made.set(index, key);
                self.keep(index, kept);
                (true, stale)
            } else {
                (false, stale)
            }
        };
        self.unmake_stale(index, stale);
        published
    }

    /// Makes the slots whose new view's upload has run
    /// ([`HostHeap::texture_slot_flip`]); returns how many.
    pub(crate) fn texture_slots_flip(&self) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let finished = crate::host::submissions().1;
        let ready: Vec<Flip> = {
            let mut flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if flips.is_empty() {
                return 0;
            }
            let own = std::ptr::from_ref(self) as usize;
            let (ready, wait): (Vec<Flip>, Vec<Flip>) =
                flips.drain(..).partition(|f| f.after <= finished && f.heap == own);
            *flips = wait;
            ready
        };
        // Held back by `show_new_later`: no longer once flipped. With the
        // requeue switch on, those asked again go back into the set below,
        // or the next draw of the slot would make a second flip of the
        // same record at every frame.
        let requeue_on = flip_requeue();
        let mut held_back = std::collections::HashSet::new();
        {
            let mut pending = NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            if !pending.is_empty() {
                for f in &ready {
                    if pending.remove(&(f.heap, f.index, f.key)) && requeue_on {
                        held_back.insert((f.heap, f.index, f.key));
                    }
                }
            }
        }
        let mut flipped = 0;
        let mut late_flipped = 0;
        let requeue = requeue_on;
        let frame_now = crate::frame::current();
        // Late flips to ask again, and slots dropped as changed to check,
        // both handled after the loop, outside the slots' lock.
        let mut again: Vec<Flip> = Vec::new();
        let mut changed: Vec<RequeueKey> = Vec::new();
        // Slot, record's address and the dropped record, of the same, for
        // `VICTORY_FLIP_CHANGED_REQUEUE`.
        let mut changed_slots: Vec<(u32, u64, u64)> = Vec::new();
        let changed_requeue = flip_changed_requeue();
        enum RequeueOp {
            Remove(RequeueKey),
            Unmapped(Flip),
        }
        let mut asked_this_frame: std::collections::HashSet<RequeueKey> = std::collections::HashSet::new();
        let mut requeue_ops: Vec<RequeueOp> = Vec::new();
        if requeue && ready.iter().any(|f| f.late.is_some()) {
            let asked = REQUEUED.lock().unwrap_or_else(|e| e.into_inner());
            for f in &ready {
                if f.late.is_some() {
                    let id = (f.heap, f.index, f.key);
                    if asked.get(&id).is_some_and(|&(_, last)| last == frame_now) {
                        asked_this_frame.insert(id);
                    }
                }
            }
        }
        for f in ready {
            if requeue && f.late.is_some() && asked_this_frame.contains(&(f.heap, f.index, f.key)) {
                // Asked again this frame already: next frame.
                again.push(f);
                continue;
            }
            let _made = self.made.lock_as(7, f.index);
            let Some(shown) = self.made.get(f.index) else {
                if requeue {
                    let id = (f.heap, f.index, f.key);
                    asked_this_frame.remove(&id);
                    requeue_ops.push(RequeueOp::Remove(id));
                }
                continue;
            };
            if shown == f.key {
                if requeue {
                    let id = (f.heap, f.index, f.key);
                    asked_this_frame.remove(&id);
                    requeue_ops.push(RequeueOp::Remove(id));
                }
                continue;
            }
            // Written again since, or made null: that write is in the queue.
            // (A slot shown late is null until now.)
            let view = view_at(f.key as u32, (f.key >> 32) as u32);
            let there = shown != 0 || f.late.is_some();
            let (true, true, Some(view)) = (f.key != 0 && record_key(f.handle) == f.key, there, view) else {
                FLIPPED[1].fetch_add(1, Relaxed);
                LATE[4].fetch_add(u64::from(f.late.is_some()), Relaxed);
                if changed_requeue && f.late.is_some() {
                    changed_slots.push((f.index, f.handle, f.key));
                }
                if requeue && f.late.is_some() {
                    let id = (f.heap, f.index, f.key);
                    asked_this_frame.remove(&id);
                    requeue_ops.push(RequeueOp::Remove(id));
                    changed.push(id);
                }
                continue;
            };
            // Its memory went meanwhile: the texture pass finds that.
            if f.late.is_some()
                && let View::Placed(_, resource, desc) = &view
            {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    LATE[5].fetch_add(1, Relaxed);
                    if requeue {
                        asked_this_frame.insert((f.heap, f.index, f.key));
                        requeue_ops.push(RequeueOp::Unmapped(f));
                    }
                    continue;
                }
            }
            if requeue && f.late.is_some() {
                let id = (f.heap, f.index, f.key);
                asked_this_frame.remove(&id);
                requeue_ops.push(RequeueOp::Remove(id));
            }
            if let Some(kept) = make(&view, self.at(f.index)) {
                #[cfg(feature = "diagnostics")]
                note_before(f.index, shown, if f.late.is_some() { "shown after its upload" } else { "flip" });
                self.put(f.index);
                #[cfg(feature = "diagnostics")]
                let was = shown;
                self.quick_is(f.index, 0);
                self.made.set(f.index, f.key);
                self.keep(f.index, kept);
                #[cfg(feature = "diagnostics")]
                if f.late.is_some() && was != 0 {
                    same_bytes(was, f.key);
                }
                if let Some(since) = f.late {
                    late_flipped += 1;
                    let frames = crate::frame::current().saturating_sub(since);
                    let n = LATE[0].fetch_add(1, Relaxed) + 1;
                    let all = LATE[1].fetch_add(frames, Relaxed) + frames;
                    let most = LATE[2].fetch_max(frames, Relaxed).max(frames);
                    if n == 1 || n.is_multiple_of(5000) {
                        tracing::info!(
                            "slots shown after their texture's upload (VICTORY_SHOW_AFTER=1), since the start: {n}, {:.2} frames after they were asked for, the longest {most}; the neutral texture meanwhile in {} episodes (a slot that showed something before); not shown any more by then: {} record changed, {} memory not mapped ({} asked again, {} given up, VICTORY_FLIP_REQUEUE=1), {} changed with no newer flip pending; of those dropped as changed, {} made due in the queue again, {} left alone (VICTORY_FLIP_CHANGED_REQUEUE=1)",
                            all as f64 / n as f64,
                            LATE[3].load(Relaxed),
                            LATE[4].load(Relaxed),
                            LATE[5].load(Relaxed),
                            LATE[6].load(Relaxed),
                            LATE[7].load(Relaxed),
                            LATE[8].load(Relaxed),
                            LATE[9].load(Relaxed),
                            LATE[10].load(Relaxed)
                        );
                    }
                } else {
                    flipped += 1;
                }
            }
        }
        if !requeue_ops.is_empty() {
            let mut asked = REQUEUED.lock().unwrap_or_else(|e| e.into_inner());
            for op in requeue_ops {
                match op {
                    RequeueOp::Remove(id) => {
                        asked.remove(&id);
                    }
                    RequeueOp::Unmapped(f) => {
                        let id = (f.heap, f.index, f.key);
                        match requeue_decide(&mut asked, id, frame_now, REQUEUE_MAX) {
                            Requeue::Again => {
                                LATE[6].fetch_add(1, Relaxed);
                                again.push(f);
                            }
                            Requeue::GiveUp => {
                                LATE[7].fetch_add(1, Relaxed);
                            }
                        }
                    }
                }
            }
        }
        if !again.is_empty() {
            // `after` is already finished, so they are ready at the next
            // call; the top of the loop holds them to the next frame.
            {
                let mut pending = NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner());
                for f in &again {
                    let id = (f.heap, f.index, f.key);
                    if held_back.contains(&id) {
                        pending.insert(id);
                    }
                }
            }
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).extend(again);
        }
        if !changed.is_empty() {
            note_orphans(&changed, !changed_requeue);
        }
        if !changed_slots.is_empty() {
            self.requeue_changed(&changed_slots, frame_now);
        }
        FLIPPED[0].fetch_add(flipped as u64, Relaxed);
        flipped + late_flipped
    }

    /// Slots whose late flip was dropped because their record changed
    /// (`VICTORY_FLIP_CHANGED_REQUEUE=1`): each that now holds a texture view
    /// that is not shown yet, and has no flip of it pending, is put in the
    /// texture queue as a slot just written (due now, nothing known of it),
    /// so the next pass uploads what its new record shows and flips it when
    /// that has run. A slot a table's draw reads lately is the draw's, as
    /// everywhere. Not under the slots' lock; the queue's lock is only
    /// tried (an op left in the list is applied by whoever takes it next),
    /// so no thread waits for a pass here. The count of asks per slot is
    /// bounded by the drops: each needs a late flip of its own, which this
    /// consumed.
    fn requeue_changed(&self, slots: &[(u32, u64, u64)], frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        if slots.is_empty() {
            return;
        }
        if self.sampler {
            LATE[10].fetch_add(slots.len() as u64, Relaxed);
            return;
        }
        let mut candidates = Vec::new();
        for &(index, handle, old) in slots {
            let new = record_key(handle);
            let texture = new != 0 && view_at(new as u32, (new >> 32) as u32).is_some_and(|v| is_texture_view(&v));
            if !texture || new == old || self.made.get(index) == Some(new) {
                LATE[10].fetch_add(1, Relaxed);
                continue;
            }
            candidates.push((index, new));
        }
        if candidates.is_empty() {
            return;
        }
        let heap = std::ptr::from_ref(self) as usize;
        // Collect pending keys with strictly unnested locks (FLIPS, then PENDING_LIST_FLIPS).
        let mut pending: std::collections::HashSet<(u32, u64)> = std::collections::HashSet::new();
        {
            let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            for f in flips.iter() {
                if f.heap == heap {
                    pending.insert((f.index, f.key));
                }
            }
        }
        {
            let lists = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            for p in lists.iter() {
                if p.flip.heap == heap {
                    pending.insert((p.flip.index, p.flip.key));
                }
            }
        }
        for (index, new) in candidates {
            if pending.contains(&(index, new)) || self.tabled_lately(index, frame) {
                LATE[10].fetch_add(1, Relaxed);
                continue;
            }
            let op = QueueOp::Written { index, frame, due: 0, seen: false };
            if lock_or_defer(&self.textures, &self.deferred, op).is_some() {
                super::super::QUEUE_LOCK[0][super::super::queue_site::MADE_DUE].fetch_add(1, Relaxed);
            }
            LATE[9].fetch_add(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod bake_flip_tests {
    use super::*;

    #[test]
    fn pending_list_flips_promote_once_and_clean_up() {
        let heap = 0xdead_beefusize;
        let id1 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id2 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingListFlip {
                id: id1,
                origin: (1, 1),
                flip: Flip { after: 0, heap, index: 7, handle: 0, key: 11, late: Some(1) },
            });
            pending.push(PendingListFlip {
                id: id2,
                origin: (2, 1),
                flip: Flip { after: 0, heap, index: 8, handle: 0, key: 12, late: Some(1) },
            });
            PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        }
        let taken = take_pending_list_flip(id1).expect("id1 should be present");
        assert_eq!(taken.index, 7);
        assert!(take_pending_list_flip(id1).is_none(), "second take must be a no-op");
        remove_pending_list_flip(id2);
        assert!(take_pending_list_flip(id2).is_none(), "removed entry must be gone");
    }

    #[test]
    fn deferred_flip_closure_keeps_pending_entry_alive_until_called_or_dropped() {
        let heap = 0xcafe_babeusize;
        let id1 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id2 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            for (id, idx) in [(id1, 10), (id2, 11)] {
                pending.push(PendingListFlip {
                    id,
                    origin: (3, 1),
                    flip: Flip { after: 0, heap, index: idx, handle: 0, key: 20, late: Some(1) },
                });
            }
            PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        }
        struct TestGuard(u64);
        impl TestGuard {
            fn id(&self) -> u64 {
                self.0
            }
        }
        impl Drop for TestGuard {
            fn drop(&mut self) {
                remove_pending_list_flip(self.0);
            }
        }
        let make_cb = |id: u64| -> Box<dyn Fn() -> Option<u32> + Send + 'static> {
            let guard = TestGuard(id);
            Box::new(move || take_pending_list_flip(guard.id()).map(|f| f.index))
        };
        let cb1 = make_cb(id1);
        let cb2 = make_cb(id2);
        // Must still be present after make_cb returns (guard moved, not dropped).
        assert_eq!(cb1(), Some(10));
        assert_eq!(cb1(), None);
        drop(cb2);
        assert!(take_pending_list_flip(id2).is_none(), "dropping uncalled closure cleans up entry");
    }
}
