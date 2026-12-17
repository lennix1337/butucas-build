//! Textures placed in the title's memory by address and description (`texture_at`, `placed_*`): the
//! tables of the ones made, their layouts and the cache that answers a lookup again.
//! Runs on the title's threads and the list threads (`victory-list-*`).
//! Must not hold the tables' locks across a creation.
//! Neighbours: `create.rs`, `hosted.rs`, `layout.rs`.

use super::*;

/// Textures the title placed in its own memory and views without a
/// resource object (device 0x230, the title's streamed and
/// interface textures), by address and description: a resource at that
/// address, made the first time a draw reads one.
/// The resource is kept for the run (views and lists name its address);
/// its host texture is let go when nothing names it any more
/// ([`let_go_idle`]) and made again on the next use.
#[cfg(windows)]
pub(super) static PLACED_TEXTURES: crate::sharded::RwLock<std::collections::BTreeMap<(u64, [u32; 14]), usize>> =
    crate::sharded::RwLock::new(std::collections::BTreeMap::new());

/// The placed textures asked for with filler words set, as asked
/// (address and description): for [`PLACED_TWINS`].
#[cfg(windows)]
static PLACED_RAW: std::sync::Mutex<std::collections::BTreeSet<(u64, [u32; 14])>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Placed textures asked for a second time with other filler words in
/// their description: each was a second resource and host copy before the
/// filler was left out of the key ([`texture_at`]).
#[cfg(windows)]
static PLACED_TWINS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`PLACED_TWINS`].
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn placed_filler_twins() -> u64 {
    PLACED_TWINS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Width, height and format of texture `this` (`None` for a buffer), for
/// `crate::texback`'s kinds.
#[cfg(windows)]
pub(crate) fn texture_kind(this: This) -> Option<(u64, u32, u32)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    const TEXTURE_2D: u32 = 3;
    (r.desc.dimension == TEXTURE_2D && r.desc.sample_count <= 1)
        .then_some((r.desc.width, r.desc.height, r.desc.format))
}

/// Texture `this`'s console layout (one plane), where it lies in title
/// memory and the bytes that layout takes, for `crate::texback`; `None` for
/// a buffer or a texture with planes.
#[cfg(windows)]
pub(crate) fn title_texture(this: This) -> Option<(victory_formats::texture::Layout, usize, usize)> {
    if this.is_null() {
        return None;
    }
    let r = resource(this);
    if r.desc.dimension == BUFFER || matches!(r.backing, Backing::Handle(_)) {
        return None;
    }
    let t = texture_layout(&r.desc)?;
    let [plane] = &t.planes[..] else {
        return None;
    };
    Some((plane.layout.clone(), r.data() as usize, t.size as usize))
}

/// The bytes of title memory a texture with the resource description
/// `desc` (as words) takes where the title placed it; `None` for a buffer
/// and for a description without a size.
#[cfg(windows)]
pub(crate) fn placed_bytes(desc: &[u32; 14]) -> Option<u64> {
    // SAFETY: 56 bytes in the description's layout.
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    footprint(&d).map(|f| f.size)
}

// The placed textures' descriptions as the card-only mip levels take them
// (`crate::mips`, `crate::texevents`), ported from the fork CNF-Larp by
// recklessfish (its `resource` helpers of the same names).

/// A placed resource description for keying: words 1 and 13 are struct
/// padding (after `dimension`, and at the end) where the title leaves
/// uninitialized stack values, so two views of the same texture can differ
/// only there (as [`texture_at`] keys it).
#[cfg(windows)]
pub(crate) fn placed_desc_key(desc: &[u32; 14]) -> [u32; 14] {
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    key
}

/// `desc` (resource description words, of a texture of `mips` levels)
/// with its levels from `first` on as the whole texture: width and height
/// halved `first` times (at least 1), `first` fewer levels.
#[cfg(windows)]
pub(crate) fn placed_desc_from(desc: &[u32; 14], first: u32, mips: u32) -> [u32; 14] {
    // SAFETY: 56 bytes in the description's layout.
    let mut d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    d.width = (d.width >> first.min(63)).max(1);
    d.height = (d.height >> first.min(31)).max(1);
    d.mip_levels = mips.saturating_sub(first).clamp(1, u32::from(u16::MAX)) as u16;
    let mut out = [0u32; 14];
    // SAFETY: as above, into 56 bytes.
    unsafe { out.as_mut_ptr().cast::<ResourceDesc>().write_unaligned(d) };
    out
}

