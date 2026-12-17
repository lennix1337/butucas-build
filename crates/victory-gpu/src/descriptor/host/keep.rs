//! What a slot keeps alive: the kept resource swap and guard, the kin rules deciding whether a
//! rewritten slot may keep showing its old view, and the copied-slots window (`Copied`).
//! Runs on the title's threads (descriptor copies) and the list threads (`victory-list-*`).
//! Must not drop a kept resource while a list that names it is unsubmitted.
//! Neighbours: `kept.rs` (the slot storage), `slots.rs`, `nulls.rs`, `flip.rs`.

use super::*;

/// Writes of a slot with another view of the placed texture it showed,
/// since the start: the slot kept showing the old view.
pub(crate) static KEPT_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a slot written with another view of the placed texture it
/// shows keeps showing the old one until the new is made;
/// `VICTORY_KEEP_VIEWS=0` makes it null at once, as before.
pub(super) fn keep_views() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_VIEWS").is_none_or(|v| v != "0"))
}

/// What the texture view a slot is written with has to do with the one it
/// shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kin {
    /// A view of the same placed texture ([`same_placed_texture`]).
    Same,
    /// A texture of the same description placed elsewhere (moved, or one of
    /// its kind).
    Moved,
    /// One of the same format and shape in another size: the same texture
    /// with more or fewer levels, as a title streams it.
    Sized,
    /// A view of the same dimension, of another texture.
    Other,
    /// A view no shader that reads the one can read.
    None,
}

impl Kin {
    /// Whether the slot goes on showing what it shows, by [`keep_shown`].
    pub(super) fn kept(self, keep: u8) -> bool {
        match self {
            Kin::Same => true,
            Kin::Moved | Kin::Sized => keep >= 1,
            Kin::Other => keep >= 2,
            Kin::None => false,
        }
    }
}

impl Kin {
    /// [`Kin::kept`], and at `keep` 3 (`VICTORY_KEEP_SHOWN=3`) only when a
    /// shader that reads the old view can read the new one's place as well:
    /// see [`readable_in_place_of`]. Levels 0 to 2 are as they were.
    pub(super) fn kept_for(self, keep: u8, old: &View, new: &View) -> bool {
        if keep >= 3 {
            self != Kin::None && readable_in_place_of(old, new)
        } else {
            self.kept(keep)
        }
    }
}

/// The class of what a shader gets from a texture view of DXGI format
/// `format` (a number of `DXGI_FORMAT`): 0 float (float, unorm, snorm, sRGB,
/// block compressed, depth read as a colour), 1 unsigned integer, 2 signed
/// integer. `None` for typeless, unknown and video formats: a typed read of
/// those depends on the view, which is not known here.
fn format_class(format: u32) -> Option<u8> {
    match format {
        // R32G32B32A32, R32G32B32, R16G16B16A16, R32G32, R10G10B10A2, R8G8B8A8,
        // R16G16, R32, R8G8, R16, R8: UINT, then SINT; X32_X8_G8 and
        // X24_G8 read the stencil bits as unsigned integers.
        3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 47 | 22 | 50 | 57 | 62 => Some(1),
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => Some(2),
        // Typeless, and the depth-stencil formats no shader view has.
        0 | 1 | 5 | 9 | 15 | 19 | 20 | 23 | 27 | 33 | 39 | 44 | 45 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97 => None,
        2..=115 => Some(0),
        _ => None,
    }
}

/// The view dimension (`D3D12_SRV_DIMENSION`) and format class a texture
/// view reads as, for views of a texture the title placed or of a host one
/// made with a description; `None` for a buffer, or when it is not known.
/// A view with the format `UNKNOWN` reads as its resource's format (words
/// of a placed resource: 8).
fn shape(view: &View) -> Option<(u32, u8)> {
    match view {
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let format = if desc[0] == 0 { resource[8] } else { desc[0] };
            Some((desc[1], format_class(format)?))
        }
        View::Shader(r, Some(desc)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
            Some((desc[1], format_class(desc[0])?))
        }
        _ => None,
    }
}

