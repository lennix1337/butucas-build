//! The console's ray-tracing structure builder (`XboxBvhBuilder.dll`) at its API boundary:
//! the title's calls into it, hooked at the title's imports (`apps/victory` places them), and
//! the two title functions every block of structure memory comes from and goes back through
//! (`xmem_alloc_wc_256_or_break`, `xmem_free_bvh`), detoured beside them. The DLL's prebuild,
//! build, rehydrate and copy are not called while the host has ray tracing: the prebuild is
//! answered with the host device's sizes, so every size the title holds for a structure and
//! its scratch is the host's, and the other three with host structures alone (`crate::rt`).
//! The title's structure memory is then the layer's buffers on the card: each block the title
//! asks for is a host buffer and its card address ([`structure_block`]), and a free of one
//! releases it ([`structure_freed`]); the title's own allocator over its arena's block runs
//! unchanged, over a card address. Of the DLL only its constructor, its destructor and
//! `Set64BitMortonCodes` run. Without host ray tracing the prebuild is the DLL's own and the two
//! memory functions run as they were: the title then sizes, allocates and calls as on the
//! console, and the calls make nothing. The imports and the two detours are placed together
//! or not at all (`apps/victory` `bvh_builder`); without them nothing builds the title's
//! structures, and the builder's own programs never run (`crate::pipeline`, `of_builder`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// `VICTORY_RT_HOST=1` (off in code; `play-defaults.txt` sets it; read once): the title's ray-tracing
/// structures are built as the host's (D3D12 ray tracing) and the programs that walk them query them
/// (docs/rt-host-plan.md). On only where every known walk has something that queries the host's
/// structures ([`cover`]): a structure taken over is no longer built where the other walks read. Decided
/// at the first call, which is before any hook is placed, and said in one line. Any thread.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("VICTORY_RT_HOST").is_none_or(|v| v != "1") {
            return false;
        }
        match cover::check() {
            Ok(covered) => {
                println!("host ray tracing (VICTORY_RT_HOST): {covered}");
                true
            }
            Err(why) => {
                println!("host ray tracing (VICTORY_RT_HOST): off, {why}; the title's own builds and translated walks run");
                false
            }
        }
    })
}

mod cover;
pub(crate) use cover::refused;
pub(crate) mod found;
pub use found::{Found, recorded, walking, walking_untranslated};

/// Whether the host's default adapter has the tier the structures and queries need (1.1), asked
/// of a device of our own before the title makes its: translations are made earlier.
pub fn supported() -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    static TIER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TIER.get_or_init(|| {
        let Some(device) = probe_device() else { return false };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query into a struct of its size.
        let asked = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        asked.is_ok() && options.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0
    })
}

/// A device of the default adapter, for a question asked before the title makes its own.
fn probe_device() -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Device> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation of a device, dropped by the caller.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.ok()?;
    device
}

/// The listed programs may be translated with host ray queries from here on: call before the
/// first translation or cache lookup, and only where the hooks are or will be placed.
pub fn substitute() {
    victory_shader::emit::sites::host_binds();
}

/// Takes [`substitute`] back: a preload that looked at what the walking programs become and
/// found that a run leaves host ray tracing off. No translation runs beside this call.
pub fn unsubstitute() {
    victory_shader::emit::sites::host_unbinds();
}

/// Binds since the last report of each program that walks structures ([`walker_bound`]).
#[cfg(feature = "diagnostics")]
static WALKS: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(Vec::new());

/// The title's programs that walk structures, hash and name: `rt_walkers.txt`
/// (`victory_core::title`, embedded from `compat/`), one `<hash> <name>` a line.
fn walkers() -> &'static [(String, String)] {
    static LIST: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        let text = victory_core::title::file("rt_walkers.txt").unwrap_or_default();
        String::from_utf8_lossy(&text)
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split_once(' '))
            .map(|(hash, name)| (hash.to_owned(), name.trim().to_owned()))
            .collect()
    })
}

#[cfg(feature = "diagnostics")]
fn walker_name(hash: &str) -> Option<&'static str> {
    walkers().iter().find(|w| w.0 == hash).map(|w| w.1.as_str())
}

/// A compute program that reads title memory by address, or traces a host structure, is bound
/// for a dispatch (diagnostics, with host ray tracing): counted by program for the report.
#[cfg(feature = "diagnostics")]
pub(crate) fn walker_bound(hash: &str) {
    let mut w = WALKS.lock().unwrap_or_else(|e| e.into_inner());
    match w.iter_mut().find(|e| e.0 == hash) {
        Some(e) => e.1 += 1,
        None => w.push((hash.to_owned(), 1)),
    }
}