/// The console layout of plane 0 of a texture with the resource
/// description `desc` (words); `None` for a buffer or a description the
/// layout library does not know.
#[cfg(windows)]
pub(crate) fn placed_layout(desc: &[u32; 14]) -> Option<texture::Layout> {
    // SAFETY: 56 bytes in the description's layout.
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER || !check_texture_bounds(&d) {
        return None;
    }
    let t = texture_layout(&d)?;
    Some(t.planes.first()?.layout.clone())
}

/// The description [`placed_host_texture`] makes the host texture of
/// `desc` (words) with; `None` for a buffer's. The host texture's
/// subresources and their footprints follow from it alone.
#[cfg(windows)]
pub(crate) fn placed_host_desc(desc: &[u32; 14]) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC> {
    // SAFETY: 56 bytes in the description's layout.
    let d = unsafe { desc.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER || !check_texture_bounds(&d) {
        return None;
    }
    let d = host_desc(&d);
    if !report_texture_bounds(&d, host_texture_sample_error(&d)) {
        return None;
    }
    // SAFETY: the description has the host layout (checked size, same
    // fields).
    Some(unsafe { std::ptr::from_ref(&d).cast::<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC>().read() })
}

/// A host texture for a mip handle's texture (`crate::texevents::Hosted`)
/// of the resource description `desc` (words), made in the copy
/// destination state, cut from the pool's blocks as the card's budget
/// allows (`crate::texheap`).
#[cfg(windows)]
pub(crate) fn placed_host_texture(desc: &[u32; 14]) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    use windows::Win32::Graphics::Direct3D12::*;
    let host = crate::host::host()?;
    let d = placed_host_desc(desc)?;
    let texture = crate::texheap::texture(host, &d, D3D12_RESOURCE_STATE_COPY_DEST)?;
    crate::host::name(&texture, || format!("mip texture {}x{} f{} (texheap)", d.Width, d.Height, d.Format.0));
    Some(texture)
}

/// The resource [`texture_at`] made for a texture placed at `address` with
/// the description `desc`, if it has made one: never made here (for the
/// frame listing, which must not count as a use).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn texture_at_made(address: u64, desc: &[u32; 14]) -> Option<This> {
    let mut key = *desc;
    key[1] = 0;
    key[13] = 0;
    let map = PLACED_TEXTURES.read().unwrap_or_else(|e| e.into_inner());
    let found = map.get(&(address, key)).or_else(|| map.get(&(address, *desc)))?;
    Some(*found as This)
}

/// From which level on the title texture's host copy was filled, and from
/// which bytes (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn texture_held(resource: This) -> Option<(u32, crate::texture::Digest)> {
    *made_copy(resource)?.holds.lock().unwrap_or_else(|e| e.into_inner())
}

/// `VICTORY_TEXTURE_AT_CACHE=1` (default off) keeps successful lookups in a
/// bounded thread-local cache. The registry retains resource objects for the
/// process lifetime; evicting a host texture does not invalidate their address.
/// Diagnostics keep using the original registry path to count every raw key.
#[cfg(windows)]
fn texture_at_cache_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_AT_CACHE").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
const TEXTURE_AT_CACHE_MAX: usize = 16_384;

#[cfg(windows)]
pub(super) struct TextureAtCache {
    pub(super) entries: std::collections::HashMap<(u64, [u32; 14]), usize>,
    max: usize,
}

#[cfg(windows)]
impl TextureAtCache {
    pub(super) fn new(max: usize) -> Self {
        Self { entries: std::collections::HashMap::new(), max }
    }

