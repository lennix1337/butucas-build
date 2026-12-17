//! `VICTORY_COPYBACK=1` (off by default, read once): the textures the card writes and the title's CPU reads are served from
//! read-back buffers the title reads directly, in place of tiling them back into title memory (`crate::texback`, off with this
//! switch). Ported from the fork "CNF-Larp" by recklessfish (GPL-3.0-or-later).
//!
//! One buffer a texture (`Kept`), asked for where the title would take the texture's own memory: the title functions that make a
//! CPU view of such a texture are replaced (`install` is done by the app, places in the title folder, `copyback.*`), and a read
//! Map of a texture the host writes is answered with the buffer. A list that takes a texture with a buffer to a state something
//! writes in copies it into the buffer as it closes (`at_close`), so the copy has run when the title is told the list has run;
//! a read never waits. A texture whose copy was made before the buffer was asked for is copied once by the next list that closes.
//! A readback item over a card-written texture gets a block of its own, filled by a copy recorded at the title's own place for it.
//!
//! Where the bytes are: the card's texture -> a read-back heap buffer (one hop, a frame's writers); the title's CPU reads it
//! there. Nothing is written to title memory.
//!
//! Threads: the title functions run on the title's threads; `at_close` on the list threads. The table lock is held for lookups
//! and inserts only.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

/// See the file.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPYBACK").is_some_and(|v| v == "1"))
}

/// Set once every hook is in place: nothing of this module runs before.
static ARMED: AtomicBool = AtomicBool::new(false);

pub(crate) fn armed() -> bool {
    ARMED.load(Relaxed)
}

const ITEM_PITCH_ALIGNMENT: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;

/// Counts since the start: buffers made, refused, released; copies at list closes, their bytes; read Maps answered, left with
/// title memory; item blocks, their copies.
static COUNTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const MADE: usize = 0;
const REFUSED: usize = 1;
const RELEASED: usize = 2;
const COPIES: usize = 3;
const BYTES: usize = 4;
const MAPPED: usize = 5;
const MAP_LEFT: usize = 6;
const ITEMS: usize = 7;
const ITEM_COPIES: usize = 8;

fn add(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// The periodic line.
pub(crate) fn log(frames: f64) {
    if !armed() || frames <= 0.0 {
        return;
    }
    static LAST: Mutex<[u64; 9]> = Mutex::new([0; 9]);
    let ever: [u64; 9] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let per = |i: usize| (ever[i] - last[i]) as f64 / frames;
    tracing::info!(
        "copy-back (VICTORY_COPYBACK): buffers made {} refused {} released {}; per frame copies {:.1} ({:.2} MB), read Maps \
         answered {:.2} left {:.2}, item blocks {:.2} copies {:.2}",
        ever[MADE],
        ever[REFUSED],
        ever[RELEASED],
        per(COPIES),
        per(BYTES) / 1e6,
        per(MAPPED),
        per(MAP_LEFT),
        per(ITEMS),
        per(ITEM_COPIES),
    );
    *last = ever;
}

// ----- Buffers -----

/// A read-back buffer, mapped for its life. Dropped, it goes once no submission in flight uses it.
struct Block {
    buffer: Option<ID3D12Resource>,
    data: usize,
}

impl Block {
    fn make(size: u64) -> Option<Block> {
        if size == 0 || size > isize::MAX as u64 {
            return None;
        }
        let buffer = crate::host::host()?.read_back_buffer(size)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: our read-back buffer, mapped for its life.
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
                return None;
            }
            std::ptr::write_bytes(data.cast::<u8>(), 0, size as usize);
        }
        Some(Block { buffer: Some(buffer), data: data as usize })
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            add(RELEASED, 1);
            crate::host::retire_resource(buffer);
        }
    }
}

/// A texture's buffer, with the host copy it is filled from.
pub(crate) struct Kept {
    block: Block,
    copy: Arc<HostTexture>,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    bytes: u64,
}

