//! Keeps the card's clocks up between submissions (`VICTORY_CARD_AWAKE=1`; off
//! by default). The card stands idle half of every frame, some thirty times for
//! a millisecond or two each, while the CPU prepares the next submission. The
//! driver takes that for a light load and lowers the clocks, and what comes
//! next starts slow: a captured frame whose lists take 30 ms sent in one go
//! takes 38-40 ms with waits of 1.2-2.4 ms between its submissions
//! (`victory replay --pace`).
//!
//! One group of 64 threads counts on a compute queue, over and
//! over: it takes one or two of the card's few thousand wave slots, and the
//! card is never idle. Nothing is sent once no submission has gone out for
//! a quarter of a second (a title that stands still; not a menu, which goes on
//! drawing: the system's counter shows the compute queue at 100 % there too).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use super::stall;

/// About 2 ms at full clocks: 500 sends a second.
const COUNT: &str = r#"
#define RS "UAV(u0)"
RWByteAddressBuffer sum : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint x = id.x;
    [loop] for (uint i = 0; i < 400000u; i++) x = x * 1664525u + 1013904223u;
    sum.Store(id.x * 4u, x);
}
"#;

/// Dispatches of a list sent with `VICTORY_AWAKE_LONG`.
const LONG_RUNS: usize = 4;

/// Quiet this long after the last submission.
const QUIET_MS: u64 = 250;

fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// When a submission was last sent ([`now_ms`] plus one; 0: never).
static LAST: AtomicU64 = AtomicU64::new(0);

/// A frame of fewer draws is a menu's, a black screen's or a load's: the
/// title's menus draw some tens (another fork's count), its world thousands.
const LIGHT: u64 = 500;
/// The frames a look is taken over: one frame without a picture between two
/// shots is not a menu.
const WINDOW: u64 = 4;
/// One light stretch keeps the card busy this long at most: a game left in its
/// menu has an idle card again.
const MENU_MOST_MS: u64 = 180_000;

/// What the last window of frames drew.
struct Menu {
    frame: u64,
    drawn: u64,
    /// When the light frames began.
    since: Option<u64>,
}

impl Menu {
    /// Whether the card is behind a menu at `now`, the title at `frame` with
    /// `drawn` draws so far.
    fn look(&mut self, frame: u64, drawn: u64, now: u64) -> bool {
        if frame >= self.frame + WINDOW {
            let light = drawn.saturating_sub(self.drawn) / (frame - self.frame) < LIGHT;
            if light != self.since.is_some() {
                tracing::info!(frame, light, "the card behind a menu (VICTORY_AWAKE_MENU)");
            }
            self.since = if light { self.since.or(Some(now)) } else { None };
            (self.frame, self.drawn) = (frame, drawn);
        }
        self.since.is_some_and(|since| now.saturating_sub(since) < MENU_MOST_MS)
    }
}

/// `VICTORY_AWAKE_MENU=1` (off by default): with `VICTORY_AWAKE_REST`, the card
/// is still kept busy while the frames are a menu's, so that its clocks are up
/// when the world is drawn again. Not measured here: the other fork's card took
/// its clocks down within half a second there, and its first frames behind a
/// menu took 40 to 57 ms for it (Tequila, recompdev, commit accf510; it also
/// asks the driver's boost, which this does not).
fn behind_a_menu(now: u64) -> bool {
    static MENU: std::sync::Mutex<Menu> = std::sync::Mutex::new(Menu { frame: 0, drawn: 0, since: None });
    crate::asked_for!("VICTORY_AWAKE_MENU")
        && MENU.lock().unwrap_or_else(std::sync::PoisonError::into_inner).look(crate::frame::current(), crate::draw::drawn(), now)
}

fn wanted() -> bool {
    // `VICTORY_AWAKE_REST=1` (off by default, live with `VICTORY_AB`): not
    // kept awake, but for a menu where that is asked for ([`behind_a_menu`]).
    if crate::toggled_off!("VICTORY_AWAKE_REST") && !behind_a_menu(now_ms()) {
        return false;
    }
    let (last, now) = (LAST.load(Ordering::Relaxed), now_ms());
    last != 0 && now + 1 < last + QUIET_MS && (mode() != Mode::ByTurns || now / TURN_MS % 2 == 1)
}

