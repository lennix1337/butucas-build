//! The thread that looks at a stall while it stands: `victory-flight-sampler`.
//!
//! A list chunk and a host list's reset are [`watch`]ed: their thread stores when it began
//! in a slot of its own (two relaxed stores, no lock, no allocation). The sampler wakes
//! every 4 ms and, for one that has stood 8 ms, takes its thread's instruction pointer and
//! stack (twice at most, 4 ms or more apart) and writes them into the flight ring of its
//! own thread, so that a long chunk says where it was: the driver, ntdll, our function.
//! An instruction pointer just past a `syscall` instruction is a thread in the kernel;
//! one that waits anywhere else waits for a page.
//!
//! Every wake it also notes the process's page faults and commit, and once a second its
//! hard faults, so that a long span can be said with what the process faulted around it.
//!
//! A suspended thread may hold the heap's lock or the loader's: between the suspension and
//! the resume nothing here allocates, takes a lock or calls anything but the kernel
//! (`freeze::stand`). The stack is walked and the modules asked for after. A landing that
//! holds every thread and this one never suspend at once (`freeze::SUSPENDING`).

use std::cell::Cell;
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::time::{Duration, Instant};

/// Threads that can be watched at once: the list threads and the title's recorders.
const WATCHED: usize = 64;

/// A watched span that has stood this long is looked at, again after [`AGAIN_S`].
const STOOD_S: f64 = 0.008;
const AGAIN_S: f64 = 0.004;
const LOOKS: u32 = 2;
const WAKE: Duration = Duration::from_millis(4);

struct Slot {
    /// The thread that owns the slot (0: free).
    tid: AtomicU32,
    /// When the watched span it is in began ([`super::now`]; 0: in none).
    since: AtomicU64,
}

static SLOTS: [Slot; WATCHED] = [const {
    Slot {
        tid: AtomicU32::new(0),
        since: AtomicU64::new(0),
    }
}; WATCHED];

/// This thread's slot, given back when it ends.
struct Mine(Cell<usize>);

impl Drop for Mine {
    fn drop(&mut self) {
        if let Some(slot) = SLOTS.get(self.0.get()) {
            slot.since.store(0, Relaxed);
            slot.tid.store(0, Release);
        }
    }
}

thread_local! {
    static MINE: Mine = const { Mine(Cell::new(usize::MAX)) };
}

#[cold]
fn claim() -> usize {
    // SAFETY: a plain query.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    SLOTS
        .iter()
        .position(|s| s.tid.compare_exchange(0, tid, Acquire, Relaxed).is_ok())
        .unwrap_or(usize::MAX)
}

/// A watched span of the calling thread, until dropped.
pub(crate) struct Watched {
    slot: usize,
    before: u64,
    _thread: std::marker::PhantomData<*const ()>,
}

/// The calling thread begins a span that the sampler looks at if it stands.
#[inline]
pub(crate) fn watch() -> Watched {
    let slot = if super::on() {
        MINE.try_with(|m| {
            let mut at = m.0.get();
            if at == usize::MAX {
                at = claim();
                m.0.set(at);
            }
            at
        })
        .unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    let before = SLOTS.get(slot).map_or(0, |s| {
        let before = s.since.load(Relaxed);
        s.since.store(super::now(), Release);
        before
    });
    Watched {
        slot,
        before,
        _thread: std::marker::PhantomData,
    }
}

impl Drop for Watched {
    #[inline]
    fn drop(&mut self) {
        if let Some(s) = SLOTS.get(self.slot) {
            s.since.store(self.before, Release);
        }
    }
}

/// Starts the sampler (once).
pub(super) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new()
            .name("victory-flight-sampler".into())
            .spawn(run)
        {
            tracing::warn!(%error, id = "E-GPU-FLIGHT-NO-SAMPLER", "no thread to take the stacks of long list chunks");
        }
    });
}

/// The process's page faults and its commit in MiB.
fn process_memory() -> (u32, u32) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe {
        K32GetProcessMemoryInfo(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            &mut c,
            c.cb,
        );
    }
    (c.PageFaultCount, (c.PagefileUsage >> 20) as u32)
}