/// The report's lines (diagnostics), nothing with host ray tracing off.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let mut walks = std::mem::take(&mut *WALKS.lock().unwrap_or_else(|e| e.into_inner()));
    if !walks.is_empty() {
        walks.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let text: Vec<String> = walks
            .iter()
            .map(|(hash, n)| format!("{hash} {} {:.2}", walker_name(hash).unwrap_or(""), *n as f64 / frames))
            .collect();
        tracing::debug!(
            "  programs that walk structures, binds for a dispatch per frame ({} programs): {}",
            walks.len(),
            text.join(", ")
        );
    }
    crate::rt::report(frames);
}

/// In the timing run: the card's time of each program that walks structures (diagnostics).
/// `by`: the commands' time by what they ran (`copystat.rs`): count, microseconds, the longest.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_line(by: &[(String, (u64, u64, u64))], frames: f64) {
    if !on() {
        return;
    }
    let hash_of = |what: &str| -> Option<String> {
        let at = what.find("[compute ")? + "[compute ".len();
        Some(what[at..].chars().take(16).collect())
    };
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let mut walks: Vec<(&str, u64, u64, u64)> = Vec::new();
    for (what, (n, us, longest)) in by {
        let Some(name) = hash_of(what).and_then(|hash| walker_name(&hash)) else { continue };
        match walks.iter_mut().find(|w| w.0 == name) {
            Some(w) => (w.1, w.2, w.3) = (w.1 + n, w.2 + us, w.3.max(*longest)),
            None => walks.push((name, *n, *us, *longest)),
        }
    }
    walks.sort_by_key(|w| std::cmp::Reverse(w.2));
    let text: Vec<String> = walks
        .iter()
        .map(|(name, n, us, longest)| {
            format!("{name} {:.2} ms in {:.1} (longest {:.2} ms)", ms(*us), *n as f64 / frames, *longest as f64 / 1e3)
        })
        .collect();
    tracing::info!(
        "  the card's time (timing run), ray tracing: the programs that walk structures {:.1} ms a frame: {}",
        ms(walks.iter().map(|w| w.2).sum()),
        if text.is_empty() { "none".to_owned() } else { text.join(", ") },
    );
}

/// The periodic counter line, at most every ten seconds, from the title's builder calls.
fn line() {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = std::time::Instant::now();
    if last.is_some_and(|at| now.duration_since(at).as_secs() < 10) {
        return;
    }
    *last = Some(now);
    println!("{}", crate::rt::line());
}

/// The title's pager gives back the chunks of the resource map at `map` (title folder fact
/// `rt_host.pager_free`; called before the title's own function runs, on its thread, under its
/// locks): the prebuilt structures named in that memory end. The map's layout: virtual chunk count
/// (u8), physical chunk count (u8), the 4 KiB slots the last virtual chunk keeps (u16), then from
/// byte 16 chunks of 24 bytes with the address at 8 and the size at 16.
///
/// # Safety
/// `map` is the title's resource map, as it passes it to that function.
pub unsafe fn streamed_released(map: *const u8) {
    if !hooked() || map.is_null() {
        return;
    }
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) = unsafe {
        (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned())
    };
    let chunk = |i: usize| {
        // SAFETY: the map's chunks, by its counts.
        unsafe {
            let c = map.add(16 + 24 * i);
            (c.add(8).cast::<u64>().read_unaligned(), c.add(16).cast::<u64>().read_unaligned())
        }
    };
    if kept != 0 && virtuals != 0 {
        let (at, size) = chunk(virtuals - 1);
        let keep = u64::from(kept) << 12;
        crate::rt::released((at + keep) as usize, size.saturating_sub(keep) as usize);
        virtuals -= 1;
    }
    for i in 0..virtuals + physicals {
        let (at, size) = chunk(i);
        crate::rt::released(at as usize, size as usize);
    }
}

/// Set once the four are in place (see [`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// The DLL's `GetRaytracingAccelerationStructurePrebuildInfo`, as the title's import was bound.
static CONSOLE_PREBUILD: AtomicUsize = AtomicUsize::new(0);

/// Whether the calls are hooked: only then are host structures built.
pub(crate) fn hooked() -> bool {
    HOOKED.load(Ordering::Relaxed)
}

/// Reads a `T` of title memory at `at` (any title address); None if it is
/// not readable.
fn read<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_into(at as *const u8, bytes).then_some(v)
}

