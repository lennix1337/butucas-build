//! The host texture object (`HostTexture` methods), the transitions and views asked of it, and the
//! on-demand tiled texture (`OnDemand`).
//! Runs on the list threads (`victory-list-*`), the submit thread and the title's threads.
//! Must not read card memory back; the title's bytes stay in title memory.
//! Neighbours: `hosted.rs`, `twins.rs`, `census.rs`, `crate::texture`.

use super::*;

/// Host textures alive (the title's and the twins) and the bytes the host
/// gives them, for the memory line.
#[cfg(windows)]
pub(crate) static HOST_TEXTURES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The bytes the host allocates for `texture`.
#[cfg(windows)]
fn host_bytes(texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> u64 {
    let Some(host) = crate::host::host() else {
        return 0;
    };
    // SAFETY: plain queries on a live resource and device.
    unsafe {
        let desc = texture.GetDesc();
        host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes
    }
}

#[cfg(windows)]
impl HostTexture {
    /// The march clamp's view of the texture (R16G16B16A16_FLOAT, level 0),
    /// in a heap of one slot that is made on the first ask and kept (see
    /// the field). The caller has checked the texture's format and that it
    /// allows unordered access.
    pub(crate) fn march_uav(
        &self,
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> windows::core::Result<&windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap> {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT};
        if let Some(heap) = self.march_uav.get() {
            return Ok(heap);
        }
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        // SAFETY: plain creations; the live texture has the clamp's format
        // and allows unordered access (checked by the caller), and the
        // handle is the start of the heap just made.
        let heap: ID3D12DescriptorHeap = unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            device.CreateUnorderedAccessView(&self.texture, None::<&ID3D12Resource>, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart());
            heap
        };
        // Two lists may make one at once; only the one that is published is
        // ever bound.
        Ok(self.march_uav.get_or_init(|| heap))
    }

    /// A host texture around `texture`, for tests of what records into one.
    #[cfg(test)]
    pub(crate) fn for_test(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, state: u32) -> HostTexture {
        HostTexture::new(texture, state)
    }

    pub(crate) fn flags(&self) -> u32 {
        self.flags
    }

    /// A list or an upload wrote the texture: its stamp is one no other
    /// texture has had.
    pub(crate) fn mark_written(&self) {
        self.written.store(crate::copyskip::next_stamp(), std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn new(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, state: u32) -> HostTexture {
        use std::sync::atomic::Ordering::Relaxed;
        let bytes = host_bytes(&texture);
        // SAFETY: a live texture.
        let flags = unsafe { texture.GetDesc() }.Flags.0 as u32;
        HOST_TEXTURES[0].fetch_add(1, Relaxed);
        HOST_TEXTURES[1].fetch_add(bytes, Relaxed);
        HostTexture {
            texture,
            state: std::sync::atomic::AtomicU32::new(state),
            march_uav: Default::default(),
            bytes,
            filled: false,
            tiled: None,
            base: 0,
            serial: SERIAL.fetch_add(1, Relaxed) + 1,
            grown: Default::default(),
            holds: Default::default(),
            ahead: crate::texture::ahead::fresh(),
            written: std::sync::atomic::AtomicU64::new(crate::copyskip::next_stamp()),
            copied_from: Default::default(),
            flags,
            rest: None,
        }
    }

    /// The host copy of a resource object at a loaded mip handle
    /// (`crate::mips`): the handle's own texture, which rests in `rest`
    /// ([`HostTexture::rest`]) and is in it now. Its bytes on the card are
    /// counted with the handle's texture (`crate::texevents`), not here.
    pub(super) fn at_handle(texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource, rest: u32) -> HostTexture {
        use std::sync::atomic::Ordering::Relaxed;
        let mut own = HostTexture::new(texture, rest);
        HOST_TEXTURES[1].fetch_sub(own.bytes, Relaxed);
        own.bytes = 0;
        own.rest = Some(rest);
        own
    }

    /// A texture made without memory of its own (`crate::tiles`): counted
    /// as a host texture of no bytes.
    pub(super) fn new_tiled(
        texture: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        state: u32,
        tiled: crate::tiles::Tiled,
    ) -> HostTexture {
        HOST_TEXTURES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: a live texture.
        let flags = unsafe { texture.GetDesc() }.Flags.0 as u32;
        HostTexture {
            texture,
            state: std::sync::atomic::AtomicU32::new(state),
            march_uav: Default::default(),
            bytes: 0,
            filled: false,
            tiled: Some(tiled),
            base: 0,
            serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            grown: Default::default(),
            holds: Default::default(),
            ahead: crate::texture::ahead::fresh(),
            written: std::sync::atomic::AtomicU64::new(crate::copyskip::next_stamp()),
            copied_from: Default::default(),
            flags,
            rest: None,
        }
    }
}

#[cfg(windows)]
impl Drop for HostTexture {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        HOST_TEXTURES[0].fetch_sub(1, Relaxed);
        HOST_TEXTURES[1].fetch_sub(self.bytes, Relaxed);
        if self.filled {
            KINDS[0].fetch_sub(1, Relaxed);
            KINDS[1].fetch_sub(self.bytes, Relaxed);
        }
    }
}

/// How many textures placed in title memory have a resource of ours
/// (never released), for the memory line.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn placed_textures() -> u64 {
    PLACED_TEXTURES.read().unwrap_or_else(|e| e.into_inner()).len() as u64
}