/// This thread's priority: above the others while it looks, which takes microseconds.
fn above(others: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    };
    let priority = if others {
        THREAD_PRIORITY_HIGHEST
    } else {
        THREAD_PRIORITY_NORMAL
    };
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

fn run() {
    above(true);
    let mut words = vec![0usize; COPIED + PAST];
    // Per slot: the span looked at, how often, and when last.
    let mut looked = [(0u64, 0u32, 0u64); WATCHED];
    let mut modules = Modules::default();
    let mut hard_at = Instant::now();
    loop {
        std::thread::sleep(WAKE);
        let (faults, commit_mib) = process_memory();
        super::value(
            super::PROCESS_MEMORY,
            u64::from(faults) | u64::from(commit_mib) << 32,
        );
        if hard_at.elapsed() >= Duration::from_secs(1) {
            hard_at = Instant::now();
            // (About 1.2 ms and a large allocation: it takes no frame thread's processor.)
            above(false);
            if let Some(hard) = crate::freeze::hard_faults() {
                super::value(super::PROCESS_HARD_FAULTS, u64::from(hard));
            }
            above(true);
        }
        let hz = super::hz_cached();
        for (slot, seen) in SLOTS.iter().zip(looked.iter_mut()) {
            let since = slot.since.load(Acquire);
            let now = super::now();
            if since == 0 || (now.saturating_sub(since) as f64) < STOOD_S * hz {
                continue;
            }
            if seen.0 != since {
                *seen = (since, 0, 0);
            }
            if seen.1 >= LOOKS
                || (seen.1 != 0 && (now.saturating_sub(seen.2) as f64) < AGAIN_S * hz)
            {
                continue;
            }
            let tid = slot.tid.load(Relaxed);
            if tid == 0 {
                continue;
            }
            // (Asked while the thread is suspended: the span it stood in is still the one.)
            let Some(mut stood) = crate::freeze::stand(tid, &mut words[..COPIED], || {
                slot.since.load(Acquire) == since
            }) else {
                continue;
            };
            (seen.1, seen.2) = (seen.1 + 1, now);
            // (A shorter stack than the last look's: its words past the end are not read.)
            words[stood.words..COPIED].fill(0);
            say(&mut modules, tid, since, &mut stood, &words);
        }
    }
}