/// The bytes of an index buffer in the console's packed format (DXGI
/// format 53 in a geometry description), at `ib`, as the builder's
/// triangle loaders read it (`ReloadTriangles.ll`, `LoadTriangles.ll`): a
/// 12-byte header whose first dword's low 17 bits count 16-byte block
/// records after it, then a dword per triangle (the second header dword
/// counts them), then 16-bit indices, which a block record places at up
/// to 2 × 0x1FFFF bytes and a triangle's dword up to 254 bytes further.
/// The end is taken from all block records; 0 if the
/// header cannot be read. The bytes are read from the system copy of a
/// piece's address.
pub(crate) fn packed_indices(ib: u64) -> u64 {
    if ib.checked_add(8).is_none() { return 0 }
    let Some(second) = ib.checked_add(4) else { return 0 };
    let (Some(d0), Some(d1)) = (read::<u32>(ib), read::<u32>(second)) else {
        return 0;
    };
    packed_indices_len(d0, d1, |offset, bytes| {
        ib.checked_add(12 + offset).is_some_and(|at| {
            at.checked_add(bytes.len() as u64).is_some() && crate::host::read_into(at as *const u8, bytes)
        })
    })
}

/// Scan every block in bounded chunks, retaining the old maximum-placement
/// fallback if any part is unreadable. A partial scan cannot bound the end.
fn packed_indices_len(d0: u32, d1: u32, mut read_records: impl FnMut(u64, &mut [u8]) -> bool) -> u64 {
    let blocks = u64::from(d0 & 0x1FFFF);
    let triangles = 12 + 16 * blocks;
    let indices = triangles + 4 * u64::from(d1);
    const MAX: u64 = 0x1FFFF;
    let mut furthest = 0u64;
    let mut records = vec![0u8; (blocks.min(4096) * 16) as usize];
    // No records and no triangle words means there is no index payload.
    // Retain the conservative bound for a nonempty or unreadable stream.
    if blocks == 0 && d1 != 0 {
        furthest = MAX;
    }
    for first in (0..blocks).step_by(4096) {
        let bytes = &mut records[..((blocks - first).min(4096) * 16) as usize];
        if !read_records(first * 16, bytes) {
            furthest = MAX;
            break;
        }
        for r in bytes.as_chunks::<16>().0 {
            let x = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
            let y = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
            furthest = furthest.max(u64::from(((x << 2) & 0x1_0000) | (y & 0xFFFF)));
        }
        if furthest == MAX {
            break;
        }
    }
    indices + 2 * furthest + 256 + 4
}

/// The address a view of a ray-tracing structure names, for a shader that takes it as
/// numbers (`draw.rs` `host_word`) or for the host structure mapped there (`crate::rt`): a
/// shader resource view of dimension
/// `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE` (11), no resource, its `Location`
/// in the description's dwords 4 and 5. Only with the builder's calls hooked: without them no
/// structure is built, and a program is given 0.
pub(crate) fn structure_view(view: &crate::descriptor::View) -> Option<u64> {
    if !hooked() {
        return None;
    }
    let crate::descriptor::View::Shader(_, Some(d)) = view else {
        return None;
    };
    if d[1] != 11 {
        return None;
    }
    let at = u64::from(d[4]) | u64::from(d[5]) << 32;
    (at != 0).then_some(at)
}

/// Write the size answer if the title supplied an output, including the zero
/// answer used for an unavailable builder.
fn write_prebuild_info(info: *mut u8, sizes: [u64; 3]) {
    if !info.is_null() {
        // SAFETY: the title's out-parameter, 24 bytes it gave for the answer.
        unsafe { info.cast::<[u64; 3]>().write_unaligned(sizes) };
    }
}

type ConsolePrebuild = extern "system" fn(usize, *const u8, *const u8, *mut u8);

fn console_prebuild_or_zero(addr: usize, this: usize, inputs: *const u8, stream: *const u8, info: *mut u8) {
    if addr == 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::error!("BVH prebuild: console builder import unavailable"));
        write_prebuild_info(info, [0; 3]);
        return;
    }
    // SAFETY: the nonzero DLL address was published by the import resolver.
    let console: ConsolePrebuild = unsafe { std::mem::transmute(addr) };
    console(this, inputs, stream, info);
}

/// In place of `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo(inputs,
/// stream, info)`: `info` (result, scratch and update scratch sizes, 24 bytes) is the host's
/// answer for the D3D12 inputs at `inputs` (`crate::rt`), or without host ray tracing the
/// DLL's own.
pub extern "system" fn prebuild(this: usize, inputs: *const u8, stream: *const u8, info: *mut u8) {
    match crate::rt::prebuild(inputs as u64, stream as u64) {
        Some(sizes) => write_prebuild_info(info, sizes),
        None => console_prebuild_or_zero(CONSOLE_PREBUILD.load(Ordering::Acquire), this, inputs, stream, info),
    }
}