    pub(super) fn get_or_insert_with(
        &mut self,
        address: u64,
        key: [u32; 14],
        lookup: impl FnOnce(u64, &[u32; 14]) -> Option<usize>,
    ) -> Option<usize> {
        if let Some(&resource) = self.entries.get(&(address, key)) {
            return Some(resource);
        }
        let resource = lookup(address, &key)?;
        if self.max == 0 {
            return Some(resource);
        }
        if self.entries.len() >= self.max {
            self.entries.clear();
        }
        self.entries.insert((address, key), resource);
        Some(resource)
    }
}

/// The resource for a texture placed at `address` with the resource
/// description `desc` (as words), made on first use. The optional cache
/// bypasses the shared registry on repeated successful lookups per thread.
#[cfg(windows)]
pub(crate) fn texture_at(address: u64, desc: &[u32; 14]) -> Option<This> {
    // Words 1 and 13 of the description are the filler of its layout
    // (after the dimension, and at the end): the title leaves there what
    // its stack held, and two views of one texture that differed only in
    // them each got a resource and a host copy of their own, on a card
    // that fills at world entry. They are not part of what a texture is.
    // `VICTORY_PLACED_FILLER=1`: kept in the key, as before.
    static KEPT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let raw = *desc;
    let mut key = *desc;
    if !*KEPT.get_or_init(|| std::env::var_os("VICTORY_PLACED_FILLER").is_some_and(|v| v == "1")) {
        key[1] = 0;
        key[13] = 0;
    }
    if texture_at_cache_on() && !cfg!(feature = "diagnostics") {
        thread_local! {
            static CACHE: std::cell::RefCell<TextureAtCache> =
                std::cell::RefCell::new(TextureAtCache::new(TEXTURE_AT_CACHE_MAX));
        }
        return CACHE.with(|cache| {
            // Nested resource creation should use the registry, not borrow the
            // same thread's cache recursively.
            match cache.try_borrow_mut() {
                Ok(mut cache) => cache
                    .get_or_insert_with(address, key, |a, k| texture_at_table(a, k, &raw).map(|p| p as usize))
                    .map(|resource| resource as This),
                Err(_) => texture_at_table(address, &key, &raw),
            }
        });
    }
    texture_at_table(address, &key, &raw)
}

/// The registry lookup, including diagnostics and first creation; `key` is
/// already canonicalized according to `VICTORY_PLACED_FILLER`.
#[cfg(windows)]
fn texture_at_table(address: u64, key: &[u32; 14], raw: &[u32; 14]) -> Option<This> {
    if !cfg!(feature = "diagnostics")
        && let Some(&r) = PLACED_TEXTURES.read().unwrap_or_else(|e| e.into_inner()).get(&(address, *key))
    {
        return Some(r as This);
    }
    let mut map = PLACED_TEXTURES.write().unwrap_or_else(|e| e.into_inner());
    // How many resources the filler alone would have added (a count for
    // the log: `placed_filler_twins`).
    if cfg!(feature = "diagnostics") && *raw != *key {
        let mut seen = PLACED_RAW.lock().unwrap_or_else(|e| e.into_inner());
        if seen.insert((address, *raw)) {
            let others = seen.range((address, [0; 14])..=(address, [u32::MAX; 14])).filter(|(_, r)| {
                let mut blank = *r;
                blank[1] = 0;
                blank[13] = 0;
                blank == *key
            });
            if others.count() > 1 {
                PLACED_TWINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    if let Some(&r) = map.get(&(address, *key)) {
        return Some(r as This);
    }
    // SAFETY: 56 bytes in the description's layout.
    let d = unsafe { key.as_ptr().cast::<ResourceDesc>().read_unaligned() };
    if d.dimension == BUFFER {
        return None;
    }
    let mut out = std::ptr::null();
    let made = create_at_address(
        std::ptr::null(),
        address,
        &ResourceDesc1::from_desc(d),
        0,
        std::ptr::null(),
        &RESOURCE_IIDS[0],
        &mut out,
    );
    if made != S_OK {
        return None;
    }
    map.insert((address, *key), out as usize);
    crate::texture::placed_in_host_written(address, key);
    placed_inside_target(address, out);
    resource(out)
        .host
        .placed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    Some(out)
}
