//! Opt-in compatibility hooks for known title builds.
//!
//! LOCAL: copied from vitutu1/victory-perf crates/victory-loader/src/hooks.rs, which ported it from
//! ZigZagBoi1/ScarlettPort (`runtime/victory`, GPL-3.0-or-later).
//! Nothing of the title itself is kept here (asset policy): the build's hash, the places and the bytes
//! expected there lie in the user's `title` folder ([`victory_core::title`]). Every hook checks the build's
//! hash and the exact bytes it replaces, and does nothing otherwise, and without the facts.

use victory_core::title;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Environment variable that turns the watchdog hook on.
pub(crate) const NO_WATCHDOG_ENV: &str = "VICTORY_NO_WATCHDOG";

/// One code patch: `rva` must hold exactly `expect` before `new` is written.
struct Patch {
    what: &'static str,
    rva: usize,
    expect: Vec<u8>,
    new: Vec<u8>,
}

/// The patch `what` at the place of the title's facts under `key` (`<key>.rva`, `<key>.expect`).
fn patch_at(what: &'static str, key: &str, new: Vec<u8>) -> Option<Patch> {
    Some(Patch {
        what,
        rva: usize::try_from(title::number(&format!("{key}.rva"))?).ok()?,
        expect: title::bytes(&format!("{key}.expect"))?,
        new,
    })
}