struct Item {
    block: Block,
    resource: usize,
    subresource: u32,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

#[derive(Default)]
struct Table {
    by_resource: HashMap<usize, Arc<Kept>>,
    /// By the host copy (`Arc::as_ptr`), as the lists' states name it.
    by_copy: HashMap<usize, Arc<Kept>>,
    /// Made with a host copy already there: owed one copy.
    first: Vec<Arc<Kept>>,
    items: HashMap<usize, Arc<Item>>,
}

static TABLE: LazyLock<RwLock<Table>> = LazyLock::new(RwLock::default);
static ANY: AtomicBool = AtomicBool::new(false);

fn table() -> std::sync::RwLockReadGuard<'static, Table> {
    TABLE.read().unwrap_or_else(|e| e.into_inner())
}

fn table_mut() -> std::sync::RwLockWriteGuard<'static, Table> {
    TABLE.write().unwrap_or_else(|e| e.into_inner())
}

/// Whether any texture has a buffer (one load for every transition otherwise).
pub(crate) fn any() -> bool {
    ANY.load(Acquire)
}

/// The address of texture `resource`'s buffer, made at the first ask.
fn texture_buffer(resource: usize) -> Result<usize, &'static str> {
    if let Some(k) = table().by_resource.get(&resource) {
        return Ok(k.block.data);
    }
    let made = make_kept(resource);
    add(if made.is_ok() { MADE } else { REFUSED }, 1);
    made
}

fn make_kept(resource: usize) -> Result<usize, &'static str> {
    let this = resource as This;
    if !crate::resource::is_resource(this) {
        return Err("not a resource object of the layer's");
    }
    let Some((_, desc)) = crate::resource::texture_memory(this) else {
        return Err("no texture");
    };
    if desc.flags() & 0x2 != 0 || desc.samples() > 1 {
        return Err("a depth or multisampled texture");
    }
    let before = crate::resource::made_copy(this).is_some();
    let copy = crate::resource::host_copy(this).ok_or("no host copy")?;
    let host = crate::host::host().ok_or("no host")?;
    // SAFETY: a live texture.
    let d = unsafe { copy.texture.GetDesc() };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut total) = (0u32, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe { host.device.GetCopyableFootprints(&d, 0, 1, 0, Some(&raw mut footprint), Some(&raw mut rows), None, Some(&raw mut total)) };
    let total = footprint_bytes(&footprint, rows, total).ok_or("no copyable footprint")?;
    // The title's readers find texels in its own plain layout: the buffer's rows must be at the same pitch.
    let console = crate::resource::texture_layout(&desc).and_then(|t| {
        let plane = t.planes.first()?;
        let mip = plane.layout.mips.first()?;
        Some((plane.layout.desc.swizzle.0 == 0, u64::from(mip.pitch) * u64::from(plane.layout.desc.element_bytes)))
    });
    if console != Some((true, u64::from(footprint.Footprint.RowPitch))) {
        tracing::warn!(
            ?desc,
            ?console,
            buffer = footprint.Footprint.RowPitch,
            id = "E-GPU-COPYBACK-PITCH",
            "copy-back: a texture the CPU reads is not plain with rows at its buffer's pitch: its readers find texels elsewhere"
        );
    }
    let block = Block::make(total).ok_or("no read-back buffer")?;
    let k = Arc::new(Kept { block, copy: copy.clone(), footprint, bytes: total });
    let mut t = table_mut();
    if let Some(other) = t.by_resource.get(&resource) {
        return Ok(other.block.data);
    }
    let data = k.block.data;
    t.by_resource.insert(resource, k.clone());
    t.by_copy.insert(Arc::as_ptr(&copy) as usize, k.clone());
    if before {
        t.first.push(k);
    }
    // Publish the first entry before list threads use the lock-free shortcut.
    ANY.store(true, Release);
    Ok(data)
}

