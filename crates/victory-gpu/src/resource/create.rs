//! Creating resources the title asks for: `create_committed`, `create_placed`, handing out a
//! `Resource` and finding a resource by handle (`at_handle`); `Drop` for `Resource`.
//! Runs on the title's threads (the device methods of the title).
//! Must not make a host texture here unless the rules in `hosted.rs` say so.
//! Neighbours: `memory.rs`, `placed.rs`, `hosted.rs`, `footprints.rs`.

use super::*;

impl Resource {
    pub(super) fn data(&self) -> *mut u8 {
        match self.backing {
            Backing::Committed(ref memory) => memory.ptr.as_ptr(),
            // SAFETY: placement checked the range lies inside the heap.
            Backing::Placed { heap, offset } => unsafe {
                (*heap.cast::<Heap>())
                    .memory
                    .ptr
                    .as_ptr()
                    .add(offset as usize)
            },
            Backing::Address(at) => at,
            Backing::Handle(handle) => handle as *mut u8,
        }
    }
}

pub(super) fn resource<'a>(this: This) -> &'a Resource {
    // SAFETY: called from resource methods only.
    unsafe { &*this.cast::<Resource>() }
}

// The creation methods' own arguments, passed on.
#[allow(clippy::too_many_arguments)]
fn hand_out_resource(
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    #[cfg(not(windows))]
    let _ = (state, clear);
    let resource = Box::new(Resource {
        object: Object::new(&RESOURCE_FUNCTIONS),
        desc,
        heap,
        heap_flags,
        backing,
        #[cfg(windows)]
        host: Hosted {
            ended: std::sync::atomic::AtomicBool::new(false),
            made: crate::light::Light::new(None),
            state,
            // SAFETY: the title passes a whole clear value (the format,
            // then color or depth and stencil: 5 words) or null.
            clear: (!clear.is_null()).then(|| unsafe { clear.cast::<[u32; 5]>().read_unaligned() }),
            used: std::sync::atomic::AtomicU64::new(0),
            refused: std::sync::atomic::AtomicBool::new(false),
            gone: std::sync::atomic::AtomicBool::new(false),
            placed: std::sync::atomic::AtomicBool::new(false),
            wanted: std::sync::atomic::AtomicU32::new(u32::MAX),
            grown: std::sync::atomic::AtomicBool::new(false),
            moved: std::sync::atomic::AtomicU64::new(0),
            tracked: std::sync::atomic::AtomicU8::new(0),
        },
    });
    // The host copy waits for the texture's first use ([`Hosted`]).
    #[cfg(windows)]
    if desc.dimension != BUFFER {
        let at = std::ptr::from_ref::<Resource>(&resource) as usize;
        textures().insert(at);
        crate::texback::replaced(resource.data() as usize);
        if !fills(&desc) {
            TARGETS_AT
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(resource.data() as u64, at);
        }
        if !lazy() {
            let _ = hosted(at as This, true);
        }
    }
    #[cfg(windows)]
    if desc.dimension == BUFFER {
        crate::rt::register_buffer(
            std::ptr::from_ref::<Resource>(&resource) as usize,
            resource.data() as usize,
            desc.width,
            matches!(&resource.backing, Backing::Committed(_)),
        );
    }
    #[cfg(windows)]
    // (A buffer at a piece's address, `crate::pieces`, is no title buffer: binds there are the piece's buffer's.)
    if desc.dimension == BUFFER && !crate::pieces::holds(resource.data() as u64, desc.width) {
        let at = std::ptr::from_ref::<Resource>(&resource) as usize;
        crate::shadow::register(at, resource.data() as u64, desc.width);
    }
    object::hand_out(RESOURCE, resource, iid, &RESOURCE_IIDS, out)
}

#[cfg(windows)]
impl Drop for Resource {
    fn drop(&mut self) {
        self.let_go();
    }
}

