//! `VICTORY_CB_ALIGN256=1` or `=2` (off without it, read once by the launcher that
//! calls [`apply`] or [`apply_allocator`]): the title's constant blocks start on 256
//! bytes, not 16. `1` changes the callers that name 16 (those the title's facts
//! list, on both of the contexts' chunks); `2` changes the bump function they all
//! end in, so that every request for 16 (the callers of `1`, those that reach it
//! through a method table, the second queue's) gets 256.
//!
//! The title copies each draw's constants into a bump allocator that hands out
//! memory from the top of a chunk downwards, rounding the start down to the
//! alignment the caller asks for. Its callers ask for 16, with an immediate
//! (`mov r8d, imm32` before the call). A constant buffer view of the host needs
//! 256, so a constant block that is the title's own bytes could not be read
//! where it lies (`VICTORY_TABLES_INPLACE`); with 256 asked, it can.
//!
//! What this changes and what it does not: only the rounding of a block's
//! start (the allocator takes the padding from the chunk's room, and asks a new
//! chunk when it is out). The size of a block, the chunk size, the chunk count,
//! the offsets the title stores (they are bytes from the chunk base, never
//! divided) and the size fields (rounded to 16 from the size) do not change.
//! The title already asks for 256 at one site of its own.
//!
//! The sites are facts of the title and lie in its `title` folder
//! ([`victory_core::title`], keys `cbalign.N.window`, `.imm`, `.bytes`: the
//! image offset of the window, the immediate's offset in it, the window's
//! bytes). Each window's bytes are compared before anything is written; a site
//! that differs is left alone and said so. Without the facts nothing is done.

use std::sync::OnceLock;
use victory_core::title;

/// The alignment asked for in place of 16.
pub const ALIGN: u32 = 256;

/// A `mov r8d, imm32` of the title to change: the window's offset in the
/// image, the immediate's offset in the window and the window's bytes.
pub struct Site {
    pub window: usize,
    pub imm: usize,
    pub bytes: &'static [u8],
}

/// The sites as the title's facts give them (`cbalign.N.*`, N from 0), read
/// once. Empty without them.
pub fn sites() -> &'static [Site] {
    static SITES: OnceLock<Vec<Site>> = OnceLock::new();
    SITES.get_or_init(|| {
        (0..)
            .map_while(|n| {
                let key = |field: &str| format!("cbalign.{n}.{field}");
                Some(Site {
                    window: usize::try_from(title::number(&key("window"))?).ok()?,
                    imm: usize::try_from(title::number(&key("imm"))?).ok()?,
                    bytes: Box::leak(title::bytes(&key("bytes"))?.into_boxed_slice()),
                })
            })
            .collect()
    })
}

/// The allocator's own line that turns the alignment asked for into a mask (`dec r8d`, then the
/// `add rax, r11` after it, six bytes in all, no jump lands inside): the window's offset in the
/// image, the line's offset in the window and the window's bytes (`cbalign.alloc.*`).
pub fn allocator() -> Option<&'static Site> {
    static SITE: OnceLock<Option<Site>> = OnceLock::new();
    SITE.get_or_init(|| {
        Some(Site {
            window: usize::try_from(title::number("cbalign.alloc.window")?).ok()?,
            imm: usize::try_from(title::number("cbalign.alloc.at")?).ok()?,
            bytes: Box::leak(title::bytes("cbalign.alloc.bytes")?.into_boxed_slice()),
        })
    })
    .as_ref()
}

/// The code at `to` for the allocator's line (`dec r8d` ; `add rax, r11`): a request for 16 is
/// made one for 256, then the line as it was, then back to `back`.
fn allocator_stub(to: usize, back: usize) -> Option<Vec<u8>> {
    let mut out = vec![
        0x41, 0x83, 0xf8, 0x10, // cmp r8d, 16
        0x75, 0x06, // jne past the next
        0x41, 0xb8, 0x00, 0x01, 0x00, 0x00, // mov r8d, 256
        0x41, 0xff, 0xc8, // dec r8d
        0x4c, 0x01, 0xd8, // add rax, r11
    ];
    out.extend(crate::console_insn::jump(to + out.len(), back)?);
    Some(out)
}

