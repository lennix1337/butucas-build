//! Cheaper hand-offs between the title's own threads: its unnamed auto-reset events and
//! semaphores, and its `Sleep(0)` polling. The trace of 29/11 (p5-1129-1709) has the
//! title's workers at about 22,000 `NtSetEvent` and semaphore wakes a second, and a polling
//! thread that spends 54 % of its time in the kernel. Both switches are off by default and
//! read once.
//!
//! # `VICTORY_FAST_EVENTS=1`
//!
//! The title's imports of the event and semaphore calls are bound to the wrappers here
//! ([`import`]). An unnamed auto-reset event or a semaphore the title makes is real as
//! ever (a kernel object, with a handle), and is also entered in a table by its handle.
//! For such an object:
//!
//! * a set makes no kernel call: it leaves a pending token in the table and looks at
//!   whether a thread stands announced as a waiter; if one does, the token is taken back
//!   and given to the kernel (a flush), which wakes it;
//! * a wait first takes a pending token if there is one, spins for
//!   `VICTORY_FAST_EVENTS_SPIN_US` (default 20, at most 200) for one to come, and only then
//!   announces itself as a waiter, looks once more, and waits in the kernel.
//!
//! Setter and waiter each write their word and then read the other's, all sequentially
//! consistent: either the setter sees the waiter and flushes, or the waiter sees the token
//! and takes it. A token is never left where a wait of the kernel's alone would have to
//! see it: every other call that waits on or hands out such a handle (`WaitForMultipleObjects`,
//! `SignalObjectAndWait`, an alertable wait, `DuplicateHandle`, the thread pool's waits,
//! `PulseEvent`) flushes it first, and the last three also take the object out of the
//! table for good (it is then the kernel's alone). `CloseHandle` takes it out before the
//! handle can be made again. Manual-reset and named objects are not in the table.
//!
//! What it does not cover: a wait on such a handle that does not go through the title's
//! imports (the layer's own code waiting on a handle the title made, a direct `NtWait...`)
//! does not see a pending token. Nothing of ours is known to wait that way on an event
//! the title made; an event the driver signals itself (a fence's) is the kernel's state,
//! which a wait always reaches in the end. A semaphore's maximum is checked against the
//! pending count only, not the kernel's, and a release that wants the previous count
//! goes to the kernel.
//!
//! # `VICTORY_FAST_POLL=<n>`
//!
//! (2 or more; off when unset.) `Sleep(0)`, `SleepEx(0, FALSE)` and `SwitchToThread` yield to
//! another ready thread, a system call each time; a thread that polls with them stands in the
//! kernel for most of its time. With this, `n - 1` of every `n` such calls of a thread are a
//! pause loop of a few hundred nanoseconds, and the `n`th is the real yield. It lets the
//! polling thread keep its core a little longer where the threads waiting for one are
//! many (the trace has the title's threads waiting for a core about 40 % of the critical
//! path), so it can cost another thread latency: measure it in-run.
//!
//! Neither is measured in a run.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering::*};

type H = *mut c_void;

const WAIT_OBJECT_0: u32 = 0;

/// Kinds of the table's entries.
const NONE: u32 = 0;
const EVENT: u32 = 1;
const SEMAPHORE: u32 = 2;
/// Once in the table and now the kernel's alone.
const KERNEL: u32 = 3;

struct Slot {
    handle: AtomicUsize,
    kind: AtomicU32,
    /// Tokens set and not given to the kernel (an event: 0 or 1).
    pending: AtomicI32,
    /// Threads announced as about to wait in the kernel.
    waiters: AtomicI32,
    /// A semaphore's maximum count.
    max: AtomicI32,
}

const SLOTS: usize = 1 << 16;

/// By the handle's value (`>> 2`): a handle that finds its place taken by another is not
/// in the table.
static TABLE: [Slot; SLOTS] = [const {
    Slot {
        handle: AtomicUsize::new(0),
        kind: AtomicU32::new(NONE),
        pending: AtomicI32::new(0),
        waiters: AtomicI32::new(0),
        max: AtomicI32::new(0),
    }
}; SLOTS];

fn slot_of(handle: H) -> &'static Slot {
    &TABLE[(handle as usize >> 2) & (SLOTS - 1)]
}