/// In place of `XboxBvhBuilder::BuildRaytracingAccelerationStructureBatched2X(
/// list, count, descs)`: the host structures alone.
pub extern "system" fn build(_this: usize, list: usize, count: u32, descs: *const u8) {
    crate::rt::built(list, count, descs);
    line();
}

/// In place of `XboxBvhBuilder::RehydrateRaytracingAccelerationStructureBatched2X(
/// list, count, descs, cpu addresses of the sources)`: the host structures alone. The DLL's
/// call is an HRESULT (E_INVALIDARG for a source that is not dehydrated); the host
/// build does not read the source, and answers S_OK.
pub extern "system" fn rehydrate(_this: usize, list: usize, count: u32, descs: *const u8, cpu: *const u64) -> i32 {
    crate::rt::rehydrated(list, count, descs, cpu);
    line();
    0
}

/// In place of `XboxBvhBuilder::CopyRaytracingAccelerationStructure(list, destination,
/// source, mode)` (the title compacts with it): the host structures alone (a compaction
/// compacts the host's).
pub extern "system" fn copy(_this: usize, list: usize, dest: u64, source: u64, mode: u32) {
    crate::rt::copied(list, dest, source, mode);
}

/// In place of `xmem_alloc_wc_256_or_break(size)`: a block of structure memory of `size`
/// bytes, a host buffer's card address (`crate::rt::block`); the title's own function (`title`)
/// makes it without host ray tracing, or where no buffer could be made.
pub fn structure_block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    crate::rt::block(size, title)
}

/// In place of `xmem_free_bvh(memory)`: the title gives back the structure memory at `at`
/// (`crate::rt::freed`). True: the title's own function is to run as well (a range its arena
/// handed out goes back to the arena; memory the layer did not make goes where the title sends
/// it).
pub fn structure_freed(at: u64) -> bool {
    crate::rt::freed(at)
}

/// The hooks are in place (`apps/victory` detoured the two memory functions, then wrote the
/// title's imports); `console_prebuild` is what the prebuild's import was bound to, called when
/// the host has no ray tracing. Before this, the detoured memory functions run as they were.
pub fn now_hooked(console_prebuild: usize) {
    CONSOLE_PREBUILD.store(console_prebuild, Ordering::Release);
    HOOKED.store(true, Ordering::Release);
    tracing::info!(
        "ray-tracing structure builder: the title's calls into it are hooked (prebuild, build, rehydrate, copy), \
         and its structure memory's two functions (a block, a free); the host answers them while it has ray tracing"
    );
}

/// The title's global that holds its ray-tracing structure arena (`g_mem_bvh_arena_q`, an
/// allocator object or null), in the image (0: not known for this build).
static ARENA: AtomicUsize = AtomicUsize::new(0);

/// The title's allocation-failure counts of structure memory (`g_mem_bvh_alloc_fail_count_q`,
/// two qwords), in the image (0: not known for this build).
static FAILURES: AtomicUsize = AtomicUsize::new(0);

/// The title's two globals that hold its streamed memory's window as the title tests an address
/// against it (the pool's CPU view: its base, then 8 bytes on its size), in the image.
static WINDOW: AtomicUsize = AtomicUsize::new(0);

pub fn window_at(global: usize) {
    WINDOW.store(global, Ordering::Release);
}

/// The streamed memory window `[base, base + size)` if set by the title.
pub(crate) fn window_range() -> Option<(u64, u64)> {
    let global = WINDOW.load(Ordering::Acquire) as u64;
    if global == 0 {
        return None;
    }
    let (Some(base), Some(size)) = (read::<u64>(global), read::<u64>(global + 8)) else { return None };
    (base != 0 && size != 0).then_some((base, base.saturating_add(size)))
}

/// Whether any of `[at, at + len)` lies in the address range of streamed memory's window: the
/// title rebases a structure view's address inside it (`xmem_bvh_tlas_srv_init`), and a
/// prebuilt structure is named by its address there. False until the title has made its pool.
pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    let Some((base, end)) = window_range() else { return false };
    at < end && base < at.saturating_add(len.max(1))
}

