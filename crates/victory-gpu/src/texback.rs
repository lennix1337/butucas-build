//! Textures shaders write that the title's own code then reads on the CPU.
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's ocean is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what boats float on; it read memory
//! nothing had written (run rw1, `VICTORY_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and boats sank.
//!
//! For textures of the kinds in `VICTORY_TEXTURE_BACK` (comma-separated
//! `<width>x<height>f<format>`; unset or `1`: the four water formats found by
//! the upstream trace; `0`: none), a list in which shaders write one copies it
//! into a read-back buffer of ours when it closes, and once the list has run
//! the texels are tiled into the texture's title memory in the console's
//! layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("VICTORY_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (VICTORY_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    // With `VICTORY_COPYBACK` the title reads these from buffers of ours: nothing goes back to title memory.
    !crate::copyback::armed()
        && !kinds.is_empty()
        && crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k))
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
struct Ticket {
    owner: usize,
    at: usize,
    end: usize,
    valid: AtomicBool,
}

impl Ticket {
    // A resource address may be reused before the recording is closed.
    // An invalidated target cannot stand for the replacement's writes.
    fn names(&self, owner: usize) -> bool {
        self.owner == owner && self.valid.load(Ordering::Acquire)
    }
}

static TICKETS: Mutex<Vec<Weak<Ticket>>> = Mutex::new(Vec::new());
static TRACKING: AtomicBool = AtomicBool::new(false);

fn track(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let ticket = Arc::new(Ticket { owner, at, end, valid: AtomicBool::new(true) });
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    tickets.retain(|weak| weak.strong_count() != 0);
    tickets.push(Arc::downgrade(&ticket));
    TRACKING.store(true, Ordering::Relaxed);
    ticket
}

fn invalidate(matches: impl Fn(&Ticket) -> bool) {
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    TICKETS.lock().unwrap_or_else(|e| e.into_inner()).retain(|weak| {
        let Some(ticket) = weak.upgrade() else { return false };
        if matches(&ticket) {
            ticket.valid.store(false, Ordering::Release);
        }
        true
    });
}

pub(crate) fn released(owner: usize) {
    invalidate(|ticket| ticket.owner == owner);
}

pub(crate) fn replaced(at: usize) {
    invalidate(|ticket| ticket.at == at);
}

#[allow(dead_code)]
pub(crate) fn remapped(at: usize, len: usize) {
    remapped_batch(&[(at, len)]);
}