/// The title released `resource`.
pub(crate) fn forget(resource: usize) {
    if !any() || !table().by_resource.contains_key(&resource) {
        return;
    }
    let mut t = table_mut();
    if let Some(k) = t.by_resource.remove(&resource) {
        let key = Arc::as_ptr(&k.copy) as usize;
        t.by_copy.remove(&key);
        t.first.retain(|f| !Arc::ptr_eq(f, &k));
    }
}

/// As a list closes: the copies it owes into buffers, of the textures it wrote (`wrote`, host copies by address) and of those
/// asked for since the last list closed.
pub(crate) fn at_close<S: std::hash::BuildHasher>(list: &HostList, wrote: HashSet<usize, S>) {
    if !any() {
        return;
    }
    let mut work: Vec<Arc<Kept>> = {
        let t = table();
        wrote.iter().filter_map(|k| t.by_copy.get(k).cloned()).collect()
    };
    if !table().first.is_empty() {
        for k in std::mem::take(&mut table_mut().first) {
            if !work.iter().any(|w| Arc::ptr_eq(w, &k)) {
                work.push(k);
            }
        }
    }
    for k in work {
        let Some(buffer) = k.block.buffer.clone() else { continue };
        list.copy_into_buffer(&k.copy, 0, &buffer, k.footprint);
        list.hold_copy_back(k.clone());
        add(COPIES, 1);
        add(BYTES, k.bytes);
    }
}

// ----- Read Maps -----

/// A Map of `resource` with out pointer `out`: the buffer's address if this is a read lock of a texture the host writes.
///
/// The title's texture lock passes itself as the out pointer; +0x30 is its texture object, whose +0x20 is this resource, and
/// +0x3C its mode (1: read). Worked out by the fork from the title's lock function.
pub(crate) fn mapped(resource: This, read: *const std::ffi::c_void, out: *mut *mut u8) -> Option<*mut u8> {
    let mut lock = [0u8; 64];
    if !armed() || out.is_null() || !crate::host::read_into(out.cast_const().cast(), &mut lock) {
        return None;
    }
    let object = usize::from_le_bytes(lock[0x30..0x38].try_into().ok()?);
    let mut d3d = [0u8; 8];
    if object == 0
        || !crate::host::read_into(object.wrapping_add(0x20) as *const u8, &mut d3d)
        || usize::from_le_bytes(d3d) != resource as usize
        || lock[0x3C] != 1
        || crate::resource::texture_memory(resource).is_none()
        || (crate::resource::title_fills(resource) && !crate::texture::host_wrote(resource as usize))
    {
        return None;
    }
    // The title adds the read range's start to the answer; a buffer holds subresource 0 at its start only.
    let mut begin = [0u8; 8];
    if !read.is_null() && crate::host::read_into(read.cast(), &mut begin) && usize::from_le_bytes(begin) != 0 {
        add(MAP_LEFT, 1);
        return None;
    }
    match texture_buffer(resource as usize) {
        Ok(address) => {
            add(MAPPED, 1);
            Some(address as *mut u8)
        }
        Err(why) => {
            add(MAP_LEFT, 1);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(why, id = "E-GPU-COPYBACK-MAP", "copy-back: a read Map left with title memory"));
            None
        }
    }
}

// ----- The title's functions -----

/// The title functions the replacements call and the globals they read, as addresses (the title folder, `copyback.*`).
#[derive(Clone, Copy, Default)]
pub struct Title {
    pub bits_per_element: usize,
    pub uav_target_create: usize,
    pub uav_target_create_square: usize,
    pub query_item_buffer: usize,
    pub fills: [usize; 3],
    pub free: usize,
    pub cmdlist_begin: usize,
    pub item_getter: usize,
    pub region_map_layout: usize,
    pub views: [usize; 3],
    pub query_sampler: usize,
    pub query_scale: usize,
    pub context_list: usize,
    pub context_begin: usize,
}