/// The title's watchdog thread ends the process on purpose when its main
/// thread has not advanced for about 30 one-second ticks. Two places do it:
/// the handler it calls (a store to address 0) and, when the handler
/// returns or is unset, a fallback right after the call (the same store, then
/// `int3`). Jumping over the whole block returns the loop to its normal
/// path (`watchdog.a.new` is that jump); the second patch makes the handler
/// harmless if something else calls it (an eleven-byte NOP).
fn watchdog() -> Vec<Patch> {
    [
        title::bytes("watchdog.a.new").and_then(|new| patch_at("watchdog: skip the call and the fallback fault", "watchdog.a", new)),
        patch_at("watchdog: handler's deliberate fault", "watchdog.b", vec![0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0, 0, 0, 0, 0]),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Applies the watchdog patches whose bytes match. Returns how many applied.
///
/// # Safety
/// `base` is the mapped image whose original BLAKE3 is `hash`, and no title
/// code is running yet.
pub(crate) unsafe fn disarm_watchdog(base: usize, hash: &blake3::Hash) -> usize {
    if !crate::prepare::known_build(hash) {
        return 0;
    }
    watchdog()
        .iter()
        // SAFETY: forwarded from this function's contract.
        .filter(|p| unsafe { apply(base, p) })
        .count()
}

/// The title's wait for a fence calls `Sleep(0)` in its loop; the call becomes a call of the stub in
/// `fence_park` (`VICTORY_FENCE_PARK`). Returns how many patches applied.
///
/// # Safety
/// As `disarm_watchdog`.
pub(crate) unsafe fn fence_park(base: usize, hash: &blake3::Hash) -> usize {
    if !crate::prepare::known_build(hash) {
        return 0;
    }
    let Some(mut patch) = patch_at("fence wait: park on the value", "fence_park", vec![0; 5]) else { return 0 };
    if patch.expect.len() != 5 || patch.expect[0] != 0xE8 {
        return 0;
    }
    let at = base + patch.rva;
    let Some(stub) = crate::fence_park::stub_near(at) else {
        tracing::warn!(id = "E-LOADER-HOOKS-FENCE-PARK-NO-PAGE", "fence park: no page within reach of the title's code");
        return 0;
    };
    let rel = (stub as i64 - (at as i64 + 5)) as i32;
    patch.new = [&[0xE8][..], &rel.to_le_bytes()].concat();
    // SAFETY: forwarded from this function's contract.
    usize::from(unsafe { apply(base, &patch) })
}

/// `VICTORY_NATIVE_R2=2`: the title's table allocation draws from a ring in the gap in front of R2, its chunk count is raised
/// by the gap's chunks before it sizes its graphics block, and its chunk records of the gap are kept taken
/// (`victory_core::r2gap`). Three places of the title: the entry of the table allocation (replaced by a jump to
/// `r2gap::tables`: all its instructions are replaced, none displaced), the call that builds the chunk records (a call to a
/// stub that makes that call and then `r2gap::trimmed`) and the call of the block's sizing (a stub that calls `r2gap::grow`
/// first). All are checked byte for byte; the table hook goes first so that a refusal of the others leaves it passing every
/// call to the title's own allocator, and `r2gap::set_hooked` is said only when all three are in: without it the count is
/// not raised and the layer places no heap. Returns how many applied.
///
/// # Safety
/// As `disarm_watchdog`.
pub(crate) unsafe fn r2_tables(base: usize, hash: &blake3::Hash) -> usize {
    if !crate::prepare::known_build(hash) {
        return 0;
    }
    // Also without the switch: diagnostics and the freeze's line read the title's chunk pool.
    victory_core::r2gap::confirm_build();
    if !std::env::var_os("VICTORY_NATIVE_R2").is_some_and(|v| v == "2") {
        return 0;
    }
    if !victory_core::r2gap::set_image(base) {
        return 0;
    }
    let Some(mut entry) = patch_at("r2 tables: the table allocation draws from the gap", "r2.tables", vec![]) else { return 0 };
    let Some(mut call) = patch_at("r2 chunks: the gap's chunk records are kept taken", "r2.init_call", vec![0; 5]) else { return 0 };
    let Some(init) = title::number("r2.init.rva").and_then(|n| usize::try_from(n).ok()) else { return 0 };
    let Some(mut size) = patch_at("r2 chunks: the chunk count is raised by the gap's before the block is sized", "r2.grow_call", vec![0; 5]) else { return 0 };
    let Some(build) = title::number("r2.build.rva").and_then(|n| usize::try_from(n).ok()) else { return 0 };
    if title::number("r2.config.count_global").is_none() || title::number("r2.config.chunk_global").is_none() {
        return 0;
    }
    let is_call = |p: &Patch| p.expect.len() == 5 && p.expect[0] == 0xE8;
    if entry.expect.len() < 14 || !is_call(&call) || !is_call(&size) {
        return 0;
    }
    let mut jump = vec![0xFF, 0x25, 0, 0, 0, 0];
    jump.extend((victory_core::r2gap::tables as *const () as usize as u64).to_le_bytes());
    jump.resize(entry.expect.len(), 0x90);
    entry.new = jump;
    // sub rsp, 0x28; mov rax, init; call rax; mov rax, trimmed; call rax; add rsp, 0x28; ret
    let mut code = vec![0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8];
    code.extend(((base + init) as u64).to_le_bytes());
    code.extend([0xFF, 0xD0, 0x48, 0xB8]);
    code.extend((victory_core::r2gap::trimmed as *const () as usize as u64).to_le_bytes());
    code.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0xC3]);
    // sub rsp, 0x28; mov rax, grow; call rax; mov rax, build; call rax; add rsp, 0x28; ret (the builder takes no argument,
    // and its result in al is the stub's)
    let mut sizing = vec![0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8];
    sizing.extend((victory_core::r2gap::grow as *const () as usize as u64).to_le_bytes());
    sizing.extend([0xFF, 0xD0, 0x48, 0xB8]);
    sizing.extend(((base + build) as u64).to_le_bytes());
    sizing.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0xC3]);
    for (patch, code) in [(&mut call, &code), (&mut size, &sizing)] {
        let at = base + patch.rva;
        let Some(stub) = crate::fence_park::code_near(at, code) else {
            tracing::warn!("r2 chunks: no page within reach of the title's code");
            return 0;
        };
        let rel = (stub as i64 - (at as i64 + 5)) as i32;
        patch.new = [&[0xE8][..], &rel.to_le_bytes()].concat();
    }
    // SAFETY: forwarded from this function's contract.
    if !unsafe { apply(base, &entry) } {
        return 0;
    }
    // The compute context has a table allocation of its own with the same shape (its tables were left in card memory).
    let second = patch_at("r2 tables: the compute context's table allocation draws from the gap", "r2.tables2", vec![]).filter(|p| p.expect.len() >= 14).map(|mut p| {
        let mut jump = vec![0xFF, 0x25, 0, 0, 0, 0];
        jump.extend((victory_core::r2gap::tables2 as *const () as usize as u64).to_le_bytes());
        jump.resize(p.expect.len(), 0x90);
        p.new = jump;
        p
    });
    // SAFETY: as above.
    let records = unsafe { apply(base, &call) };
    // SAFETY: as above.
    let sized = records && unsafe { apply(base, &size) };
    if sized {
        victory_core::r2gap::set_hooked();
    } else {
        tracing::warn!(id = "E-LOADER-HOOK-NOT-APPLIED", feature = "native_r2", "native_r2 is off: not all of its places in the title took the hook");
    }
    let mut applied = 1 + usize::from(records) + usize::from(sized);
    if let Some(second) = second {
        // SAFETY: as above.
        applied += usize::from(unsafe { apply(base, &second) });
    }
    applied
}