/// With `VICTORY_CARD_AWAKE=turns`: this long on, this long off.
const TURN_MS: u64 = 20_000;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    On,
    /// On and off by turns, to compare the two in one run (the log says when).
    ByTurns,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_CARD_AWAKE").as_deref() {
        Ok("1") => Mode::On,
        Ok("turns") => Mode::ByTurns,
        _ => Mode::Off,
    })
}

/// A submission of the title's goes to `device`'s drawing queue.
pub(super) fn sent(device: &ID3D12Device) {
    if mode() == Mode::Off {
        return;
    }
    let now = now_ms();
    let before = LAST.swap(now + 1, Ordering::Relaxed);
    if mode() == Mode::ByTurns && before.saturating_sub(1) / TURN_MS != now / TURN_MS {
        tracing::info!(on = now / TURN_MS % 2 == 1, "the card is kept awake, by turns");
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        // Runs as long as the process does.
        std::mem::forget(start(device, wanted));
    });
}

/// The thread that keeps the card busy; it ends when this is dropped.
pub(crate) struct Awake {
    stop: std::sync::Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Keeps the card of `device` busy while `wanted`.
pub(crate) fn start(device: &ID3D12Device, wanted: impl Fn() -> bool + Send + 'static) -> Option<Awake> {
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (device, ended) = (device.clone(), stop.clone());
    let thread = std::thread::Builder::new()
        .name("victory-card-awake".into())
        .spawn(move || {
            if let Err(e) = run(&device, &wanted, &ended) {
                // Often the first thread to find the device gone: say what is known of it now.
                // SAFETY: a plain query.
                if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                    super::log_removal_context();
                }
                tracing::warn!(error = %e, id = "E-GPU-HOST-AWAKE-CARD-KEPT-AWAKE", "the card is not kept awake");
            }
        })
        .ok()?;
    Some(Awake {
        stop,
        thread: Some(thread),
    })
}

