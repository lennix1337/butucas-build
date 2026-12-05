//! `VICTORY_POOL_CHECK=1` (off by default): watches one of the title's range allocators, whose free list was
//! found corrupt at a crash, and says which call was the first to see it broken.
//!
//! The title's calls of the allocator's functions are sent through a stub of ours that checks the lists before
//! and after the call. Broken before: something wrote the nodes between two calls. Broken after: that call did
//! it. Two threads inside at once are said too. At the first fault the log gets the last calls, and two files in
//! `VICTORY_DATA_DIR` get the nodes as they were after the last good call and as they are.
//!
//! Where the bytes are: the nodes are the title's own PC memory (20 bytes each, `u16` links at 0 right, 2 left,
//! 4 next free, 6 previous free; `u32` at 8 offset, 12 size). We only read them, and keep one copy of them.
//! Thread: whichever thread of the title calls the allocator, inside the title's own lock for it.
//!
//! The places are the title's facts (`title.toml`): `pool_check.globals` = image offsets of the nodes' pointer,
//! the node count, the first free-block index, the free list's head and tail; `pool_check.sites` = one
//! `"<rva> <operation> <the five bytes of the call>"` per call.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};

use victory_core::title;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

/// The switch, read once at load.
pub(crate) const ENV: &str = "VICTORY_POOL_CHECK";

const NODE: usize = 20;
const KEPT: usize = 64;

/// Addresses of the globals, in the order of `pool_check.globals`.
static GLOBALS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
static INSIDE: AtomicU32 = AtomicU32::new(0);
static DONE: AtomicBool = AtomicBool::new(false);

struct Site {
    rva: usize,
    op: String,
}

#[derive(Default)]
struct State {
    sites: Vec<Site>,
    calls: VecDeque<(usize, u16, u32, u32)>,
    good: Vec<u8>,
}

static STATE: Mutex<State> = Mutex::new(State { sites: Vec::new(), calls: VecDeque::new(), good: Vec::new() });

pub(crate) fn asked() -> bool {
    std::env::var_os(ENV).is_some_and(|v| v == "1")
}

/// The first thing wrong with the lists, if any. `first` is the lowest index of a free block.
fn broken(nodes: &[u8], first: usize, head: usize, tail: usize) -> Option<String> {
    let count = nodes.len() / NODE;
    let link = |node: usize, at: usize| usize::from(u16::from_le_bytes([nodes[node * NODE + at], nodes[node * NODE + at + 1]]));
    if head >= count || tail >= count {
        return Some(format!("head {head} or tail {tail} past the {count} nodes"));
    }
    let mut at = head;
    for _ in 0..count {
        let next = link(at, 4);
        if next >= count || (next < first && next != tail) {
            return Some(format!("node {at}: next free is {next}"));
        }
        if link(next, 6) != at {
            return Some(format!("node {at}: next free {next} says its previous is {}", link(next, 6)));
        }
        if next == tail {
            return None;
        }
        let (right, left) = (link(next, 0), link(next, 2));
        if right >= count || left >= count || link(right, 2) != next || link(left, 0) != next {
            return Some(format!("free node {next}: neighbours {left} and {right} do not point back"));
        }
        at = next;
    }
    Some("the free list does not reach its tail (a cycle)".to_owned())
}

/// The nodes and the three indices, read from the title; none before the title made them.
fn nodes() -> Option<(&'static [u8], usize, usize, usize)> {
    let at = |i: usize| GLOBALS[i].load(Relaxed);
    // SAFETY: the five addresses are globals inside the mapped image (checked at install).
    unsafe {
        let base = std::ptr::read_unaligned(at(0) as *const *const u8);
        let count = std::ptr::read_unaligned(at(1) as *const u32) as usize;
        if base.is_null() || !(3..=0x1_0000).contains(&count) {
            return None;
        }
        let word = |i: usize| usize::from(std::ptr::read_unaligned(at(i) as *const u16));
        // SAFETY: the title's array of `count` nodes, held still by the lock its caller holds.
        Some((std::slice::from_raw_parts(base, count * NODE), word(2), word(3), word(4)))
    }
}