/// Batched [`remapped`]: acquires `TICKETS` once for all `ranges`.
pub(crate) fn remapped_batch(ranges: &[(usize, usize)]) {
    if ranges.is_empty() {
        return;
    }
    invalidate(|ticket| {
        ranges.iter().any(|&(at, len)| {
            let end = at.saturating_add(len);
            at < ticket.end && ticket.at < end
        })
    });
}

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        // `VICTORY_TARGET_NO_MAPPING` (off by default, live with `VICTORY_AB`
        // in the `ab` build): no mapping lock here. This runs on the
        // recording threads, which then stood behind every change of mapping
        // of the title (p4-1129-1516: 200 to 240 ms each in 17 s). It reads
        // no title memory: `title_texture` takes the layout, address and size
        // from our books of the resource, and `track` only notes them. What
        // the lock was for, a ticket that a change of mapping does not
        // invalidate, does not need it: a change invalidates the tickets that
        // exist when it calls `unmapping` / `remapped` (`watch.rs`), a ticket
        // made after that is made for the mapping that is there, and one made
        // in between (before the change's own call) is invalidated by it. The
        // landing (`land`) takes the lock and reads the pages fault-safely,
        // as before, so a ticket for an allocation that is away lands nothing.
        let _mapping = (!crate::toggled_off!("VICTORY_TARGET_NO_MAPPING")).then(crate::watch::title_memory_reading);
        let (layout, at, size) = crate::resource::title_texture(resource)?;
        // A multisampled, 3D XOR or `4KB_R_X` layout cannot be tiled here, so
        // `land` would fail after the card copy, the buffer and the
        // whole-allocation read were paid for. Refuse before any of that; the
        // title keeps the old bytes.
        if !layout.addressable() {
            static SKIPPED: AtomicU64 = AtomicU64::new(0);
            let skipped = SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
            if skipped.is_power_of_two() {
                let d = &layout.desc;
                tracing::warn!(
                    skipped,
                    width = d.width,
                    height = d.height,
                    depth_or_array = d.depth,
                    mips = d.mips,
                    element_bytes = d.element_bytes,
                    samples = d.samples,
                    swizzle = d.swizzle.0,
                    id = "E-GPU-TEXBACK-TEXTURE-READBACKS-SKIPPED-LAYOUT",
                    "texture readbacks skipped: the layout cannot be tiled"
                );
            }
            return None;
        }
        let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
        let ticket = track(resource as usize, at, end);
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn names(&self, resource: This) -> bool {
        self.ticket.names(resource as usize)
    }
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: ID3D12Resource,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Back {
    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }

    /// The read-back buffer, for the pool once the list has run
    /// (`VICTORY_READBACK_POOL`, `host::give_read_backs`).
    pub(crate) fn into_buffer(self) -> ID3D12Resource {
        self.buffer
    }
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    let texture = &target.copy.texture;
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let subresources = mips * u32::from(desc.DepthOrArraySize.max(1));
    let n = subresources as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        host.device.GetCopyableFootprints(
            &desc,
            0,
            subresources,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        )
    };
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    for (footprint, &rows) in footprints.iter().zip(&rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(rows))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
    }
    // In a class and kept between lists with `VICTORY_READBACK_POOL=1`; the
    // footprints start at 0, so a larger buffer holds them all the same.
    let buffer = host.read_back_kept(total)?;
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    Some(Back { buffer, footprints, rows, mips, layout: target.layout, ticket: target.ticket })
}

/// `VICTORY_REMAP_LAND_LATER=1` (off by default; read once, so not live): a
/// texel read-back whose allocation cannot be written at once, because the
/// runtime is changing a mapping (the title's mapping calls hold
/// [`crate::watch::title_memory_remapping`]'s lock across system calls that
/// wait 150 to 700 ms for the kernel's address-space lock while pages
/// stream in), is not waited for by the landing thread: the texels are
/// copied out of the list's buffer, which goes back to the pool, and tiled
/// into the title's memory by the next landing that can, in the order they
/// were made. Otherwise the landing thread stands in that wait with every
/// fence the title waits for behind it, which showed as a frozen frame.
/// The price: the title is told the list ran while the texels are still
/// held, and until a landing finds the lock free it reads what was there
/// before the change. That is as old as the lock stays taken, not one frame:
/// several to tens of frames in the waits above, longer if changes follow
/// each other. A mapping change that touched the allocation meanwhile
/// invalidates the ticket, and the texels are dropped as they are when that
/// happens after the list ran.
fn land_later() -> bool {
    crate::asked_for!("VICTORY_REMAP_LAND_LATER")
}

/// Texels copied out of a read-back buffer that could not be landed at once
/// ([`land_later`]), oldest first.
struct Later {
    ticket: Arc<Ticket>,
    layout: victory_formats::texture::Layout,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    /// The buffer's bytes, from 0 to the end of the last footprint's rows.
    texels: Vec<u8>,
}

static LATER: Mutex<Vec<Later>> = Mutex::new(Vec::new());

/// How many entries [`LATER`] holds, so that a landing with none pays one load.
static LATER_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Bytes of the buffer the footprints cover.
fn covered(footprints: &[D3D12_PLACED_SUBRESOURCE_FOOTPRINT], rows: &[u32]) -> usize {
    footprints
        .iter()
        .zip(rows)
        .map(|(f, &rows)| f.Offset as usize + f.Footprint.RowPitch as usize * rows as usize * f.Footprint.Depth as usize)
        .max()
        .unwrap_or(0)
}

