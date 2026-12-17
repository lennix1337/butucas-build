//! Detours: our code in place of a title function, which stays callable.
//!
//! ```text
//! function:  jmp relay              ; E9 rel32, over its first instructions
//! relay:     jmp [rip+0]; <hook>    ; FF 25 00000000, imm64
//! original:  <the instructions the jump displaced>
//!            jmp [rip+0]; <function + their length>
//! ```
//!
//! The relay and the copy lie in a page of ours within reach of a 32-bit
//! jump of the function (as the TLS thunks do, `crate::tls`); the hook may
//! lie anywhere. Calling `original` runs the function as it was: no
//! register is touched on either way, and from the end of the displaced
//! instructions on the function's frame and unwind data are its own (a
//! stack walk from inside it passes through the hook's frame to the
//! title's caller). The copy itself has no unwind data: a walk of a thread
//! caught in those few instructions reads it as a leaf.
//!
//! shortcut: there is no instruction decoder here. The caller names the
//! displaced bytes (whole instructions, five bytes or more, from the
//! disassembly of the one build the hook is for), and they are compared
//! with the image before anything is written, so another build is refused
//! and not broken. A moved instruction needs one thing changed, a
//! RIP-relative displacement, and the caller says where those lie.
//! Relative branches and calls cannot be displaced, nor can instructions
//! another branch of the function jumps to.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip+0]`, followed by the address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = JUMP.len() + 8;
/// The most bytes a detour displaces: a five-byte jump can end inside an
/// instruction of up to fifteen.
const MAX_DISPLACED: usize = 19;
/// One detour's room in a page: the relay, the copy and the jump back.
const SLOT: usize = (JUMP_LEN + MAX_DISPLACED + JUMP_LEN).next_multiple_of(16);
const PAGE: usize = 0x1000;
/// How far from a function a page of an earlier detour may lie to serve it
/// too. A new page lies within 1 GiB (`crate::tls::near`), and a 32-bit
/// displacement reaches 2 GiB: the rest is for what the displaced
/// instructions address, elsewhere in the function's image.
const REACH: usize = 0x6000_0000;

/// Our pages and how much of each is used.
static PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

#[derive(Debug, thiserror::Error)]
pub enum DetourError {
    #[error("a detour displaces 5 to {MAX_DISPLACED} bytes and a patch as many as it replaces, not {0}")]
    Length(usize),
    #[error("a displacement at {0} is not inside the displaced bytes")]
    Displacement(usize),
    #[error("the code at {0:#x} is not the code the hook was written for")]
    OtherCode(usize),
    #[error("no free page near {0:#x}")]
    NoRoom(usize),
    #[error("{0:#x} is out of reach of a 32-bit displacement")]
    Reach(usize),
    #[error("the code at {0:#x} cannot be made writable")]
    Protect(usize),
    #[error("the instruction cache for code at {0:#x} cannot be flushed")]
    Flush(usize),
}

/// Puts `hook` in place of the function at `target`, whose first bytes are
/// `displaced`, and stores in `original` what to call for the function as
/// it was (same signature), before the first call can reach the hook.
/// `rip_relative` holds the offsets in `displaced` of the 32-bit
/// displacements of RIP-relative operands. On an error the function is as
/// it was.
///
/// # Safety
/// `target` is the start of a function in mapped code whose first
/// `displaced.len()` bytes are whole instructions that no branch targets and
/// that hold no relative branch; `hook` has the function's signature and
/// lives as long as the process; no thread is executing those bytes (the
/// write over them is not atomic: detours go in before the title runs).
pub unsafe fn detour(
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), DetourError> {
    // SAFETY: forwarded from the caller's contract.
    unsafe { detour_in(&PAGES, target, displaced, rip_relative, hook, original) }
}