/// Moves the host texture to `wanted` (a host texture state); the host
/// resource and the state it leaves, if that is a change.
#[cfg(windows)]
pub(crate) fn host_transition(this: This, wanted: u32) -> Option<(*mut c_void, u32)> {
    use windows::core::Interface;
    let (host, _) = hosted_as(this, true, false)?;
    let before = host
        .state
        .swap(wanted, std::sync::atomic::Ordering::Relaxed);
    (before != wanted).then(|| (host.texture.as_raw(), before))
}

/// The host GPU's copy of a title resource, if it has one: made now if
/// this is the texture's first use ([`Hosted`]). Asking is a use; what must
/// not count as one asks `host_made`.
#[cfg(windows)]
pub(crate) fn host_resource<'a>(
    this: This,
) -> Option<&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if this.is_null() {
        return None;
    }
    let (host, _) = hosted_as(this, true, false)?;
    // SAFETY: the resource holds the host copy until the title releases it
    // (lists and slots that name the texture hold it past that), or until
    // `let_go_idle` takes it: only from a texture the title fills, that no
    // list and no slot holds and that nothing asked for in seconds (the
    // asking just made is noted under the same lock).
    Some(unsafe { &*std::ptr::from_ref(&host.texture) })
}

/// Whether `this` is a valid title resource created by this runtime.
#[cfg(windows)]
pub(crate) fn is_resource(this: This) -> bool {
    let mut table = [0; size_of::<usize>()];
    crate::host::read_into(this.cast(), &mut table)
        && usize::from_ne_bytes(table) == RESOURCE_FUNCTIONS.0.as_ptr() as usize
}

/// A title texture's host copy, shared, for a list to hold.
#[cfg(windows)]
pub(crate) fn host_copy(this: This) -> Option<std::sync::Arc<HostTexture>> {
    if this.is_null() {
        return None;
    }
    hosted_as(this, true, false).map(|made| made.0)
}

/// A title texture's host copy and whether it has a depth-colour twin,
/// fetched in one `r.host.made` lock acquisition.
#[cfg(windows)]
pub(crate) fn host_copy_and_twin(this: This) -> Option<(std::sync::Arc<HostTexture>, bool)> {
    if this.is_null() {
        return None;
    }
    hosted_as(this, true, false).map(|(copy, twin)| (copy, twin.is_some()))
}

/// A title texture's host copy if it is made; not made here.
#[cfg(windows)]
pub(crate) fn made_copy(this: This) -> Option<std::sync::Arc<HostTexture>> {
    if this.is_null() {
        return None;
    }
    hosted_as(this, false, false).map(|made| made.0)
}

/// A host texture like the title's: same description, in GPU memory,
/// without the console's layout and flags.
#[cfg(windows)]
pub(super) fn host_texture(
    desc: &ResourceDesc,
    state: u32,
    clear: *const c_void,
) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    host_texture_as(desc, state, clear, false)
}

