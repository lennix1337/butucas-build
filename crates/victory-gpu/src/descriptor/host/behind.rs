//! Slots that have to be pointed elsewhere while lists in the air may read
//! them: the descriptor is made now, in a place the card does not see, with
//! all that the heap notes about the slot; it is copied to the slot at a
//! point of the queue where those lists have run and no later one has started
//! ([`crate::host::Host::behind_the_card`]). For the decoration bake's
//! sources (`draw/bake.rs`), which the list thread stood for the card for.
//! Made on a list thread, shown on `victory-behind-card`.

use super::*;

/// One slot to be written.
struct Slot {
    index: u32,
    /// What the slot viewed until now: the lists in the air read it until the
    /// slot is written, so it is let go only after.
    old: Option<ID3D12Resource>,
}

/// Descriptors made and not yet in their slots.
pub(crate) struct Shown {
    /// The host heap they are of (its address).
    heap: usize,
    /// Which making these are ([`Made::set_aside`]).
    making: u64,
    slots: Vec<Slot>,
    /// Holds them, in the order of `slots`; the card does not see it.
    from: ID3D12DescriptorHeap,
}

// SAFETY: a CPU descriptor heap and resources of D3D12, all free-threaded;
// the descriptors are written before it is handed over and only read after.
unsafe impl Send for Shown {}

impl Shown {
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Copies each descriptor to its slot, unless the slot was written again
    /// since, from another record or the same one. Only when no list on the
    /// card can read the slots, or all that start from here on are to see
    /// them.
    pub(crate) fn show(self) {
        let written = super::super::with_host_heap(self.heap, |host| host.write_shown(&self));
        if written.is_none() {
            // The title let the heap go while its lists were in the air.
            tracing::warn!(
                id = "E-GPU-DESCRIPTOR-HOST-BEHIND-HEAP-GONE",
                slots = self.slots.len(),
                "a view heap was gone before the slots made for it were written"
            );
        }
        let written = written.unwrap_or(0);
        crate::tally!("bake.behind_written", written);
        crate::tally!("bake.behind_left", self.slots.len() - written);
        self.let_go();
    }

    fn let_go(self) {
        for slot in self.slots {
            if let Some(old) = slot.old {
                // (Not the batched one: this thread lets go too little to fill one.)
                crate::host::retire_resource(old);
            }
        }
    }
}

impl HostHeap {
    /// For each `(index, record's address, record)` of `wanted` that still
    /// holds the record and does not show it: the view is made aside and the
    /// slot noted as showing it, as [`HostHeap::publish_uploaded_slot`] does,
    /// but the card's slot keeps what it holds until [`Shown::show`].
    ///
    /// `false` with it: a slot was left alone that the caller must not write
    /// while lists are in the air (what it shows now is no texture, or has a
    /// raw twin, so the card reads more of it than this descriptor; or the
    /// view could not be made). The caller then stands for the card.
    pub(crate) fn show_later_than_the_card(&self, wanted: &[(u32, u64, u64)]) -> Option<(Shown, bool)> {
        let host = host()?;
        if self.sampler || wanted.is_empty() {
            return None;
        }
        // SAFETY: plain creation of a heap of our own.
        let from: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: u32::try_from(wanted.len()).ok()?,
                ..Default::default()
            })
        }
        .ok()?;
        // SAFETY: of the heap just made.
        let start = unsafe { from.GetCPUDescriptorHandleForHeapStart() };
        static MAKINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let making = MAKINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut shown = Shown { heap: std::ptr::from_ref(self) as usize, making, slots: Vec::new(), from };
        let mut all = true;
        for &(index, handle, key) in wanted {
            if index >= self.count || key == 0 {
                continue;
            }
            let stale = {
                let _made = self.made.lock_as(6, index);
                if self.bake_slot_published(index, key) || record_key(handle) != key {
                    continue;
                }
                let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                    continue;
                };
                // What the card's slot holds: nothing, or the view of this key.
                let old = self.made.get(index);
                let old_view = old.filter(|&k| k != 0).and_then(|k| view_at(k as u32, (k >> 32) as u32));
                if old.is_some_and(|k| k != 0) && old_view.is_none() {
                    // (The title released what it showed: not known to be a texture.)
                    crate::tally!("bake.left_old_gone", 1);
                    all = false;
                    continue;
                }
                if old.is_none() || !is_texture_view(&view) || self.twin_shown(index) || old_view.is_some_and(|v| !is_texture_view(&v)) {
                    crate::tally!("bake.left_not_a_texture", 1);
                    all = false;
                    continue;
                }
                let stale = self.note_buffer(index, Some(&view), true);
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + shown.slots.len() * self.step as usize };
                let Some(kept) = make(&view, at) else {
                    crate::tally!("bake.left_not_made", 1);
                    all = false;
                    continue;
                };
                self.quick_is(index, 0);
                self.made.set_aside(index, key, making);
                let old = self.keep_swap(index, kept.as_ref());
                shown.slots.push(Slot { index, old });
                stale
            };
            self.unmake_stale(index, stale);
        }
        Some((shown, all))
    }

    /// How many of them it wrote.
    fn write_shown(&self, shown: &Shown) -> usize {
        let Some(host) = host() else { return 0 };
        let mut written = 0;
        // SAFETY: of the heap the descriptors were made in.
        let start = unsafe { shown.from.GetCPUDescriptorHandleForHeapStart() };
        for (n, slot) in shown.slots.iter().enumerate() {
            let _made = self.made.lock_as(6, slot.index);
            if !self.made.aside_due(slot.index, shown.making) {
                continue;
            }
            let from = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + n * self.step as usize };
            // SAFETY: a slot of our heap, and one of the aside heap's.
            unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(slot.index), from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            self.rt_overwritten(slot.index);
            written += 1;
        }
        written
    }

    /// The flips of this heap whose upload is still in the air, as
    /// `(index, record's address, record)`: what a settle before a bake
    /// would have shown.
    pub(crate) fn flips_in_the_air(&self) -> Vec<(u32, u64, u64)> {
        self.flips_after(crate::host::submissions().1)
    }
}