static TITLE: OnceLock<Title> = OnceLock::new();
/// The functions as they were, for the hooks that keep them.
pub static COPY_FROM_TEXTURE: AtomicUsize = AtomicUsize::new(0);
pub static FREE_COPY_DEST: AtomicUsize = AtomicUsize::new(0);
pub static READBACK_DEST: AtomicUsize = AtomicUsize::new(0);
/// For the replacements that run nothing of the title's own.
pub static UNUSED: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

fn title() -> &'static Title {
    TITLE.get().expect("set before the hooks are placed")
}

/// The addresses the replacements use. Before the title runs.
pub fn set_title(t: Title) {
    let _ = TITLE.set(t);
}

/// Every hook is placed.
pub fn arm() {
    ARMED.store(true, Relaxed);
}

/// The hooks in the order the app places them, with their title-facts keys.
pub fn hooks() -> [(&'static str, usize, &'static AtomicUsize); 8] {
    [
        ("copyback.query_item_create", query_item_create as *const () as usize, &UNUSED[0]),
        ("copyback.view_init", view_init as *const () as usize, &UNUSED[1]),
        ("copyback.views_setup", views_setup as *const () as usize, &UNUSED[2]),
        ("copyback.target_create", target_create as *const () as usize, &UNUSED[3]),
        ("copyback.targets_clear", targets_clear as *const () as usize, &UNUSED[4]),
        ("copyback.copy_from_texture", copy_from_texture as *const () as usize, &COPY_FROM_TEXTURE),
        ("copyback.free_copy_dest", free_copy_dest as *const () as usize, &FREE_COPY_DEST),
        ("copyback.readback_dest", readback_dest as *const () as usize, &READBACK_DEST),
    ]
}

/// The query step's call that takes the query target's address.
pub fn query_read_hook() -> usize {
    query_target as *const () as usize
}

/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's.
    unsafe { (at as *const T).read_unaligned() }
}

/// # Safety
/// `at` is writable for `T`.
unsafe fn put<T>(at: usize, value: T) {
    // SAFETY: the caller's.
    unsafe { (at as *mut T).write_unaligned(value) }
}

/// There is no memory of the title's behind these addresses to fall back on.
fn stop(why: &str) -> ! {
    tracing::error!(id = "E-GPU-COPYBACK-STOP", why, "copy-back: the title cannot be given what its CPU reads; stopping (unset VICTORY_COPYBACK)");
    std::process::abort()
}

fn buffer_of(resource: usize) -> u64 {
    match texture_buffer(resource) {
        Ok(address) => address as u64,
        Err(why) => stop(why),
    }
}

/// A region map's CPU view: +0 the render target, +8 the texture's buffer, +0x10 bytes a texel, +0x14 and +0x18 the level's size.
extern "system" fn view_init(view: u64, rtgt: u64, _c: u64) -> u64 {
    let t = title();
    let (view, rtgt) = (view as usize, rtgt as usize);
    if rtgt == 0 {
        return 0;
    }
    // SAFETY: the title's view, target and texture, as the function replaced read and wrote them.
    unsafe {
        let bits: extern "system" fn(u64) -> u64 = std::mem::transmute(t.bits_per_element);
        let texture = get::<usize>(rtgt + 8);
        put::<u64>(view, rtgt as u64);
        put::<u32>(view + 0x10, bits(u64::from(get::<u8>(texture + 0x3F))) as u32 >> 3);
        let level = (get::<u8>(rtgt + 0x12) >> 1) & 0xF;
        put::<u32>(view + 0x14, (u32::from(get::<u16>(texture + 0x38)) >> level).max(1));
        put::<u32>(view + 0x18, (u32::from(get::<u16>(texture + 0x3A)) >> level).max(1));
        let address = buffer_of(get::<usize>(texture + 0x20));
        put::<u64>(view + 8, address);
        address
    }
}

