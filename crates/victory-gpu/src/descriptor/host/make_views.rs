//! Making a view at a slot: `make_at`, the raw and constant views (`raw_at*`, `constant_*`),
//! twins, and the warm run that makes a range of slots.
//! Runs on the title's threads (view creation) and the list threads (`victory-list-*`).
//! Must not read the title's memory twice for one view; the bytes come from the one kept copy.
//! Neighbours: `desc.rs`, `buffers.rs`, `nulls.rs`, `mirror.rs`.

use super::*;

impl HostHeap {
    /// Makes slot `index` (a dynamic one) from `view`; a null view if the
    /// host cannot. Returns whether it actually holds a host resource.
    pub(crate) fn make_at(&self, index: u32, view: &View) -> bool {
        if !view_heap_matches(view, self.sampler) {
            self.make_null(index);
            return false;
        }
        let kept = make_twinned(view, self.at(index), self.twin(index), false, self.sampler);
        if kept.is_none() {
            if self.sampler {
                self.make_null(index);
                return false;
            }
            null_for(view, self.at(index));
        }
        self.put(index);
        self.twin_made(index, kept.is_some() && twinned(view));
        let (word, address) = if kept.is_some() { (view_stride_word(view), entered_address(view)) } else { (victory_shader::emit::VIEW_NOT_CONSTANT, 0) };
        self.write_stride(index, word, address);
        let resource = kept.flatten();
        let materialized = resource.is_some();
        self.keep(index, resource);
        materialized
    }

    /// Where the raw twin of slot `index` is made.
    pub(super) fn twin(&self, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        (index < self.twins.len() as u32).then(|| staged(self.sampler, 1).unwrap_or_else(|| self.cpu(self.raw + index)))
    }