/// The entry of `handle`, if it is a live event or semaphore of the table.
fn lookup(handle: H) -> Option<&'static Slot> {
    let slot = slot_of(handle);
    (slot.handle.load(Acquire) == handle as usize && matches!(slot.kind.load(Acquire), EVENT | SEMAPHORE)).then_some(slot)
}

fn events_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("VICTORY_FAST_EVENTS"))
}

fn spin_us() -> u64 {
    static US: OnceLock<u64> = OnceLock::new();
    *US.get_or_init(|| std::env::var("VICTORY_FAST_EVENTS_SPIN_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(20).min(200))
}

/// The 1 in this many `Sleep(0)`s that really yield (0: none is changed).
fn poll_every() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("VICTORY_FAST_POLL").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        if n >= 2 { n.min(1024) } else { 0 }
    })
}

/// Names in the order of [`wrappers`]; the first [`POLL`] are the events' group.
const NAMES: [&str; 22] = [
    "CreateEventW",
    "CreateEventA",
    "CreateEventExW",
    "CreateEventExA",
    "CreateSemaphoreW",
    "CreateSemaphoreExW",
    "SetEvent",
    "ResetEvent",
    "PulseEvent",
    "ReleaseSemaphore",
    "WaitForSingleObject",
    "WaitForSingleObjectEx",
    "WaitForMultipleObjects",
    "WaitForMultipleObjectsEx",
    "SignalObjectAndWait",
    "CloseHandle",
    "DuplicateHandle",
    "RegisterWaitForSingleObject",
    "SetThreadpoolWait",
    "Sleep",
    "SleepEx",
    "SwitchToThread",
];
const POLL: usize = 19;

static REAL: [AtomicUsize; NAMES.len()] = [const { AtomicUsize::new(0) }; NAMES.len()];

/// The system's function number `i`: the one the title's import had, or the system's own.
fn real(i: usize) -> usize {
    let at = REAL[i].load(Relaxed);
    if at != 0 {
        return at;
    }
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    for dll in [c"kernelbase.dll", c"kernel32.dll"] {
        // SAFETY: NUL-terminated names of modules every process has.
        let module = unsafe { GetModuleHandleA(dll.as_ptr().cast()) };
        let name = std::ffi::CString::new(NAMES[i]).expect("a plain name");
        if !module.is_null()
            // SAFETY: `module` is a live loaded system DLL handle and `name` is a NUL-terminated CString.
            && let Some(f) = unsafe { GetProcAddress(module, name.as_ptr().cast()) }
        {
            REAL[i].store(f as *const () as usize, Relaxed);
            return f as *const () as usize;
        }
    }
    0
}

macro_rules! real {
    ($i:expr, $t:ty) => {
        // (Used inside the caller's `unsafe`: the function of that name, as the system has it.)
        std::mem::transmute::<usize, $t>(real($i))
    };
}

/// What the title's import of `name`, which the host has at `address`, is bound to.
pub fn import(name: &str, address: usize) -> usize {
    let Some(i) = NAMES.iter().position(|n| *n == name) else {
        return address;
    };
    if (i < POLL && !events_on()) || (i >= POLL && poll_every() == 0) {
        return address;
    }
    if REAL[i].load(Relaxed) == 0 {
        REAL[i].store(address, Relaxed);
    }
    wrappers::address(i)
}

// -- the table ---------------------------------------------------------------------------

/// `handle` is a new unnamed object of `kind`.
fn track(handle: H, kind: u32, max: i32) {
    if handle.is_null() || handle as isize == -1 {
        return;
    }
    let slot = slot_of(handle);
    match slot.handle.compare_exchange(0, handle as usize, AcqRel, Acquire) {
        Ok(_) => {}
        // (The handle's value made again: whatever was in the table for it was closed some
        // other way.)
        Err(held) if held == handle as usize => {}
        Err(_) => return,
    }
    slot.kind.store(NONE, SeqCst);
    slot.pending.store(0, SeqCst);
    slot.waiters.store(0, SeqCst);
    slot.max.store(max, SeqCst);
    slot.kind.store(kind, SeqCst);
}