/// The water query's CPU views: three sampler views filled, then each view's current and previous region maps' addresses.
extern "system" fn views_setup(query: u64, slots: u64, a: f32, b: f32, c: f32) -> u64 {
    let t = title();
    let (query, slots) = (query as usize, slots as usize);
    // SAFETY: the title's functions of no argument, its globals, query and slot views, as the function replaced used them.
    unsafe {
        let mut ok = true;
        for (fill, view) in t.fills.iter().zip(t.views) {
            let f: extern "system" fn() -> u64 = std::mem::transmute(*fill);
            f();
            ok &= get::<u64>(view) != 0;
        }
        put::<u32>(query + 0xC, 3);
        let mut k = 0usize;
        loop {
            if !ok || get::<u32>(slots + 8 + 16 * k) == 0 {
                return 0;
            }
            let previous = get::<usize>(slots + 0x68 + 8 * k);
            let current = get::<usize>(slots + 0x50 + 8 * k);
            if current == 0 || previous == 0 {
                return 0;
            }
            let at = query + 32 * k;
            let texture = get::<usize>(get::<usize>(current + 0x10) + 8);
            if texture != 0 {
                put::<u64>(at + 0x28, get::<u64>(t.region_map_layout));
                put::<u64>(at + 0x20, u64::from(get::<u16>(texture + 0x3A)) << 32 | u64::from(get::<u16>(texture + 0x38)));
                let mut address = get::<u64>(current + 0x18);
                if address == 0 {
                    address = buffer_of(get::<usize>(texture + 0x20));
                }
                put::<u64>(at + 0x18, address);
            }
            let texture = get::<usize>(get::<usize>(previous + 0x10) + 8);
            let address = if texture == 0 {
                get::<u64>(at + 0x78)
            } else {
                put::<u64>(at + 0x88, get::<u64>(t.region_map_layout));
                put::<u64>(at + 0x80, u64::from(get::<u16>(texture + 0x3A)) << 32 | u64::from(get::<u16>(texture + 0x38)));
                let mut address = get::<u64>(previous + 0x18);
                if address == 0 {
                    address = buffer_of(get::<usize>(texture + 0x20));
                }
                put::<u64>(at + 0x78, address);
                address
            };
            ok = address != 0 && get::<u64>(at + 0x18) != 0;
            k += 1;
            if k >= get::<u32>(query + 0xC) as usize {
                break;
            }
        }
        if ok {
            put::<f32>(query + 4, a);
            put::<f32>(query + 8, b);
            put::<f32>(query, c);
            put::<u64>(query + 0xD0, t.query_sampler as u64);
            put::<f32>(query + 0xD8, get::<f32>(t.query_scale));
        }
        u64::from(ok)
    }
}

/// A water set target made, its CPU pointer (+0x10) the texture's buffer unless it has one.
extern "system" fn target_create(object: u64, format: u64, width: u64, height: u64, cpu: u64) -> u64 {
    let t = title();
    // SAFETY: the title's function of seven arguments, passed on as the title passes them; then its object and texture.
    unsafe {
        let f: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = std::mem::transmute(t.uav_target_create);
        f(object, format, width, height, 0, cpu & 0xFF, 0);
        let object = object as usize;
        if get::<u64>(object + 0x10) == 0 {
            let texture = get::<usize>(get::<usize>(object) + 8);
            put::<u64>(object + 0x10, buffer_of(get::<usize>(texture + 0x20)));
        }
    }
    0
}

/// The title zeroes set A's targets through their CPU pointers: a buffer is zeros until its first copy.
extern "system" fn targets_clear() -> u64 {
    0
}