unsafe fn detour_in(
    pool: &Mutex<Vec<(usize, usize)>>,
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), DetourError> {
    let len = displaced.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(DetourError::Length(len));
    }
    if let Some(&at) = rip_relative.iter().find(|&&at| at + 4 > len) {
        return Err(DetourError::Displacement(at));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != displaced {
        return Err(DetourError::OtherCode(target));
    }
    let mut pages = pool.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let copy = relay + JUMP_LEN;

    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    code.extend_from_slice(displaced);
    for &at in rip_relative {
        // The operand is where it was; the instruction is not.
        let field = JUMP_LEN + at;
        let old = i32::from_le_bytes(code[field..field + 4].try_into().expect("four bytes"));
        let aimed = (target + at + 4).wrapping_add_signed(old as isize);
        let new = i32::try_from(aimed as i64 - (copy + at + 4) as i64)
            .map_err(|_| DetourError::Reach(aimed))?;
        code[field..field + 4].copy_from_slice(&new.to_le_bytes());
    }
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&((target + len) as u64).to_le_bytes());
    let jump = i32::try_from(relay as i64 - (target + 5) as i64)
        .map_err(|_| DetourError::Reach(relay))?;

    // SAFETY: our page, executable whenever a detour in it can run (other
    // slots of it may be running now); then the function's first bytes, by
    // contract, made writable for the jump and given their protection back.
    unsafe {
        let mut target_old = 0u32;
        if VirtualProtect(target as *const _, len, PAGE_EXECUTE_READWRITE, &mut target_old) == 0 {
            return Err(DetourError::Protect(target));
        }
        let mut relay_old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut relay_old) == 0 {
            VirtualProtect(target as *const _, len, target_old, &mut target_old);
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut relay_old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
        // Publish only after both writable protections succeeded, but
        // before the target can reach the hook.
        pages[index].1 = used + SLOT;
        original.store(copy, Ordering::Release);

        let entry = std::slice::from_raw_parts_mut(target as *mut u8, len);
        // The jump, and traps over what is left of the last instruction.
        entry[0] = 0xE9;
        entry[1..5].copy_from_slice(&jump.to_le_bytes());
        entry[5..].fill(0xCC);
        VirtualProtect(target as *const _, len, target_old, &mut target_old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, len);
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        relay = format_args!("{relay:#x}"),
        hook = format_args!("{hook:#x}"),
        "detour: placed"
    );
    Ok(())
}

/// The 32-bit displacement that takes a five-byte jump or call at `target`
/// to `hook`: to the hook itself where it is in reach, else to a relay
/// (`jmp [rip+0]; <hook>`) in a page of ours near `target`.
fn reach(target: usize, hook: usize) -> Result<i32, DetourError> {
    let aim = |to: usize| i32::try_from(to as i64 - (target + 5) as i64).ok();
    if let Some(jump) = aim(hook) {
        return Ok(jump);
    }
    let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let relay = page + used;
    let jump = aim(relay).ok_or(DetourError::Reach(relay))?;
    let mut code = Vec::with_capacity(JUMP_LEN);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    // SAFETY: our page, executable whenever a detour in it can run.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
    }
    pages[index].1 = used + SLOT;
    Ok(jump)
}

/// Makes the call at `target` (the five bytes `old`: `E8` and a 32-bit
/// displacement) call `hook` in place of the function it named; the
/// arguments and the return are the instruction's own, so `hook` has the
/// signature of the function it stands in for at this one site. On an error
/// the code is as it was.
///
/// # Safety
/// `target` is a direct call in mapped code whose bytes are `old`; `hook`
/// may be called there and lives as long as the process; no thread is
/// executing those bytes (they go in before the title runs).
pub unsafe fn call_site(target: usize, old: &[u8; 5], hook: usize) -> Result<(), DetourError> {
    if old[0] != 0xE8 {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, 5) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let to = reach(target, hook)?;
    let mut new = [0xE8u8; 5];
    new[1..].copy_from_slice(&to.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch(target, old, &new) }
}

/// Writes `new` over the bytes `old` of title code at `target` (whole
/// instructions of the same length). On an error the code is as it was.
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions, and
/// `new` is code that may stand there; no thread is executing those bytes
/// (patches go in before the title runs).
pub unsafe fn patch(target: usize, old: &[u8], new: &[u8]) -> Result<(), DetourError> {
    let len = old.len();
    if len == 0 || new.len() != len {
        return Err(DetourError::Length(new.len()));
    }
    // SAFETY: mapped code, by contract; made writable for the write and
    // given its protection back.
    unsafe {
        if std::slice::from_raw_parts(target as *const u8, len) != old {
            return Err(DetourError::OtherCode(target));
        }
        let mut before = 0u32;
        if VirtualProtect(target as *const _, len, PAGE_EXECUTE_READWRITE, &mut before) == 0 {
            return Err(DetourError::Protect(target));
        }
        std::ptr::copy_nonoverlapping(new.as_ptr(), target as *mut u8, len);
        VirtualProtect(target as *const _, len, before, &mut before);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, len);
    }
    Ok(())
}