/// What was set and not given is given to the kernel.
fn flush(slot: &Slot, handle: H, kind: u32) {
    match kind {
        EVENT => {
            if slot.pending.compare_exchange(1, 0, SeqCst, SeqCst).is_ok() {
                // SAFETY: the system's own call.
                unsafe { real!(6, unsafe extern "system" fn(H) -> i32)(handle) };
            }
        }
        SEMAPHORE => {
            let n = slot.pending.swap(0, SeqCst);
            if n > 0 {
                // SAFETY: the system's own call.
                unsafe { real!(9, unsafe extern "system" fn(H, i32, *mut i32) -> i32)(handle, n, std::ptr::null_mut()) };
            }
        }
        _ => {}
    }
}

/// One token of the object, if one is pending.
fn take(slot: &Slot) -> bool {
    let mut p = slot.pending.load(SeqCst);
    while p > 0 {
        match slot.pending.compare_exchange_weak(p, p - 1, SeqCst, SeqCst) {
            Ok(_) => return true,
            Err(now) => p = now,
        }
    }
    false
}

/// The object is the kernel's alone from now on, and what was pending is given to it.
fn to_kernel(handle: H) {
    if let Some(slot) = lookup(handle) {
        let kind = slot.kind.swap(KERNEL, SeqCst);
        flush(slot, handle, kind);
    }
}

fn spin_for_token(slot: &Slot) -> bool {
    let until = spin_us();
    if until == 0 {
        return false;
    }
    let began = std::time::Instant::now();
    loop {
        for _ in 0..32 {
            std::hint::spin_loop();
            if slot.pending.load(Relaxed) > 0 && take(slot) {
                return true;
            }
        }
        if began.elapsed().as_micros() as u64 >= until {
            return false;
        }
    }
}

/// A wait for `handle`, as the title's `real` does it.
fn wait_one(handle: H, ms: u32, alertable: bool, call: impl FnOnce() -> u32) -> u32 {
    let Some(slot) = lookup(handle) else {
        return call();
    };
    if !alertable {
        if take(slot) {
            return WAIT_OBJECT_0;
        }
        if ms == 0 {
            return call();
        }
        if spin_for_token(slot) {
            return WAIT_OBJECT_0;
        }
    }
    let kind = slot.kind.load(SeqCst);
    slot.waiters.fetch_add(1, SeqCst);
    let done = if !alertable && take(slot) {
        Some(WAIT_OBJECT_0)
    } else {
        // (An alertable wait, or one a token came to between the two looks: to the kernel,
        // which sees it.)
        flush(slot, handle, kind);
        None
    };
    let result = done.unwrap_or_else(call);
    slot.waiters.fetch_sub(1, SeqCst);
    result
}