/// The description of the host texture made for a texture of the title's
/// description `desc` (not a buffer): the console's layout and flags left
/// out, the format the host's (stand-ins, typeless depth, no sRGB unordered
/// access), and a depth target's unordered access dropped (counted).
#[cfg(windows)]
pub(super) fn host_desc(desc: &ResourceDesc) -> ResourceDesc {
    const PC_FLAGS: u32 = 0xf; // render target, depth, UAV, no shader access
    let mut d = *desc;
    d.layout = 0;
    d.alignment = 0;
    d.flags &= PC_FLAGS;
    // PC refuses depth targets that are also unordered-access (the console
    // allows both; the title's shadow maps ask for it).
    // The host copy loses the unordered access: shaders write a colour
    // twin instead ([`Twin`]).
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    if d.flags & DEPTH != 0 {
        if d.flags & UNORDERED != 0 {
            DEPTH_UNORDERED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        d.flags &= !UNORDERED;
    }
    note_console_format(d.format, SEEN_TEXTURE);
    const TARGET: u32 = 1;
    // A console-only format in its stand-in (`VICTORY_CONSOLE_FORMATS=1`);
    // 191 as its typeless family, and only where the host need not render
    // to it or write it (`console_stand_in`).
    let written = d.flags & (TARGET | UNORDERED) != 0;
    d.format = match console_stand_in(d.format) {
        Some(_) if d.format == 191 && written => pc_format(d.format),
        Some(stand_in) if d.format == 191 => family(stand_in),
        Some(stand_in) => stand_in,
        None => pc_format(d.format),
    };
    if d.flags & (TARGET | UNORDERED) != 0 {
        d.format = target_format(d.format);
    }
    const DENY_SHADER_RESOURCE: u32 = 8;
    if d.flags & DENY_SHADER_RESOURCE == 0
        && let Some(&(_, typeless)) = DEPTH_FORMATS.iter().find(|&&(f, _)| f == d.format)
    {
        d.format = typeless;
    }
    // The host has no sRGB unordered access: such textures are typeless,
    // their unordered access views plain UNORM.
    if d.flags & UNORDERED != 0 && SRGB.iter().any(|&(srgb, _)| srgb == d.format) {
        d.format = family(d.format);
    }
    d
}

/// [`host_texture`]; `reserved`: without memory of its own, to be given
/// tiles level by level (`crate::tiles`).
#[cfg(windows)]
pub(super) fn host_texture_as(
    desc: &ResourceDesc,
    state: u32,
    clear: *const c_void,
    reserved: bool,
) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    use windows::Win32::Graphics::Direct3D12::*;
    if desc.dimension == BUFFER || !check_texture_bounds(desc) {
        return None;
    }
    let host = crate::host::host()?;
    let mut d = host_desc(desc);
    if !report_texture_bounds(&d, host_texture_sample_error(&d)) {
        return None;
    }
    const TARGET: u32 = 1;
    const UNORDERED: u32 = 4;
    let written = d.flags & (TARGET | UNORDERED) != 0;
    // The clear value names the format too: format, then color or depth
    // and stencil (5 words).
    let clear_value = (!clear.is_null()).then(|| {
        // SAFETY: the title passes a whole clear value.
        let mut value = unsafe { clear.cast::<[u32; 5]>().read_unaligned() };
        value[0] = if written {
            target_texel_format(value[0])
        } else {
            texel_format(value[0])
        };
        value
    });
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    // A texture the title fills, whose every subresource is uploaded before
    // anything reads it: cut from a block (what the piece held before shows
    // in no texel).
    if fills(desc)
        && d.sample_count <= 1
        && clear_value.is_none()
        && texture_layout(desc).is_some_and(|t| !t.planes[0].layout.desc.swizzle.xor())
        // SAFETY: the description has the host layout, as below.
        && let Some(t) = unsafe {
            crate::pool::texture(
                &host.device,
                (&raw const d).cast(),
                D3D12_RESOURCE_STATES(crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32),
            )
        }
    {
        crate::host::name(&t, || {
            format!("texture {}x{} f{} flags {:#x} (in a block)", d.width, d.height, d.format, d.flags)
        });
        return Some(t);
    }
    // No free range in the blocks fits it and none may be made
    // (`crate::pool::only_holes`): not one of its own either.
    if crate::pool::no_hole_now() {
        return None;
    }
    let mut texture: Option<ID3D12Resource> = None;
    let made = if reserved {
        // The card's own layout of 64 KiB tiles, which a reserved texture
        // must have.
        d.layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE.0 as u32;
        // SAFETY: as below; a texture the title fills has no clear value.
        unsafe {
            host.device.CreateReservedResource(
                (&raw const d).cast(),
                D3D12_RESOURCE_STATES(
                    crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32,
                ),
                None,
                &mut texture,
            )
        }
    } else {
        // SAFETY: the description has the host layout (checked size, same
        // fields); the out pointer is ours.
        unsafe {
            host.device.CreateCommittedResource(
                &heap,
                crate::host::not_resident(),
                (&raw const d).cast(),
                D3D12_RESOURCE_STATES(
                    crate::host::legal_for(d.flags, crate::host::texture_state(state)) as i32,
                ),
                // The same layout: format, then color or depth and stencil.
                clear_value.as_ref().map(|v| std::ptr::from_ref(v).cast()),
                &mut texture,
            )
        }
    };
    if let Err(e) = &made {
        crate::residency::allocation_error(e);
        tracing::warn!(error = %e, desc = ?d, reserved, id = "E-GPU-RESOURCE-HOST-TEXTURE", "no host texture");
    }
    if !reserved
        && made.is_ok()
        && let Some(t) = &texture
        && let Err(e) = crate::host::resident(&host.device, t).and_then(|()| crate::host::mapped(&host.device))
    {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, desc = ?d, id = "E-GPU-RESOURCE-HOST-TEXTURE-RESIDENT", "a host texture is not resident");
        texture = None;
    }
    if let Some(t) = &texture {
        if !reserved && made.is_ok() && let Some(priority) = crate::residency::for_texture_flags(d.flags) {
            crate::residency::set_committed(&host.device, t, priority);
        }
        crate::host::name(t, || {
            format!("texture {}x{} f{} flags {:#x}", d.width, d.height, d.format, d.flags)
        });
    }
    texture
}