fn run(device: &ID3D12Device, wanted: &dyn Fn() -> bool, stop: &AtomicBool) -> windows::core::Result<()> {
    let code = super::compile(COUNT, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
    // SAFETY: plain object creation; the code lives through the calls, the
    // root signature is inside it. Two closed lists, sent in turn, whose
    // objects live until what was sent last has run.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        })?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ..Default::default()
        })?;
        let mut sum: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut sum,
        )?;
        let sum = sum.ok_or_else(windows::core::Error::empty)?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
        let mut lists = Vec::new();
        for _ in 0..2 {
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, &pso)?;
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(0, sum.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.Close()?;
            lists.push(Some(list.cast::<ID3D12CommandList>()?));
        }
        // The same, with `LONG_RUNS` dispatches one after the other (a barrier
        // between): sent instead with `VICTORY_AWAKE_LONG=1` (off by default,
        // live with `VICTORY_AB`). Each send is a call of ours, a signal and
        // a wake of this thread when it is done, some 500 a second with the
        // short lists (about 10 % of a core in the profile of 29/11); with
        // these a quarter of that, and the card is as busy, since the next is
        // on its way before the one before has ended. It takes up to that
        // many times longer to stop once nothing is wanted.
        let mut long = Vec::new();
        for _ in 0..2 {
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, &pso)?;
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(0, sum.GetGPUVirtualAddress());
            for run in 0..LONG_RUNS {
                if run != 0 {
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                }
                list.Dispatch(1, 1, 1);
            }
            list.Close()?;
            long.push(Some(list.cast::<ID3D12CommandList>()?));
        }
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut value = 0u64;
        let mut result = Ok(());
        // With `VICTORY_CARD_STALL_TIME` (`super::stall`): the two lists
        // again, each dispatch between two stamps, made the first time the
        // switch is on (`Some(None)`: the queue has no stamps); and by list,
        // when what is on the card of it was sent, if it was a stamped one.
        let mut stamped: Option<Option<Stamped>> = None;
        let mut stamped_sent = [false; 2];
        // When the wait for a stamped list began, kept over a wait that ran
        // out (a second) until the list is done.
        let mut wait_from: Option<u64> = None;
        while !stop.load(Ordering::Relaxed) && result.is_ok() {
            // A stamped wait that ran out goes on, wanted or not, until its
            // list is done: a send in between would be into the same slot
            // (the one behind value - 1 is the one sent next), write its
            // stamps over the long wait's and leave the next wait with this
            // one's start. Only with `VICTORY_CARD_STALL_TIME` is it ever
            // set; without it the loop is the one it was.
            let waiting_on = wait_from.is_some();
            if !waiting_on && !wanted() {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            // Never more than two on the way. (While `waiting_on` nothing was
            // sent since the wait began, so `value` is still the one it was
            // for.)
            if waiting_on || (value >= 2 && fence.GetCompletedValue() + 2 <= value) {
                // The list behind value - 1 is the one sent at value - 2.
                let at = ((value - 2) % 2) as usize;
                if stamped_sent[at] && wait_from.is_none() {
                    wait_from = Some(stall::now());
                }
                result = fence.SetEventOnCompletion(value - 1, event);
                if result.is_ok() {
                    WaitForSingleObject(event, 1000);
                    result = device.GetDeviceRemovedReason();
                    if result.is_ok() {
                        super::note_alive();
                    }
                }
                // Done: the wait is read and cleared together with its slot,
                // so a wait that is kept never outlives its list. The thread
                // does nothing beside this wait, so it is free from its start.
                if (stamped_sent[at] || wait_from.is_some()) && fence.GetCompletedValue() + 1 >= value {
                    let from = wait_from.take();
                    if std::mem::take(&mut stamped_sent[at])
                        && let (Some(from), Some(Some((stamps, _, _)))) = (from, &stamped)
                    {
                        stall::waited(stall::AWAKE, from, from, stall::now(), stamps.ran(at as u32));
                    }
                }
                continue;
            }
            let at = (value % 2) as usize;
            if stall::on() {
                let made = stamped.get_or_insert_with(|| stamped_lists(device, &queue, &root, &pso, &sum));
                if let Some((_, timed, _)) = made {
                    queue.ExecuteCommandLists(&timed[at..][..1]);
                    stamped_sent[at] = true;
                } else {
                    queue.ExecuteCommandLists(&lists[at..][..1]);
                    stamped_sent[at] = false;
                }
            } else {
                let sent = if crate::toggled_off!("VICTORY_AWAKE_LONG") { &long } else { &lists };
                queue.ExecuteCommandLists(&sent[at..][..1]);
                stamped_sent[at] = false;
            }
            value += 1;
            result = queue.Signal(&fence, value);
        }
        if result.is_ok() && fence.GetCompletedValue() < value && fence.SetEventOnCompletion(value, event).is_ok() {
            WaitForSingleObject(event, INFINITE);
        }
        let _ = CloseHandle(event);
        result
    }
}

/// The stamps, the two stamped lists, and the allocator they were recorded
/// with (kept while they may be sent: they are never reset).
type Stamped = (stall::Stamps, Vec<Option<ID3D12CommandList>>, ID3D12CommandAllocator);

/// With `VICTORY_CARD_STALL_TIME`: the two lists of [`run`] again, each
/// dispatch between the two stamps of its own slot. `None` when the queue
/// gives no stamps or a list cannot be made; the plain lists go on then.
fn stamped_lists(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    root: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
    sum: &ID3D12Resource,
) -> Option<Stamped> {
    let stamps = stall::Stamps::make(device, queue, D3D12_COMMAND_LIST_TYPE_COMPUTE, 2)?;
    // SAFETY: plain object creation and recording into lists of our own;
    // the root signature, pipeline and buffer live as long as the thread.
    let made = unsafe {
        (|| -> windows::core::Result<(Vec<Option<ID3D12CommandList>>, ID3D12CommandAllocator)> {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
            let mut lists = Vec::new();
            for slot in 0..2 {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, pso)?;
                list.SetComputeRootSignature(root);
                list.SetComputeRootUnorderedAccessView(0, sum.GetGPUVirtualAddress());
                stamps.begin(&list, slot);
                list.Dispatch(1, 1, 1);
                stamps.end(&list, slot);
                list.Close()?;
                lists.push(Some(list.cast::<ID3D12CommandList>()?));
            }
            Ok((lists, allocator))
        })()
    };
    match made {
        Ok((lists, allocator)) => Some((stamps, lists, allocator)),
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-HOST-AWAKE-CARD-AWAKE-DISPATCHES-STAMPED", "the card-awake dispatches are not stamped (VICTORY_CARD_STALL_TIME)");
            None
        }
    }
}