/// Environment variable that pins the title's internal render scale
/// (`0.2..=1.0` of the output size). Testing lever, off by default.
pub(crate) const RENDER_SCALE_ENV: &str = "VICTORY_RENDER_SCALE";
/// Environment variable that makes the title use its own temporal upscaler
/// on every console profile (Series S otherwise picks FSR).
pub(crate) const OWN_UPSCALER_ENV: &str = "VICTORY_OWN_UPSCALER";

/// The upscaler choice: a load of the own upscaler's number, then a conditional
/// move (FSR when the profile asks for it). NOPing the move keeps the own one.
fn own_upscaler() -> Option<Patch> {
    patch_at("upscaler: always the title's own", "levers.own_upscaler", vec![0x0F, 0x1F, 0x00])
}

/// Read-only float constants of this build usable as the FSR scale (`levers.fsr_scales`, each
/// `"<value> <rva>"`): value, RVA.
fn fsr_scales() -> Vec<(f32, usize)> {
    title::list("levers.fsr_scales")
        .iter()
        .filter_map(|entry| {
            let (value, rva) = entry.split_once(' ')?;
            Some((value.parse().ok()?, usize::from_str_radix(rva.trim().trim_start_matches("0x"), 16).ok()?))
        })
        .collect()
}

/// The render-scale patches for `scale`, with the image at `base` (none without the title's facts):
/// - the own upscaler's minimum scale (an immediate, 2/3 by default) set to
///   `scale` and its maximum made equal to the minimum (`vmaxss` → `vmovss`),
///   so the scale is fixed;
/// - FSR's scale (a load of 2/3 on Series S) pointed at a constant equal to
///   `scale`, when this build has one, and its maximum size made the scaled
///   size (vtable slot 11 → slot 10's function).
fn render_scale_patches(base: usize, scale: f32, fsr: bool) -> Vec<Patch> {
    let (Some(minimum), Some(maximum)) = (
        patch_at("render scale: own upscaler minimum", "levers.scale_min", scale.to_le_bytes().to_vec()),
        title::bytes("levers.scale_max.new").and_then(|new| patch_at("render scale: own upscaler maximum = minimum", "levers.scale_max", new)),
    ) else {
        return Vec::new();
    };
    let mut patches = vec![minimum, maximum];
    if !fsr {
        return patches;
    }
    match fsr_scales().iter().find(|(v, _)| (v - scale).abs() < 1e-3) {
        Some(&(_, constant)) => {
            let (Some(load), Some(max_at), Some(max_to)) = (
                title::number("levers.fsr_load.rva").and_then(|n| usize::try_from(n).ok()),
                title::number("levers.fsr_max.expect").and_then(|n| usize::try_from(n).ok()),
                title::number("levers.fsr_max.new").and_then(|n| usize::try_from(n).ok()),
            ) else {
                return patches;
            };
            // vmovss xmm0, [rip + disp32]; the next instruction is at +8.
            let disp = (constant as i64 - (load as i64 + 8)) as i32;
            let mut new = vec![0xC5, 0xFA, 0x10, 0x05];
            new.extend_from_slice(&disp.to_le_bytes());
            patches.extend(patch_at("render scale: FSR scale", "levers.fsr_load", new));
            if let Some(rva) = title::number("levers.fsr_max.rva").and_then(|n| usize::try_from(n).ok()) {
                patches.push(Patch {
                    what: "render scale: FSR maximum = scaled size",
                    rva,
                    expect: ((base + max_at) as u64).to_le_bytes().to_vec(),
                    new: ((base + max_to) as u64).to_le_bytes().to_vec(),
                });
            }
        }
        None => tracing::warn!(
            scale,
            id = "E-LOADER-HOOKS-FSR-CONSTANT-SCALE-0",
            "no FSR constant for this scale; FSR keeps its own (use {OWN_UPSCALER_ENV}=1)"
        ),
    }
    patches
}
/// The scale `VICTORY_RENDER_SCALE` asks for, if valid.
fn parse_scale(text: &str) -> Option<f32> {
    let v: f32 = text.trim().parse().ok()?;
    (0.2..=1.0).contains(&v).then_some(v)
}

