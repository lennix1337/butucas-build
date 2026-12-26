//! Ported from the fork CNF-Larp by recklessfish. `VICTORY_PIECES=1` (off without it, read once; it needs
//! `VICTORY_STREAM_PAGER=1`). The card's side is `victory_gpu::pieces`.
//!
//! The title's functions that give a buffer object its GPU address or read
//! one, replaced whole at their boundary, the title's lines in the title's
//! order, with a piece of the layer's buffers where the title had the
//! buffer's memory (`victory_gpu::pieces`, whose comment says what a piece
//! is, when it is made, filled and released).
//!
//! On the console a buffer's memory is the GPU's too, and the title gives
//! the GPU a buffer's memory address moved from its CPU window to its GPU
//! window. Here a buffer whose memory lies in the streaming arena is read
//! by the card in a piece, at the piece's address:
//! - `gbuf_create_resource` (the one writer of +0x18 and +0x38 for created
//!   and placed buffers): +0x38 is the piece's address for memory in the
//!   arena, the memory's own otherwise; given a piece's address as the
//!   memory (the compute graph's constants, below), +0x18 is the piece's
//!   system copy. The resource object, a constant-view record (bind & 4)
//!   and every view the title's callers make are made from +0x38.
//! - `gctx_set_root_srv`, `cctx_set_root_srv`: the address stored as given
//!   (no window move), with its size.
//! - The thirteen loads of +0x18 that feed the two setters read +0x38
//!   (title facts `pieces.load.*`): each is followed by a compare with the
//!   context's stored address through the same register, and the size the
//!   site passes is the buffer's count x stride.
//! - `xmem_bvh_title_geometry_from_drawable_q`: the vertex buffer, index
//!   buffer and packed index object are taken from +0x38.
//! - `gbuf_uav_alias_slot_create_q`: the new buffer's memory is the source
//!   object's piece (found by object), in place of its +0x18.
//! - `tex_lock`: a buffer with no resource object is pointed at +0x18 (with
//!   the offset the title adds), not at +0x38 moved back. Its texture and
//!   format-44 paths keep the title's window tests.
//!
//! Besides the fork's six: `gbuf_release` ends a piece with its buffer object, and the three functions that fill a
//! vertex copy send its bytes up again (the fork places these from its write-combined heap and streamed-chunk hooks).
//!
//! Every place is a title fact and is compared first: any that differs leaves nothing written. A failure after the
//! first write stops the run: half of these would bind a piece's address where the title reads memory, or memory
//! where a piece is. The write-combined heap and root-view size modules of the fork are not in this layer, so
//! their events are not told.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use victory_core::title;
use victory_loader::title_detour::{entry, matches, present, rewrite};

/// Title functions the replacements call, by offset in the image (`pieces.call.<name>`).
struct Calls {
    alloc_gpu_memory: usize,
    free_gpu_memory: usize,
    wants_d3d_resource: usize,
    check_hresult: usize,
    view_pool_alloc: usize,
    transient_page_release: usize,
    plane_layout: usize,
    bits_per_element: usize,
    new_rw: usize,
    alias_make_views: usize,
    alias_views_release: usize,
    buffer_release: usize,
}

/// Title globals the replacements read (`pieces.global.<name>`; the windows are the pager's facts).
struct Globals {
    device: usize,
    device_main: usize,
    resource_iid: usize,
    buffer_desc: usize,
    window_a: usize,
    window_size: usize,
    window_b: usize,
    placed_vtable: usize,
    vertex_vtable: usize,
}

/// The build's facts and where the image is. The `*_at` are offsets in the recording contexts (`pieces.at.<name>`).
struct Table {
    calls: Calls,
    globals: Globals,
    graphics_address_at: usize,
    graphics_size_at: usize,
    graphics_dirty_at: usize,
    graphics_page_at: usize,
    compute_address_at: usize,
    compute_size_at: usize,
    compute_dirty_at: usize,
}

struct At {
    p: Table,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("set before the replacements are placed")
}

/// The functions run as they were: `gbuf_release` and the vertex copies' fills.
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
static FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// A value of `T` at `at` (title memory, any alignment).
///
/// # Safety
/// `at` is readable for `T`.
unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: caller guarantees `at` is readable for `T`.
    unsafe { (at as *const T).read_unaligned() }
}