/// Names a texture [`cast_texture`] made (private data of the object, so it goes with it).
#[cfg(windows)]
const CAST: windows::core::GUID = windows::core::GUID::from_u128(0x6d1a7a52_0b3e_4c55_9a57_1f0e6c2b8d31);

/// Whether `texture` is one [`cast_texture`] made: R32_UINT that R9G9B9E5 views may show.
#[cfg(windows)]
pub(crate) fn is_cast(texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool {
    let mut size = 1u32;
    let mut there = 0u8;
    // SAFETY: a live object; one byte of ours for the one that was stored.
    unsafe { texture.GetPrivateData(&CAST, &mut size, Some((&raw mut there).cast())) }.is_ok() && there == 1
}

/// The host texture of a view the title placed, as R9G9B9E5, in the memory of `source`, an R32_UINT texture the host writes
/// ([`alias_of`]): R32_UINT too, castable to the view's format, so that what was written comes over in one copy between two
/// textures of one format ([`crate::texture::alias`]) and not through a buffer. Each such view cost five barrier calls and two
/// copies a time, some 110 levels a frame in the recorded street: -0.96 ms of the card (22/12, replay, picture the same). In the common state, which
/// is where a texture made by layout and moved by the older barriers has to begin.
///
/// `None`, and the view is made as any other: another pair of formats, a card or runtime without relaxed casts, a written texture
/// that is not hosted as R32_UINT, and while the frame recorder is on (it does not know textures made this way).
/// `VICTORY_ALIAS_CAST=0`: never.
#[cfg(windows)]
pub(super) fn cast_texture(desc: &ResourceDesc, source: This) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
    use windows::core::Interface;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_ALIAS_CAST").is_none_or(|v| v != "0") && std::env::var_os("VICTORY_RECORD").is_none();
        crate::flight::read("VICTORY_ALIAS_CAST", if on { "on" } else { "off" });
        on
    });
    const WRITABLE: u32 = 0x7;
    let mut d = host_desc(desc);
    if !on
        || d.format != DXGI_FORMAT_R9G9B9E5_SHAREDEXP.0 as u32
        || host_desc(&resource(source).desc).format != DXGI_FORMAT_R32_UINT.0 as u32
        || d.flags & WRITABLE != 0
        || d.sample_count > 1
        || !check_texture_bounds(desc)
        || !casting_support().1
    {
        return None;
    }
    d.format = DXGI_FORMAT_R32_UINT.0 as u32;
    let host = crate::host::host()?;
    let device: ID3D12Device10 = host.device.cast().ok()?;
    // SAFETY: the description has the host layout (as in `host_texture_as`).
    let d0 = unsafe { std::ptr::from_ref(&d).cast::<D3D12_RESOURCE_DESC>().read() };
    let d1 = D3D12_RESOURCE_DESC1 {
        Dimension: d0.Dimension,
        Alignment: d0.Alignment,
        Width: d0.Width,
        Height: d0.Height,
        DepthOrArraySize: d0.DepthOrArraySize,
        MipLevels: d0.MipLevels,
        Format: d0.Format,
        SampleDesc: d0.SampleDesc,
        Layout: d0.Layout,
        Flags: d0.Flags,
        SamplerFeedbackMipRegion: Default::default(),
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; the out pointer is ours.
    let made = unsafe {
        device.CreateCommittedResource3(
            &heap,
            crate::host::not_resident(),
            &d1,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None::<&ID3D12ProtectedResourceSession>,
            Some(&[DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R9G9B9E5_SHAREDEXP]),
            &mut texture,
        )
    };
    let texture = made
        .ok()
        .and(texture)
        .filter(|t| crate::host::resident(&host.device, t).and_then(|()| crate::host::mapped(&host.device)).is_ok())
        // SAFETY: a live object; the byte is copied.
        .filter(|t| unsafe { t.SetPrivateData(&CAST, 1, Some(std::ptr::from_ref(&1u8).cast())) }.is_ok());
    let Some(texture) = texture else {
        // (The older way asks for its memory itself, and says it if there is none.)
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(desc = ?d, "no castable texture for a view in another format: copied through a buffer"));
        return None;
    };
    crate::host::name(&texture, || format!("texture {}x{} f{} flags {:#x} (castable to f67)", d.width, d.height, d.format, d.flags));
    Some(texture)
}