    /// Whether slot `index` shows a raw twin that was made (a constant buffer's, by
    /// [`constant_twinned`]): what a table kept in place needs of a constant buffer's slot
    /// (`VICTORY_TABLES_INPLACE`), since translated shaders read it there.
    pub(crate) fn twin_shown(&self, index: u32) -> bool {
        self.twins.get(index as usize).is_some_and(|made| made.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The raw twin of slot `index` was made by this thread ([`make_twinned`]),
    /// or is a null view if it was not.
    pub(super) fn twin_made(&self, index: u32, made: bool) {
        if !made {
            return self.clear_twin(index);
        }
        if let Some(shown) = self.twins.get(index as usize) {
            self.put_twin(index);
            shown.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The raw twin of slot `index` is a null view again.
    pub(super) fn clear_twin(&self, index: u32) {
        if let Some(made) = self.twins.get(index as usize)
            // `VICTORY_LISTED_LEAN`: a load first; the swap is a locked
            // read-modify-write on every slot a list writes. Only the thread
            // that owns the dynamic slot writes it, so the load is exact.
            && (!listed_lean() || made.load(std::sync::atomic::Ordering::Relaxed))
            && made.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            null_buffer_view(self.at(self.raw + index));
            self.put(self.raw + index);
        }
    }

    /// `VICTORY_TABLE_PREFETCH`: the cache lines that hold the per-slot state of the run of dynamic slots
    /// `first..first + n` a list thread is about to fill (the slot mutexes or, with
    /// `VICTORY_HEAP_KEEP_FREE`, the slot words; the `owns` flags) are asked for before the loop that writes
    /// them, so the misses of a table's slots overlap and do not come one by one inside the loop. The
    /// run is the thread's own (taken by `dynamic_waiting`), last written by whichever thread held it a
    /// frame ago, so each first touch is a transfer from another core; the sampled profile of the list
    /// threads has the slot mutex's lock at 4 % of all samples in `keep_swap`, which does no waiting
    /// (contended waits are separate rows). Moves no byte and changes no value; a prefetch cannot fault.
    /// At most 256 slots a call. Where the bytes are: none, this is the heap's own bookkeeping in PC memory.
    pub(crate) fn warm_run(&self, first: u32, n: u32) {
        fn lines<T>(run: &[T]) {
            let step = (64 / size_of::<T>().max(1)).max(1);
            for item in run.iter().step_by(step) {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: a prefetch is a hint; it reads nothing the program sees and cannot fault. The
                // pointer is to a live element anyway.
                unsafe {
                    core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(std::ptr::from_ref(item).cast());
                }
                #[cfg(not(target_arch = "x86_64"))]
                let _ = item;
            }
        }
        let (first, n) = (first as usize, n.min(256) as usize);
        if !self.kept_free.is_empty() {
            self.kept_free.warm(first, n, lines);
        } else {
            self.kept.warm(first, n, lines);
        }
        if let Some(k) = first.checked_sub(self.count as usize) {
            let end = (k + n).min(self.owns.len());
            lines(self.owns.get(k..end).unwrap_or(&[]));
        }
    }

    /// The raw view just materialized by the normal dynamic table path.
    /// No descriptor is rebuilt or reread from title memory here.
    pub(crate) fn decal_raw_at(&self, index: u32, view: &View, input: crate::draw::decal_capture::Input) -> Option<crate::draw::decal_capture::Input> {
        decal_raw_input(view, &self.kept_in(index)?, input)
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view of `len` bytes
    /// of `buffer` from byte `offset` (a multiple of 16): a root SRV with a
    /// size, whose reads past it return zeros instead of reaching whatever
    /// the host placed after the buffer.
    #[cfg(test)]
    pub(crate) fn raw_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        self.raw_at_sized(index, buffer, None, offset, len);
    }

    /// [`Self::raw_at`] for a caller that knows the buffer's width (the host
    /// copy's `Shadow::width`, read once): the width is not asked of the
    /// device again, and the slot's hold is not cloned again when the slot
    /// held the buffer already (`VICTORY_RAW_AT_KNOWN`, off, live: what it
    /// changes is the cost of the call only, not the view it makes).
    pub(crate) fn raw_at_sized(&self, index: u32, buffer: &ID3D12Resource, width: Option<u64>, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let known = width.filter(|_| crate::toggled_off!("VICTORY_RAW_AT_KNOWN"));
        let Some(range) = raw_view_range(buffer, known, offset, len, &RAW_SRV_CUTS) else {
            self.null_raw_at(index);
            return;
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: range.first,
                    NumElements: range.elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device
                .CreateShaderResourceView(buffer, Some(&desc), self.at(index))
        };
        self.put(index);
        // (Bound by its handle, not read by index.)
        self.clear_twin(index);
        self.write_stride(index, 1, 0);
        if known.is_some() || descriptor_fast() {
            self.keep_ref(index, Some(buffer));
        } else {
            self.keep(index, Some(buffer.clone()));
        }
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// `len` bytes of `buffer` from byte `offset` (a multiple of 16): a
    /// root UAV with a size, whose accesses past it do nothing instead of
    /// reaching whatever the host placed after the buffer.
    pub(crate) fn raw_uav_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let Some(range) = raw_view_range(buffer, None, offset, len, &RAW_UAV_CUTS) else {
            self.null_raw_uav_at(index);
            return;
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: range.first,
                    NumElements: range.elements,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device.CreateUnorderedAccessView(
                buffer,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 1, 0);
        if descriptor_fast() {
            self.keep_ref(index, Some(buffer));
        } else {
            self.keep(index, Some(buffer.clone()));
        }
    }

    /// The shader-visible handle of slot `index`.
    pub(crate) fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live shader-visible heap.
        let start = if descriptor_fast() { self.gpu } else { unsafe { self.heap.GetGPUDescriptorHandleForHeapStart().ptr } };
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: start + u64::from(index) * u64::from(self.step),
        }
    }

    /// Makes slot `index` (a dynamic one) a constant buffer view of host
    /// memory, `size` bytes at `gpu` of `buffer`, which the slot holds.
    ///
    /// The list holds it too, until it is reset; the slot shows it until it
    /// is made again, and a shader that picks the slot by an index it
    /// computes from wrong data reads it through there. The list's scratch
    /// chunks go back to the pool and are freed past its limit: session n02
    /// lost the device to a page fault in the memory of three freed ones.
    /// `VICTORY_SLOT_HOLDS=0`: only the list holds it, as before.
    pub(crate) fn constant_at(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32) {
        if let Some(old) = self.constant_made(index, buffer, gpu, size) {
            crate::host::retire_resource(old);
        }
    }

    /// [`Self::constant_at`] without the retiring: what the slot showed
    /// before, if that was another buffer, is handed back for the caller to
    /// retire (a caller that makes many slots retires each buffer once).
    pub(crate) fn constant_made(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32) -> Option<ID3D12Resource> {
        self.constant_made_from(index, buffer, gpu, size, None)
    }

    /// [`Self::constant_made`] when the caller knows `base`, the GPU address
    /// of `buffer`'s first byte (`VICTORY_DESCRIPTOR_FAST`: slots of a list
    /// that all show one buffer ask for it once, not for each slot).
    pub(crate) fn constant_made_from(
        &self,
        index: u32,
        buffer: &ID3D12Resource,
        gpu: u64,
        size: u32,
        base: Option<u64>,
    ) -> Option<ID3D12Resource> {
        self.constant_made_with(index, buffer, gpu, size, base, false)
    }

    /// [`Self::constant_made_from`] for a constant buffer in a scratch chunk
    /// of the list (`VICTORY_CBV_FAST`): the slot does not own the buffer
    /// (no lock, clone or release of it per slot). The list holds its
    /// chunks until every submission of it has run (`HostList::reset`), and
    /// the slot is one of a table the list took, read only while its
    /// submission runs: the buffer outlives every read of the slot. A slot
    /// that owned something before is emptied the ordinary way.
    pub(crate) fn constant_made_held(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32, base: u64) {
        self.constant_made_with(index, buffer, gpu, size, Some(base), true);
    }

    fn constant_made_with(
        &self,
        index: u32,
        buffer: &ID3D12Resource,
        gpu: u64,
        size: u32,
        base: Option<u64>,
        held: bool,
    ) -> Option<ID3D12Resource> {
        static HOLDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let holds = *HOLDS.get_or_init(|| std::env::var_os("VICTORY_SLOT_HOLDS").is_none_or(|v| v != "0"));
        let host = host()?;
        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: constant_bytes(size),
        };
        // SAFETY: a slot of our heap; the memory is the caller's.
        unsafe {
            host.device
                .CreateConstantBufferView(Some(&desc), self.at(index))
        };
        self.put(index);
        // A program that reads it as raw bytes reads its twin.
        let twin = self.twin(index).filter(|_| desc.SizeInBytes > 0);
        if let Some(twin) = twin {
            // SAFETY: a live buffer that holds the range.
            let base = base.unwrap_or_else(|| unsafe { buffer.GetGPUVirtualAddress() });
            let first = (gpu - base) / 4;
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first,
                        NumElements: desc.SizeInBytes / 4,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: as above, and a slot of our heaps.
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&raw), twin) };
        }
        self.twin_made(index, twin.is_some());
        self.write_stride(index, 0, 0);
        if held {
            if index >= self.count && self.dynamic_owns(index) {
                self.keep_ref(index, None);
            }
            return None;
        }
        // After the descriptor: what it showed is let go when nothing shows
        // it any more.
        self.keep_swap(index, holds.then_some(buffer))
    }

    /// Renderer port 5 (`crate::port_cbv`): makes slot `index` (a dynamic
    /// one) show the constant buffer of `size` bytes at `gpu` of `buffer`
    /// (title memory in place) with nothing copied: its raw twin a raw view
    /// of those bytes, which translated shaders read; the slot itself a
    /// constant buffer view of them where that can be (on 256 bytes), else a
    /// null one. Whether the twin was made (`false`: the caller copies the
    /// bytes as before).
    ///
    /// `known`: the byte offset of `gpu` in `buffer` and the buffer's width
    /// when the caller has them (a title memory copy keeps both:
    /// `crate::shadow::Shadow::view_known`), so that the two COM calls for
    /// them are not made for each of the ~46,000 constant buffers of a frame
    /// (their estimate, on their card); `None`: asked of the buffer, as
    /// before. Known with `VICTORY_DESCRIPTOR_FAST`.
    pub(crate) fn constant_raw_at_known(
        &self,
        index: u32,
        buffer: &ID3D12Resource,
        gpu: u64,
        size: u32,
        known: Option<(u64, u64)>,
    ) -> bool {
        let Some(host) = host() else { return false };
        let Some(twin) = self.twin(index) else { return false };
        let (offset, width) = match known {
            Some((offset, width)) => (offset, width),
            None => {
                // SAFETY: a live buffer.
                let (base, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
                let Some(offset) = gpu.checked_sub(base) else { return false };
                (offset, width)
            }
        };
        if offset >= width || !crate::port_cbv::raw_ok(offset) {
            return false;
        }
        let bytes = u64::from(constant_bytes(size)).min(width - offset) & !3;
        if bytes == 0 {
            return false;
        }
        let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: offset / 4,
                    NumElements: (bytes / 4) as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: if gpu.is_multiple_of(256) { gpu } else { 0 },
            SizeInBytes: if gpu.is_multiple_of(256) { constant_bytes(size).min(((width - offset) & !255) as u32) } else { 0 },
        };
        let cbv = if cbv.SizeInBytes == 0 { D3D12_CONSTANT_BUFFER_VIEW_DESC::default() } else { cbv };
        // SAFETY: slots of our heaps; the ranges lie in the live buffer (a
        // zero location makes a null constant buffer view).
        unsafe {
            host.device.CreateConstantBufferView(Some(&cbv), self.at(index));
            self.put(index);
            host.device.CreateShaderResourceView(buffer, Some(&raw), twin);
        }
        self.twin_made(index, true);
        self.write_stride(index, 0, 0);
        if descriptor_fast() {
            self.keep_ref(index, Some(buffer));
        } else {
            self.keep(index, Some(buffer.clone()));
        }
        true
    }

    /// Where a descriptor for slot `index` is made, then [`HostHeap::put`]:
    /// a slot of this thread's in a heap the card does not see
    /// ([`staged`]), or the slot itself.
    pub(super) fn at(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        staged(self.sampler, 0).unwrap_or_else(|| self.cpu(index))
    }

    /// The descriptor this thread made last ([`HostHeap::at`]) goes to slot
    /// `index`.
    pub(super) fn put(&self, index: u32) {
        if self.copy_to(index, 0) {
            self.rt_overwritten(index);
        }
    }

    /// An RT mirror holds the physical ownership lock across this copy and
    /// publishes the new owner itself. Caller also holds the MADE slot lock.
    pub(super) fn put_rt(&self, index: u32) {
        self.copy_to(index, 0);
        self.rt_slots.get_or_init(|| Slots::new(self.count as usize)).put(index);
    }

    /// Only after a physical non-RT write; all title slots have their MADE
    /// lock held by the writer. Dynamic slots and raw twins cannot own RT.
    pub(super) fn rt_overwritten(&self, index: u32) {
        if index < self.count && self.rt_slots.get().is_some_and(|slots| slots.remove(index)) {
            crate::rt::slot_overwritten(self.id, index);
        }
    }

    /// Keep the exact physical heap's RT ownership map with the recording,
    /// even if the title releases its heap wrapper before execution.
    pub(crate) fn keep_rt_lifetime(&self, list: &crate::host::HostList) {
        list.hold_arc_once(&self.rt_lifetime);
    }

    /// The raw twin this thread made last goes to that of slot `index`.
    fn put_twin(&self, index: u32) {
        if self.twin(index).is_some() {
            self.copy_to(self.raw + index, 1);
        }
    }

    fn copy_to(&self, to: u32, which: u32) -> bool {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(host) = host() else { return false };
        let Some(from) = staged(self.sampler, which) else { return true }; // made in place
        let kind = if self.sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        // SAFETY: a slot of our heap, and one of this thread's heap slots.
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, kind) };
        true
    }

    pub(super) fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + index as usize * self.step as usize,
        }
    }
}