/// # Safety
/// `at` is writable for `T`.
unsafe fn put<T>(at: usize, value: T) {
    // SAFETY: caller guarantees `at` is writable for `T`.
    unsafe { (at as *mut T).write_unaligned(value) }
}

impl At {
    fn f(&self, rva: usize) -> usize {
        self.base + rva
    }
    /// A title global's value.
    fn global(&self, rva: usize) -> u64 {
        // SAFETY: a global of the title's image, eight bytes.
        unsafe { get::<u64>(self.base + rva) }
    }
    /// The pager's windows: A's base, their size, B's base.
    fn windows(&self) -> (u64, u64, u64) {
        let g = &self.p.globals;
        (self.global(g.window_a), self.global(g.window_size), self.global(g.window_b))
    }
    /// `x` moved from window B to window A where it lies in B, as the title's
    /// texture paths of `tex_lock` move it.
    fn b_to_a(&self, x: u64) -> u64 {
        let (a, size, b) = self.windows();
        if x >= b && x < b.wrapping_add(size) { x - b + a } else { x }
    }
    /// `rdev_check_hresult_fatal_q(hr)`.
    fn check(&self, hr: i32) {
        // SAFETY: the title's function of one argument.
        let f: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(self.f(self.p.calls.check_hresult)) };
        f(hr as u32 as u64);
    }
}

/// In place of `gbuf_create_resource(buf, init) -> byte`.
///
/// The buffer (`rage_gpu_buffer`): +8 the count (dword), +0xC the stride
/// (low 12 bits), +0xE the bind, +0x10 mem_flags (cpu_kind bits 0-1, owned
/// bit 2, gpu_kind bits 3-4), +0x18 the memory, +0x20 the resource object,
/// +0x38 the GPU address or record. `init` (`rage_buffer_init_data`): +0 a
/// source, +8 its bytes, +0x10 memory to make the buffer at.
extern "system" fn create(buf: usize, init: usize) -> u64 {
    // SAFETY: the buffer the title passed, alive for this call, and its initial data if not null.
    let result = u64::from(unsafe { create_buffer(buf, init) });
    // SAFETY: the same certified creation return boundary, with a live object.
    unsafe { victory_loader::ownership_observer::created(buf as *mut u8, init as *const u8, result) };
    result
}

/// Return the requested allocation extent and the title's resource extent.
/// The allocator receives the unrounded size, even when a view is rounded.
/// Initial bytes are copied only when we allocate memory, never for a
/// caller-supplied address. Check before allocating or publishing a piece.
fn buffer_extent(count: u32, stride: u16, bind: u16, initial_bytes: Option<u64>) -> Option<(u32, u32)> {
    let size = count.checked_mul(u32::from(stride & 0xFFF))?;
    let rounded = if bind & 7 != 0 { size.checked_add(15)? & !15 } else { size };
    if initial_bytes.is_some_and(|n| n > u64::from(size)) {
        return None;
    }
    Some((size, rounded))
}