/// Whether the slot that shows `old` may go on showing it while the title's
/// view `new` is not made (`VICTORY_KEEP_SHOWN=3`): both are texture views
/// of the same view dimension (2D, 2D array, cube, 3D... are not
/// interchangeable in a bindless read: the shader's declared type decides
/// how the descriptor is read) and of the same class of component (a shader
/// that reads floats must not get an integer back, nor the reverse), whatever
/// their size, mip count or format within the class. A bindless read sees an
/// old but valid resource: the slot's host descriptor is untouched and the
/// resource it views stays held by the slot (`HostHeap::keep`) until the
/// new view is made in its place, when the old goes through
/// `retire_resource_batched` and outlives the submissions that may read it.
/// Nothing shown is freed here.
pub(super) fn readable_in_place_of(old: &View, new: &View) -> bool {
    matches!((shape(old), shape(new)), (Some(a), Some(b)) if a == b)
}

/// Slots that showed a texture, written with another: of those kept at
/// `VICTORY_KEEP_SHOWN=3`; refused although the level-2 rule (any of the
/// same dimension) would have kept them, for another class of component;
/// refused because of another view dimension; refused because one is a
/// buffer or a view of which no shape is known.
static KEEP3: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Counts what `VICTORY_KEEP_SHOWN=3` decided for a rewrite of a slot
/// that showed the texture view `old` (also at lower levels: the counts of
/// the causes of a refusal are the point, for the level to be chosen).
pub(super) fn note_keep3(kin: Kin, old: &View, new: &View) {
    use std::sync::atomic::Ordering::Relaxed;
    let which = match (shape(old), shape(new)) {
        (Some(a), Some(b)) if a == b && kin != Kin::None => 0,
        (Some((da, _)), Some((db, _))) if da == db => 1,
        (Some(_), Some(_)) => 2,
        _ => 3,
    };
    KEEP3[which].fetch_add(1, Relaxed);
}

/// [`Kin`] of the view `old`, which a slot shows, and `new`.
pub(super) fn kin(old: &View, new: &View) -> Kin {
    if same_placed_texture(old, new) {
        return Kin::Same;
    }
    if let (View::Placed(false, a, from), View::Placed(false, b, to)) = (old, new) {
        if a[0] == 1 || b[0] == 1 || from[1] != to[1] {
            return Kin::None;
        }
        // (Width, 64 bits, height, depth and levels, format: words 4 to 8.)
        if a[0] == b[0] && a[2..13] == b[2..13] {
            return Kin::Moved;
        }
        let (wide, high) = ([a[4], b[4]].map(u64::from), [a[6], b[6]].map(u64::from));
        return if from[0] == to[0] && a[0] == b[0] && wide[0] * high[1] == wide[1] * high[0] {
            Kin::Sized
        } else {
            Kin::Other
        };
    }
    let dimension = |view: &View| match view {
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        View::Shader(r, Some(desc)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => desc[1],
        _ => 0,
    };
    match (dimension(old), dimension(new)) {
        (0, _) | (_, 0) => Kin::None,
        (a, b) if a == b => Kin::Other,
        _ => Kin::None,
    }
}

/// Whether a slot that is written with a view of another texture goes on
/// showing the one it shows until the new one is made and its upload has run
/// (`VICTORY_KEEP_SHOWN`): 0: never, it reads as zeros, then as the neutral
/// texture; 1: one of the same kind in another place or size; 2: any of the
/// same dimension; 3: any of the same dimension and the same class of
/// component (float, unsigned, signed: [`readable_in_place_of`]), in any
/// size or format. 3 is new (counted in the line of rewrites below).
pub(super) fn keep_shown() -> u8 {
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_KEEP_SHOWN") {
        return if on { 2 } else { 0 };
    }
    static KEEP: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| std::env::var("VICTORY_KEEP_SHOWN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1))
}

/// Slots that showed a texture and were written with a view of another,
/// since the start, by [`Kin`] (moved, sized, other, none), and those of
/// them that kept what they showed.
static REWRITTEN: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

pub(super) fn rewritten(kin: Kin, kept: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let class = match kin {
        Kin::Moved | Kin::Same => 0,
        Kin::Sized => 1,
        Kin::Other => 2,
        Kin::None => 3,
    };
    REWRITTEN[class].fetch_add(1, Relaxed);
    REWRITTEN[4].fetch_add(u64::from(kept), Relaxed);
    let n: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(5000) {
        tracing::info!(
            "slots that showed a texture and were written with another, since the start: {} of the same kind elsewhere, {} of another size, {} others, {} of another dimension; {} of them kept what they showed meanwhile (VICTORY_KEEP_SHOWN); of the texture pairs seen, {} readable in place of each other (VICTORY_KEEP_SHOWN=3), {} of another component class, {} of another view dimension, {} with a buffer or a shape not known",
            REWRITTEN[0].load(Relaxed),
            REWRITTEN[1].load(Relaxed),
            REWRITTEN[2].load(Relaxed),
            REWRITTEN[3].load(Relaxed),
            REWRITTEN[4].load(Relaxed),
            KEEP3[0].load(Relaxed),
            KEEP3[1].load(Relaxed),
            KEEP3[2].load(Relaxed),
            KEEP3[3].load(Relaxed)
        );
    }
}

/// Diagnostics: whether a texture that a slot showed until its new one came
/// holds the new one's bytes (the title moved it), by the bytes their host
/// copies were filled from: equal, different, not known.
#[cfg(feature = "diagnostics")]
pub(super) fn same_bytes(old: u64, new: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static SEEN: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
    let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
    let (Some(old), Some(new)) = (view(old), view(new)) else {
        return;
    };
    let held = |view: &View| {
        let View::Placed(false, resource, desc) = view else {
            return None;
        };
        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        crate::resource::texture_held(crate::resource::texture_at_made(address, resource)?)
    };
    let class = match kin(&old, &new) {
        Kin::Moved => 0,
        Kin::Same | Kin::None => return,
        _ => 3,
    };
    let which = match (held(&old), held(&new)) {
        (Some(a), Some(b)) if a == b => 0,
        (Some(a), Some(b)) if a.0 == b.0 => 1,
        _ => 2,
    };
    SEEN[class + which].fetch_add(1, Relaxed);
    let n: u64 = SEEN.iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(1000) {
        let seen: Vec<u64> = SEEN.iter().map(|n| n.load(Relaxed)).collect();
        tracing::info!(
            "slots that went on showing another texture until the new one came, since the start: of one of the same kind elsewhere {} had the new one's bytes, {} others, {} not known; of others {}, {}, {}",
            seen[0], seen[1], seen[2], seen[3], seen[4], seen[5]
        );
    }
}

/// For `crate::popwatch`, since the start: slots made null as they were
/// written with another texture, such that kept the old one, slots given the
/// neutral texture, slots made null as their memory was another's.
#[cfg(feature = "diagnostics")]
pub(crate) fn pop_causes() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    let all: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    let kept = REWRITTEN[4].load(Relaxed);
    [all.saturating_sub(kept), kept, LATE[3].load(Relaxed), STALE[0].load(Relaxed)]
}