/// Applies the resolution levers asked for in the environment
/// ([`RENDER_SCALE_ENV`], [`OWN_UPSCALER_ENV`]). Returns how many applied.
///
/// # Safety
/// As `disarm_watchdog`.
pub(crate) unsafe fn resolution_levers(base: usize, hash: &blake3::Hash) -> usize {
    let scale = std::env::var(RENDER_SCALE_ENV).ok();
    let own = std::env::var_os(OWN_UPSCALER_ENV).is_some_and(|v| v != "0");
    if scale.is_none() && !own {
        return 0;
    }
    // Every image the loader maps comes here (the title's DLLs too); only
    // the executable the title's facts are of has the patched places.
    if !crate::prepare::known_build(hash) {
        tracing::debug!("resolution levers: not the executable the title's facts are of; nothing patched");
        return 0;
    }
    let mut applied = 0;
    if own {
        // SAFETY: forwarded from this function's contract.
        applied += own_upscaler().is_some_and(|p| unsafe { apply(base, &p) }) as usize;
    }
    if let Some(text) = scale {
        match parse_scale(&text) {
            Some(scale) => {
                // With the own upscaler forced, FSR is left as it is.
                for p in render_scale_patches(base, scale, !own) {
                    // SAFETY: forwarded from this function's contract.
                    applied += usize::from(unsafe { apply(base, &p) });
                }
            }
            None => tracing::warn!(text, id = "E-LOADER-HOOKS-WANTS-NUMBER-0-2", "{RENDER_SCALE_ENV} wants a number in 0.2..=1.0"),
        }
    }
    applied
}

/// Environment variable that turns the allocator oracle on (`1`: the hooks and the check; `2`: also stage 2,
/// the watch of the chunk area is told by the oracle instead of by guards, with a judge that gives it up).
pub(crate) const NATIVE_RING_ENV: &str = "VICTORY_NATIVE_RING";

/// A hook of the oracle: at `<key>.rva` the title holds `<key>.expect` (14 bytes or more, whole
/// instructions without relative operands); they are replaced by a jump to a stub that saves what the
/// title may hold in registers, calls `target` with the arguments `args` sets up, restores them, runs
/// the displaced instructions and jumps back.
struct Hook {
    what: &'static str,
    key: &'static str,
    /// Machine code putting the arguments in rcx, rdx, r8 (the registers are saved as: rbx points at
    /// the saved block, rax at +64, rcx at +56, rdx at +48; r14 and r15 are untouched).
    args: &'static [u8],
    target: usize,
}