/// The title's `gbuf_create_resource`, with the GPU address taken from
/// where it is (a piece's for memory in the arena).
///
/// # Safety
/// `buf` is a live buffer object; `init` null or its initial data.
unsafe fn create_buffer(buf: usize, init: usize) -> bool {
    let a = at();
    let c = &a.p.calls;
    // SAFETY: by the contract, throughout.
    unsafe {
        let bind = get::<u16>(buf + 0xE);
        let supplied = if init == 0 { 0 } else { get::<u64>(init + 0x10) };
        let source = if supplied == 0 && init != 0 { get::<u64>(init) } else { 0 };
        let initial_bytes = if source != 0 {
            Some(get::<u64>(init + 8))
        } else {
            None
        };
        let Some((size, rounded)) = buffer_extent(get::<u32>(buf + 8), get::<u16>(buf + 0xC), bind, initial_bytes) else {
            return false;
        };
        // The description (64 bytes, as the title lays it out): a buffer of
        // `rounded` bytes, one high, deep and mip; the format, samples and
        // layout from the title's qword (twice); its flags from the bind
        // (0x80 unordered access, 0x10 the console's 0x20000).
        let mut desc = [0u8; 64];
        desc[0..4].copy_from_slice(&1u32.to_le_bytes());
        desc[16..24].copy_from_slice(&u64::from(rounded).to_le_bytes());
        desc[24..32].copy_from_slice(&0x1_0001_0000_0001u64.to_le_bytes());
        let shape = a.global(a.p.globals.buffer_desc);
        desc[32..40].copy_from_slice(&shape.to_le_bytes());
        desc[40..48].copy_from_slice(&shape.to_le_bytes());
        let flags = ((u32::from(bind) >> 5) | (u32::from(bind) << 13)) & 0x20004;
        desc[48..52].copy_from_slice(&flags.to_le_bytes());
        let memory = if supplied == 0 {
            let mem_flags = get::<u8>(buf + 0x10);
            // SAFETY: the title's allocator, four integer arguments.
            let alloc: extern "system" fn(u64, u64, u64, u64) -> u64 = std::mem::transmute(a.f(c.alloc_gpu_memory));
            let memory = alloc(u64::from(mem_flags >> 3 & 3), u64::from(mem_flags & 3), u64::from(size), 16);
            if memory == 0 {
                return false;
            }
            put::<u8>(buf + 0x10, get::<u8>(buf + 0x10) | 4);
            if let Some(n) = initial_bytes {
                std::ptr::copy_nonoverlapping(source as *const u8, memory as *mut u8, n as usize);
            }
            memory
        } else {
            supplied
        };
        // Where the GPU reads the bytes, and where the CPU has them.
        let mut piece = None;
        let (gpu, system) = if victory_gpu::pieces::holds(memory, 1) {
            (memory, victory_gpu::pieces::system(memory).unwrap_or(memory))
        } else {
            piece = victory_gpu::pieces::make(buf, get::<usize>(buf), memory as usize, size as usize, bind);
            (piece.unwrap_or(memory), memory)
        };
        // SAFETY: the title's test, one argument.
        let wants: extern "system" fn(usize) -> u64 = std::mem::transmute(a.f(c.wants_d3d_resource));
        if wants(buf) & 0xff != 0 {
            let device = a.global(a.p.globals.device) as usize;
            // SAFETY: the title's device object; its method +0x428 makes a
            // resource at an address (device, address, description,
            // layout, clear value, interface, out).
            let make: extern "system" fn(usize, u64, *const u8, u32, usize, usize, usize) -> i32 =
                std::mem::transmute(get::<usize>(get::<usize>(device) + 0x428));
            let hr = make(device, gpu, desc.as_ptr(), u32::MAX, 0, a.f(a.p.globals.resource_iid), buf + 0x20);
            a.check(hr);
            if hr < 0 {
                let mem_flags = get::<u16>(buf + 0x10);
                if mem_flags & 4 != 0 {
                    // SAFETY: the title's free, two arguments.
                    let free: extern "system" fn(u64, u64) -> u64 = std::mem::transmute(a.f(c.free_gpu_memory));
                    free(u64::from(mem_flags & 3), memory);
                }
                if let Some(piece) = piece {
                    victory_gpu::pieces::unmade(piece);
                }
                return false;
            }
        } else {
            put::<u64>(buf + 0x20, 0);
        }
        put::<u64>(buf + 0x18, system);
        put::<u64>(buf + 0x38, gpu);
        if bind & 4 != 0 {
            let mut slot = [0u64; 7];
            // SAFETY: the title's pool, one argument (room for its result).
            let alloc: extern "system" fn(*mut u64) -> u64 = std::mem::transmute(a.f(c.view_pool_alloc));
            alloc(slot.as_mut_ptr());
            let record = slot[0];
            put::<u64>(buf + 0x38, record);
            let main = a.global(a.p.globals.device_main) as usize;
            if get::<u8>(main + 0x18) != 0 {
                let view: [u64; 2] = [gpu, u64::from(rounded)];
                // SAFETY: the title's main device; its method +0x88 writes a
                // constant view of {address, size} into the record.
                let write: extern "system" fn(usize, *const u64, u64) -> u64 =
                    std::mem::transmute(get::<usize>(get::<usize>(main) + 0x88));
                write(main, view.as_ptr(), record);
            } else {
                put::<u64>(record as usize, gpu.wrapping_add(1 << 52));
                put::<u64>(record as usize + 8, ((u64::from(rounded) + 15) >> 4) | 0x2_403C_0000_0000);
            }
        }
        true
    }
}