/// The host copy of title texture `this` if it is made and was made
/// without memory of its own (`crate::tiles`); it is not made here.
#[cfg(windows)]
pub(crate) fn host_tiled(this: This) -> Option<OnDemand> {
    if this.is_null() || !crate::tiles::wanted() {
        return None;
    }
    hosted_as(this, false, false).map(|(host, _)| host).filter(|host| host.tiled.is_some()).map(OnDemand)
}

/// The first level a view of title texture `this` may show, if its host
/// copy is made level by level and some level is held and has memory
/// (`crate::tiles::Tiled::first_shown`).
#[cfg(windows)]
pub(crate) fn first_shown(this: This) -> Option<u32> {
    host_tiled(this)?.tiled()?.first_shown()
}

/// A host copy made without memory of its own (`crate::tiles`), as a
/// submission-time step of a list holds it.
#[cfg(windows)]
#[derive(Clone)]
pub(crate) struct OnDemand(std::sync::Arc<HostTexture>);

// SAFETY: the host texture is named only in queue calls, which any thread
// may make; what it has been given is behind a lock of its own.
#[cfg(windows)]
unsafe impl Send for OnDemand {}
// SAFETY: as above.
#[cfg(windows)]
unsafe impl Sync for OnDemand {}

#[cfg(windows)]
impl OnDemand {
    pub(crate) fn tiled(&self) -> Option<&crate::tiles::Tiled> {
        self.0.tiled.as_ref()
    }

    /// [`crate::tiles::Tiled::uploaded`]; `memory`: where the texture's
    /// title memory starts (its slots are made again if the first level
    /// they may show changed).
    /// Held levels get tiles only while the card has room ([`room`]).
    /// Returns whether a level is still without its tiles: the caller
    /// records the upload again later.
    pub(crate) fn uploaded(&self, held: u32, memory: u64) -> bool {
        let Some(tiled) = &self.0.tiled else {
            return false;
        };
        let (changed, waiting) = tiled.uploaded(&self.0.texture, held, room(crate::host::host().and_then(|h| h.video_memory())));
        if changed {
            crate::descriptor::host::levels_changed(memory);
        }
        if waiting {
            crate::tiles::STATS[9].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        waiting
    }

    /// [`crate::tiles::Tiled::card_wrote`]; `memory` as above.
    pub(crate) fn card_wrote(&self, levels: u32, memory: u64) {
        if let Some(tiled) = &self.0.tiled
            && tiled.card_wrote(&self.0.texture, levels)
        {
            crate::descriptor::host::levels_changed(memory);
        }
    }
}

/// A texture's console memory and description; `None` for buffers.
pub(crate) fn texture_memory(this: This) -> Option<(*const u8, ResourceDesc)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    // (An object at a loaded mip handle has no memory: nothing is read or
    // uploaded for it.)
    (r.desc.dimension != BUFFER && !matches!(r.backing, Backing::Handle(_))).then(|| (r.data().cast_const(), r.desc))
}

/// Whether resource `this` lies in memory the title mapped itself (made at
/// an address): the only resource memory that can be unmapped while the
/// resource lives. A committed resource's memory and a heap's are ours,
/// allocated and zeroed whole when they were made.
pub(crate) fn at_title_address(this: This) -> bool {
    !this.is_null() && matches!(resource(this).backing, Backing::Address(_))
}

/// A buffer's host memory and size; `None` for textures.
pub(crate) fn buffer_bytes(this: This) -> Option<(*mut u8, u64)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    (r.desc.dimension == BUFFER).then(|| (r.data(), r.desc.width))
}