/// The stub of a hook, to be placed at `at`; `displaced` are the bytes it replaces, `back` where it goes on.
fn stub(h: &Hook, displaced: &[u8], back: usize, at: usize) -> Vec<u8> {
    let mut c: Vec<u8> = Vec::new();
    // push rax rcx rdx r8 r9 r10 r11, pushfq, push rbx; mov rbx, rsp; and rsp, -16; sub rsp, 0xA0
    c.extend([0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x9C, 0x53]);
    c.extend([0x48, 0x89, 0xE3, 0x48, 0x83, 0xE4, 0xF0, 0x48, 0x81, 0xEC, 0xA0, 0, 0, 0]);
    // movdqu [rsp + 0x20 + 16 * i], xmm_i for i in 0..6
    for i in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x7F, 0x44 | (i << 3), 0x24, 0x20 + 16 * i]);
    }
    c.extend(h.args);
    // call [rip + disp] to the pointer after the code (patched below)
    c.extend([0xFF, 0x15, 0, 0, 0, 0]);
    let call_end = c.len();
    for i in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x6F, 0x44 | (i << 3), 0x24, 0x20 + 16 * i]);
    }
    // mov rsp, rbx; pop rbx; popfq; pop r11 r10 r9 r8 rdx rcx rax
    c.extend([0x48, 0x89, 0xDC, 0x5B, 0x9D, 0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58]);
    c.extend(displaced);
    // jmp [rip + 0]; dq back
    c.extend([0xFF, 0x25, 0, 0, 0, 0]);
    c.extend((back as u64).to_le_bytes());
    // the pointer of the call
    let slot = c.len();
    c.extend((h.target as u64).to_le_bytes());
    let disp = (slot - call_end) as i32;
    c[call_end - 4..call_end].copy_from_slice(&disp.to_le_bytes());
    let _ = at;
    c
}

/// Installs the oracle's hooks (`VICTORY_NATIVE_RING`), when the build is the one the title's facts are of
/// and the bytes at both places are the expected ones. Returns how many applied.
///
/// # Safety
/// As `disarm_watchdog`.
pub(crate) unsafe fn native_ring(base: usize, hash: &blake3::Hash) -> usize {
    if !std::env::var_os(NATIVE_RING_ENV).is_some_and(|v| v != "0") || !crate::prepare::known_build(hash) {
        return 0;
    }
    victory_core::ring::set_image(base);
    let hooks = [
        // r14 = allocator, r15 = the record it leaves, rax = the record it takes
        Hook {
            what: "ring: an allocator takes a chunk",
            key: "ring.refill",
            args: &[0x4C, 0x89, 0xF1, 0x4C, 0x89, 0xFA, 0x4C, 0x8B, 0x43, 0x40],
            target: victory_core::ring::refill as *const () as usize,
        },
        // the same refill in the other allocator class: rbx = allocator (saved at +0), r14 = the record it leaves
        Hook {
            what: "ring: an allocator of the other class takes a chunk",
            key: "ring.refill2",
            args: &[0x48, 0x8B, 0x0B, 0x4C, 0x89, 0xF2, 0x4C, 0x8B, 0x43, 0x40],
            target: victory_core::ring::refill as *const () as usize,
        },
        // the third class, which refills in its own function: r14 = allocator, r15 = the record it leaves, rax = the record it takes
        Hook {
            what: "ring: an allocator of the third class takes a chunk",
            key: "ring.refill3",
            args: &[0x4C, 0x89, 0xF1, 0x4C, 0x89, 0xFA, 0x49, 0x89, 0xC0],
            target: victory_core::ring::refill as *const () as usize,
        },
        // rdx = the chunk's record, rcx = the allocator
        Hook {
            what: "ring: a chunk goes back to the pool",
            key: "ring.recycle",
            args: &[0x48, 0x8B, 0x4B, 0x30, 0x48, 0x8B, 0x53, 0x38],
            target: victory_core::ring::recycle as *const () as usize,
        },
    ];
    // SAFETY: forwarded from this function's contract.
    let applied: usize = hooks.iter().map(|h| unsafe { install(base, h) }).sum();
    if applied == hooks.len() && std::env::var_os(NATIVE_RING_ENV).is_some_and(|v| v == "2") {
        victory_core::ring::arm();
    }
    applied
}

/// Environment variable that lets streamed chunks be final from placement to release (`victory_core::finals`).
pub(crate) const STREAMED_FINAL_ENV: &str = "VICTORY_STREAMED_FINAL";

/// The pager's window globals as addresses: window A's base, the windows' size, window B's base.
static WINDOWS: [std::sync::atomic::AtomicUsize; 3] = [const { std::sync::atomic::AtomicUsize::new(0) }; 3];