/// The addresses of the title's `g_mem_bvh_arena_q` and `g_mem_bvh_alloc_fail_count_q`.
pub fn arena_at(global: usize, failures: Option<usize>) {
    ARENA.store(global, Ordering::Release);
    FAILURES.store(failures.unwrap_or(0), Ordering::Release);
}

/// The title's arena object and its vtable entry at `slot`; `None` without one (not known for
/// this build, none made yet, or after the device's end).
fn arena_entry(slot: u64) -> Option<(u64, u64)> {
    let global = ARENA.load(Ordering::Acquire) as u64;
    let arena = read::<u64>(global).filter(|&a| a != 0)?;
    let entry = read::<u64>(read::<u64>(arena)? + slot).filter(|&f| f != 0)?;
    Some((arena, entry))
}

/// The size of the range the title's structure arena handed out at `at` (on its 256 bytes), 0
/// for an address it did not hand out or without an arena. By the allocator's own size entry
/// (its vtable's +0x48, (this, address)), which takes a lock of the title's: call it with no
/// lock of the layer held.
pub(crate) fn handed_out(at: u64) -> u64 {
    let Some((arena, entry)) = arena_entry(0x48) else { return 0 };
    // SAFETY: the title's allocator's size entry, called as the title calls it.
    let size: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(entry as usize) };
    size(arena, at)
}

/// Whether `at` lies in the title's structure arena's block (its vtable's +0xC0, (this,
/// address), what `xmem_free_bvh` asks); false without an arena. A title lock, as
/// [`handed_out`].
pub(crate) fn in_arena(at: u64) -> bool {
    let Some((arena, entry)) = arena_entry(0xC0) else { return false };
    // SAFETY: the title's allocator's owns entry, called as `xmem_free_bvh` calls it.
    let owns: extern "system" fn(u64, u64) -> u8 = unsafe { std::mem::transmute(entry as usize) };
    owns(arena, at) != 0
}

/// The title's count of failed allocations of structure memory since its start (the larger of
/// its two qwords: `rt_scene_render_update` copies the one into the other at each update and
/// the allocators add to one); `None` where not known for this build.
#[cfg(feature = "diagnostics")]
pub(crate) fn alloc_failures() -> Option<u64> {
    let at = FAILURES.load(Ordering::Acquire) as u64;
    if at == 0 {
        return None;
    }
    Some(read::<u64>(at)?.max(read::<u64>(at + 8)?))
}

#[cfg(test)]
mod packed_index_tests {
    use super::packed_indices_len;

    #[test]
    fn packed_index_size_includes_later_blocks() {
        let len = packed_indices_len(5000, 10000, |offset, bytes| {
            bytes.fill(0);
            if offset == 4096 * 16 {
                let at = (4500 - 4096) * 16 + 4;
                bytes[at..at + 4].copy_from_slice(&0xFFFFu32.to_le_bytes());
            }
            true
        });
        assert_eq!(len, 251342);
    }

    #[test]
    fn unreadable_later_blocks_use_format_maximum() {
        let len = packed_indices_len(5000, 10000, |offset, bytes| {
            bytes.fill(0);
            offset == 0
        });
        assert_eq!(len, 12 + 16 * 5000 + 4 * 10000 + 2 * 0x1FFFF + 260);
    }

    #[test]
    fn empty_stream_has_no_furthest_placement() {
        assert_eq!(packed_indices_len(0, 0, |_, _| panic!("no records")), 272);
        assert_eq!(packed_indices_len(0, 5, |_, _| panic!("no records")), 272 + 20 + 2 * 0x1FFFF);
        assert_eq!(packed_indices_len(1, 0, |_, _| false), 272 + 16 + 2 * 0x1FFFF);
    }

    #[test]
    fn unbound_console_prebuild_writes_zero_and_accepts_null() {
        let mut out = [u64::MAX; 3];
        super::console_prebuild_or_zero(0, 0, std::ptr::null(), std::ptr::null(), out.as_mut_ptr().cast());
        assert_eq!(out, [0; 3]);
        super::console_prebuild_or_zero(0, 0, std::ptr::null(), std::ptr::null(), std::ptr::null_mut());
    }

    #[test]
    fn bound_console_prebuild_forwards_abi() {
        extern "system" fn fake(this: usize, inputs: *const u8, stream: *const u8, info: *mut u8) {
            super::write_prebuild_info(info, [this as u64, inputs as u64, stream as u64]);
        }
        let mut out = [0; 3];
        super::console_prebuild_or_zero(fake as *const () as usize, 7, 8usize as *const u8, 9usize as *const u8, out.as_mut_ptr().cast());
        assert_eq!(out, [7u64, 8, 9]);
    }
}