/// Makes the allocator ask for [`ALIGN`] where it was asked for 16 (a stub of ours, a jump in its
/// place; the flags the line left are not read before the next `sub`). What became of it, said in
/// the log too.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply_allocator(base: usize, size: usize) -> Patched {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const LINE: [u8; 6] = [0x41, 0xff, 0xc8, 0x4c, 0x01, 0xd8];
    let done = (|| {
        let Some(site) = allocator() else {
            return Patched::Failed("nothing is known of it");
        };
        if site.window.checked_add(site.bytes.len()).is_none_or(|end| end > size) || site.imm + LINE.len() > site.bytes.len() {
            return Patched::Failed("outside the image");
        }
        let window = base + site.window;
        // SAFETY: inside the mapped image (checked above).
        let there = unsafe { std::slice::from_raw_parts(window as *const u8, site.bytes.len()) };
        if there != site.bytes {
            return Patched::Differs;
        }
        if site.bytes[site.imm..site.imm + LINE.len()] != LINE {
            return Patched::Failed("not the line expected");
        }
        let at = window + site.imm;
        let Some(place) = crate::console_insn::near(at) else {
            return Patched::Failed("no room for code near the title's");
        };
        let (Some(body), Some(jump)) = (allocator_stub(place, at + LINE.len()), crate::console_insn::jump(at, place)) else {
            return Patched::Failed("out of reach");
        };
        let mut old = 0;
        // SAFETY: our own code memory, which nothing runs yet; then the line, whose page is made
        // writable for it and put back, and which nothing runs either.
        unsafe {
            std::ptr::copy_nonoverlapping(body.as_ptr(), place as *mut u8, body.len());
            if VirtualProtect(at as *const _, LINE.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Patched::Failed("Windows would not make it writable");
            }
            std::ptr::write_bytes(at as *mut u8, 0x90, LINE.len());
            std::ptr::copy_nonoverlapping(jump.as_ptr(), at as *mut u8, jump.len());
            VirtualProtect(at as *const _, LINE.len(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, LINE.len());
        }
        Patched::Done
    })();
    let offset = format_args!("{:#x}", allocator().map_or(0, |s| s.window + s.imm));
    match done {
        Patched::Done => tracing::info!(site = %offset, align = ALIGN, "constant blocks: the title's allocator asked for 16 gives 256 (VICTORY_CB_ALIGN256=2)"),
        Patched::Differs => tracing::warn!(site = %offset, id = "E-LOADER-CB-ALIGN-ALLOCATOR-PATCHED-TITLE", "constant blocks: the allocator is not patched, the title's bytes there are not the ones expected (another build?)"),
        Patched::Failed(why) => tracing::warn!(site = %offset, why, id = "E-LOADER-CB-ALIGN-ALLOCATOR-PATCHED", "constant blocks: the allocator is not patched"),
    }
    done
}

/// What became of a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// Its bytes are not the ones expected: left alone.
    Differs,
    /// Outside the image, not a 16 there, or Windows refused.
    Failed(&'static str),
}

/// Makes each site of `sites` in the image of `size` bytes at `base` ask for
/// [`ALIGN`]. What became of each, said in the log too.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, sites: &[Site]) -> Vec<Patched> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    sites
        .iter()
        .map(|site| {
            let done = (|| {
                if site.window.checked_add(site.bytes.len()).is_none_or(|end| end > size) || site.imm + 4 > site.bytes.len() {
                    return Patched::Failed("outside the image");
                }
                let window = base + site.window;
                // SAFETY: inside the mapped image (checked above).
                let there = unsafe { std::slice::from_raw_parts(window as *const u8, site.bytes.len()) };
                if there != site.bytes {
                    return Patched::Differs;
                }
                if site.bytes[site.imm..site.imm + 4] != 16u32.to_le_bytes() {
                    return Patched::Failed("the immediate there is not 16");
                }
                let at = window + site.imm;
                let mut old = 0;
                // SAFETY: the immediate's page is made writable for the store and put back;
                // nothing runs the code yet.
                unsafe {
                    if VirtualProtect(at as *const _, 4, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                        return Patched::Failed("Windows would not make it writable");
                    }
                    std::ptr::copy_nonoverlapping(ALIGN.to_le_bytes().as_ptr(), at as *mut u8, 4);
                    VirtualProtect(at as *const _, 4, old, &mut old);
                    FlushInstructionCache(GetCurrentProcess(), at as *const _, 4);
                }
                Patched::Done
            })();
            let offset = format_args!("{:#x}", site.window);
            match done {
                Patched::Done => tracing::info!(site = %offset, align = ALIGN, "constant blocks: the title's alignment for them patched (VICTORY_CB_ALIGN256)"),
                Patched::Differs => tracing::warn!(site = %offset, id = "E-LOADER-CB-ALIGN-CONSTANT-BLOCKS-PATCHED-TITLE", "constant blocks: not patched, the title's bytes there are not the ones expected (another build?)"),
                Patched::Failed(why) => tracing::warn!(site = %offset, why, id = "E-LOADER-CB-ALIGN-CONSTANT-BLOCKS-PATCHED", "constant blocks: not patched"),
            }
            done
        })
        .collect()
}