/// Puts `stub` (position-independent code that ends in `ret` and leaves
/// every register the title's code at `target` still needs) in a page of
/// ours near `target` and writes a call to it over the instructions `old`
/// there (whole instructions, five bytes or more; what is left of them
/// becomes no-ops). The stub does what `old` did, and more. On an error the
/// code is as it was.
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions that no
/// branch enters but at their first; `stub` may run in their place; no
/// thread is executing those bytes (stubs go in before the title runs).
pub unsafe fn call_stub(target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    // SAFETY: forwarded from the caller.
    unsafe { call_stub_in(&PAGES, target, old, stub) }
}

unsafe fn call_stub_in(pool: &Mutex<Vec<(usize, usize)>>, target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    if !(5..=MAX_DISPLACED).contains(&old.len()) {
        return Err(DetourError::Length(old.len()));
    }
    if stub.is_empty() || stub.len() > SLOT {
        return Err(DetourError::Length(stub.len()));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, old.len()) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let mut pages = pool.lock().unwrap_or_else(|e| e.into_inner());
    let serves = |&(page, used): &(usize, usize)| page.abs_diff(target) <= REACH && used + SLOT <= PAGE;
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = crate::tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, used) = pages[index];
    let at = page + used;
    let to = i32::try_from(at as i64 - (target + 5) as i64).map_err(|_| DetourError::Reach(at))?;
    let mut new = vec![0x90u8; old.len()];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&to.to_le_bytes());
    // SAFETY: our page; no slot is published until the target patch succeeds.
    unsafe {
        let mut was = 0u32;
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut was) == 0 {
            return Err(DetourError::Protect(page));
        }
        std::ptr::copy_nonoverlapping(stub.as_ptr(), at as *mut u8, stub.len());
        if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut was) == 0 {
            return Err(DetourError::Protect(page));
        }
        if FlushInstructionCache(GetCurrentProcess(), at as *const _, stub.len()) == 0 {
            return Err(DetourError::Flush(at));
        }
        patch(target, old, &new)?;
    }
    pages[index].1 = used + SLOT;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
        MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile, VirtualAlloc, VirtualFree,
    };

    // The loader does not enable windows-sys's Win32_Security feature.
    // This test only passes NULL for SECURITY_ATTRIBUTES; no new dependency
    // or feature is needed for the Win32 fixture.
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        #[link_name = "CreateFileMappingW"]
        fn create_file_mapping(
            file: HANDLE, attributes: *const std::ffi::c_void, protect: u32,
            size_high: u32, size_low: u32, name: *const u16,
        ) -> HANDLE;
    }

    #[test]
    fn call_stub_rejects_empty_and_mismatched_input_before_allocating() {
        let bytes = [0x90u8; 5];
        let target = bytes.as_ptr() as usize;
        let pool = Mutex::new(Vec::new());
        // SAFETY: readable input; both paths must reject before any write.
        unsafe {
            assert!(matches!(call_stub_in(&pool, target, &bytes, &[]), Err(DetourError::Length(0))));
            assert!(matches!(call_stub_in(&pool, target, &[0xCC; 5], &[0xC3]), Err(DetourError::OtherCode(at)) if at == target));
        }
        assert!(pool.into_inner().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[test]
    fn refused_call_stub_target_leaves_slot_unused() {
        let bytes = [0x90u8; 5];
        let pool = Mutex::new(Vec::new());
        // SAFETY: own section and views; no executing code.
        unsafe {
            let mapping = create_file_mapping(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, PAGE as u32, std::ptr::null());
            assert!(!mapping.is_null());
            let rw = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, PAGE);
            assert!(!rw.Value.is_null());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), rw.Value.cast::<u8>(), bytes.len());
            assert_ne!(UnmapViewOfFile(rw), 0);
            let ro = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, PAGE);
            assert!(!ro.Value.is_null());
            let target = ro.Value as usize;
            assert!(matches!(call_stub_in(&pool, target, &bytes, &[0xC3]), Err(DetourError::Protect(at)) if at == target));
            assert_eq!(std::slice::from_raw_parts(target as *const u8, bytes.len()), &bytes);
            for (page, used) in pool.into_inner().unwrap_or_else(|e| e.into_inner()) {
                assert_eq!(used, 0);
                assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
            }
            assert_ne!(UnmapViewOfFile(ro), 0);
            assert_ne!(CloseHandle(mapping), 0);
        }
    }

    #[test]
    fn refused_target_protection_does_not_publish_relay() {
        extern "system" fn hook() {}

        // A read-only view of a non-executable section is readable but
        // cannot be made executable/writable with VirtualProtect.
        let stub = [0x90u8; 5];
        let pool = Mutex::new(Vec::new());
        let original = AtomicUsize::new(17);
        // SAFETY: owned Win32 views; no code is executing in either view.
        unsafe {
            let mapping = create_file_mapping(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, PAGE as u32, std::ptr::null());
            assert!(!mapping.is_null());
            let rw = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, PAGE);
            assert!(!rw.Value.is_null());
            std::ptr::copy_nonoverlapping(stub.as_ptr(), rw.Value.cast::<u8>(), stub.len());
            assert_ne!(UnmapViewOfFile(rw), 0);
            let ro = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, PAGE);
            assert!(!ro.Value.is_null());
            let target = ro.Value as usize;
            let err = detour_in(&pool, target, &stub, &[], hook as *const () as usize, &original).unwrap_err();
            assert!(matches!(err, DetourError::Protect(at) if at == target));
            assert_eq!(original.load(Ordering::Acquire), 17);
            assert_eq!(std::slice::from_raw_parts(target as *const u8, stub.len()), &stub);
            for (page, used) in pool.into_inner().unwrap_or_else(|e| e.into_inner()) {
                assert_eq!(used, 0);
                assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
            }
            assert_ne!(UnmapViewOfFile(ro), 0);
            assert_ne!(CloseHandle(mapping), 0);
        }
    }

    #[test]
    fn successful_detour_preserves_rip_relative_original() {
        static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn hook(x: u32) -> u32 {
            // SAFETY: the detour publishes the matching trampoline before
            // the hook can be called.
            let original: extern "system" fn(u32) -> u32 = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
            original(x) + 100
        }

        // mov eax,[rip+10]; add eax,ecx; ret; data at offset 16.
        let displaced = [0x8b, 0x05, 0x0a, 0, 0, 0];
        let mut code = [0u8; 20];
        code[..6].copy_from_slice(&displaced);
        code[6..9].copy_from_slice(&[0x01, 0xc8, 0xc3]);
        code[16..20].copy_from_slice(&42u32.to_le_bytes());
        let pool = Mutex::new(Vec::new());
        // SAFETY: owned private executable page, matching x64 ABI;
        // neither the page nor its relay is executing during the patch.
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            assert!(!mem.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), mem.cast::<u8>(), code.len());
            let mut old = 0;
            assert_ne!(VirtualProtect(mem, PAGE, PAGE_EXECUTE_READ, &mut old), 0);
            assert_ne!(FlushInstructionCache(GetCurrentProcess(), mem, code.len()), 0);
            let func: extern "system" fn(u32) -> u32 = std::mem::transmute(mem);
            assert_eq!(func(5), 47);
            detour_in(&pool, mem as usize, &displaced, &[2], hook as *const () as usize, &ORIGINAL).unwrap();
            assert_ne!(ORIGINAL.load(Ordering::Acquire), 0);
            assert_eq!(func(5), 147);
            ORIGINAL.store(0, Ordering::Release);
            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
            for (page, used) in pool.into_inner().unwrap_or_else(|e| e.into_inner()) {
                assert_eq!(used, SLOT);
                assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
            }
        }
    }
}