/// Whether a slot already made from its record is told so without the lock
/// (`VICTORY_QUICK_MIRROR=0`: with it, as before).
pub(super) fn quick_mirror() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUICK_MIRROR").is_none_or(|v| v != "0"))
}

/// The records last seen of a heap, held ([`HostHeap::copied_begin`]).
pub(crate) struct Copied<'a> {
    at: *mut u8,
    len: usize,
    step: usize,
    _held: std::sync::MutexGuard<'a, Vec<u8>>,
}

// SAFETY: the bytes are reached through `changes` alone, whose callers take
// parts apart from one another; the guard stays with the thread that has it.
unsafe impl Sync for Copied<'_> {}

impl Copied<'_> {
    /// The slots of `records` (as the title has them now, from slot `first`
    /// on) that are not the ones last seen, which they are from here on.
    /// (`records`: as the caller read them, through the kernel, which fails on
    /// a page the title unmapped meanwhile where a read in place would fault:
    /// the title unmaps heap pages too.)
    ///
    /// # Safety
    /// No other call beside this one has any of these slots.
    pub(crate) unsafe fn changes(&self, first: u32, records: &[u8], out: &mut Vec<u32>) {
        let at = first as usize * self.step;
        let end = (at + records.len()).min(self.len);
        if at >= end {
            return;
        }
        // SAFETY: within the records held; the caller's slots alone.
        let last = unsafe { std::slice::from_raw_parts_mut(self.at.add(at), end - at) };
        changed_records(last, &records[..end - at], self.step, first, out);
    }

    /// As [`Copied::changes`] for the `count` records of title memory at
    /// `title` (slot `first` on), 32 bytes each, read where they are, each
    /// once ([`crate::safecopy::changed`]); `bits` is room. False when a page
    /// of them could not be read: those before it are done, the others
    /// stay as last seen.
    ///
    /// # Safety
    /// As [`Copied::changes`]; `title` is title memory (read by a copy that
    /// fails where a page is not there).
    pub(crate) unsafe fn changes_in_place(&self, first: u32, title: *const u8, count: usize, bits: &mut Vec<u64>, out: &mut Vec<u32>) -> bool {
        let at = first as usize * self.step;
        let count = count.min(self.len.saturating_sub(at) / 32);
        if self.step != 32 || count == 0 {
            return true;
        }
        bits.clear();
        bits.resize(count.div_ceil(64), 0);
        // SAFETY: within the records held; the caller's slots alone.
        let whole = unsafe { crate::safecopy::changed(title, self.at.add(at), count, bits) };
        for (n, &word) in bits.iter().enumerate() {
            let mut word = word;
            while word != 0 {
                out.push(first + (n * 64) as u32 + word.trailing_zeros());
                word &= word - 1;
            }
        }
        whole
    }

    /// The `count` records last seen from slot `first` on (fewer where the
    /// heap ends).
    ///
    /// # Safety
    /// As [`Copied::changes`]: no other call beside this one has any of
    /// these slots.
    pub(crate) unsafe fn seen(&self, first: u32, count: usize) -> &[u8] {
        let at = (first as usize * self.step).min(self.len);
        let len = (count * self.step).min(self.len - at);
        // SAFETY: within the records held; the caller's slots alone.
        unsafe { std::slice::from_raw_parts(self.at.add(at), len) }
    }
}