/// In place of `gctx_set_root_srv(context, address, size) -> size`: the
/// context's transient page reference let go, then the address stored as
/// given and its size (a dword), the view marked dirty.
extern "system" fn graphics_root_view(context: usize, address: u64, size: u64) -> u64 {
    let a = at();
    let p = &a.p;
    // SAFETY: the title's recording context, alive for this call.
    unsafe {
        let page = get::<u64>(context + p.graphics_page_at);
        put::<u64>(context + p.graphics_page_at, 0);
        if page != 0 {
            // SAFETY: the title's function, two arguments.
            let release: extern "system" fn(usize, u64) -> u64 =
                std::mem::transmute(a.f(p.calls.transient_page_release));
            release(context, page);
        }
        let size = u64::from(size as u32);
        put::<u64>(context + p.graphics_address_at, address);
        put::<u64>(context + p.graphics_size_at, size);
        put::<u8>(context + p.graphics_dirty_at, get::<u8>(context + p.graphics_dirty_at) | 0x10);
        size
    }
}

/// In place of `cctx_set_root_srv(context, address, size) -> size`.
extern "system" fn compute_root_view(context: usize, address: u64, size: u64) -> u64 {
    let p = &at().p;
    // SAFETY: the title's recording context, alive for this call.
    unsafe {
        let size = u64::from(size as u32);
        put::<u64>(context + p.compute_address_at, address);
        put::<u64>(context + p.compute_size_at, size);
        put::<u8>(context + p.compute_dirty_at, get::<u8>(context + p.compute_dirty_at) | 0x10);
        size
    }
}

/// In place of `xmem_bvh_title_geometry_from_drawable_q(out, geometry,
/// opaque, own_format)`: the 48-byte geometry `out` from the drawable's
/// `geometry` (+8 the vertex buffer, whose +0x40 is its format; +0x10 the
/// index buffer; +0x40 the packed index object, if any, whose +0 is a
/// buffer and +0xA its dword index count in the low 23 bits, in
/// triangles).
extern "system" fn bvh_geometry(out: usize, geometry: usize, opaque: u64, own_format: u64) -> u64 {
    // SAFETY: the title's objects, alive for this call.
    unsafe {
        let packed = get::<usize>(geometry + 0x40);
        let vb = get::<usize>(geometry + 8);
        let ib = get::<usize>(geometry + 0x10);
        let indices = if packed != 0 { (get::<u32>(packed + 0xA) & 0x7F_FFFF).wrapping_mul(3) } else { get::<u32>(ib + 8) };
        let format = get::<usize>(vb + 0x40);
        let flags = ((opaque as u8).wrapping_add(opaque as u8) | (get::<u8>(out) & 0xF8)).wrapping_add(1);
        put::<u8>(out, flags);
        put::<u64>(out + 8, get::<u64>(vb + 0x38));
        put::<u8>(out + 0x18, 6);
        put::<u16>(out + 0x1A, 12);
        put::<u32>(out + 0x24, get::<u32>(format));
        put::<u32>(out + 0x1C, get::<u32>(format + 0x138) >> 10);
        put::<u32>(out + 0x20, indices);
        if packed != 0 || ib == 0 {
            put::<u64>(out + 0x10, 0);
            put::<u8>(out + 0x19, 0x39);
        } else {
            put::<u64>(out + 0x10, get::<u64>(ib + 0x38));
            put::<u8>(out + 0x19, if get::<u16>(ib + 0xC) & 0xFFF == 2 { 0x39 } else { 0x2A });
        }
        put::<u64>(out + 0x28, 0);
        if own_format as u8 != 0 {
            put::<u8>(out + 0x18, get::<u8>(format + 0x104));
            put::<u16>(out + 0x1A, u16::from(get::<u8>(format + 0xD0)));
        }
        if packed != 0 {
            put::<u64>(out + 0x10, get::<u64>(get::<usize>(packed) + 0x38));
            put::<u8>(out + 0x19, 0x35);
        }
        put::<u64>(out + 0x28, 0);
    }
    0
}