/// The physical chunks of a resource map: (address in window A, bytes). The map holds the counts of virtual
/// and physical chunks at +0 and +1 and chunks of 24 bytes from +16, the physical after the virtual ones,
/// each with its destination at +8 and its size at +16 (read from the title's placement and release functions).
///
/// # Safety
/// `map` is a resource map the title passed to one of those functions, alive for the call.
unsafe fn physical_chunks(map: *const u8) -> impl Iterator<Item = (usize, usize)> {
    // SAFETY: by the contract, the header.
    let (virtuals, physicals) = if map.is_null() { (0, 0) } else { unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) } };
    (virtuals..virtuals + physicals).map(move |i| {
        // SAFETY: by the contract, the chunks the header counts.
        unsafe {
            let chunk = map.add(16 + 24 * i).cast::<u64>();
            (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
        }
    })
}

/// The address of `at`'s bytes in the other window, or 0.
fn other_window(at: usize) -> usize {
    // SAFETY: the title's globals in its mapped image, their addresses stored before the hooks were placed.
    let read = |i: usize| unsafe { (WINDOWS[i].load(std::sync::atomic::Ordering::Relaxed) as *const usize).read_volatile() };
    let (a, size, b) = (read(0), read(1), read(2));
    if at >= a && at - a < size {
        at - a + b
    } else {
        0
    }
}