/// `VICTORY_BURN_CARD` (see `crate::burn`): 1.19 ms of the drawing queue on an RTX 4070 SUPER (timed alone with timestamps, 19/12; written down as "about 4 ms" until then), alone on it.
#[cfg(feature = "ab")]
pub(crate) fn burn(host: &super::Host) {
    struct Lists(Vec<Option<ID3D12CommandList>>, #[allow(dead_code)] (ID3D12Resource, ID3D12CommandAllocator, ID3D12PipelineState));
    // SAFETY: closed lists of free-threaded objects, only ever executed.
    unsafe impl Send for Lists {}
    // SAFETY: closed lists of free-threaded objects, only ever executed.
    unsafe impl Sync for Lists {}
    static LISTS: OnceLock<Option<Lists>> = OnceLock::new();
    static TURN: AtomicU64 = AtomicU64::new(0);
    let lists = LISTS.get_or_init(|| {
        let made = || -> windows::core::Result<Lists> {
            let code = super::compile(COUNT, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
            // SAFETY: plain object creation, as in `run`.
            unsafe {
                let device = &host.device;
                let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
                let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })?;
                let sum = host.uav_buffer(256).ok_or_else(windows::core::Error::empty)?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let alone = [D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
                    },
                }];
                let mut lists = Vec::new();
                for _ in 0..8 {
                    let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pso)?;
                    list.SetComputeRootSignature(&root);
                    list.SetComputeRootUnorderedAccessView(0, sum.GetGPUVirtualAddress());
                    for _ in 0..2 {
                        list.ResourceBarrier(&alone);
                        list.Dispatch(1, 1, 1);
                    }
                    list.ResourceBarrier(&alone);
                    list.Close()?;
                    lists.push(Some(list.cast::<ID3D12CommandList>()?));
                }
                Ok(Lists(lists, (sum, allocator, pso)))
            }
        };
        made().ok()
    });
    if let Some(lists) = lists {
        let turn = TURN.fetch_add(1, Ordering::Relaxed) as usize % lists.0.len();
        // SAFETY: a closed list; eight frames are never on the card at once.
        unsafe { host.queue.ExecuteCommandLists(std::slice::from_ref(&lists.0[turn])) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Card memory the CPU maps holds what the CPU wrote, with the card kept
    /// awake meanwhile; the thread ends when it is let go.
    #[test]
    fn mapped_card_memory_is_written_by_the_cpu_and_read_by_the_card() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let awake = start(&host.device, || true);
        assert!(awake.is_some());
        let Some((buffer, data)) = host.mapped_card_buffer(4096, true) else {
            return;
        };
        let (seen, back) = host.shared_buffer(4096).unwrap();
        // SAFETY: mappings of 4096 bytes; a list, a queue and a fence of the
        // test's own, and nothing is read before the copy has run.
        let read = unsafe {
            for i in 0..4096 {
                data.add(i).write((i * 7 + i / 251) as u8);
            }
            let device = &host.device;
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.CopyBufferRegion(&seen, 0, &buffer, 0, 4096);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // No event: returns when the fence is there.
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            std::slice::from_raw_parts(back, 4096).to_vec()
        };
        assert!(read.iter().enumerate().all(|(i, &b)| b == (i * 7 + i / 251) as u8));
        drop(awake);
    }
}