/// In place of `gbuf_uav_alias_slot_create_q(slot, key, source) -> byte`:
/// an unordered-access buffer of `source+0x28` bytes (format 57, two bytes
/// an element, bind 0x88) over the source's buffer (`source+0x10`), at its
/// piece's address, or over a copy of `source+0x18`; its two views in the
/// slot (+0x18, +0x20), the slot keyed (+0) and counted (+8) on success.
extern "system" fn uav_alias(slot: usize, key: u64, source: usize) -> u64 {
    let a = at();
    let c = &a.p.calls;
    // SAFETY: the title's slot and source, alive for this call; the
    // functions are the title's, with their arguments.
    unsafe {
        let size = get::<u32>(source + 0x28);
        let buffer = get::<usize>(source + 0x10);
        let mut init = [0u8; 0x28];
        if buffer != 0 {
            let memory = victory_gpu::pieces::alias_source(buffer, u64::from(size)).unwrap_or(get::<u64>(buffer + 0x18));
            init[0x10..0x18].copy_from_slice(&memory.to_le_bytes());
            init[0x18..0x20].copy_from_slice(&u64::from(size).to_le_bytes());
        } else {
            let from = get::<u64>(source + 0x18);
            if from == 0 {
                return 0;
            }
            init[0..8].copy_from_slice(&from.to_le_bytes());
            init[8..0x10].copy_from_slice(&u64::from(size).to_le_bytes());
        }
        let bits: extern "system" fn(u64) -> u64 = std::mem::transmute(a.f(c.bits_per_element));
        let stride = (bits(0x39) as u32) >> 3;
        let new_rw: extern "system" fn(u64, u64, u64, *const u8, u64, u64, u64, u64, u64) -> usize =
            std::mem::transmute(a.f(c.new_rw));
        let made = new_rw(u64::from(size >> 1), u64::from(stride), 0, init.as_ptr(), 0x88, 0, 0xFF, 0x39, 0);
        put::<usize>(slot + 0x10, made);
        let views_release: extern "system" fn(usize) -> u64 = std::mem::transmute(a.f(c.alias_views_release));
        let counted = &*((slot + 8) as *const std::sync::atomic::AtomicU32);
        if made == 0 {
            put::<u64>(slot, 0);
            counted.swap(0, Ordering::SeqCst);
            views_release(slot + 0x18);
            put::<usize>(slot + 0x10, 0);
            return 0;
        }
        let make_views: extern "system" fn(usize, usize) -> u64 = std::mem::transmute(a.f(c.alias_make_views));
        make_views(slot + 0x18, made);
        if get::<u64>(slot + 0x18) == 0 || get::<u64>(slot + 0x20) == 0 {
            views_release(slot + 0x18);
            let release: extern "system" fn(usize) -> u64 = std::mem::transmute(a.f(c.buffer_release));
            release(get::<usize>(slot + 0x10));
            put::<u64>(slot, 0);
            counted.swap(0, Ordering::SeqCst);
            put::<usize>(slot + 0x10, 0);
            return 0;
        }
        put::<u64>(slot, key);
        counted.swap(1, Ordering::SeqCst);
        1
    }
}

/// In place of `tex_lock(lock) -> byte`: the title's four paths (a texture,
/// a format-44 buffer with memory, a buffer with no resource object, a
/// buffer with one), the third pointed at +0x18; a lock that succeeded is
/// told to the write-combined heap.
extern "system" fn lock(lock: usize) -> u64 {
    // SAFETY: the lock the title passed and its resource, alive for this call.
    let result = u64::from(unsafe { lock_resource(lock) });
    // SAFETY: the same certified lock return boundary.
    unsafe { victory_loader::ownership_observer::locked(lock as *mut u8, result) };
    result
}