/// The physical chunks are made final at a placement (`VICTORY_STREAMED_FINAL`; the placement hook also stands
/// for `VICTORY_STREAM_PAGER` alone, which makes nothing final).
static FINAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The placement hook is in.
static PLACE_HOOKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// What hears of each placement's physical chunks (window A address, bytes; none empty), as a `fn`; 0: none.
static PLACED_SINK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the placement hook is in (`VICTORY_STREAMED_FINAL` or `VICTORY_STREAM_PAGER` asked, the facts there and the
/// bytes the expected ones).
pub fn place_hooked() -> bool {
    PLACE_HOOKED.load(std::sync::atomic::Ordering::Acquire)
}

/// `sink` hears of each placement's physical chunks from now on, on the thread whose place constructors ran
/// (`victory_gpu::mips::placed`: the mip handles' loaded textures of that place).
pub fn on_placed(sink: fn(&[(usize, usize)])) {
    PLACED_SINK.store(sink as usize, std::sync::atomic::Ordering::Release);
}

// Small placements need no heap allocation on the title's streaming thread.
// Preserve the order and all nonempty ranges, including larger placements.
fn with_placement_chunks(chunks: impl Iterator<Item = (usize, usize)>, sink: impl FnOnce(&[(usize, usize)])) {
    let mut chunks = chunks.filter(|&(at, len)| at != 0 && len != 0);
    let mut inline = [(0, 0); 16];
    let mut count = 0;
    for chunk in chunks.by_ref().take(inline.len()) {
        inline[count] = chunk;
        count += 1;
    }
    if let Some(extra) = chunks.next() {
        let heap: Vec<_> = inline.into_iter().chain(std::iter::once(extra)).chain(chunks).collect();
        sink(&heap);
    } else {
        sink(&inline[..count]);
    }
}

/// In place of the title's write-back of a placed resource's chunks (a console cache operation, nothing on
/// this host): the physical chunks are final, and the sink hears of them. Runs on the title's streaming threads.
extern "system" fn chunks_placed(map: *const u8) {
    use std::sync::atomic::Ordering;
    if FINAL.load(Ordering::Relaxed) {
        // SAFETY: the map the title passed.
        for (at, len) in unsafe { physical_chunks(map) } {
            victory_core::finals::make(at, other_window(at), len);
        }
    }
    let sink = PLACED_SINK.load(Ordering::Acquire);
    if sink != 0 {
        // SAFETY: the map the title passed.
        let chunks = unsafe { physical_chunks(map) };
        // SAFETY: a `fn(&[(usize, usize)])` stored by `on_placed`.
        let sink: fn(&[(usize, usize)]) = unsafe { std::mem::transmute::<usize, fn(&[(usize, usize)])>(sink) };
        with_placement_chunks(chunks, sink);
    }
}

fn chunk_ends(at: usize, len: usize) {
    victory_core::finals::end(at, len);
    let other = other_window(at);
    if other != 0 {
        victory_core::finals::end(other, len);
    }
}

/// Ahead of the title's release of one chunk (address, size, is physical).
extern "system" fn chunk_released(at: usize, len: usize, physical: usize) {
    if physical & 0xff != 0 {
        chunk_ends(at, len.max(1));
    }
}

/// Ahead of the title's release of a resource map: all its physical chunks (small ones and whole maps go
/// back without the release of one chunk).
extern "system" fn map_released(_manager: usize, map: *const u8) {
    // SAFETY: the map the title passed.
    for (at, len) in unsafe { physical_chunks(map) } {
        chunk_ends(at, len.max(1));
    }
}

/// Installs the three hooks of `VICTORY_STREAMED_FINAL`, all or none (a placement without its releases would
/// leave memory final after it was given to another); with `VICTORY_STREAM_PAGER=1` alone, the placement hook only
/// (it makes nothing final then; the mip front end, which goes in with the pager, hears of the placements,
/// [`on_placed`]). Returns how many applied.
///
/// # Safety
/// As `disarm_watchdog`.
pub(crate) unsafe fn streamed_final(base: usize, hash: &blake3::Hash) -> usize {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE as RWX, VirtualAlloc};
    let finals = std::env::var_os(STREAMED_FINAL_ENV).is_some_and(|v| v != "0");
    let pager = std::env::var("VICTORY_STREAM_PAGER").is_ok_and(|v| v.trim() == "1");
    if !(finals || pager) || !crate::prepare::known_build(hash) {
        return 0;
    }
    // (key, target, whether the whole function is left out: its bytes are replaced by a return)
    let table = [
        ("streamed.release", chunk_released as *const () as usize, false),
        ("streamed.release_map", map_released as *const () as usize, false),
        ("streamed.place", chunks_placed as *const () as usize, true),
    ];
    for (slot, key) in WINDOWS.iter().zip(["streamed.window_a", "streamed.window_size", "streamed.window_b"]) {
        let Some(rva) = title::number(key).and_then(|n| usize::try_from(n).ok()) else {
            return 0;
        };
        slot.store(base + rva, std::sync::atomic::Ordering::Relaxed);
    }
    let mut found = Vec::new();
    for (key, target, whole) in table.into_iter().filter(|&(key, ..)| finals || key == "streamed.place") {
        let (Some(rva), Some(expect)) = (
            title::number(&format!("{key}.rva")).and_then(|n| usize::try_from(n).ok()),
            title::bytes(&format!("{key}.expect")),
        ) else {
            return 0;
        };
        // SAFETY: the offset is inside the mapped code of this exact build.
        if expect.len() < 14 || unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expect.len()) } != expect.as_slice() {
            return 0;
        }
        found.push((rva, expect, target, whole));
    }
    let mut applied = 0;
    for (rva, expect, target, whole) in found {
        let h = Hook { what: "streamed chunks final", key: "", args: &[], target };
        let ret = [0xC3];
        let code = stub(&h, if whole { &ret } else { &expect }, base + rva + expect.len(), 0);
        // SAFETY: a new executable block for the stub.
        let block = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, RWX) } as *mut u8;
        if block.is_null() {
            break;
        }
        // SAFETY: the block is ours and large enough.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), block, code.len()) };
        let mut jump = vec![0xFF, 0x25, 0, 0, 0, 0];
        jump.extend((block as u64).to_le_bytes());
        jump.resize(expect.len(), 0x90);
        // SAFETY: forwarded from this function's contract.
        if !unsafe { apply(base, &Patch { what: h.what, rva, expect, new: jump }) } {
            // (The releases come first: without them the placement is not hooked.)
            break;
        }
        applied += 1;
        if whole {
            FINAL.store(finals, std::sync::atomic::Ordering::Relaxed);
            PLACE_HOOKED.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    applied
}