/// The records (`step` bytes each, the first is slot `first`) that differ
/// between `last` and `records` (of one length) go into `out` and `last`.
/// Most of a changed page is as it was: it is looked at sixteen records at a
/// time.
fn changed_records(last: &mut [u8], records: &[u8], step: usize, first: u32, out: &mut Vec<u32>) {
    const AT_A_TIME: usize = 16;
    let block = AT_A_TIME * step;
    for (b, (old, new)) in last.chunks_mut(block).zip(records.chunks(block)).enumerate() {
        if old == new {
            continue;
        }
        for (n, (old, new)) in old.chunks_exact_mut(step).zip(new.chunks_exact(step)).enumerate() {
            if old != new {
                old.copy_from_slice(new);
                out.push(first + (b * AT_A_TIME + n) as u32);
            }
        }
    }
}

/// Whether both are shader views of one texture the title placed in
/// memory: the same address and the same resource description, whatever
/// part of it each shows.
pub(super) fn same_placed_texture(a: &View, b: &View) -> bool {
    match (a, b) {
        (View::Placed(false, resource, desc), View::Placed(false, other, other_desc)) => {
            // (Words 1 and 13 are the filler of the description's layout, not
            // part of what a texture is: `crate::resource::texture_at`.)
            let same = |from: usize, to: usize| resource[from..to] == other[from..to];
            resource[0] != 1 && resource[0] == other[0] && same(2, 13) && desc[10..12] == other_desc[10..12]
        }
        _ => false,
    }
}

