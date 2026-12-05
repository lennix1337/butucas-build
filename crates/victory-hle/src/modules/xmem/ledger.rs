//! `VICTORY_RAM_LEDGER=1` (off, read once): where the title's memory is, as
//! hosted here, written to the log a few times while the title runs. It
//! changes nothing. Three lines each time:
//!
//! 1. the process and the PC (working set, commit, free memory);
//! 2. the title's physical pages ([`Section`]s): how much is committed, how
//!    much of it the title still owns, how much a view shows now, and what
//!    smaller sections would give back (a section of a pagefile-backed
//!    allocation goes only when all its pages are freed: `VirtualFree`
//!    decommit on a view fails with error 87 and `MEM_RESET` on it leaves
//!    the pages and the working set as they were, measured on this PC);
//! 3. the address space by class, committed against resident (one 4 KiB page
//!    in four asked of `QueryWorkingSetEx`), and private allocations below
//!    1 TiB that hold the most committed memory that is not resident.
//!
//! Runs on a thread of its own, the first one a minute after the title's
//! first physical pages. The tables are read under their own locks for the
//! length of a walk over some 100,000 pages.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{LAZY, PAGE, Section, page_table, physical};

/// Whether the ledger is on.
pub(super) fn on() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("VICTORY_RAM_LEDGER").is_some_and(|v| v == "1"));
    *ON
}

