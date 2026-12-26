//! `VICTORY_COMMAND_MEMORY_AHEAD=<lists>` (off by default, read once; at most 4096): at the start a
//! thread of its own opens that many command lists at once and lets them go again, so that the
//! driver takes its command memory before the title runs.
//!
//! NVIDIA's driver keeps one pool of command memory for all allocators: it asks the graphics kernel
//! for more when a list is opened and nothing is free in it, and gives none back (Tequila's finding,
//! eed2bc6 by recompdev, driver 621.14). Each time more lists are on their way than ever before, the
//! thread that opens one waits for the kernel. This layer's logs have such waits at the reset of a
//! command list: of the 352 run logs of 19/12 to 24/12 16:00, 19 name one of 5 ms or more (116 in
//! all), 10 one of 50 ms or more (21 in all), the longest 406 ms; at most 0.7 ms of a processor
//! each.
//!
//! A probe on this PC (24/12, one run, other builds beside it): 800 lists opened anew raise the
//! system's commit by 0.6 to 0.7 GiB; 800 opened again after the first were released raise it by
//! 0.04, so the pool is kept; of 1,600 then, p99 of an opening was 29 ms and the longest 37 ms.
//! That is several times their figure (0.6 GiB for 3,000, and 800 for a PC with 12 to 24 GiB
//! free). Whether lists opened ahead take the game's waits away is not measured, so this is off.

use windows::Win32::Graphics::Direct3D12::*;

/// Below this much free physical memory, or commit left, the lists are not opened.
const ROOM: u64 = 6 << 30;
/// The most lists taken from the switch.
const MOST: u32 = 4096;

fn lists(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0).min(MOST)
}

struct Sent(ID3D12Device);

// SAFETY: a D3D12 device is free-threaded.
unsafe impl Send for Sent {}

/// Called once, when the host device is made.
pub(super) fn start(device: &ID3D12Device) {
    let count = lists(std::env::var("VICTORY_COMMAND_MEMORY_AHEAD").ok().as_deref());
    if count == 0 {
        return;
    }
    let sent = Sent(device.clone());
    let spawned = std::thread::Builder::new().name("victory-command-memory".into()).spawn(move || {
        let sent = sent;
        take(&sent.0, count);
    });
    if let Err(error) = spawned {
        tracing::info!(%error, "no thread for the command memory; the driver takes it as the lists are recorded");
    }
}

fn take(device: &ID3D12Device, count: u32) {
    // (What the driver takes is committed memory, and this PC runs nearer its commit limit than
    // out of pages.)
    if crate::residency::free_and_commit_left().is_some_and(|(free, commit)| free.min(commit) < ROOM) {
        tracing::info!("command memory not taken ahead: under 6 GiB of RAM free or of commit left");
        return;
    }
    let started = std::time::Instant::now();
    let mut held = Vec::with_capacity(count as usize);
    for _ in 0..count {
        // SAFETY: plain object creation; a list is open when it is made, which is when the driver
        // gives it its memory, and it is never given to a queue.
        let made = unsafe {
            device
                .CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .and_then(|allocator| {
                    device
                        .CreateCommandList::<_, _, ID3D12GraphicsCommandList>(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                        .map(|list| (list, allocator))
                })
        };
        match made {
            Ok(pair) => held.push(pair),
            Err(error) => {
                tracing::info!(%error, made = held.len(), "command memory ahead ends early");
                break;
            }
        }
    }
    let opened = held.len();
    for (list, _) in &held {
        // SAFETY: an open list of this thread's alone, with nothing in it.
        if let Err(error) = unsafe { list.Close() } {
            tracing::info!(%error, "a list opened ahead did not close");
        }
    }
    // (A pair drops its list before its allocator; the driver's pool keeps what both took.)
    drop(held);
    tracing::info!(lists = opened, ms = started.elapsed().as_millis() as u64, "command memory taken ahead (VICTORY_COMMAND_MEMORY_AHEAD)");
}