/// The host view of a mip handle's view (`crate::mips`): of the texture
/// the registry has for the handle now (`crate::texevents::lookup`, which
/// keeps the texture shown before while the new one's copies may be behind
/// a list that reads the slot), its levels moved to the host texture's.
/// `None` (a null view of the kind): no texture for it yet, or one the host
/// had no memory for. The slot keeps the texture it shows.
pub(super) fn mip_view(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<Kept> {
    let host = host()?;
    let (hosted, words) = crate::texevents::lookup(view).ok()?;
    let texture = hosted.texture(crate::texevents::Maker::Slot)?;
    let mut desc = srv_desc(&words);
    if !fits(texture, Some(&mut desc.Format), false) {
        return None;
    }
    // SAFETY: a live texture and a slot of our heap.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&raw const desc), at) };
    Some(Some(texture.clone()))
}

/// A shader view of a texture the title placed in memory itself, as a view
/// of the resource made for that memory (on first use).
pub(crate) fn placed_texture(view: &View) -> Option<View> {
    const BUFFER: u32 = 1;
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    // A mip handle's view: no title memory (`mip_view`).
    if crate::texevents::takes(view) {
        return None;
    }
    if resource[0] == BUFFER {
        return None;
    }
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let texture = crate::resource::texture_at(address, resource)?;
    crate::resource::want_level(texture, crate::resource::first_mip(desc));
    Some(View::Shader(texture as usize, desc[..10].try_into().ok()))
}

impl HostHeap {
    /// Slot `index` now views `resource` (or nothing of the host's).
    pub(super) fn keep(&self, index: u32, resource: Option<ID3D12Resource>) {
        // A running submission may still read the old resource through
        // this slot.
        // VICTORY_KEPT_MOVE=1 (off, read once): move the already owned
        // reference into the slot instead of cloning it then releasing the
        // input. Same slot, same identity check and old-resource retirement.
        let old = if crate::asked_for!("VICTORY_KEPT_MOVE") {
            self.keep_swap_owned(index, resource)
        } else {
            self.keep_swap(index, resource.as_ref())
        };
        if let Some(old) = old {
            crate::host::retire_resource_batched(old);
        }
    }

    /// [`Self::keep`] for a caller that has the resource by reference: the
    /// slot that holds it already costs no clone and no release
    /// (`VICTORY_DESCRIPTOR_FAST`).
    pub(super) fn keep_ref(&self, index: u32, resource: Option<&ID3D12Resource>) {
        if let Some(old) = self.keep_swap(index, resource) {
            crate::host::retire_resource_batched(old);
        }
    }

    /// [`Self::keep`] without the retiring: slot `index` now views `resource`,
    /// and what it viewed before is handed back for the caller to retire
    /// (`None` when it showed the same one, which is then not even cloned).
    pub(super) fn keep_swap(&self, index: u32, resource: Option<&ID3D12Resource>) -> Option<ID3D12Resource> {
        use windows::core::Interface;
        let want = resource.map_or(std::ptr::null_mut(), Interface::as_raw);
        self.keep_swap_with(index, want, || resource.cloned())
    }

    pub(super) fn keep_swap_owned(&self, index: u32, resource: Option<ID3D12Resource>) -> Option<ID3D12Resource> {
        use windows::core::Interface;
        let want = resource.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
        self.keep_swap_with(index, want, || resource)
    }

    /// `want` is the identity of the resource produced by `resource`, or
    /// null for no resource. Acquire the new slot reference only after the
    /// existing identity differs. The previous slot reference is returned
    /// to its caller, never released under the slot lock.
    pub(super) fn keep_swap_with(
        &self,
        index: u32,
        want: *mut std::ffi::c_void,
        resource: impl FnOnce() -> Option<ID3D12Resource>,
    ) -> Option<ID3D12Resource> {
        use windows::core::Interface;
        let present = !want.is_null();
        if !self.kept_free.is_empty() {
            return self.kept_free.for_write(index as usize, present)?.swap(want, resource);
        }
        let slot = self.kept.for_write(index as usize, present)?;
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        // The same again: nothing to retire.
        if slot.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw) == want {
            // Repair a conservative ownership hint even on the empty
            // identity hit: otherwise every later LIST_HOLDS write
            // would enter the slow path only to find the slot empty.
            if !present && let Some(owns) = index.checked_sub(self.count).and_then(|k| self.owns.get(k as usize)) {
                owns.store(false, Ordering::Relaxed);
            }
            return None;
        }
        if let Some(owns) = index.checked_sub(self.count).and_then(|k| self.owns.get(k as usize)) {
            owns.store(present, Ordering::Relaxed);
        }
        std::mem::replace(&mut *slot, resource())
    }

    /// Slot `index` held for looking at (and taking from), `None` past the
    /// heap's end. With locks the slot's lock; without, the slot pinned.
    pub(super) fn kept_guard(&self, index: u32) -> Option<KeptGuard<'_>> {
        if let Some(slot) = self.kept_free.get_or_init(index as usize) {
            let pins = self.kept_pins.lock().unwrap_or_else(|e| e.into_inner());
            return Some(KeptGuard::Pinned { cur: slot.pin(), slot, _pins: pins });
        }
        let slot = self.kept.get_or_init(index as usize)?;
        Some(KeptGuard::Locked {
            cur: slot.lock().unwrap_or_else(|e| e.into_inner()),
            owns: index.checked_sub(self.count).and_then(|k| self.owns.get(k as usize)),
        })
    }

    /// Whether slot `index` views something, without a lock, a clone or a
    /// pin: this is the check the recording threads make per descriptor
    /// (`texture_slot_made_from`), so it must not touch `kept_pins`, which
    /// is for the sweep and diagnostics only. A pinner shows [`PINNED`]
    /// whether or not the slot had a resource (the pinner holds only for a
    /// `GetDesc` and a put-back), so that case waits it out for a few
    /// yields and then falls back to the pin path, which is exact.
    pub(super) fn kept_present(&self, index: u32) -> bool {
        if let Some(slot) = self.kept_free.get(index as usize) {
            for _ in 0..64 {
                let now = slot.0.load(Ordering::Acquire);
                if now != PINNED {
                    return !now.is_null();
                }
                std::thread::yield_now();
            }
            return self.kept_guard(index).is_some_and(|g| g.as_ref().is_some());
        }
        self.kept.get(index as usize).is_some_and(|m| m.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    }

    /// A record key alone can name a null descriptor after host texture
    /// creation failed. A bake only skips publication when the slot also
    /// holds the host resource whose descriptor was made.
    pub(super) fn bake_slot_published(&self, index: u32, key: u64) -> bool {
        bake_slot_published_state(self.made.get(index), key, || self.kept_present(index))
    }

    /// What slot `index` views (diagnostics and the sweep's checks; the
    /// recording path asks [`Self::kept_present`]).
    pub(super) fn kept_in(&self, index: u32) -> Option<ID3D12Resource> {
        if !self.kept_free.is_empty() {
            self.kept_free.get(index as usize)?;
            return self.kept_guard(index)?.as_ref().cloned();
        }
        self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The records last seen of the title's heap, `step` bytes each, held for
    /// threads that compare what they read of its changed pages beside one
    /// another ([`Copied::changes`]; `super::super::sync_heaps`: the title copies
    /// records into its heap as bytes).
    ///
    /// The page says only that something on it was written, and `mirror`
    /// by itself would take every buffer or placed-texture record on it for
    /// newly written each time (it leaves such a slot unmade until a draw
    /// or a pass uses it): the texture queue's entry for the slot would
    /// start again, and the buffer pass would look at 2,048 slots for one
    /// that changed.
    pub(crate) fn copied_begin(&self, step: usize) -> Copied<'_> {
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        if copied.is_empty() {
            // Nothing there: a slot never looked at that holds nothing is
            // as it was.
            copied.resize(self.count as usize * step, 0);
        }
        let (at, len) = (copied.as_mut_ptr(), copied.len());
        Copied { at, len, step, _held: copied }
    }

    /// Whether new records of draws' tables are left to the draws
    /// (`VICTORY_HEAP_SYNC=all`: every new record is mirrored at once, as
    /// it first was).
    ///
    /// The title builds each draw's tables in its heap by copying records
    /// there as bytes: 60,000 to 210,000 a frame in its world (session
    /// play-1125-0127), 0.9 microseconds each on the submitting thread and
    /// 1.4 more in the buffer pass they were all handed to, 120 to 600 ms
    /// of every frame, and the draws make what they read of them anyway.
    pub(crate) fn copied_waits(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SYNC").is_none_or(|v| v != "all"))
    }

    /// Whether a draw read title slot `index` through a table within the
    /// last few frames before `frame` ([`HostHeap::tabled`]): what it holds
    /// is such a draw's to make.
    pub(crate) fn copied_tabled(&self, index: u32, frame: u64) -> bool {
        if !self.copied_waits() {
            return false;
        }
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        stamp != 0 && now.wrapping_sub(stamp) & !TABLED_READ <= COPIED_FRAMES
    }

    /// New records the title copied into slots `slots` in `frame` wait for
    /// the draw that may read them through a table.
    pub(crate) fn copied_wait(&self, frame: u64, slots: Vec<u32>) {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, slots));
    }

    /// The slots that have waited long enough at `frame`
    /// ([`HostHeap::copied_wait`]), each once.
    pub(crate) fn copied_before(&self, frame: u64) -> Vec<u32> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while waiting.front().is_some_and(|(written, _)| written + COPIED_GRACE <= frame) {
            out.extend(waiting.pop_front().into_iter().flat_map(|(_, slots)| slots));
        }
        drop(waiting);
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod changed_records_tests {
    use super::changed_records;

    #[test]
    fn changed_records_are_those_that_differ_one_by_one() {
        for (step, count) in [(32usize, 128usize), (32, 2048), (16, 77), (32, 5), (32, 17)] {
            let mut seed = 7u64;
            let mut random = move || {
                seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
                (seed >> 33) as usize
            };
            let mut last: Vec<u8> = (0..step * count).map(|_| random() as u8).collect();
            let mut now = last.clone();
            let mut differ = Vec::new();
            for slot in 0..count {
                if random() % 9 == 0 {
                    now[slot * step + random() % step] ^= 1 + (random() % 255) as u8;
                    differ.push(1000 + slot as u32);
                }
            }
            let mut out = Vec::new();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert_eq!(out, differ);
            assert_eq!(last, now);
            out.clear();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert!(out.is_empty());
        }
    }
}