/// Places one stub hook: 1 when the facts are there and the bytes are the expected ones.
///
/// # Safety
/// As `disarm_watchdog`.
unsafe fn install(base: usize, h: &Hook) -> usize {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, VirtualAlloc};
    let (Some(rva), Some(expect)) = (
        title::number(&format!("{}.rva", h.key)).and_then(|n| usize::try_from(n).ok()),
        title::bytes(&format!("{}.expect", h.key)),
    ) else {
        return 0;
    };
    if expect.len() < 14 {
        return 0;
    }
    let at = base + rva;
    // SAFETY: the offset is inside the mapped code of this exact build.
    let now = unsafe { std::slice::from_raw_parts(at as *const u8, expect.len()) };
    if now != expect.as_slice() {
        tracing::warn!(what = h.what, id = "E-LOADER-HOOKS-HOOK-SKIPPED-BYTES-EXPECTED", "hook skipped: the bytes are not the expected ones");
        return 0;
    }
    let code = stub(h, &expect, at + expect.len(), 0);
    // SAFETY: a new executable block for the stub.
    let block = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
    if block.is_null() {
        return 0;
    }
    // SAFETY: the block is ours and large enough.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), block, code.len()) };
    let mut jump = vec![0xFF, 0x25, 0, 0, 0, 0];
    jump.extend((block as u64).to_le_bytes());
    jump.resize(expect.len(), 0x90);
    let p = Patch { what: h.what, rva, expect, new: jump };
    // SAFETY: forwarded from this function's contract.
    usize::from(unsafe { apply(base, &p) })
}

/// # Safety
/// See `disarm_watchdog`.
unsafe fn apply(base: usize, p: &Patch) -> bool {
    let at = (base + p.rva) as *mut u8;
    // SAFETY: the offset is inside the mapped code of this exact build.
    let now = unsafe { std::slice::from_raw_parts(at, p.expect.len()) };
    if now != p.expect || p.new.len() != p.expect.len() {
        tracing::warn!(what = p.what, id = "E-LOADER-HOOKS-HOOK-SKIPPED-BYTES-EXPECTED", "hook skipped: the bytes are not the expected ones");
        return false;
    }
    let mut old = 0;
    // SAFETY: changing the protection of those bytes only, restored below.
    if unsafe { VirtualProtect(at as _, p.new.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    // SAFETY: writable now; the bytes are the ones checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(p.new.as_ptr(), at, p.new.len());
        VirtualProtect(at as _, p.new.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, p.new.len());
    }
    tracing::info!(what = p.what, "hook applied");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_chunks_preserve_nonempty_ranges_at_inline_boundary() {
        for count in [0, 1, 15, 16, 17, 255] {
            let expected: Vec<_> = (1..=count).map(|at| (at, at * 4096)).collect();
            let input = expected.iter().flat_map(|&chunk| [(0, 4096), chunk, (4096, 0)]);
            let mut calls = 0;
            with_placement_chunks(input, |chunks| {
                calls += 1;
                assert_eq!(chunks, expected.as_slice());
            });
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn scales_outside_the_floor_are_refused() {
        assert_eq!(parse_scale("0.5"), Some(0.5));
        assert_eq!(parse_scale(" 1 "), Some(1.0));
        assert_eq!(parse_scale("0.1"), None);
        assert_eq!(parse_scale("1.5"), None);
        assert_eq!(parse_scale("half"), None);
    }

    #[test]
    fn half_scale_patches_both_upscalers() {
        let Some(scale_half) = fsr_scales().into_iter().find(|(v, _)| *v == 0.5) else { return };
        let base = 0x7ff0_0000_0000;
        let p = render_scale_patches(base, 0.5, true);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0].new, 0.5f32.to_le_bytes());
        // The FSR load now reads the 0.5 constant: disp from the next instruction.
        let load = title::number("levers.fsr_load.rva").unwrap() as i64;
        assert_eq!(p[2].new[4..], ((scale_half.1 as i64 - (load + 8)) as i32).to_le_bytes());
        assert_eq!(p[3].new, ((base + title::number("levers.fsr_max.new").unwrap() as usize) as u64).to_le_bytes());
        assert!(p.iter().all(|p| p.new.len() == p.expect.len()));
    }

    #[test]
    fn odd_scales_patch_only_the_own_upscaler() {
        if own_upscaler().is_none() {
            return;
        }
        assert_eq!(render_scale_patches(0, 0.6, true).len(), 2);
        assert_eq!(render_scale_patches(0, 0.5, false).len(), 2);
    }
}
