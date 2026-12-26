//! The vectored fault handler (`install`) and the fault-ahead of blocks.
//! Runs on whichever thread faults on a guarded page of title memory.
//! Guards rule 1: the first write to a clean block is seen here.
//! Neighbours: `protecting`, `ring_soft`, `block_state`.

use super::*;

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        // Debug strings and language exceptions also reach this handler,
        // including during process teardown after Rust's thread state is gone.
        // Only memory faults may enter the tracing machinery.
        #[cfg(all(windows, feature = "diagnostics"))]
        if crate::announce::stepped(info) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return match crate::safecopy::failing_exit(r.ExceptionAddress as usize) {
                Some(exit) => {
                    // SAFETY: the system's context, returning from our copy.
                    unsafe { (*(*info).ContextRecord).Rip = exit as u64 };
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        // (Before the span, so that it is written after it: `names`.)
        let _named = (r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS)
            .then(|| names::fault(r.ExceptionInformation[1], r.ExceptionAddress as usize))
            .flatten();
        let _fault = crate::timeline::span("a fault looked at");
        // What shaders wrote that stays on the card (`crate::lazy`): landed
        // before the access goes on, whoever makes it, ours included.
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && crate::lazy::fault(r.ExceptionInformation[1], r.ExceptionInformation[0] == 1, r.ExceptionAddress as usize)
        {
            names::outcome("landed what the card held");
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // The writer census's own pages: noted and given back before anyone else looks.
        #[cfg(all(windows, feature = "diagnostics"))]
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS && crate::announce::fault(info) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        // Memory the runtime mapped lazily: mapped now, and the access is
        // made again (any access, the title's or ours).
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && match soft() {
                // (Counted by whose code it was: the title's own touch of a
                // view is what the books cannot spare it.)
                Some(soft) => (soft.fault)(r.ExceptionInformation[1], r.ExceptionAddress as usize),
                None => materialize(r.ExceptionInformation[1], 1),
            }
        {
            names::outcome("view made real");
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    names::outcome("page came back");
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        let block = at / BLOCK;
        #[cfg(all(windows, feature = "diagnostics"))]
        if PROTECTED.any(block, block + 1) {
            // SAFETY: the context the system passes.
            crate::announce::guard_fault(unsafe { &*context }, at);
        }
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            names::outcome("stored beside the guard");
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        for _ in 0..3 {
            if !PROTECTED.any(block, block + 1) && writable(at) {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                names::outcome("another opened it");
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: the context the system passes.
                let rsp = unsafe { (*context).Rsp } as usize;
                crate::origin::fault_site(at, r.ExceptionAddress as usize, rsp);
            }
            let (opened, _waited) = open_faulted(at);
            #[cfg(feature = "diagnostics")]
            let waited = _waited;
            if opened != 0 {
                // Renderer port #2's fallback says who wrote a block of the heap.
                crate::port_descriptors::faulted(at, r.ExceptionAddress as usize);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = began.elapsed().saturating_sub(waited).as_nanos() as u64;
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                fault_ahead(block);
                names::outcome("opened");
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            names::outcome("another opened it");
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => {
                names::outcome("page came back");
                EXCEPTION_CONTINUE_EXECUTION
            }
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// `VICTORY_FAULT_AHEAD=<n>` (read once; unset or 0: off, as before; at most 16): a
/// thread that faults on three blocks one after the other (a title writing a big
/// buffer front to back, about 312 faults a frame in the trace of 29/11) has the next
/// `n` guarded blocks opened by the third fault, as by faults of their own: the
/// exception round trip of each is not paid. The cost is the blocks of that run the
/// title does not write after all: they count as written at the next asking and are
/// copied again. Not measured in a run.
pub(super) fn fault_ahead_blocks() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_FAULT_AHEAD").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(16))
}

thread_local! {
    /// The block this thread's last guard fault opened, and how many in a row
    /// followed the one before them.
    pub(super) static LAST_FAULT: std::cell::Cell<(usize, u32)> = const { std::cell::Cell::new((usize::MAX - 1, 0)) };
}

/// The fault of this thread on `block` was taken: see [`fault_ahead_blocks`].
pub(super) fn fault_ahead(block: usize) {
    let n = fault_ahead_blocks();
    if n == 0 || !crate::toggled!("VICTORY_FAULT_AHEAD_LIVE") {
        return;
    }
    let run = LAST_FAULT.with(|last| {
        let (before, run) = last.get();
        let run = if block == before.wrapping_add(1) { run + 1 } else { 0 };
        last.set((block, run));
        run
    });
    if run < 2 {
        return;
    }
    for next in block + 1..=block + n {
        // (Not ours to open: another thread's, or never guarded.)
        if !PROTECTED.any(next, next + 1) || open_faulted(next * BLOCK).0 == 0 {
            break;
        }
        LAST_FAULT.with(|last| last.set((next, run)));
    }
}

/// Whether `at` is committed read-write memory now.
pub(super) fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}