/// The title's `tex_lock`.
///
/// # Safety
/// `lock` is a live lock whose resource (+0x30) is live.
unsafe fn lock_resource(lock: usize) -> bool {
    let a = at();
    // SAFETY: by the contract, throughout; the functions are the title's.
    unsafe {
        let r = get::<usize>(lock + 0x30);
        let mem_flags = get::<u16>(r + 0x10);
        let kind = mem_flags & 0x1F80;
        let bytes = get::<u32>(r + 8).wrapping_mul(u32::from(get::<u16>(r + 0xC) & 0xFFF));
        let added = if mem_flags & 0x2040 != 0 { u64::from(get::<u32>(r + 0x14)) } else { 0 };
        // A texture: the subresource's range of its plane's layout, mapped.
        if kind == 0x980 {
            let sub = get::<u32>(lock + 0x38);
            let mips = u32::from(get::<u8>(r + 0x42));
            let resource = get::<usize>(r + 0x20);
            let mip = sub % mips;
            let format = get::<u8>(r + 0x3F);
            let planes = if format == 0x14 || format == 0x76 { 2 } else { 1 };
            let slice = sub / mips / planes;
            let arrays = if get::<u8>(r + 0x3E) != 3 { u32::from(get::<u16>(r + 0x3C)) } else { 1 };
            let plane = sub / arrays.wrapping_mul(mips);
            let swizzle = (mem_flags & 0xFF00) | ((mem_flags & 0xFF) >> 3 & 3);
            let mut layout = [0u64; 0x6D0 / 8];
            let plane_layout: extern "system" fn(*mut u64, usize, u64, u64, u64) -> u64 =
                std::mem::transmute(a.f(a.p.calls.plane_layout));
            plane_layout(layout.as_mut_ptr(), r + 0x38, u64::from(get::<u16>(r + 0xE)), u64::from(swizzle), u64::from(plane));
            let bytes_of = |at: usize| get::<u64>(layout.as_ptr() as usize + at);
            let level = 0x38 + 0x70 * mip as usize;
            let offset = u64::from(slice).wrapping_mul(bytes_of(0x10)).wrapping_add(bytes_of(level + 8));
            let size = bytes_of(level);
            let pitch = get::<u32>(layout.as_ptr() as usize + level + 0x1C);
            let slice_pitch = bytes_of(level + 0x10) as u32;
            let range: [u64; 2] = [u64::from(offset as u32), u64::from((size as u32).wrapping_add(offset as u32))];
            let map: extern "system" fn(usize, u32, *const u64, usize) -> i32 =
                std::mem::transmute(get::<usize>(get::<usize>(resource) + 0x40));
            let hr = map(resource, 0, range.as_ptr(), lock);
            a.check(hr);
            if hr < 0 {
                return false;
            }
            put::<u32>(lock + 8, pitch);
            put::<u32>(lock + 0xC, slice_pitch);
            put::<u32>(lock + 0x18, size as u32);
            put::<usize>(lock + 0x10, resource);
            put::<u64>(lock, a.b_to_a(u64::from(offset as u32).wrapping_add(get::<u64>(lock))));
            return true;
        }
        // Format 44 with memory: its memory and the subresource's offset.
        if kind == 0x1600 && get::<u64>(r + 0x18) != 0 {
            let memory = a.b_to_a(get::<u64>(r + 0x18));
            put::<u64>(lock, memory.wrapping_add(u64::from(get::<u32>(lock + 0x38))));
            put::<u64>(lock + 8, 0);
            put::<u32>(lock + 0x18, bytes);
            put::<u64>(lock + 0x10, 0);
            return true;
        }
        let resource = get::<usize>(r + 0x20);
        // No resource object: its memory, where the CPU has the bytes.
        if resource == 0 {
            put::<u64>(lock, get::<u64>(r + 0x18).wrapping_add(added));
            put::<u64>(lock + 8, 0);
            put::<u32>(lock + 0x18, bytes);
            put::<u64>(lock + 0x10, 0);
            return true;
        }
        // A resource object: the whole buffer mapped.
        let range: [u64; 2] = [0, u64::from(bytes)];
        let map: extern "system" fn(usize, u32, *const u64, usize) -> i32 =
            std::mem::transmute(get::<usize>(get::<usize>(resource) + 0x40));
        let hr = map(resource, get::<u32>(lock + 0x38), range.as_ptr(), lock);
        a.check(hr);
        if hr < 0 {
            return false;
        }
        put::<u64>(lock + 8, 0);
        put::<u32>(lock + 0x18, bytes);
        put::<usize>(lock + 0x10, resource);
        put::<u64>(lock, get::<u64>(lock).wrapping_add(added));
        true
    }
}

/// In place of `gbuf_release(buffer)`: the title ends a buffer object's resource, its piece with it; then the function.
extern "system" fn buffer_released(buffer: usize) -> u64 {
    victory_loader::ownership_observer::released(buffer);
    // SAFETY: the buffer the title passed, alive for this call: its memory at +0x18.
    let memory = unsafe { get::<u64>(buffer + 0x18) } as usize;
    victory_gpu::pieces::ended(buffer, memory);
    // SAFETY: the function as it was, one argument; `rax` passed back.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    original(buffer)
}

