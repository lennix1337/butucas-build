//! The report of a damaged heap (`STATUS_HEAP_CORRUPTION`, 0xC0000374).
//!
//! Adapted from VODKA 7fc23cf (GPL-3.0-or-later), rewritten here.
//!
//! The ordinary report ([`super::report`]) builds `String`s, prints through
//! the locked stderr and walks the module list: every one of those can take
//! a heap lock or allocate, and after this exception the heap is the thing
//! that is broken, so a report made that way hangs or faults and the run
//! ends with nothing. This one touches no heap and takes no lock a thread of
//! ours may hold: it formats into a buffer on the stack, writes with
//! `WriteFile` on handles opened ahead of time (`log_crashes_to`, on the
//! starting thread), `OutputDebugStringA`, and the stderr handle that
//! `std::io::stderr` hands out without its lock. Modules are named by the
//! address space (`VirtualQuery`), not by the loader's list (its lock may be
//! held by the thread that was inside the heap).
//!
//! It lists what a heap fault needs to be found: the code, the exception's
//! parameters, the address with its module base and offset, the thread, the
//! registers that point somewhere and the return addresses found by reading
//! the stack words (raw, not unwound: the unwinder looks up function tables
//! under locks).

use std::fmt::Write as _;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_POINTERS, OutputDebugStringA};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};

/// `STATUS_HEAP_CORRUPTION`.
pub(super) const HEAP_CORRUPTION: i32 = 0xC000_0374_u32 as i32;

/// The crash log and the run's log, opened for appending on the starting
/// thread and never closed (0: none).
static LOGS: [AtomicIsize; 2] = [AtomicIsize::new(0), AtomicIsize::new(0)];
/// Set by the first report: the exception is seen again by the unhandled
/// filter (and by every thread that hits the damage), and one report is
/// enough.
static REPORTED: AtomicBool = AtomicBool::new(false);

/// Opens `file` for appending and keeps the handle for the report. Called
/// from `log_crashes_to`, not from a handler.
pub(super) fn keep_log(slot: usize, file: &std::path::Path) {
    if slot >= LOGS.len() {
        return;
    }
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        // Replaced handles are leaked on purpose: a handler may be writing.
        LOGS[slot].store(f.into_raw_handle() as isize, Ordering::Release);
    }
}

/// Text in a fixed buffer; what does not fit is dropped.
struct Text {
    bytes: [u8; 6144],
    len: usize,
}

impl std::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = self.bytes.len() - self.len;
        let n = s.len().min(room);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Writes `bytes` to a handle that is not ours to close.
fn write_to(handle: isize, bytes: &[u8]) {
    use std::io::Write as _;
    if handle == 0 || handle == -1 {
        return;
    }
    // SAFETY: a handle opened by `keep_log` or the process's stderr; the
    // `ManuallyDrop` keeps `File` from closing it.
    let mut file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(handle as _) });
    let _ = file.write_all(bytes);
}

/// The address space's own name for the code at `address`: the base of its
/// allocation (an image's base) and whether the page runs code.
fn region(address: usize) -> Option<(usize, bool)> {
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: address-space metadata into our own structure; takes no lock of ours.
    let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
    if n == 0 || info.State != MEM_COMMIT {
        return None;
    }
    let runs = matches!(
        info.Protect & 0xff,
        PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    );
    Some((info.AllocationBase as usize, runs))
}

/// The name an image gives itself in its export directory, when it has one
/// (read through the kernel, bounded; no loader list).
fn export_name(base: usize, out: &mut [u8; 48]) -> usize {
    let mut head = [0u8; 0x40];
    if !super::crash_bytes(base, &mut head, false) || &head[..2] != b"MZ" {
        return 0;
    }
    let nt = u32::from_le_bytes([head[0x3c], head[0x3d], head[0x3e], head[0x3f]]) as usize;
    if nt == 0 || nt > 0x1000 {
        return 0;
    }
    // signature, file header (20), optional header: magic 0x20b has its
    // data directories at +112.
    let mut opt = [0u8; 0x80];
    if !super::crash_bytes(base + nt + 24, &mut opt, false) || opt[..2] != [0x0b, 0x02] {
        return 0;
    }
    let dir = u32::from_le_bytes([opt[112], opt[113], opt[114], opt[115]]) as usize;
    if dir == 0 {
        return 0;
    }
    let mut export = [0u8; 16];
    if !super::crash_bytes(base + dir, &mut export, false) {
        return 0;
    }
    let name = u32::from_le_bytes([export[12], export[13], export[14], export[15]]) as usize;
    if name == 0 || !super::crash_bytes(base + name, &mut out[..], false) {
        return 0;
    }
    out.iter().position(|&b| b == 0).unwrap_or(0)
}

