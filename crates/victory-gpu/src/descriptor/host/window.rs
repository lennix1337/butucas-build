//! The card's descriptor of a raw view of bytes that already lie in the card's memory
//! (`crate::native_r2`), made from the words of its record alone.
//! Runs on the list threads (`victory-list-*`).
//! Must not be used for memory that has a host copy of ours: such a view is made on the copy, which
//! a refresh has to bring up to date (`make_views.rs`, `crate::draw::readable`).
//! Neighbours: `listed.rs` (every other view a table names), `crate::descriptor::window_record`.
//!
//! The title gives each draw that changed a constant block new bytes and a new raw view of them (its
//! table filler), so these are the views no list and no frame has seen: 37,000 of the
//! 82,600 records of a street frame's fresh tables, 16,500 of them the first of their list to name
//! the window (recorded frame r1219b). Each was looked for among the list's views, built over a copy
//! of the card's heap looked up for it, and brought up to date, where there is nothing to bring: the
//! title's store is the one move of those bytes. The descriptor is a function of the place in the
//! one buffer and the count of dwords, so it is kept by those two and never goes stale.

use super::*;

/// Descriptors a thread keeps of the windows it met, one place for each by its number.
const KEPT: usize = 1024;

struct Windows {
    /// Held for `start`.
    _heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
    /// The window each slot of the heap shows: `offset << 32 | dwords`, 0 for none.
    shows: Box<[u64; KEPT]>,
}

impl Windows {
    fn new() -> Option<Windows> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: KEPT as u32,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(Windows { _heap: heap, start, step, shows: Box::new([0; KEPT]) })
        }
    }

    /// The thread's descriptor of the raw view of `dwords` dwords at byte `offset` of `buffer`,
    /// the one buffer over the card's memory.
    fn of(&mut self, buffer: &ID3D12Resource, offset: u64, dwords: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        let shows = offset << 32 | u64::from(dwords);
        let at = (shows.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - KEPT.trailing_zeros())) as usize;
        let slot = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + at * self.step };
        if self.shows[at] != shows {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: offset / 4,
                        NumElements: dwords,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            let host = host()?;
            // SAFETY: a live buffer that holds the range (the caller's), and a slot of our heap.
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&desc), slot) };
            self.shows[at] = shows;
        }
        Some(slot)
    }
}

thread_local! {
    static WINDOWS: std::cell::RefCell<Option<Windows>> = const { std::cell::RefCell::new(None) };
}

/// The buffer, the byte of it and the dwords of the raw view the record `words` names, if its bytes
/// lie in the card's memory. A raw view begins on 16 bytes of its buffer; one that does not is made
/// on bytes of its own (`view_words.rs`, `view_own`), so it is not one of these.
fn card_window(words: [u32; 3]) -> Option<(&'static ID3D12Resource, u64, u32)> {
    let (address, dwords) = super::super::window_record(words)?;
    let (buffer, offset) = crate::native_r2::source(address, u64::from(dwords) * 4)?;
    // (The title addresses its structure builder reads are entered beside the slot by the other
    // path: `entered_address`.)
    (offset.is_multiple_of(16) && offset <= u64::from(u32::MAX) && !super::view_words::addresses_entered())
        .then_some((buffer, offset, dwords))
}

impl HostHeap {
    /// Makes the dynamic slot `index` (and its raw twin) the view the record `words` names, if
    /// [`card_window`] has it: what [`HostHeap::make_listed_with_view`] makes of the same record,
    /// with no view looked up, no copy looked for and nothing to bring up to date afterwards.
    /// False, nothing written: any other record.
    ///
    /// The slot owns nothing: the buffer is the card's heap itself, which lives as long as the run.
    pub(crate) fn window_at(&self, index: u32, words: [u32; 3]) -> bool {
        if self.sampler || index < self.count {
            return false;
        }
        let Some((buffer, offset, dwords)) = card_window(words) else { return false };
        let made = WINDOWS.with(|windows| {
            let mut windows = windows.borrow_mut();
            if windows.is_none() {
                *windows = Windows::new();
            }
            windows.as_mut()?.of(buffer, offset, dwords)
        });
        let Some(from) = made else { return false };
        self.copy_from(index, from);
        match self.twins.get(index as usize) {
            // (A raw view's twin is that view again.)
            Some(shown) => {
                self.copy_from(self.raw + index, from);
                shown.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            None => self.clear_twin(index),
        }
        // A raw view's word: elements of one byte (`view_stride_word`).
        self.write_stride(index, 1, 0);
        if self.dynamic_owns(index) {
            self.keep_ref(index, None);
        }
        true
    }
}