impl Resource {
    /// The record's end, once: out of every table of ours, its host copy retired and none made any
    /// more. On the title's thread that made the last Release; threads of ours that read its
    /// address before may still look at it ([`super::ended`]).
    pub(super) fn let_go(&self) {
        #[cfg(windows)]
        if self.host.ended.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        if self.desc.dimension == BUFFER {
            crate::rt::retire_buffer(std::ptr::from_ref::<Resource>(self) as usize);
        }
        // Out of the table of textures first: the sweep looks at the ones
        // in it, under its lock.
        if self.desc.dimension != BUFFER {
            let address = std::ptr::from_ref::<Resource>(self) as usize;
            crate::texback::released(address);
            crate::copyback::forget(address);
            textures().remove(&address);
            if !fills(&self.desc) {
                let mut targets = TARGETS_AT.write().unwrap_or_else(|e| e.into_inner());
                let at = self.data() as u64;
                if targets.get(&at) == Some(&(std::ptr::from_ref::<Resource>(self) as usize)) {
                    targets.remove(&at);
                }
            }
        }
        let made = self
            .host
            .made
            .guard()
            .take();
        #[cfg(feature = "diagnostics")]
        if made
            .as_ref()
            .is_some_and(|(h, _)| std::sync::Arc::strong_count(h) > 1)
        {
            // Before lists held their textures, this freed a texture that
            // lists not yet run still named (a GPU page fault).
            static OUTLIVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = OUTLIVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(
                    n,
                    desc = ?self.desc,
                    "a title texture was released while a list not yet reset names its host copy"
                );
            }
        }
        // A running submission may still read the host copy (and a depth
        // texture's colour twin).
        if let Some((host, twin)) = made {
            crate::host::retire(host);
            if let Some(twin) = twin {
                crate::host::retire(twin);
            }
        }
        if self.desc.dimension != BUFFER {
            let tracked = self.host.tracked.load(std::sync::atomic::Ordering::Acquire);
            if tracked != 0 {
                crate::texture::forget(std::ptr::from_ref::<Resource>(self) as usize, tracked);
            }
        }
        crate::descriptor::forget(std::ptr::from_ref::<Resource>(self) as usize);
        if self.desc.dimension == BUFFER && !crate::pieces::holds(self.data() as u64, self.desc.width) {
            crate::shadow::unregister(
                std::ptr::from_ref::<Resource>(self) as usize,
                self.data() as u64,
            );
        }
        // The title's last Release of an object at a loaded handle: the
        // object names the handle no longer (its host copy, the handle's
        // texture, was retired above with the lists that hold it).
        if let Backing::Handle(handle) = self.backing {
            crate::mips::object_gone(handle);
        }
    }
}

pub(crate) extern "system" fn create_committed(
    _: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::event(crate::announce::Category::Textures, "create a committed resource", 0, 0);
    // SAFETY: the title passes both descriptions (null is tolerated).
    let (Some(&heap), Some(&desc)) = (unsafe { (heap.as_ref(), desc.as_ref()) }) else {
        return E_INVALIDARG;
    };
    if !check_texture_bounds(&desc) {
        return E_INVALIDARG;
    }
    let Some(info) = footprint(&desc) else {
        tracing::warn!(?desc, id = "E-GPU-RESOURCE-SIZE-RESOURCE", "no size for this resource");
        return E_INVALIDARG;
    };
    tracing::debug!(
        dimension = desc.dimension,
        size = info.size,
        heap = heap.kind,
        "committed resource"
    );
    let memory = match Memory::for_resource(info, heap.kind) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    hand_out_resource(
        desc,
        heap,
        heap_flags,
        Backing::Committed(memory),
        state,
        clear,
        iid,
        out,
    )
}

/// Device method 0x3f8, inferred from the title's calls
/// (its back buffers, heap flag "allow display"): the
/// committed resource creation of the enhanced-barrier interfaces,
/// `(heap, heap flags, desc1, initial layout, clear value, protected
/// session, castable format count, castable formats, iid, out)`. The host
/// copy starts in the common state, as layouts are not tracked.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn create_committed3(
    this: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    _layout: u32,
    clear: *const c_void,
    _protected: This,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    const COMMON: u32 = 0;
    if desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title supplies a description, checked non-null above.
    let desc = unsafe { ResourceDesc1::read_desc(desc) };
    create_committed(this, heap, heap_flags, &desc, COMMON, clear, iid, out)
}

/// Registered page pools (64 KiB pages the title maps into tiled
/// resources by page index): first address and page count; a handle is an
/// index plus one, a removed pool leaves `None`.
static PAGE_POOLS: std::sync::Mutex<Vec<Option<(u64, u32)>>> = std::sync::Mutex::new(Vec::new());

fn page_pools() -> std::sync::MutexGuard<'static, Vec<Option<(u64, u32)>>> {
    PAGE_POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method 0x250: `(address, page count, handle out)`.
