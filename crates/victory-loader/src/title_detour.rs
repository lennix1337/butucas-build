//! Detours of whole title functions and of single calls, at places the title folder's facts name
//! (`<key>.rva`, `<key>.expect`, and for an entry whose moved instructions hold one rip-relative
//! displacement, `<key>.rip`: its offset in `expect`). The build's hash and the bytes are checked; nothing
//! is changed otherwise. What the hooks do is the caller's (`victory_gpu::title_races`).

use std::sync::atomic::{AtomicUsize, Ordering};

use victory_core::title;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip + 0]` and the address.
fn far_jump(to: usize) -> [u8; 14] {
    let mut c = [0u8; 14];
    c[..2].copy_from_slice(&[0xFF, 0x25]);
    c[6..].copy_from_slice(&(to as u64).to_le_bytes());
    c
}

/// The place and bytes under `key`, if the image holds exactly them.
///
/// # Safety
/// `base` is a mapped image of `size` bytes.
unsafe fn place(base: usize, size: usize, key: &str) -> Option<(usize, Vec<u8>)> {
    let rva = usize::try_from(title::number(&format!("{key}.rva"))?).ok()?;
    let expect = title::bytes(&format!("{key}.expect"))?;
    if rva.checked_add(expect.len())? > size {
        return None;
    }
    // SAFETY: inside the image, checked above.
    let now = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expect.len()) };
    (now == expect.as_slice()).then_some((base + rva, expect))
}

/// Whether the image is the known build and holds the bytes of `key`, five or more: for hooks that go in all or none.
///
/// # Safety
/// `base` is a mapped image of `size` bytes whose original BLAKE3 is `hash`.
pub unsafe fn present(base: usize, size: usize, hash: &blake3::Hash, key: &str) -> bool {
    // SAFETY: the caller's.
    crate::prepare::known_build(hash) && unsafe { place(base, size, key) }.is_some_and(|(_, expect)| expect.len() >= 5)
}

/// Whether the image is the known build and holds the bytes of `key` (any length): for places rewritten in place.
///
/// # Safety
/// As [`present`].
pub unsafe fn matches(base: usize, size: usize, hash: &blake3::Hash, key: &str) -> bool {
    // SAFETY: the caller's.
    crate::prepare::known_build(hash) && unsafe { place(base, size, key) }.is_some()
}

/// Writes `new`, as long as the bytes of `key`, over them.
///
/// # Safety
/// As [`present`], no title code is running yet, and `new` is code that may stand there.
pub unsafe fn rewrite(base: usize, size: usize, hash: &blake3::Hash, key: &str, new: &[u8]) -> bool {
    if !crate::prepare::known_build(hash) {
        return false;
    }
    // SAFETY: the caller's.
    let Some((at, expect)) = (unsafe { place(base, size, key) }) else { return false };
    // SAFETY: the bytes compared above; no title code runs yet.
    expect.len() == new.len() && unsafe { write_code(at, new) }
}

/// Writes `new` over the `expect` bytes at `rva`, if they are there.
///
/// # Safety
/// `base` is the mapped image of `size` bytes whose bytes there are code or data no thread uses yet.
pub unsafe fn bytes_at(base: usize, size: usize, rva: usize, expect: &[u8], new: &[u8]) -> bool {
    if expect.len() != new.len() || rva.checked_add(expect.len()).is_none_or(|end| end > size) {
        return false;
    }
    // SAFETY: inside the image, checked above.
    let same = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expect.len()) } == expect;
    // SAFETY: the bytes compared; the caller's.
    same && unsafe { write_code(base + rva, new) }
}

/// `len` bytes of zeroed data within reach of a `rip`-relative displacement from the image around `near`.
pub fn near_data(near: usize, len: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    (1..0x4000usize).find_map(|step| {
        let at = (near & !0xFFFF) + 0x0100_0000 + step * 0x1_0000;
        // SAFETY: asks for fresh pages at `at`; a taken place makes it return null.
        let page = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        (page != 0 && page.abs_diff(near) < 0x7000_0000).then_some(page)
    })
}

/// Writes `new` over title code at `at`.
///
/// # Safety
/// `new.len()` bytes of mapped code at `at`, which no thread runs.
unsafe fn write_code(at: usize, new: &[u8]) -> bool {
    let mut old = 0;
    // SAFETY: the caller's; the protection is put back.
    unsafe {
        if VirtualProtect(at as _, new.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(new.as_ptr(), at as *mut u8, new.len());
        VirtualProtect(at as _, new.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, new.len());
    }
    true
}

/// A 5-byte branch (`0xE9` jump or `0xE8` call) at `at` to `to`, which must be within reach.
fn branch(op: u8, at: usize, to: usize) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let mut c = [op, 0, 0, 0, 0];
    c[1..].copy_from_slice(&rel.to_le_bytes());
    Some(c)
}

/// Sends the title function at `key` to `hook`; `original` gets the address that runs it as it was
/// (the moved instructions, then a jump back). `expect` is whole instructions, five bytes or more.
///
/// # Safety
/// `base` is the mapped image of `size` bytes whose original BLAKE3 is `hash`, no title code is running
/// yet, and `hook` has the function's signature.
pub unsafe fn entry(base: usize, size: usize, hash: &blake3::Hash, key: &str, hook: usize, original: &AtomicUsize) -> bool {
    if !crate::prepare::known_build(hash) {
        return false;
    }
    // SAFETY: the caller's.
    let Some((at, expect)) = (unsafe { place(base, size, key) }) else { return false };
    if expect.len() < 5 {
        return false;
    }
    // The block: a hop to the hook, then the moved instructions and the jump back.
    let mut code = far_jump(hook).to_vec();
    code.extend(&expect);
    code.extend(far_jump(at + expect.len()));
    let Some(block) = crate::fence_park::code_near(at, &code) else { return false };
    let moved = block + 14;
    if let Some(offset) = title::number(&format!("{key}.rip")).and_then(|n| usize::try_from(n).ok()) {
        if offset + 4 > expect.len() {
            return false;
        }
        let old = i32::from_le_bytes([expect[offset], expect[offset + 1], expect[offset + 2], expect[offset + 3]]);
        let Ok(new) = i32::try_from(i64::from(old) + at as i64 - moved as i64) else { return false };
        // SAFETY: inside our own page, which is writable.
        unsafe { std::ptr::write_unaligned((moved + offset) as *mut i32, new) };
    }
    let Some(jump) = branch(0xE9, at, block) else { return false };
    let mut new = jump.to_vec();
    new.resize(expect.len(), 0x90);
    original.store(moved, Ordering::Release);
    // SAFETY: the bytes compared above; no title code runs yet.
    unsafe { write_code(at, &new) }
}

/// Where the title's direct call at `key` (`expect`: its five bytes) goes, as an address: what a hook put there
/// by [`call`] stands in for.
pub fn called(base: usize, key: &str) -> Option<usize> {
    let rva = usize::try_from(title::number(&format!("{key}.rva"))?).ok()?;
    let [0xE8, a, b, c, d] = title::bytes(&format!("{key}.expect"))?[..] else { return None };
    (base + rva + 5).checked_add_signed(i32::from_le_bytes([a, b, c, d]) as isize)
}

/// Points the title's direct call at `key` (`expect`: its five bytes) at `hook`.
///
/// # Safety
/// As [`entry`], and `hook` has the called function's signature.
pub unsafe fn call(base: usize, size: usize, hash: &blake3::Hash, key: &str, hook: usize) -> bool {
    if !crate::prepare::known_build(hash) {
        return false;
    }
    // SAFETY: the caller's.
    let Some((at, expect)) = (unsafe { place(base, size, key) }) else { return false };
    if expect.len() != 5 || expect[0] != 0xE8 {
        return false;
    }
    let Some(hop) = crate::fence_park::code_near(at, &far_jump(hook)) else { return false };
    // SAFETY: the five bytes compared above; no title code runs yet.
    branch(0xE8, at, hop).is_some_and(|new| unsafe { write_code(at, &new) })
}

/// Points a call through a register at `hook`. The bytes at `key` are the instructions that finish its arguments and
/// then `call qword [rbx]` or `call qword [rbx+imm8]`, five bytes or more in all: the instructions run in a near
/// block, which then jumps to `hook`, so `hook` returns to the title where the call did and finds the called
/// function through the registers the call had.
///
/// # Safety
/// As [`entry`]; no branch lands past the first of those bytes, the instructions before the call hold nothing
/// relative to their own place, and `hook` takes the called function's arguments and finds that function in them.
pub unsafe fn call_through(base: usize, size: usize, hash: &blake3::Hash, key: &str, hook: usize) -> bool {
    if !crate::prepare::known_build(hash) {
        return false;
    }
    // SAFETY: the caller's.
    let Some((at, expect)) = (unsafe { place(base, size, key) }) else { return false };
    // SAFETY: the bytes compared above; the caller's.
    unsafe { through(at, &expect, hook) }
}

/// The write of [`call_through`] on the `expect` bytes at `at`.
///
/// # Safety
/// As [`call_through`], with `expect` standing at `at`.
unsafe fn through(at: usize, expect: &[u8], hook: usize) -> bool {
    let call = match expect {
        [.., 0xFF, 0x13] => 2,
        [.., 0xFF, 0x53, _] => 3,
        _ => return false,
    };
    if expect.len() < 5 {
        return false;
    }
    let mut block = expect[..expect.len() - call].to_vec();
    block.extend(far_jump(hook));
    let Some(block) = crate::fence_park::code_near(at, &block) else { return false };
    // The new call ends where the old one did, so it returns to the same place.
    let Some(jump) = branch(0xE8, at + expect.len() - 5, block) else { return false };
    let mut new = vec![0x90; expect.len() - 5];
    new.extend(jump);
    // SAFETY: the caller's; no title code runs yet.
    unsafe { write_code(at, &new) }
}