/// A water query item as the title makes it, with its target's buffer made now, so every dispatch into it is copied.
extern "system" fn query_item_create(item: u64, layout: u64) -> u64 {
    let t = title();
    let at = item as usize;
    // SAFETY: the title's item in its making; its functions of two and five arguments.
    unsafe {
        put::<u32>(at + 0x38, 0);
        put::<u32>(at + 0x30, 2);
        let buffer: extern "system" fn(u64, u64) -> u64 = std::mem::transmute(t.query_item_buffer);
        buffer(item, layout);
        buffer(item + 0x18, layout);
        let create: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = std::mem::transmute(t.uav_target_create_square);
        create(item + 0x278, 0x32, 0x40, 0, 0);
        let texture = get::<usize>(get::<usize>(at + 0x278) + 8);
        put::<u64>(at + 0x288, texture as u64);
        buffer_of(get::<usize>(texture + 0x20));
        texture as u64
    }
}

/// In place of the query step's call for the target's address (memory, resource).
extern "system" fn query_target(_memory: u64, resource: u64) -> u64 {
    buffer_of(resource as usize)
}

// ----- Readback items -----

/// Whether the card writes texture `resource`: ours, with console memory, neither depth nor multisampled, written by the
/// host, with a host copy.
fn card_written(resource: usize) -> bool {
    let this = resource as This;
    crate::resource::is_resource(this)
        && crate::resource::texture_memory(this).is_some_and(|(_, d)| d.flags() & 0x2 == 0 && d.samples() <= 1)
        && (!crate::resource::title_fills(this) || crate::texture::host_wrote(resource))
        && crate::resource::host_copy(this).is_some()
}

/// Reject invalid levels before they can alias a different array slice.
/// A 3D subresource denotes the entire mip, as in the existing path.
fn item_subresource(desc: &D3D12_RESOURCE_DESC, level: u32, slice: u32) -> Option<u32> {
    let mips = u32::from(desc.MipLevels).max(1);
    if level >= mips {
        return None;
    }
    match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Some(level),
        D3D12_RESOURCE_DIMENSION_TEXTURE1D | D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
            if slice >= u32::from(desc.DepthOrArraySize).max(1) {
                return None;
            }
            slice.checked_mul(mips)?.checked_add(level)
        }
        _ => None,
    }
}

/// Upstream #5681: D3D12's failed-footprint sentinels are not byte counts.
/// Include the complete last pitched row and the footprint's starting offset.
fn footprint_bytes(footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, total: u64) -> Option<u64> {
    let f = &footprint.Footprint;
    if total == 0 || total == u64::MAX || footprint.Offset == u64::MAX
        || f.RowPitch == 0 || f.RowPitch == u32::MAX || f.Depth == 0 || f.Depth == u32::MAX
        || rows == 0 || rows == u32::MAX
    {
        return None;
    }
    let end = u64::from(f.RowPitch).checked_mul(u64::from(rows))?
        .checked_mul(u64::from(f.Depth))?.checked_add(footprint.Offset)?;
    let bytes = total.max(end);
    (bytes <= isize::MAX as u64).then_some(bytes)
}

fn item_pitch(footprint: &mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, total: u64, pitch: u32) -> Option<u64> {
    if pitch < footprint.Footprint.RowPitch || !pitch.is_multiple_of(ITEM_PITCH_ALIGNMENT) {
        return None;
    }
    let mut candidate = *footprint;
    candidate.Footprint.RowPitch = pitch;
    let bytes = footprint_bytes(&candidate, rows, total)?;
    *footprint = candidate;
    Some(bytes)
}