/// Copies `back`'s texels out of its buffer into [`LATER`]; a later entry
/// for the same allocation replaces an earlier one (each lands over all of
/// the subresources it covers, so the last is what the title is to see).
fn hold(back: &Back) {
    if !back.ticket.valid.load(Ordering::Acquire) {
        return;
    }
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run.
    let texels = unsafe {
        if back.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            return;
        }
        // SAFETY: the buffer was made at least as large as the footprints cover (`record`).
        let texels = std::slice::from_raw_parts(data.cast::<u8>(), covered(&back.footprints, &back.rows)).to_vec();
        back.buffer.Unmap(0, None);
        texels
    };
    let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
    let (at, end) = back.range();
    later.retain(|l| (l.ticket.at, l.ticket.end) != (at, end));
    later.push(Later {
        ticket: back.ticket.clone(),
        layout: back.layout.clone(),
        footprints: back.footprints.clone(),
        rows: back.rows.clone(),
        mips: back.mips,
        texels,
    });
    // Held for this long means mappings change for a long time: the oldest
    // of many go (the newest cover what they covered).
    if later.len() > 256 {
        later.remove(0);
    }
    LATER_N.store(later.len(), Ordering::Release);
}

/// Lands what [`hold`] kept, as far as the runtime lets it (no waiting): a
/// change of mapping under way leaves all of it for the next landing.
pub(crate) fn land_pending() {
    if LATER_N.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(_mapping) = crate::watch::title_memory_reading_now() else {
        return;
    };
    land_kept();
}

/// Lands all that [`hold`] kept, in order. With the mapping lock held for
/// reading.
fn land_kept() {
    if LATER_N.load(Ordering::Acquire) == 0 {
        return;
    }
    let kept = std::mem::take(&mut *LATER.lock().unwrap_or_else(|e| e.into_inner()));
    LATER_N.store(0, Ordering::Release);
    for later in kept {
        land_texels(&later.ticket, &later.layout, &later.footprints, &later.rows, later.mips, &later.texels);
    }
}

/// Once the list has run, tile its texels back into the same title allocation.
pub(crate) fn land(back: &Back) {
    let _mapping = if land_later() {
        match crate::watch::title_memory_reading_now() {
            // What was kept goes first, under the same hold: kept texels
            // landing after these would put an older picture over them.
            Some(mapping) => {
                land_kept();
                mapping
            }
            None => {
                hold(back);
                return;
            }
        }
    } else {
        crate::watch::title_memory_reading()
    };
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run.
    unsafe {
        if back.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            return;
        }
    }
    // SAFETY: the buffer was made at least as large as the footprints cover (`record`).
    let texels = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), covered(&back.footprints, &back.rows)) };
    land_texels(&back.ticket, &back.layout, &back.footprints, &back.rows, back.mips, texels);
    // SAFETY: mapped above.
    unsafe { back.buffer.Unmap(0, None) };
}