/// The names of the modules met, kept for the program's life (the ring holds them as
/// `&'static str`).
#[derive(Default)]
struct Modules(Vec<(usize, &'static str)>);

impl Modules {
    /// The module of `address`: its name and the address in it.
    fn of(&mut self, address: usize) -> (&'static str, usize) {
        let Some((base, name)) = crate::freeze::module_at(address as u64) else {
            return ("?", address);
        };
        let name = match self.0.iter().find(|m| m.0 == base) {
            Some(m) => m.1,
            None => {
                let name: &'static str = Box::leak(name.into_boxed_str());
                self.0.push((base, name));
                name
            }
        };
        (name, address - base)
    }
}

/// Addresses of our code kept of a stack, and other modules named in it.
const OURS: usize = 12;
const THROUGH: usize = 6;
/// Frames walked at most.
const DEPTH: usize = 64;
/// Words of stack copied, and zeroes past them: the unwinder reads at most a frame past
/// where it stands. Our longest is 99 KiB (the tables of the player's build), so there is 1 MiB
/// of room, a whole default stack; the pages never read are never made.
const COPIED: usize = 8192;
const PAST: usize = 1 << 17;

/// The return addresses of a stack that [`crate::freeze::stand`] copied, nearest first, each
/// given to `frame`: the system's unwinder (the images' own tables) run over the copy, with
/// the registers that point into the thread's stack pointed into the copy instead. The
/// thread runs on meanwhile. A code with no table (none of ours) is taken for a leaf; the
/// walk stops where the stack or a frame register leaves the copy.
fn unwind(stood: &mut crate::freeze::Stood, copy: &[usize], mut frame: impl FnMut(u64)) {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        RtlLookupFunctionEntry, RtlVirtualUnwind,
    };
    let from = stood.context.Rsp & !7;
    let bytes = stood.words as u64 * 8;
    let low = copy.as_ptr() as u64;
    let held = low..low + bytes;
    // (The general registers lie in the context in the unwind codes' order, Rax to R15.)
    let into_copy = |context: &mut windows_sys::Win32::System::Diagnostics::Debug::CONTEXT| {
        let registers = (&raw mut context.Rax).cast::<u64>();
        for i in 0..16 {
            // SAFETY: sixteen registers in a row from `Rax`.
            unsafe {
                let v = registers.add(i).read_unaligned();
                if v >= from && v < from + bytes {
                    registers.add(i).write_unaligned(v - from + low);
                }
            }
        }
    };
    let context = &mut stood.context;
    into_copy(context);
    for _ in 0..DEPTH {
        if !held.contains(&context.Rsp) {
            break;
        }
        let mut base = 0;
        // SAFETY: a query about an address, with a valid out pointer and no history table.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut base, std::ptr::null_mut()) };
        if entry.is_null() {
            // SAFETY: inside the copy (checked above).
            context.Rip = unsafe { (context.Rsp as *const u64).read_unaligned() };
            context.Rsp += 8;
        } else {
            // SAFETY: the entry's unwind information lies in the image it was found in; its
            // fourth byte holds the frame register in its low half.
            let register = unsafe {
                *((base + u64::from((*entry).Anonymous.UnwindInfoAddress)) as *const u8).add(3)
            } & 0x0F;
            // SAFETY: one of the sixteen registers in a row from `Rax`.
            let frame_at = unsafe {
                (&raw const context.Rax)
                    .cast::<u64>()
                    .add(usize::from(register))
                    .read_unaligned()
            };
            if register != 0 && !held.contains(&frame_at) {
                break;
            }
            let mut data = std::ptr::null_mut();
            let mut establisher = 0;
            // SAFETY: the entry found for this address; every register the unwinder reads
            // the stack through points into the copy, which has `PAST` words of room after it.
            unsafe {
                RtlVirtualUnwind(
                    0,
                    base,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut establisher,
                    std::ptr::null_mut(),
                );
            }
            // (What it restored from the stack are the thread's addresses again.)
            into_copy(context);
        }
        if context.Rip == 0 {
            break;
        }
        frame(context.Rip);
    }
}

/// What one look found, into this thread's ring.
fn say(
    modules: &mut Modules,
    tid: u32,
    since: u64,
    stood: &mut crate::freeze::Stood,
    copy: &[usize],
) {
    let at = stood.context.Rip as usize;
    let found = modules.of(at);
    // (The two bytes before an instruction pointer in a module's code are mapped.)
    // SAFETY: inside an image, past its headers' page.
    let syscall = found.0 != "?"
        && found.1 > 0x1000
        && unsafe { ((at - 2) as *const [u8; 2]).read_unaligned() } == [0x0F, 0x05];
    super::sample(found.0, since, tid, found.1 as u64, syscall, stood.was);
    let ours_base = crate::freeze::own_base();
    let mut ours = [0u32; OURS];
    let mut n = 0;
    let mut through: [(&'static str, usize); THROUGH] = [("", 0); THROUGH];
    let mut others = 0;
    unwind(stood, copy, |address| {
        let address = address as usize;
        let (name, offset) = modules.of(address);
        if name == "?" {
            return;
        }
        if address - offset == ours_base {
            if n < OURS {
                ours[n] = offset as u32;
                n += 1;
            }
        } else if others < THROUGH && !through[..others].iter().any(|t| t.0 == name) {
            through[others] = (name, offset);
            others += 1;
        }
    });
    for &(name, offset) in &through[..others] {
        super::sample_through(name, offset as u64);
    }
    for four in ours[..n].chunks(4) {
        let mut v = [0u32; 4];
        v[..four.len()].copy_from_slice(four);
        super::sample_ours(v);
    }
}