/// Starts the thread, once, if the ledger is on.
pub(super) fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !on() || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("victory-ram-ledger".into()).spawn(|| {
        std::thread::sleep(Duration::from_secs(60));
        for _ in 0..10 {
            process_and_pc();
            pages();
            address_space();
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

const MB: u64 = 1 << 20;

fn process_and_pc() {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    tracing::info!(
        "ram ledger (VICTORY_RAM_LEDGER), the process: working set {} MB (a page in two views counts twice), commit {} MB; the PC: {} MB of {} MB free, {} MB of commit left of {} MB",
        c.WorkingSetSize as u64 / MB,
        c.PagefileUsage as u64 / MB,
        m.ullAvailPhys / MB,
        m.ullTotalPhys / MB,
        m.ullAvailPageFile / MB,
        m.ullTotalPageFile / MB,
    );
}

/// What the walk knows of one section: a bit a page for the pages a view of
/// the title shows (or a lazy view will), and for the pages the title owns
/// (allocated, not freed).
struct Seen {
    section: Arc<Section>,
    shown: Vec<u64>,
    owned: Vec<u64>,
}

fn mark(bits: &mut [u64], from: usize, n: usize, pages: usize) {
    for p in from..(from + n).min(pages) {
        bits[p / 64] |= 1 << (p % 64);
    }
}

fn pages() {
    let mut seen: HashMap<usize, Seen> = HashMap::new();
    let mut entry = |s: &Arc<Section>| -> usize {
        let key = Arc::as_ptr(s) as usize;
        seen.entry(key).or_insert_with(|| {
            let words = s.pages.div_ceil(64);
            Seen { section: s.clone(), shown: vec![0; words], owned: vec![0; words] }
        });
        key
    };
    let mut shown: Vec<(usize, usize, usize)> = Vec::new();
    {
        let physical = physical();
        for (len, slice) in physical.views.values() {
            shown.push((entry(&slice.section), slice.index, len / PAGE));
        }
    }
    for (len, slice) in LAZY.read().unwrap_or_else(|e| e.into_inner()).values() {
        shown.push((entry(&slice.section), slice.index, len / PAGE));
    }
    let mut owned: Vec<(usize, usize)> = Vec::new();
    for slice in page_table().pages.values() {
        owned.push((entry(&slice.section), slice.index));
    }
    for (key, index, n) in shown {
        if let Some(e) = seen.get_mut(&key) {
            let pages = e.section.pages;
            mark(&mut e.shown, index, n, pages);
        }
    }
    for (key, index) in owned {
        if let Some(e) = seen.get_mut(&key) {
            let pages = e.section.pages;
            mark(&mut e.owned, index, 1, pages);
        }
    }
    // Pages, in the order: reserved, committed, owned and committed, shown and committed, owned and committed but
    // shown nowhere, committed and freed by the title.
    let mut t = [0u64; 6];
    // By the size of a section of 1, 4 and 16 MiB: the committed pages in chunks the title owns nothing of (a section
    // of that size would go), and in chunks it owns but no view shows.
    const CHUNK: [usize; 3] = [16, 64, 256];
    let mut freed_whole = [0u64; 3];
    let mut idle_whole = [0u64; 3];
    let bit = |bits: &[u64], p: usize| bits[p / 64] >> (p % 64) & 1 != 0;
    for e in seen.values() {
        let s = &e.section;
        let committed = |p: usize| s.committed[p / 64].load(Ordering::Acquire) >> (p % 64) & 1 != 0;
        t[0] += s.pages as u64;
        for p in 0..s.pages {
            if !committed(p) {
                continue;
            }
            t[1] += 1;
            let (o, v) = (bit(&e.owned, p), bit(&e.shown, p));
            if o {
                t[2] += 1;
            } else {
                t[5] += 1;
            }
            if v {
                t[3] += 1;
            } else if o {
                t[4] += 1;
            }
        }
        for (g, &size) in CHUNK.iter().enumerate() {
            let mut from = 0;
            while from < s.pages {
                let to = (from + size).min(s.pages);
                let (mut c, mut any_owned, mut any_shown) = (0u64, false, false);
                for p in from..to {
                    c += committed(p) as u64;
                    any_owned |= bit(&e.owned, p);
                    any_shown |= bit(&e.shown, p);
                }
                if !any_owned {
                    freed_whole[g] += c;
                } else if !any_shown {
                    idle_whole[g] += c;
                }
                from = to;
            }
        }
    }
    let mb = |pages: u64| pages * PAGE as u64 / MB;
    tracing::info!(
        "ram ledger, the title's physical pages: {} sections, {} MB reserved, {} MB committed: {} MB owned by the title ({} MB shown by a view now, {} MB owned and shown nowhere), {} MB freed by the title and held; sections of 1 / 4 / 16 MiB would give back {} / {} / {} MB of the freed and {} / {} / {} MB of the owned and not shown",
        seen.len(),
        mb(t[0]),
        mb(t[1]),
        mb(t[2]),
        mb(t[3]),
        mb(t[4]),
        mb(t[5]),
        mb(freed_whole[0]),
        mb(freed_whole[1]),
        mb(freed_whole[2]),
        mb(idle_whole[0]),
        mb(idle_whole[1]),
        mb(idle_whole[2]),
    );
}

fn address_space() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    use windows_sys::Win32::System::ProcessStatus::{K32GetMappedFileNameW, K32QueryWorkingSetEx};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const NAMES: [&str; 8] = [
        "private allocations below 1 TiB (owner not identified)",
        "mapped views below 1 TiB (owner not identified)",
        "host private write-combined",
        "host private, allocations of 1 MiB and more",
        "host private, smaller",
        "host mapped, pagefile-backed (windows on the title's pages, shared buffers)",
        "host mapped, files",
        "programs and libraries",
    ];
    /// Address threshold for grouping; host allocations can also lie below it.
    const HOST: usize = 1 << 40;
    /// One page asked of the working set stands for this much.
    const STEP: usize = 16 << 10;
    // Allocation, start, bytes, committed, type, protection.
    let mut regions: Vec<(usize, usize, usize, bool, u32, u32)> = Vec::new();
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State != MEM_FREE {
            regions.push((m.AllocationBase as usize, m.BaseAddress as usize, m.RegionSize, m.State == MEM_COMMIT, m.Type, m.Protect));
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    let mut whole: HashMap<usize, usize> = HashMap::new();
    for r in &regions {
        *whole.entry(r.0).or_default() += r.2;
    }
    let mut file_backed: HashMap<usize, bool> = HashMap::new();
    let mut committed = [0u64; 8];
    let mut resident = [0u64; 8];
    // Private allocations below the threshold: committed and resident bytes.
    let mut title: HashMap<usize, (u64, u64)> = HashMap::new();
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let mut stands: Vec<(usize, usize, u64)> = Vec::with_capacity(4096);
    let flush = |asked: &mut Vec<[usize; 2]>,
                 stands: &mut Vec<(usize, usize, u64)>,
                 resident: &mut [u64; 8],
                 title: &mut HashMap<usize, (u64, u64)>| {
        // SAFETY: our own process; `asked` holds that many entries of two words each, as the call fills them in.
        let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0;
        if ok {
            for (a, &(class, base, bytes)) in asked.iter().zip(stands.iter()) {
                // Bit 0 of the answer: the page is in the process's memory.
                if a[1] & 1 != 0 {
                    resident[class] += bytes;
                    if class == 0 {
                        title.entry(base).or_default().1 += bytes;
                    }
                }
            }
        }
        asked.clear();
        stands.clear();
    };
    for r in regions.iter().filter(|r| r.3) {
        let console = r.0 < HOST;
        let class = if r.4 == MEM_IMAGE {
            7
        } else if r.4 == MEM_MAPPED {
            if console {
                1
            } else {
                let file = *file_backed.entry(r.0).or_insert_with(|| {
                    let mut name = [0u16; 8];
                    // SAFETY: a buffer of the length told; any address may be asked.
                    unsafe { K32GetMappedFileNameW(GetCurrentProcess(), r.0 as *const _, name.as_mut_ptr(), name.len() as u32) != 0 }
                });
                if file { 6 } else { 5 }
            }
        } else if console {
            0
        } else if r.5 & PAGE_WRITECOMBINE != 0 {
            2
        } else if whole.get(&r.0).copied().unwrap_or(0) >= 1 << 20 {
            3
        } else {
            4
        };
        committed[class] += r.2 as u64;
        if class == 0 {
            title.entry(r.0).or_default().0 += r.2 as u64;
        }
        let mut offset = 0;
        while offset < r.2 {
            asked.push([r.1 + offset, 0]);
            stands.push((class, r.0, STEP.min(r.2 - offset) as u64));
            if asked.len() == 4096 {
                flush(&mut asked, &mut stands, &mut resident, &mut title);
            }
            offset += STEP;
        }
    }
    if !asked.is_empty() {
        flush(&mut asked, &mut stands, &mut resident, &mut title);
    }
    let text: Vec<String> =
        (0..8).filter(|&k| committed[k] > 0).map(|k| format!("{} {} MB ({} MB resident)", NAMES[k], committed[k] / MB, resident[k] / MB)).collect();
    tracing::info!("ram ledger, the address space ({} regions, committed and resident, a page in two views counted in each): {}", regions.len(), text.join("; "));
    let mut by_gap: Vec<(usize, (u64, u64))> = title.into_iter().collect();
    by_gap.sort_by_key(|&(_, (c, r))| std::cmp::Reverse(c.saturating_sub(r)));
    let gap: u64 = by_gap.iter().map(|&(_, (c, r))| c.saturating_sub(r)).sum();
    let top: Vec<String> =
        by_gap.iter().take(6).map(|&(base, (c, r))| format!("{base:#x} {} MB committed, {} MB resident", c / MB, r / MB)).collect();
    tracing::info!(
        "ram ledger, private allocations below 1 TiB (owner not identified): {} MB committed and not resident (commit charge, not memory; a page the system sent to the pagefile counts here too); the six largest gaps: {}",
        gap / MB,
        top.join("; ")
    );
}