/// Tiles `texels` (the read-back buffer's bytes) into the title allocation
/// of `ticket`, if it is still valid. Called with the mapping lock held for
/// reading.
fn land_texels(
    ticket: &Ticket,
    layout: &victory_formats::texture::Layout,
    footprints: &[D3D12_PLACED_SUBRESOURCE_FOOTPRINT],
    rows: &[u32],
    mips: u32,
    texels: &[u8],
) {
    static COPIED: AtomicU64 = AtomicU64::new(0);
    static STALE: AtomicU64 = AtomicU64::new(0);
    let _ticket_guard = match TICKETS.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _phase = crate::freeze::enter("waiting for the texture read-backs' tickets (landing)");
            TICKETS.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    if !ticket.valid.load(Ordering::Acquire) {
        let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
        if skipped.is_power_of_two() {
            tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
        }
        return;
    }
    let (at, end) = (ticket.at, ticket.end);
    let size = end - at;
    // Title bytes the subresources do not cover are kept: read first, where there are any. Where their texels are as
    // many bytes as the allocation they are all of it (each element has an address of its own), and it is only asked
    // whether it can be read, which is what the read asked besides.
    let written: u64 = (0..footprints.len() as u32)
        .filter_map(|i| layout.mips.get((i % mips) as usize))
        .map(|m| u64::from(m.width) * u64::from(m.height) * u64::from(m.depth) * u64::from(layout.desc.element_bytes))
        .sum();
    let whole = written == size as u64;
    TILED.with_borrow_mut(|kept| {
        // Grown only: what a longer map left there is read over or tiled over, so nothing is zeroed again.
        if kept.len() < size {
            kept.resize(size, 0);
        }
        let tiled = &mut kept[..size];
        let readable = match whole {
            true => readable(at, size),
            false => crate::host::read_into(at as *const u8, tiled),
        };
        if !readable {
            return;
        }
        for (i, (footprint, &rows)) in footprints.iter().zip(rows).enumerate() {
            let (mip, slice) = (i as u32 % mips, i as u32 / mips);
            let f = footprint.Footprint;
            let pitch = f.RowPitch as usize;
            let len = pitch * rows as usize * f.Depth as usize;
            let linear = &texels[footprint.Offset as usize..footprint.Offset as usize + len];
            if let Err(e) = layout.tile(tiled, mip, slice, linear, pitch, pitch * rows as usize) {
                static FAILED: AtomicU64 = AtomicU64::new(0);
                let failed = FAILED.fetch_add(1, Ordering::Relaxed) + 1;
                if failed.is_power_of_two() {
                    let d = &layout.desc;
                    tracing::warn!(
                        ?e, mip, slice, failed,
                        width = d.width, height = d.height, swizzle = d.swizzle.0,
                        id = "E-TEXBACK-NOT-TILED",
                        "a texture copied back could not be tiled"
                    );
                }
                return;
            }
        }
        crate::host::copy_mapped(at as *mut u8, tiled.as_ptr(), size, true);
        let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
        if copied == 1 || copied.is_multiple_of(128) {
            tracing::info!(copied, bytes = size, "texture readback landed");
        }
    });
}