/// Announces the waiters among `handles`, gives what is pending of them to the kernel,
/// runs `call`, and takes the announcements back.
fn wait_many(count: u32, handles: *const H, call: impl FnOnce() -> u32) -> u32 {
    if count == 0 || count > 64 || handles.is_null() {
        return call();
    }
    let mut mine: [Option<(&'static Slot, H, u32)>; 64] = [None; 64];
    let mut any = false;
    for i in 0..count as usize {
        // SAFETY: the caller passes `count` handles.
        let handle = unsafe { *handles.add(i) };
        if let Some(slot) = lookup(handle) {
            slot.waiters.fetch_add(1, SeqCst);
            mine[i] = Some((slot, handle, slot.kind.load(SeqCst)));
            any = true;
        }
    }
    if !any {
        return call();
    }
    for (slot, handle, kind) in mine.iter().flatten() {
        flush(slot, *handle, *kind);
    }
    let result = call();
    for (slot, ..) in mine.iter().flatten() {
        slot.waiters.fetch_sub(1, SeqCst);
    }
    result
}

// -- the polling ---------------------------------------------------------------------------

thread_local! {
    static POLLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether this `Sleep(0)` of the thread is the pause loop instead of the yield.
fn paused() -> bool {
    let every = if crate::toggled!("VICTORY_FAST_POLL_LIVE") { poll_every() } else { 1 };
    let n = POLLS.with(|p| {
        p.set(p.get().wrapping_add(1));
        p.get()
    });
    if n.is_multiple_of(every) {
        return false;
    }
    for _ in 0..16 {
        std::hint::spin_loop();
    }
    true
}

// -- the wrappers --------------------------------------------------------------------------

#[allow(non_snake_case)]
mod wrappers {
    use super::*;

    /// Our wrapper of function number `i` of [`NAMES`].
    pub(super) fn address(i: usize) -> usize {
        match i {
        0 => CreateEventW as *const () as usize,
        1 => CreateEventA as *const () as usize,
        2 => CreateEventExW as *const () as usize,
        3 => CreateEventExA as *const () as usize,
        4 => CreateSemaphoreW as *const () as usize,
        5 => CreateSemaphoreExW as *const () as usize,
        6 => SetEvent as *const () as usize,
        7 => ResetEvent as *const () as usize,
        8 => PulseEvent as *const () as usize,
        9 => ReleaseSemaphore as *const () as usize,
        10 => WaitForSingleObject as *const () as usize,
        11 => WaitForSingleObjectEx as *const () as usize,
        12 => WaitForMultipleObjects as *const () as usize,
        13 => WaitForMultipleObjectsEx as *const () as usize,
        14 => SignalObjectAndWait as *const () as usize,
        15 => CloseHandle as *const () as usize,
        16 => DuplicateHandle as *const () as usize,
        17 => RegisterWaitForSingleObject as *const () as usize,
        18 => SetThreadpoolWait as *const () as usize,
        19 => Sleep as *const () as usize,
        20 => SleepEx as *const () as usize,
        21 => SwitchToThread as *const () as usize,
            _ => 0,
        }
    }

    unsafe extern "system" fn CreateEventW(a: H, manual: i32, initial: i32, name: *const u16) -> H {
        // SAFETY: REAL[0] is the resolved non-null CreateEventW address; forwards caller arguments.
        let h = unsafe { real!(0, unsafe extern "system" fn(H, i32, i32, *const u16) -> H)(a, manual, initial, name) };
        if manual == 0 && name.is_null() {
            track(h, EVENT, 0);
        }
        h
    }

    unsafe extern "system" fn CreateEventA(a: H, manual: i32, initial: i32, name: *const u8) -> H {
        // SAFETY: REAL[1] is the resolved non-null CreateEventA address; forwards caller arguments.
        let h = unsafe { real!(1, unsafe extern "system" fn(H, i32, i32, *const u8) -> H)(a, manual, initial, name) };
        if manual == 0 && name.is_null() {
            track(h, EVENT, 0);
        }
        h
    }

    unsafe extern "system" fn CreateEventExW(a: H, name: *const u16, flags: u32, access: u32) -> H {
        // SAFETY: REAL[2] is the resolved non-null CreateEventExW address; forwards caller arguments.
        let h = unsafe { real!(2, unsafe extern "system" fn(H, *const u16, u32, u32) -> H)(a, name, flags, access) };
        // (Flag 1: manual reset.)
        if flags & 1 == 0 && name.is_null() {
            track(h, EVENT, 0);
        }
        h
    }

    unsafe extern "system" fn CreateEventExA(a: H, name: *const u8, flags: u32, access: u32) -> H {
        // SAFETY: REAL[3] is the resolved non-null CreateEventExA address; forwards caller arguments.
        let h = unsafe { real!(3, unsafe extern "system" fn(H, *const u8, u32, u32) -> H)(a, name, flags, access) };
        if flags & 1 == 0 && name.is_null() {
            track(h, EVENT, 0);
        }
        h
    }

    unsafe extern "system" fn CreateSemaphoreW(a: H, initial: i32, max: i32, name: *const u16) -> H {
        // SAFETY: REAL[4] is the resolved non-null CreateSemaphoreW address; forwards caller arguments.
        let h = unsafe { real!(4, unsafe extern "system" fn(H, i32, i32, *const u16) -> H)(a, initial, max, name) };
        if name.is_null() && max > 0 {
            track(h, SEMAPHORE, max);
        }
        h
    }

    unsafe extern "system" fn CreateSemaphoreExW(a: H, initial: i32, max: i32, name: *const u16, flags: u32, access: u32) -> H {
        // SAFETY: REAL[5] is the resolved non-null CreateSemaphoreExW address; forwards caller arguments.
        let h = unsafe { real!(5, unsafe extern "system" fn(H, i32, i32, *const u16, u32, u32) -> H)(a, initial, max, name, flags, access) };
        if name.is_null() && max > 0 {
            track(h, SEMAPHORE, max);
        }
        h
    }

    unsafe extern "system" fn SetEvent(h: H) -> i32 {
        if let Some(slot) = lookup(h)
            && slot.kind.load(SeqCst) == EVENT
        {
            // Set, then look for a waiter (it announces itself, then looks for the set).
            if slot.pending.swap(1, SeqCst) == 0 && (slot.waiters.load(SeqCst) > 0 || slot.kind.load(SeqCst) != EVENT) {
                // (Or the object went to the kernel between the look at its kind and the
                // set, by a `DuplicateHandle` or a pool wait on another thread: the token
                // would be stranded where no wait of the kernel's sees it.)
                flush(slot, h, EVENT);
            }
            return 1;
        }
        // SAFETY: REAL[6] is the resolved non-null SetEvent address; forwards caller handle.
        unsafe { real!(6, unsafe extern "system" fn(H) -> i32)(h) }
    }

    unsafe extern "system" fn ResetEvent(h: H) -> i32 {
        if let Some(slot) = lookup(h) {
            slot.pending.store(0, SeqCst);
        }
        // SAFETY: REAL[7] is the resolved non-null ResetEvent address; forwards caller handle.
        unsafe { real!(7, unsafe extern "system" fn(H) -> i32)(h) }
    }

    unsafe extern "system" fn PulseEvent(h: H) -> i32 {
        to_kernel(h);
        // SAFETY: REAL[8] is the resolved non-null PulseEvent address; forwards caller handle.
        unsafe { real!(8, unsafe extern "system" fn(H) -> i32)(h) }
    }

    unsafe extern "system" fn ReleaseSemaphore(h: H, n: i32, before: *mut i32) -> i32 {
        if before.is_null()
            && n > 0
            && let Some(slot) = lookup(h)
            && slot.kind.load(SeqCst) == SEMAPHORE
        {
            let max = slot.max.load(Relaxed);
            let mut p = slot.pending.load(SeqCst);
            loop {
                if p.checked_add(n).is_none_or(|sum| sum > max) {
                    break;
                }
                match slot.pending.compare_exchange_weak(p, p + n, SeqCst, SeqCst) {
                    Ok(_) => {
                        // (Waiters, or the object went to the kernel meanwhile: see `SetEvent`.)
                        if slot.waiters.load(SeqCst) > 0 || slot.kind.load(SeqCst) != SEMAPHORE {
                            flush(slot, h, SEMAPHORE);
                        }
                        return 1;
                    }
                    Err(now) => p = now,
                }
            }
        }
        // (A release that wants the previous count, or may pass the maximum: the kernel's.)
        if let Some(slot) = lookup(h) {
            flush(slot, h, slot.kind.load(SeqCst));
        }
        // SAFETY: REAL[9] is the resolved non-null ReleaseSemaphore address; forwards caller arguments.
        unsafe { real!(9, unsafe extern "system" fn(H, i32, *mut i32) -> i32)(h, n, before) }
    }

    unsafe extern "system" fn WaitForSingleObject(h: H, ms: u32) -> u32 {
        // SAFETY: REAL[10] is the resolved non-null WaitForSingleObject address; forwards caller arguments.
        wait_one(h, ms, false, || unsafe { real!(10, unsafe extern "system" fn(H, u32) -> u32)(h, ms) })
    }

    unsafe extern "system" fn WaitForSingleObjectEx(h: H, ms: u32, alertable: i32) -> u32 {
        // SAFETY: REAL[11] is the resolved non-null WaitForSingleObjectEx address; forwards caller arguments.
        wait_one(h, ms, alertable != 0, || unsafe { real!(11, unsafe extern "system" fn(H, u32, i32) -> u32)(h, ms, alertable) })
    }

    unsafe extern "system" fn WaitForMultipleObjects(count: u32, objects: *const H, all: i32, ms: u32) -> u32 {
        // SAFETY: REAL[12] is the resolved non-null WaitForMultipleObjects address; forwards caller arguments.
        wait_many(count, objects, || unsafe { real!(12, unsafe extern "system" fn(u32, *const H, i32, u32) -> u32)(count, objects, all, ms) })
    }

    unsafe extern "system" fn WaitForMultipleObjectsEx(count: u32, objects: *const H, all: i32, ms: u32, alertable: i32) -> u32 {
        // SAFETY: REAL[13] is the resolved non-null WaitForMultipleObjectsEx address; forwards caller arguments.
        wait_many(count, objects, || unsafe {
            real!(13, unsafe extern "system" fn(u32, *const H, i32, u32, i32) -> u32)(count, objects, all, ms, alertable)
        })
    }

    unsafe extern "system" fn SignalObjectAndWait(signal: H, wait: H, ms: u32, alertable: i32) -> u32 {
        // (What is pending of the one signalled is given too: it is the kernel's that is set.)
        to_kernel(signal);
        // SAFETY: REAL[14] is the resolved non-null SignalObjectAndWait address; forwards caller arguments.
        wait_many(1, &raw const wait, || unsafe { real!(14, unsafe extern "system" fn(H, H, u32, i32) -> u32)(signal, wait, ms, alertable) })
    }

    unsafe extern "system" fn CloseHandle(h: H) -> i32 {
        if let Some(slot) = lookup(h) {
            slot.kind.store(NONE, SeqCst);
            slot.handle.store(0, SeqCst);
        } else {
            // (One that went to the kernel keeps its place until closed.)
            let slot = slot_of(h);
            if slot.handle.load(Acquire) == h as usize {
                slot.kind.store(NONE, SeqCst);
                slot.handle.store(0, SeqCst);
            }
        }
        // SAFETY: REAL[15] is the resolved non-null CloseHandle address; forwards caller handle.
        unsafe { real!(15, unsafe extern "system" fn(H) -> i32)(h) }
    }

    unsafe extern "system" fn DuplicateHandle(from: H, h: H, to: H, out: *mut H, access: u32, inherit: i32, options: u32) -> i32 {
        to_kernel(h);
        // SAFETY: REAL[16] is the resolved non-null DuplicateHandle address; forwards caller arguments.
        unsafe { real!(16, unsafe extern "system" fn(H, H, H, *mut H, u32, i32, u32) -> i32)(from, h, to, out, access, inherit, options) }
    }

    unsafe extern "system" fn RegisterWaitForSingleObject(out: *mut H, h: H, callback: H, context: H, ms: u32, flags: u32) -> i32 {
        to_kernel(h);
        // SAFETY: REAL[17] is the resolved non-null RegisterWaitForSingleObject address; forwards caller arguments.
        unsafe { real!(17, unsafe extern "system" fn(*mut H, H, H, H, u32, u32) -> i32)(out, h, callback, context, ms, flags) }
    }

    unsafe extern "system" fn SetThreadpoolWait(wait: H, h: H, timeout: H) {
        to_kernel(h);
        // SAFETY: REAL[18] is the resolved non-null SetThreadpoolWait address; forwards caller arguments.
        unsafe { real!(18, unsafe extern "system" fn(H, H, H))(wait, h, timeout) }
    }

    unsafe extern "system" fn Sleep(ms: u32) {
        if ms == 0 && paused() {
            return;
        }
        // SAFETY: REAL[19] is the resolved non-null Sleep address; forwards caller arguments.
        unsafe { real!(19, unsafe extern "system" fn(u32))(ms) }
    }

    unsafe extern "system" fn SleepEx(ms: u32, alertable: i32) -> u32 {
        if ms == 0 && alertable == 0 && paused() {
            return 0;
        }
        // SAFETY: REAL[20] is the resolved non-null SleepEx address; forwards caller arguments.
        unsafe { real!(20, unsafe extern "system" fn(u32, i32) -> u32)(ms, alertable) }
    }

    unsafe extern "system" fn SwitchToThread() -> i32 {
        if paused() {
            // (As the system answers when no other thread is ready.)
            return 0;
        }
        // SAFETY: REAL[21] is the resolved non-null SwitchToThread address.
        unsafe { real!(21, unsafe extern "system" fn() -> i32)() }
    }
}