/// `module+offset` for `address`, written to `text`.
fn place(text: &mut Text, address: usize) {
    match region(address) {
        Some((base, _)) if base != 0 => {
            let mut name = [0u8; 48];
            let n = export_name(base, &mut name);
            let shown = std::str::from_utf8(&name[..n]).unwrap_or("");
            let _ = write!(text, "{address:#x} ({shown}@{base:#x}+{:#x})", address - base);
        }
        _ => {
            let _ = write!(text, "{address:#x} (unmapped)");
        }
    }
}

/// Reports a heap-corruption exception once, from the vectored handler or
/// the unhandled filter, without allocating (see the module comment).
/// Returns whether `info` was one.
///
/// # Safety
/// `info` comes from the system, for an exception being dispatched.
pub(super) unsafe fn report(info: *const EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    if record.ExceptionCode != HEAP_CORRUPTION {
        return false;
    }
    if REPORTED.swap(true, Ordering::AcqRel) {
        return true;
    }
    let mut text = Text { bytes: [0; 6144], len: 0 };
    // SAFETY: no preconditions.
    let (thread, process) = unsafe { (GetCurrentThreadId(), GetCurrentProcessId()) };
    let _ = write!(text, "VIctory: heap corruption {:#010x} on thread {thread} (process {process}) at ", record.ExceptionCode as u32);
    place(&mut text, record.ExceptionAddress as usize);
    let _ = write!(text, "\n  parameters ({}):", record.NumberParameters);
    for p in record.ExceptionInformation.iter().take(record.NumberParameters as usize) {
        let _ = write!(text, " {p:#x}");
    }
    let _ = write!(text, "\n  rip {:#x} rsp {:#x} rbp {:#x} rax {:#x} rcx {:#x} rdx {:#x} r8 {:#x} r9 {:#x}", context.Rip, context.Rsp, context.Rbp, context.Rax, context.Rcx, context.Rdx, context.R8, context.R9);
    stack(&mut text, context);
    text.write_str("\n  the heap is damaged: this report was made without allocating; the run's usual report is skipped\n").ok();
    let all = &text.bytes[..text.len];
    for slot in &LOGS {
        write_to(slot.load(Ordering::Acquire), all);
    }
    write_to(std::io::stderr().as_raw_handle() as isize, all);
    // A zero-terminated copy on the stack for the debugger; the last byte
    // stays zero by the length bound.
    let mut ansi = [0u8; 2048];
    let n = all.len().min(ansi.len() - 1);
    ansi[..n].copy_from_slice(&all[..n]);
    // SAFETY: `ansi` is zero-terminated.
    unsafe { OutputDebugStringA(ansi.as_ptr()) };
    true
}

/// The words on the stack from `rsp` that point into code, as raw return
/// addresses (some will be stale; the order is the stack's, nearest first).
fn stack(text: &mut Text, context: &CONTEXT) {
    let _ = write!(text, "\n  return addresses on the stack (raw):");
    let mut shown = 0;
    let mut at = context.Rsp as usize & !7;
    let mut words = [0u8; 512];
    for _ in 0..8 {
        if !super::crash_bytes(at, &mut words, false) {
            break;
        }
        for chunk in words.as_chunks::<8>().0 {
            let value = u64::from_le_bytes(*chunk) as usize;
            if value > 0x10000 && value < 0x7fff_ffff_ffff && region(value).is_some_and(|(_, runs)| runs) {
                text.write_str("\n    ").ok();
                place(text, value);
                shown += 1;
                if shown >= 32 {
                    return;
                }
            }
        }
        at += words.len();
    }
}