thread_local! {
    /// What a landing tiles into, kept by the thread that lands: 13 to 15 water maps a frame of up to 512 KiB, each of
    /// which a new buffer would zero and fault in again.
    static TILED: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether every page of `[at, at + len)` of title memory can be read, a byte of each looked at.
fn readable(at: usize, len: usize) -> bool {
    let mut byte = [0u8];
    (at..at + len).step_by(4096).chain([at + len - 1]).all(|page| crate::host::read_into(page as *const u8, &mut byte))
}


#[cfg(test)]
mod tests {
    use super::*;
    use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};

    fn desc(swizzle: Swizzle, samples: u32) -> Desc {
        Desc {
            dimension: Dimension::Tex2d,
            width: 256,
            height: 256,
            depth: 1,
            mips: 1,
            element_bytes: 4,
            block: 1,
            samples,
            swizzle,
        }
    }

    #[test]
    fn layouts_that_cannot_be_tiled_make_no_readback() {
        // Target::new refuses exactly these layouts, and tile() fails on them.
        for (swizzle, samples) in [(Swizzle::SW_64KB_R_X, 4), (Swizzle::SW_4KB_R_X, 1)] {
            let Ok(layout) = Layout::new(&desc(swizzle, samples)) else { continue };
            assert!(!layout.addressable());
            let mut tiled = vec![0u8; layout.size as usize];
            let linear = vec![0u8; 256 * 256 * 4];
            assert!(layout.tile(&mut tiled, 0, 0, &linear, 256 * 4, 256 * 256 * 4).is_err());
        }
        // The XOR modes of single-sampled 2D textures are tiled (the water
        // maps are 64KB_R_X).
        for swizzle in [Swizzle::SW_64KB_S_X, Swizzle::SW_64KB_D_T, Swizzle::SW_64KB_R_X] {
            assert!(Layout::new(&desc(swizzle, 1)).unwrap().addressable());
        }
        let ok = Layout::new(&desc(Swizzle::SW_64KB_S, 1)).unwrap();
        assert!(ok.addressable());
        assert!(Layout::new(&desc(Swizzle::LINEAR, 1)).unwrap().addressable());
    }

    /// The water maps' landing as a run of gameplay makes it (13 to 15 a
    /// frame of these four kinds: 256x256 R32 and R32G32, 64x64 R32G32,
    /// 128x128 R16G16; linear, the tile mode 0 the title makes them with),
    /// into view memory noted as the title's. A measurement:
    /// `cargo test -p victory-gpu --lib --profile quick -- --ignored --nocapture what_a_water_map`.
    #[test]
    #[ignore]
    fn what_a_water_map_costs_to_land() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
        assert!(crate::safecopy::on());
        // (side, element bytes, landings a frame: by the sizes of the read-backs of a run)
        let kinds = [(256u32, 4u32, 5usize), (256, 8, 5), (64, 8, 3), (128, 4, 1)];
        let mut maps = Vec::new();
        for (side, element_bytes, times) in kinds {
            let layout = Layout::new(&Desc { width: side, height: side, element_bytes, ..desc(Swizzle::LINEAR, 1) }).unwrap();
            let size = layout.size as usize;
            // SAFETY: a pagefile section of our own and a view of it, noted as the runtime notes the title's.
            let at = unsafe {
                let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, size.max(1 << 16) as u32, std::ptr::null());
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size).Value as usize;
                crate::inplace::title_memory_section(section as usize, size.max(1 << 16) as u64, true);
                crate::title_memory::title_memory_remapped(at, size);
                crate::inplace::title_memory_view(at, size, section as usize, 0);
                at
            };
            let pitch = (side * element_bytes).next_multiple_of(256);
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_FLOAT, Width: side, Height: side, Depth: 1, RowPitch: pitch },
            };
            let texels: Vec<u8> = (0..pitch as usize * side as usize).map(|i| (i * 7 + i / 4096) as u8).collect();
            let ticket = track(1000 + maps.len(), at, at + size);
            maps.push((ticket, layout, [footprint], [side], texels, times));
        }
        let mut rounds = Vec::new();
        for _ in 0..41 {
            let began = std::time::Instant::now();
            for (ticket, layout, footprints, rows, texels, times) in &maps {
                for _ in 0..*times {
                    land_texels(ticket, layout, footprints, rows, 1, texels);
                }
            }
            rounds.push(began.elapsed().as_secs_f64() * 1e3);
        }
        rounds.sort_by(f64::total_cmp);
        println!("a frame's water maps (14 landings): median {:.3} ms, best {:.3}, 9th of 10 {:.3}", rounds[20], rounds[0], rounds[36]);
        // What landed is what the layout says.
        for (ticket, layout, footprints, rows, texels, _) in &maps {
            let size = ticket.end - ticket.at;
            let mut want = vec![0u8; size];
            let pitch = footprints[0].Footprint.RowPitch as usize;
            layout.tile(&mut want, 0, 0, texels, pitch, pitch * rows[0] as usize).unwrap();
            // SAFETY: the view.
            let got = unsafe { std::slice::from_raw_parts(ticket.at as *const u8, size) };
            assert!(got == want, "{:?}", layout.desc);
        }
    }

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000);
        let next = track(92, 0x2000, 0x3000);
        let far = track(93, 0x4000, 0x5000);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000).valid.load(Ordering::Acquire));
    }

    #[test]
    fn retired_recording_target_does_not_dedupe_a_reused_resource() {
        const OWNER: usize = 0x1414;
        let old = track(OWNER, 0x1414_0000, 0x1414_1000);
        let mut wanted = vec![old.clone()];
        assert!(wanted.iter().any(|target| target.names(OWNER)));
        released(OWNER);
        // This is the same predicate used when a list records a write.
        assert!(!wanted.iter().any(|target| target.names(OWNER)));
        let replacement = track(OWNER, 0x1414_0000, 0x1414_1000);
        wanted.push(replacement.clone());
        assert!(wanted.iter().any(|target| target.names(OWNER)));
        assert!(!old.names(OWNER));
        assert!(replacement.names(OWNER));
    }
}