pub(crate) extern "system" fn register_page_pool(
    _: This,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HRESULT {
    if out.is_null() || pages == 0 || !address.is_multiple_of(KIB_64) {
        return E_INVALIDARG;
    }
    tracing::debug!(address = format_args!("{address:#x}"), pages, "page pool");
    let mut pools = page_pools();
    pools.push(Some((address, pages)));
    // SAFETY: checked non-null; the title passes room for a handle.
    unsafe { out.write(pools.len()) };
    S_OK
}

/// Device method 0x258.
pub(crate) extern "system" fn unregister_page_pool(_: This, handle: usize) -> HRESULT {
    match page_pools().get_mut(handle.wrapping_sub(1)) {
        Some(pool @ Some(_)) => {
            *pool = None;
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

/// Device method 0x428, one of the `ID3D12Device9` to `ID3D12Device11`
/// additions. From the title's call: a resource at a virtual
/// address the title mapped itself, `(address, desc1, initial barrier
/// layout, clear value, iid, out)`, as `CreatePlacedResourceX` with
/// enhanced barriers. GPU addresses are CPU addresses, so the resource is
/// a view of that memory. The title uses the common description fields.
pub(crate) extern "system" fn create_at_address(
    _: This,
    address: u64,
    desc: *const ResourceDesc1,
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title supplies a description, checked non-null above.
    let desc = unsafe { ResourceDesc1::read_desc(desc) };
    if address == 0 || !check_texture_bounds(&desc) {
        return E_INVALIDARG;
    }
    tracing::debug!(
        address = format_args!("{address:#x}"),
        dimension = desc.dimension,
        width = desc.width,
        layout,
        "resource at an address"
    );
    const COMMON: u32 = 0;
    const DEFAULT: HeapProperties = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    #[cfg(windows)]
    if crate::mips::on() && desc.dimension != BUFFER {
        if crate::mips::is_handle(address) {
            return at_handle(address, desc, DEFAULT, layout, clear, iid, out);
        }
        // A texture object in a resource's chunk of the streaming arena is
        // counted (`crate::mips::arena_texture`, must be none).
        if crate::pieces::in_arena(address as usize, 1) {
            let words = resource_words(&desc);
            crate::mips::arena_texture(address, false, &words);
        }
    }
    hand_out_resource(
        desc,
        DEFAULT,
        0,
        Backing::Address(address as *mut u8),
        COMMON,
        clear,
        iid,
        out,
    )
}

/// A texture object asked for at a handle (`VICTORY_STREAM_PAGER`). A mip handle,
/// or one not known: success with no object, as the title's paths test for
/// it. A loaded handle: a resource object whose host copy is the handle's
/// own texture, so the title's lists use it (copies, barriers, the states
/// its uses need) as any object's. It has no memory: nothing reads or
/// uploads one for it ([`texture_memory`] has none), it is in no table the
/// sweeps or the censuses walk, and its GPU address is the handle. The
/// handle's texture rests in its own states ([`HostTexture::rest`]): it is
/// in them when any list that names it runs (its upload's drain goes ahead
/// of every list of the submission that first could; `crate::mips` counts
/// a layout that writes).
#[cfg(windows)]
fn at_handle(
    handle: u64,
    desc: ResourceDesc,
    heap: HeapProperties,
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let words = resource_words(&desc);
    let (texture, rest) = match crate::mips::object_asked(handle, &words, layout) {
        crate::mips::AtHandle::Mip => {
            if !out.is_null() {
                // SAFETY: the title's out pointer.
                unsafe { out.write(std::ptr::null()) };
            }
            return S_OK;
        }
        crate::mips::AtHandle::Refused => return E_OUTOFMEMORY,
        crate::mips::AtHandle::Loaded(texture, rest) => (texture, rest),
    };
    let host = std::sync::Arc::new(HostTexture::at_handle(texture, rest));
    let resource = Box::new(Resource {
        object: Object::new(&RESOURCE_FUNCTIONS),
        desc,
        heap,
        heap_flags: 0,
        backing: Backing::Handle(handle),
        host: Hosted {
            ended: std::sync::atomic::AtomicBool::new(false),
            made: crate::light::Light::new(Some((host, None))),
            state: rest,
            // SAFETY: the title passes a whole clear value (5 words) or null.
            clear: (!clear.is_null()).then(|| unsafe { clear.cast::<[u32; 5]>().read_unaligned() }),
            used: std::sync::atomic::AtomicU64::new(0),
            refused: std::sync::atomic::AtomicBool::new(false),
            gone: std::sync::atomic::AtomicBool::new(false),
            placed: std::sync::atomic::AtomicBool::new(false),
            wanted: std::sync::atomic::AtomicU32::new(u32::MAX),
            grown: std::sync::atomic::AtomicBool::new(false),
            moved: std::sync::atomic::AtomicU64::new(0),
            tracked: std::sync::atomic::AtomicU8::new(0),
        },
    });
    // (Refused, the object is dropped here, and names the handle no more.)
    object::hand_out(RESOURCE, resource, iid, &RESOURCE_IIDS, out)
}

pub(crate) extern "system" fn create_placed(
    _: This,
    heap: This,
    offset: u64,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::event(crate::announce::Category::Textures, "create a placed resource", heap as usize, 0);
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if heap.is_null() || !check_texture_bounds(&desc) {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our heaps.
    let h = unsafe { &*heap.cast::<Heap>() };
    let fits = footprint(&desc).is_some_and(|info| {
        offset.is_multiple_of(info.alignment)
            && offset
                .checked_add(info.size)
                .is_some_and(|end| end <= h.desc.size)
    });
    if !fits {
        tracing::warn!(
            ?desc,
            offset,
            heap = h.desc.size,
            id = "E-GPU-RESOURCE-PLACED-RESOURCE-DOES-FIT",
            "placed resource does not fit"
        );
        return E_INVALIDARG;
    }
    object::add_ref(heap);
    let backing = Backing::Placed { heap, offset };
    hand_out_resource(
        desc,
        h.desc.properties,
        h.desc.flags,
        backing,
        state,
        clear,
        iid,
        out,
    )
}