/// A block for an item of `level` and `slice` of `resource`, rows at the item's `pitch`, at least `size` bytes.
fn item_block(resource: usize, level: u32, slice: u32, pitch: u32, size: u64) -> Result<usize, &'static str> {
    let copy = crate::resource::host_copy(resource as This).ok_or("no host copy")?;
    let host = crate::host::host().ok_or("no host")?;
    // SAFETY: a live texture.
    let d = unsafe { copy.texture.GetDesc() };
    let subresource = item_subresource(&d, level, slice).ok_or("readback item subresource is out of range")?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut total) = (0u32, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe { host.device.GetCopyableFootprints(&d, subresource, 1, 0, Some(&raw mut footprint), Some(&raw mut rows), None, Some(&raw mut total)) };
    let host_bytes = footprint_bytes(&footprint, rows, total).ok_or("no copyable footprint of the item's level")?;
    let bytes = item_pitch(&mut footprint, rows, total, pitch).unwrap_or(host_bytes);
    let block = Block::make(bytes.max(size)).ok_or("no read-back buffer")?;
    let data = block.data;
    add(ITEMS, 1);
    table_mut().items.insert(data, Arc::new(Item { block, resource, subresource, footprint }));
    Ok(data)
}

/// The title sizes a readback item and says where the CPU reads it. After the title's own: an item over a card-written texture
/// reads a block of ours, through the layout of its description in the plain layout.
///
/// The item: +8 its description (14 bytes), +0x18 the CPU's source, +0x24 the size, +0x30 the texture, +0x38 the getter,
/// +0x40 level, +0x44 slice, +0x48 kind, +0x50 the copy's destination, +0x58 row pitch.
extern "system" fn readback_dest(item: u64) -> u64 {
    // SAFETY: the title's function as it was, with its argument.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(READBACK_DEST.load(std::sync::atomic::Ordering::Acquire)) };
    let result = original(item);
    let t = title();
    let item = item as usize;
    // SAFETY: the item the title passed and its texture, alive for the call; the getter's block as the title's function
    // builds it; the layout's methods; the old getter's deleting destructor (slot 0).
    unsafe {
        let texture = get::<usize>(item + 0x30);
        let resource = get::<usize>(texture + 0x20);
        if !card_written(resource) {
            return result;
        }
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        std::ptr::copy_nonoverlapping((item + 8) as *const u8, b, 14);
        b.add(8).write(0);
        b.add(0xC).write(b.add(0xC).read() & !0x10);
        b.add(0xE).write(get::<u8>(texture + 0x10) & 3);
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(get::<u16>(texture + 0xE)));
        b.add(0x1C).write(get::<u8>(item + 0x48));
        let getter: extern "system" fn(*mut u8) -> usize = std::mem::transmute(t.item_getter);
        let layout = getter(b);
        if layout == 0 {
            return result;
        }
        let old = get::<usize>(item + 0x38);
        put::<usize>(item + 0x38, layout);
        if old != 0 {
            let delete: extern "system" fn(usize, u32) = std::mem::transmute(get::<usize>(get::<usize>(old)));
            delete(old, 1);
        }
        let size: extern "system" fn(usize) -> u64 = std::mem::transmute(get::<usize>(get::<usize>(layout) + 56));
        let size = size(layout) & 0xFFFF_FFFF;
        let level = get::<u32>(item + 0x40);
        let slice = get::<u32>(item + 0x44);
        let pitch = get::<u32>(item + 0x58);
        let data = match item_block(resource, level, slice, pitch, size) {
            Ok(data) => data as u64,
            Err(why) => stop(why),
        };
        let theirs = get::<u64>(item + 0x50);
        if theirs != 0 {
            let free: extern "system" fn(u64) -> u64 = std::mem::transmute(t.free);
            free(theirs);
        }
        put::<u64>(item + 0x50, data);
        put::<u64>(item + 0x18, data);
        put::<u32>(item + 0x24, size as u32);
        size
    }
}