fn check(state: &mut State, when: &str) {
    let Some((now, first, head, tail)) = nodes() else { return };
    let Some(what) = broken(now, first, head, tail) else {
        state.good.clear();
        state.good.extend_from_slice(now);
        return;
    };
    DONE.store(true, Relaxed);
    let dir = std::env::var_os("VICTORY_DATA_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let stem = format!("pool-fault-{}", std::process::id());
    let (good, bad) = (dir.join(format!("{stem}-good.bin")), dir.join(format!("{stem}-bad.bin")));
    let written = std::fs::write(&good, &state.good).and_then(|()| std::fs::write(&bad, now));
    let calls: String = state
        .calls
        .iter()
        .map(|&(site, node, size, thread)| {
            let site = &state.sites[site];
            format!("\n  {} at +{:#x} node {node} size {size} thread {thread}", site.op, site.rva)
        })
        .collect();
    tracing::warn!(
        id = "E-LOADER-POOL-CHECK-FAULT",
        "pool check: the title's allocator is broken {when} the last call below: {what}. first={first} head={head} tail={tail}; nodes in {} and {} ({}). Calls, oldest first:{calls}",
        good.display(),
        bad.display(),
        if written.is_ok() { "written" } else { "NOT written" }
    );
}

extern "win64" fn before(node: u64, size: u64, site: u64) {
    if DONE.load(Relaxed) {
        return;
    }
    // SAFETY: no arguments.
    let thread = unsafe { GetCurrentThreadId() };
    let other = INSIDE.swap(thread, Relaxed);
    if other != 0 && other != thread {
        tracing::warn!(id = "E-LOADER-POOL-CHECK-FAULT", "pool check: threads {other} and {thread} are inside the title's allocator at once");
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.calls.len() == KEPT {
        state.calls.pop_front();
    }
    // The title passes a 16-bit node and a 32-bit size.
    state.calls.push_back((site as usize, node as u16, size as u32, thread));
    check(&mut state, "before");
}

extern "win64" fn after() {
    if DONE.load(Relaxed) {
        return;
    }
    check(&mut STATE.lock().unwrap_or_else(|e| e.into_inner()), "after");
    INSIDE.store(0, Relaxed);
}

/// The code a call of the title is sent to: `before(rcx, rdx, site)`, the title's function with every register
/// as the title left it, `after()`, and back with every register as that function left it. The title's compiler
/// may keep values in volatile registers across calls of its own functions, so all of them are saved.
fn stub(target: usize, site: usize, before: usize, after: usize) -> Vec<u8> {
    // push rax, rcx, rdx, r8, r9, r10, r11; sub rsp, 0x80; movups [rsp+0x20..], xmm0-5
    const SAVE: [u8; 18] = [0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x48, 0x81, 0xEC, 0x80, 0, 0, 0];
    let xmm = |out: &mut Vec<u8>, op: u8| {
        for n in 0..6u8 {
            out.extend([0x0F, op, 0x44 | (n << 3), 0x24, 0x20 + n * 16]);
        }
    };
    let save = |out: &mut Vec<u8>| {
        out.extend(SAVE);
        xmm(out, 0x11);
    };
    let restore = |out: &mut Vec<u8>| {
        xmm(out, 0x10);
        // add rsp, 0x80; pop r11, r10, r9, r8, rdx, rcx, rax
        out.extend([0x48, 0x81, 0xC4, 0x80, 0, 0, 0, 0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58]);
    };
    let call = |out: &mut Vec<u8>, to: usize| {
        out.extend([0x48, 0xB8]);
        out.extend((to as u64).to_le_bytes());
        out.extend([0xFF, 0xD0]);
    };
    let mut out = Vec::new();
    save(&mut out);
    out.extend([0x41, 0xB8]); // mov r8d, site
    out.extend((site as u32).to_le_bytes());
    call(&mut out, before);
    restore(&mut out);
    out.extend([0x48, 0x83, 0xEC, 0x28]);
    call(&mut out, target);
    out.extend([0x48, 0x83, 0xC4, 0x28]);
    save(&mut out);
    call(&mut out, after);
    restore(&mut out);
    out.push(0xC3);
    out
}

/// Sends the calls the facts name through the check. Returns how many; nothing is changed unless all of them
/// hold the expected bytes.
///
/// # Safety
/// `base` is the mapped image whose original BLAKE3 is `hash`, and no title code is running yet.
pub(crate) unsafe fn install(base: usize, hash: &blake3::Hash) -> usize {
    if !crate::prepare::known_build(hash) {
        return 0;
    }
    let number = |s: &str| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let globals: Vec<usize> = title::list("pool_check.globals").iter().filter_map(|s| number(s)).collect();
    if globals.len() != GLOBALS.len() {
        return 0;
    }
    let mut sites = Vec::new();
    for line in title::list("pool_check.sites") {
        let mut words = line.split_whitespace();
        let (Some(rva), Some(op), Some(expect)) = (words.next().and_then(number), words.next(), words.next().and_then(title::hex)) else {
            return 0;
        };
        // SAFETY: the offset is inside the mapped code of this exact build.
        let there = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, 5) };
        if expect.len() != 5 || expect[0] != 0xE8 || there != expect {
            return 0;
        }
        let rel = i32::from_le_bytes([expect[1], expect[2], expect[3], expect[4]]);
        sites.push((Site { rva, op: op.to_owned() }, (base + rva + 5).wrapping_add_signed(rel as isize)));
    }
    for (slot, rva) in GLOBALS.iter().zip(&globals) {
        slot.store(base + rva, Relaxed);
    }
    // Every stub first: a half-hooked allocator would report threads and calls that are not there.
    let mut patches = Vec::new();
    for (index, (site, target)) in sites.iter().enumerate() {
        let at = base + site.rva;
        let code = stub(*target, index, before as *const () as usize, after as *const () as usize);
        let Some(stub) = crate::fence_park::code_near(at, &code) else { return 0 };
        patches.push((at, (stub as i64 - (at as i64 + 5)) as i32));
    }
    STATE.lock().unwrap_or_else(|e| e.into_inner()).sites = sites.into_iter().map(|s| s.0).collect();
    let mut applied = 0;
    for (at, rel) in patches {
        let mut old = 0;
        // SAFETY: the displacement of a call checked above; protection restored after.
        unsafe {
            if VirtualProtect((at + 1) as _, 4, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                continue;
            }
            std::ptr::write_unaligned((at + 1) as *mut i32, rel);
            VirtualProtect((at + 1) as _, 4, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as _, 5);
        }
        applied += 1;
    }
    applied
}