/// In place of function `N` of those that write a vertex copy's vertices (`fn(owner, ...)`, at most four integer
/// arguments): the function itself, then the bytes of the vertex buffer of the copy the owner now shows go up again.
extern "system" fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back as it comes.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    // SAFETY: the owner the title passed, alive for this call: its current copy at +32 (null if none was made), the
    // copy's vertex buffer object at +32 (null if its creation failed): count +8, stride +0xC (12 bits), memory +0x18.
    unsafe {
        let copy = get::<usize>(owner as usize + 32);
        let buffer = if copy == 0 { 0 } else { get::<usize>(copy + 32) };
        if buffer != 0 {
            let len = get::<u32>(buffer + 8) as usize * usize::from(get::<u16>(buffer + 0xC) & 0xFFF);
            victory_gpu::pieces::filled(get::<u64>(buffer + 0x18) as usize, len);
        }
    }
    result
}

/// The loads of a buffer's memory as a root view's address that are rewritten (`pieces.load.<i>`).
const LOADS: usize = 13;

/// Replaces the title's functions and rewrites its loads, all or none. With `VICTORY_PIECES=1` only. `pager`: the stream
/// pager's hooks are placed. Call before the title runs.
pub fn install(image: &victory_loader::LoadedImage, hash: &blake3::Hash, pager: bool) -> anyhow::Result<bool> {
    if !victory_gpu::pieces::wanted() {
        return Ok(false);
    }
    if !victory_gpu::pieces::INTEGRATED {
        println!(
            "pieces:        VICTORY_PIECES refused: not usable yet (the card's side is not wired); streamed buffers are \
             served from title memory"
        );
        return Ok(false);
    }
    if !pager {
        println!("pieces:        VICTORY_PIECES refused: it needs the stream pager (VICTORY_STREAM_PAGER=1), which is not in");
        return Ok(false);
    }
    let (base, size) = (image.base(), image.info().size_of_image as usize);
    let replacements: [(&str, usize); 6] = [
        ("pieces.create", create as *const () as usize),
        ("pieces.lock", lock as *const () as usize),
        ("pieces.graphics_root_view", graphics_root_view as *const () as usize),
        ("pieces.compute_root_view", compute_root_view as *const () as usize),
        ("pieces.bvh_geometry", bvh_geometry as *const () as usize),
        ("pieces.uav_alias", uav_alias as *const () as usize),
    ];
    let detours: [(&str, usize, &AtomicUsize); 4] = [
        ("pieces.buffer_release", buffer_released as *const () as usize, &BUFFER_RELEASE),
        ("pieces.fill.0", vertex_copy_filled::<0> as *const () as usize, &FILLS[0]),
        ("pieces.fill.1", vertex_copy_filled::<1> as *const () as usize, &FILLS[1]),
        ("pieces.fill.2", vertex_copy_filled::<2> as *const () as usize, &FILLS[2]),
    ];
    let refuse = |what: &str| {
        println!("pieces:        asked for and not hooked ({what}: facts missing or bytes differ)");
    };
    let at = |key: String| title::number(&key).and_then(|n| usize::try_from(n).ok()).filter(|rva| *rva < size);
    let one = |key: &str| at(key.to_owned()).ok_or_else(|| key.to_owned());
    let table = (|| -> Result<Table, String> {
        let call = |n: &str| one(&format!("pieces.call.{n}"));
        let global = |n: &str| one(&format!("pieces.global.{n}"));
        let offset = |n: &str| one(&format!("pieces.at.{n}"));
        Ok(Table {
            calls: Calls {
                alloc_gpu_memory: call("alloc_gpu_memory")?,
                free_gpu_memory: call("free_gpu_memory")?,
                wants_d3d_resource: call("wants_d3d_resource")?,
                check_hresult: call("check_hresult")?,
                view_pool_alloc: call("view_pool_alloc")?,
                transient_page_release: call("transient_page_release")?,
                plane_layout: call("plane_layout")?,
                bits_per_element: call("bits_per_element")?,
                new_rw: call("new_rw")?,
                alias_make_views: call("alias_make_views")?,
                alias_views_release: call("alias_views_release")?,
                buffer_release: call("buffer_release")?,
            },
            globals: Globals {
                device: global("device")?,
                device_main: global("device_main")?,
                resource_iid: global("resource_iid")?,
                buffer_desc: global("buffer_desc")?,
                window_a: one("pager.window_a")?,
                window_size: one("pager.window_size")?,
                window_b: one("pager.window_b")?,
                placed_vtable: global("placed_vtable")?,
                vertex_vtable: global("vertex_vtable")?,
            },
            graphics_address_at: offset("graphics_address")?,
            graphics_size_at: offset("graphics_size")?,
            graphics_dirty_at: offset("graphics_dirty")?,
            graphics_page_at: offset("graphics_page")?,
            compute_address_at: offset("compute_address")?,
            compute_size_at: offset("compute_size")?,
            compute_dirty_at: offset("compute_dirty")?,
        })
    })();
    let p = match table {
        Ok(p) => p,
        Err(key) => {
            refuse(&key);
            return Ok(false);
        }
    };
    // SAFETY: the image stays mapped and nothing of it has run yet.
    let entries = replacements.iter().map(|r| r.0).chain(detours.iter().map(|d| d.0));
    for key in entries {
        // SAFETY: as above.
        if !unsafe { present(base, size, hash, key) } {
            refuse(key);
            return Ok(false);
        }
    }
    let mut loads = Vec::with_capacity(LOADS);
    for i in 0..LOADS {
        let key = format!("pieces.load.{i}");
        let new = title::bytes(&format!("{key}.new"));
        // SAFETY: as above.
        let there = unsafe { matches(base, size, hash, &key) };
        let same = new.as_ref().map(Vec::len) == title::bytes(&format!("{key}.expect")).map(|b| b.len());
        match new {
            Some(new) if there && same => loads.push((key, new)),
            _ => {
                refuse(&key);
                return Ok(false);
            }
        }
    }
    let placed_vtable = base + p.globals.placed_vtable;
    let vertex_vtable = base + p.globals.vertex_vtable;
    anyhow::ensure!(AT.set(At { p, base }).is_ok(), "pieces: installed twice");
    victory_gpu::pieces::classes(placed_vtable, vertex_vtable);
    for (key, new) in &loads {
        // SAFETY: compared above; no title code runs yet; the fact's `new` is the load with another displacement.
        anyhow::ensure!(unsafe { rewrite(base, size, hash, key, new) }, "pieces: {key} not rewritten; the pieces would be half placed");
    }
    // A replaced function is never run as it was.
    static UNUSED: AtomicUsize = AtomicUsize::new(0);
    let all = replacements.iter().map(|&(key, hook)| (key, hook, &UNUSED)).chain(detours.iter().copied());
    for (key, hook, original) in all {
        // SAFETY: as above, and each hook has the signature of what it stands for.
        anyhow::ensure!(unsafe { entry(base, size, hash, key, hook, original) }, "pieces: {key} not hooked; the pieces would be half placed");
    }
    println!("pieces:        installed {} hooks and {} rewritten loads", replacements.len() + detours.len(), loads.len());
    Ok(true)
}

#[cfg(test)]
mod extent_tests {
    use super::buffer_extent;

    #[test]
    fn extent_keeps_allocation_and_view_sizes_distinct() {
        assert_eq!(buffer_extent(5, 0xA003, 4, Some(15)), Some((15, 16)));
        assert_eq!(buffer_extent(5, 3, 8, Some(15)), Some((15, 15)));
        assert_eq!(buffer_extent(5, 3, 4, None), Some((15, 16)));
        assert_eq!(buffer_extent(0, 0, 4, Some(0)), Some((0, 0)));
    }

    #[test]
    fn extent_rejects_overflow_and_oversized_initial_copy() {
        assert_eq!(buffer_extent(u32::MAX, 2, 0, None), None);
        assert_eq!(buffer_extent(u32::MAX, 1, 4, None), None);
        assert_eq!(buffer_extent(u32::MAX, 1, 0, None), Some((u32::MAX, u32::MAX)));
        assert_eq!(buffer_extent(5, 3, 4, Some(16)), None);
        assert_eq!(buffer_extent(5, 3, 0, Some(u64::MAX)), None);
    }
}