/// The title records a readback item's copy: into a block of ours, the texture's level, at this place of the title's list.
extern "system" fn copy_from_texture(context: u64, item: u64) -> u64 {
    // SAFETY: the item's destination field.
    let destination = unsafe { get::<u64>(item as usize + 0x50) } as usize;
    let found = if destination != 0 { table().items.get(&destination).cloned() } else { None };
    let Some(b) = found else {
        // SAFETY: the title's function as it was, with its arguments.
        let original: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(COPY_FROM_TEXTURE.load(std::sync::atomic::Ordering::Acquire)) };
        return original(context, item);
    };
    let t = title();
    let context = context as usize;
    // SAFETY: the title's context and its list, begun by its own function if there is none.
    let list = unsafe {
        let mut list = get::<usize>(context + t.context_list);
        if list == 0 {
            let begin: extern "system" fn(usize) -> u64 = std::mem::transmute(t.cmdlist_begin);
            begin(context + t.context_begin);
            list = get::<usize>(context + t.context_list);
        }
        list
    };
    let work = move |host: &HostList| {
        if let (Some(copy), Some(buffer)) = (crate::resource::host_copy(b.resource as This), b.block.buffer.clone()) {
            host.copy_into_buffer(&copy, b.subresource, &buffer, b.footprint);
            host.hold_item(b);
            add(ITEM_COPIES, 1);
        }
        false
    };
    crate::list::external(list as This, Box::new(work));
    0
}

/// The title frees an item's copy destination.
extern "system" fn free_copy_dest(item: u64) -> u64 {
    // SAFETY: the item's destination field.
    let destination = unsafe { get::<u64>(item as usize + 0x50) } as usize;
    if destination != 0 && table_mut().items.remove(&destination).is_some() {
        // SAFETY: as above.
        unsafe { put::<u64>(item as usize + 0x50, 0) };
        return 0;
    }
    // SAFETY: the title's function as it was, with its argument.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(FREE_COPY_DEST.load(std::sync::atomic::Ordering::Acquire)) };
    original(item)
}

/// What a list holds until it is reset, for the buffers it copies into.
#[derive(Default)]
pub(crate) struct Held {
    pub(crate) kept: Vec<Arc<Kept>>,
    items: Vec<Arc<dyn std::any::Any + Send + Sync>>,
}

impl Held {
    pub(crate) fn item(&mut self, item: Arc<dyn std::any::Any + Send + Sync>) {
        self.items.push(item);
    }
}

/// A copy of `texture`'s subresource into `buffer` at `footprint`.
pub(crate) fn record(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    subresource: u32,
    buffer: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let to = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    };
    let from = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
    };
    // SAFETY: an open list; the texture is in the copy-source state and the buffer holds the footprint.
    unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
}

#[cfg(test)]
mod footprint_tests {
    use super::*;

    #[test]
    fn rejects_mip_slice_aliases_and_overflow() {
        let mut d = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, MipLevels: 4, DepthOrArraySize: 3, ..Default::default() };
        assert_eq!(item_subresource(&d, 3, 2), Some(11));
        assert_eq!(item_subresource(&d, 4, 0), None);
        assert_eq!(item_subresource(&d, 0, 3), None);
        assert_eq!(item_subresource(&d, 0, u32::MAX), None);
        d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        assert_eq!(item_subresource(&d, 3, 2), Some(3));
        assert_eq!(item_subresource(&d, 4, 0), None);
        d.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        assert_eq!(item_subresource(&d, 0, 0), None);
    }

    #[test]
    fn validates_padded_footprint_before_replacing_pitch() {
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 512,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: 256, Depth: 2, ..Default::default() },
        };
        assert_eq!(footprint_bytes(&f, 3, 1700), Some(2048));
        assert_eq!(footprint_bytes(&f, 3, u64::MAX), None);
        assert_eq!(footprint_bytes(&f, u32::MAX, 1700), None);
        assert_eq!(footprint_bytes(&f, 0, 1700), None);
        assert_eq!(item_pitch(&mut f, 3, 1700, 511), None);
        assert_eq!(f.Footprint.RowPitch, 256);
        assert_eq!(item_pitch(&mut f, 3, 1700, 512), Some(3584));
        assert_eq!(f.Footprint.RowPitch, 512);
        f.Footprint.Depth = u32::MAX;
        assert_eq!(footprint_bytes(&f, 3, 1700), None);
    }
}
