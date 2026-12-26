//! The host command list (`HostList`): its struct, the preludes and
//! allocators it starts from, how it is made, closed, reset and kept open,
//! and the prelude it records before the title's own calls.
//! Runs on the `victory-list-*` threads (recording) and the submit thread
//! (close, reset). Guards rule 1: a list is only a record until submission.
//! Neighbours: `rec`, `allocators`, `deferred_work`, `list_keep`, `submit`.

use super::*;

/// The batches of clamped records in one scratch buffer
/// ([`HostList::batch_place`]).
pub(super) const BATCHES: u32 = 8;

/// A host command list (its allocator: [`allocators`]).
pub(crate) struct HostList {
    /// The queue the list's type runs on (`VICTORY_ASYNC_COMPUTE`): a list
    /// can only run on a queue of its own type (a compute list on the direct
    /// queue removes the device, checked with `examples/list_type_probe.rs`),
    /// so it is fixed when the list is made. Direct for every list unless
    /// the switch is on and the title's list is a compute list.
    pub(crate) engine: two_queues::Engine,
    /// With barriers held and joined (`rec`).
    pub(crate) list: rec::Rec,
    /// Independent receipts for each selected VS, zero until sampled.
    pub(super) packed_draw_ticket: [std::sync::atomic::AtomicU64; 2],
    pub(super) workload: Mutex<Option<Box<workload_receipt::Recording>>>,
    pub(super) warp_claim: Mutex<Option<std::sync::Arc<crate::fg_cam::WarpRecordingClaim>>>,
    /// Work for submission time, in recorded order.
    pub(super) deferred: crate::light::Light<Deferred>,
    /// Upload memory for data the list's draws make (expanded vertices),
    /// reused after a reset.
    pub(super) scratch: crate::light::Light<Scratch>,
    /// Host texture states the list assumes, by host copy: at its start and
    /// at its end. Lists are recorded on many threads and run in submission
    /// order, so the transitions from a texture's real state are made at
    /// submission, in `prelude`. Holding the copies keeps every texture the
    /// list names alive until it is reset, even if the title releases the
    /// resource first.
    pub(super) states: crate::light::Light<States>,
    /// What the list does with depth textures that have a colour twin, by
    /// twin ([`TwinUse`]).
    pub(super) twins: crate::light::Light<std::collections::HashMap<usize, TwinUse, std::hash::BuildHasherDefault<AddressHash>>>,
    /// The list that runs those transitions just before this one, taken
    /// from [`PRELUDES`] when the list is submitted with such transitions
    /// and given back when it is reset ([`lazy_prelude`]).
    pub(super) prelude: Mutex<Option<StatePrelude>>,
    /// With `VICTORY_ASYNC_COMPUTE`, of a compute list: the direct list that
    /// moves textures out of the states a compute queue cannot leave
    /// (render target, depth, pixel shader read, ...) before the list's
    /// prelude, taken and given back as [`HostList::prelude`] is.
    pub(super) handoff: Mutex<Option<StatePrelude>>,
    /// The pipelines the list binds, for reports of slow submissions.
    pub(super) pipelines: std::sync::Arc<Mutex<std::collections::BTreeSet<std::sync::Arc<str>>>>,
    /// What its indirect executions ran, for the report of a removed device.
    #[cfg(feature = "diagnostics")]
    pub(super) indirects: indirects::Shared,
    /// Mapped indirect-work budget and clamp notes, zeroed per recording.
    pub(super) budget: budget_retry::RetryBudget<(ID3D12Resource, usize)>,
    /// The same words in the card's own memory ([`card_budget`]), which the
    /// clamp uses instead when there is one: zeroed in the list before its
    /// first clamp, its notes copied to `budget` when the list closes.
    pub(super) card_budget: OnceLock<Option<ID3D12Resource>>,
    /// Device-local scratch buffer for clamped indirect arguments (`indirect`),
    /// grown to the largest indirect execution recorded on the list.
    pub(super) indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    /// Scratch buffers of the batched clamps (`crate::indirect::batch`), how
    /// many batches of this recording have a place in them, and how many had
    /// one when the open run of converted draws began
    /// ([`HostList::batches_run_start`]).
    pub(super) batch_args: Mutex<(Vec<ID3D12Resource>, u32, u32)>,
    /// Current D3D12 state of the unified BVH arena buffer if this list used it
    /// under `VICTORY_BVH_FAST_MEM=1` (returned to `COMMON` at `close`).
    pub(super) arena_state: Mutex<Option<(ID3D12Resource, D3D12_RESOURCE_STATES)>>,
    /// What the list moved on the card out of the card's own memory (`place.rs`).
    pub(super) card_fill: Mutex<place::CardFill>,
    /// Refreshes of host copies that a thread of ours is still finding, and
    /// where among the list's steps they belong ([`aside`]).
    pub(super) coming: Mutex<aside::PendingRefreshes>,
    /// Another number each time something changes that what a draw reads
    /// depends on ([`HostList::changed_something`]); no two lists have the
    /// same.
    pub(super) epoch: std::sync::atomic::AtomicU64,
    /// Pipelines this list has put in `Deferred::bound` already, by address, in
    /// a small table without a lock (`VICTORY_BIND_PIPELINE_MEMO`). An entry
    /// is only ever set after the pipeline is in the set, and the table is
    /// cleared with the set (`reset`), so a hit says what the set would.
    pub(super) bound_seen: [std::sync::atomic::AtomicUsize; 8],
    /// The key `first_use_heap` last found taken (`VICTORY_HEAP_BUFFERS_MEMO`);
    /// cleared with `Deferred::textures` (`reset`).
    pub(super) heap_seen: std::sync::atomic::AtomicUsize,
    /// Keys `first_use` found taken (`VICTORY_LT_FIRST_USE_MEMO`), in a small
    /// table without a lock; cleared with `Deferred::textures` (`reset`).
    pub(super) use_seen: [std::sync::atomic::AtomicUsize; 4],
    /// Some depth twin of the list may be marked `writing`
    /// (`VICTORY_TWINS_WRITTEN_FLAG`): set where the mark is, cleared where
    /// `twins_written` takes every mark off.
    pub(super) twins_writing: std::sync::atomic::AtomicBool,
    /// The title calls that may record into the list ([`HostList::title_call`]).
    pub(super) title_calls: std::sync::atomic::AtomicU64,
    /// The run of indirect executions the list's last one belongs to
    /// ([`crate::indirect::merge`]), and its execution if it is held back.
    pub(super) indirect_run: crate::light::Light<Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>>,
    /// What the runs of mesh work in compute passes have (`VICTORY_MESH_COMPUTE`, `super::mesh_compute`).
    pub(super) mesh: Mutex<super::mesh_compute::Runs>,
    /// Whether an execution is held back.
    pub(super) holding: std::sync::atomic::AtomicBool,
    /// The upscaling (`crate::streamline`) recorded in the list, noted for
    /// the present after its submission; 0 for none.
    pub(super) upscale: std::sync::atomic::AtomicU64,
    /// The copy of the colour without the interface (`crate::streamline`)
    /// recorded in the list, noted likewise; 0 for none.
    pub(super) hudless: std::sync::atomic::AtomicU64,
    /// Left open and empty, as made or reset, for the title's next reset
    /// ([`HostList::leave_open`]): that reset finds nothing to undo. The
    /// list's title calls and epoch then, each plus one (0: not left open).
    pub(super) left_open: [std::sync::atomic::AtomicU64; 2],
    /// Counts the list in [`ALIVE`] while it lives.
    pub(super) _alive: Counted,
    /// The texts of the markers `note_op` set, in order (for device-removed
    /// data without marker texts), with the host GPU range a copy reads.
    #[cfg(feature = "diagnostics")]
    pub(super) notes: std::sync::Arc<Mutex<Vec<Note>>>,
    /// With `VICTORY_GPU_TIMING`: a GPU timestamp before each noted command
    /// and at the end, and where they are read back.
    #[cfg(feature = "diagnostics")]
    pub(super) stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
    /// Whether the last recording of the list ended in a resolve into the
    /// read-back buffer: the heap and buffer outlive resets, so without it a
    /// list recorded with timing off and read with timing on (a live
    /// `VICTORY_AB` flip) would show the previous use's stamps.
    #[cfg(feature = "diagnostics")]
    pub(super) resolved: std::sync::atomic::AtomicBool,
    /// With `VICTORY_GPU_TIMING_LISTS` (or either timing): the timestamps at
    /// the list's and its prelude's first and last command (`card_time`).
    #[cfg(feature = "ab")]
    pub(super) list_stamps: OnceLock<Option<card_time::ListStamps>>,
    /// Which of those the current recording holds (`card_time`'s bits).
    #[cfg(feature = "ab")]
    pub(super) list_stamped: std::sync::atomic::AtomicU8,
    /// An event of `VICTORY_MARKS` is open in the list.
    #[cfg(feature = "diagnostics")]
    pub(super) marked: std::sync::atomic::AtomicBool,
}

impl Drop for HostList {
    fn drop(&mut self) {
        crate::streamline::hudless_discarded(*self.hudless.get_mut());
        self.give_budgets();
    }
}


/// An allocator and a closed list of its own.
pub(super) type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

/// A list's prelude, whose allocator is shared with others ([`allocators`]).
pub(super) type StatePrelude = std::sync::Arc<allocators::Pooled>;

/// Whether the new host list each of the title's lists gets when it is
/// submitted is left open for the title's next reset ([`HostList::leave_open`];
/// `VICTORY_FRESH_OPEN=0`: closed at once and reset again, as before). What
/// runs on the card is the same: those lists are empty either way.
pub(super) fn fresh_open() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRESH_OPEN").is_none_or(|v| v != "0"))
}

/// Since the last frame line: host lists left open ([`fresh_open`]), the
/// title's resets that found one so and did nothing to it, and those closed
/// after all (submitted again without a reset, or recorded into before it).
pub(super) static FRESH_OPEN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`FRESH_OPEN`], for the frame-rate line.
pub(super) fn fresh_open_line(frames: f64) {
    let [open, kept, closed] = [0, 1, 2].map(|i| FRESH_OPEN[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if open + kept + closed > 0.0 {
        tracing::info!(
            "new host lists for the title's lists left open per frame (VICTORY_FRESH_OPEN=0: closed at once): {open:.1}, \
             {kept:.1} resets of the title found them so and had nothing to undo, {closed:.2} closed after all"
        );
    }
}

/// Whether a host list's prelude is made when the list first needs one. A
/// prelude runs the texture transitions and twin copies a list needs before
/// it; lists that name no texture never have one, and every host list was
/// made with one all the same: twice the host objects per list, for the
/// title's 630 lists and for every list made anew.
/// `VICTORY_LAZY_PRELUDE=0`: made with the list, as before.
pub(super) fn lazy_prelude() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAZY_PRELUDE").is_none_or(|v| v != "0"))
}

/// Preludes no list holds: a list takes one when it is submitted with
/// transitions and gives it back at its reset, when it has run. The driver
/// keeps some 0.7 MB for each allocator and list made, and does not give it
/// back to the system when they are let go: a prelude kept by every host
/// list alive, idle ones and those the title holds, was some 1,300 of them
/// (run ram1). Past [`PRELUDES_KEPT`] spare ones, they are let go.
pub(super) static PRELUDES: Mutex<Vec<StatePrelude>> = Mutex::new(Vec::new());
/// The same for compute lists (`VICTORY_ASYNC_COMPUTE`): a prelude runs on the
/// queue of the list it is for, so its type is that list's.
pub(super) static PRELUDES_COMPUTE: Mutex<Vec<StatePrelude>> = Mutex::new(Vec::new());
pub(super) const PRELUDES_KEPT: usize = 64;

/// The pool of preludes of the type `engine` runs.
pub(super) fn prelude_pool_of(engine: two_queues::Engine) -> &'static Mutex<Vec<StatePrelude>> {
    match engine {
        two_queues::Engine::Direct => &PRELUDES,
        two_queues::Engine::Compute => &PRELUDES_COMPUTE,
    }
}

/// The D3D12 list type that runs on queue `engine`.
pub(crate) fn list_type(engine: two_queues::Engine) -> D3D12_COMMAND_LIST_TYPE {
    match engine {
        two_queues::Engine::Direct => D3D12_COMMAND_LIST_TYPE_DIRECT,
        two_queues::Engine::Compute => D3D12_COMMAND_LIST_TYPE_COMPUTE,
    }
}

/// Whether preludes go back to [`PRELUDES`] at their list's reset
/// (`VICTORY_PRELUDE_POOL=0`: each list keeps its own, as before).
pub(super) fn prelude_pool() -> bool {
    crate::toggled!("VICTORY_PRELUDE_POOL")
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Timestamps per list (diagnostics); commands past them are not timed.
#[cfg(feature = "diagnostics")]
pub(super) const STAMPS: u32 = 4096;

/// A marker's text and the host range its command reads (diagnostics).
#[cfg(feature = "diagnostics")]
pub(super) type Note = (String, Option<(u64, u64)>);

pub(super) type States = std::collections::HashMap<
    usize,
    (u32, u32, std::sync::Arc<crate::resource::HostTexture>),
    std::hash::BuildHasherDefault<AddressHash>,
>;

/// What a list does with a depth texture that has a colour twin
/// ([`crate::resource::Twin`]). Lists are recorded on many threads and run
/// in submission order, so a list cannot know which side an earlier list
/// leaves behind: it notes which sides it uses as it finds them, and its
/// prelude copies one side into the other at submission if that side is
/// behind then. From its first use of a side on, the list knows.
pub(super) struct TwinUse {
    /// The depth texture (the title resource's host copy) and its twin.
    pub(super) depth: std::sync::Arc<crate::resource::HostTexture>,
    pub(super) twin: std::sync::Arc<crate::resource::Twin>,
    /// The sides (depth texture, twin) the list uses as it finds them.
    pub(super) needs: [bool; 2],
    /// Whether each side lacks what the other was written last, where the
    /// list is now; `None`: as the list found it.
    pub(super) behind: [Option<bool>; 2],
    /// The draw or dispatch being prepared writes the twin.
    pub(super) writing: bool,
    /// The depth plane's twin holds what the plane lacks although the list
    /// copied the twins since: the plane's pass waits for the list's close.
    pub(super) late: bool,
}

/// The lists alive while device-removed data is on, by the number their name
/// ends in, with their marker texts and the pipelines they bind: a report made
/// on another thread than the one that submits has no lists of its own.
#[cfg(feature = "diagnostics")]
#[allow(clippy::type_complexity)]
pub(super) static LIST_NOTES: Mutex<
    std::collections::BTreeMap<
        u32,
        (
            std::sync::Weak<Mutex<Vec<Note>>>,
            std::sync::Weak<Mutex<std::collections::BTreeSet<std::sync::Arc<str>>>>,
            std::sync::Weak<Mutex<indirects::Indirects>>,
        ),
    >,
> = Mutex::new(std::collections::BTreeMap::new());

/// The number in the name of a list of ours ("victory host list 7", which the
/// debug layer ends with a note of its own in brackets).
#[cfg(feature = "diagnostics")]
pub(super) fn list_number(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("victory host list ")?;
    let digits = rest.split(' ').next()?;
    (rest.len() == digits.len() || rest[digits.len()..].starts_with(" (")).then(|| digits.parse().ok()).flatten()
}

/// The numbers of [`HostList::epoch`].
pub(super) fn next_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A table by a copy's address.
pub(crate) type ByCopy<T> = std::collections::HashMap<usize, T, std::hash::BuildHasherDefault<AddressHash>>;

/// A hash for addresses of ours: the bits that tell them apart, spread. The
/// tables it serves are asked 40,000 times a frame, and hold no one's keys
/// but our own.
#[derive(Default)]
pub(crate) struct AddressHash(pub(super) u64);

impl std::hash::Hasher for AddressHash {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        // `VICTORY_LT_FAST_HASH=1` (off by default, read once at load, not live:
        // a table filled under one hash cannot be asked under another): bytes
        // go in 8 at a time. The arrays of three dwords that name a view record
        // (`ListViews::made`, asked about 40,000 times a frame by six threads)
        // hashed as 12 calls of `write_usize`, one for each byte: 3 % of the
        // list threads' CPU in p5-1129-1709. The order of a table's iteration
        // changes with the hash; nothing here depends on it.
        static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FAST.get_or_init(|| std::env::var_os("VICTORY_LT_FAST_HASH").is_some_and(|v| v == "1")) {
            let (chunks, rest) = bytes.as_chunks::<8>();
            for c in chunks {
                self.write_usize(u64::from_le_bytes(*c) as usize);
            }
            if !rest.is_empty() {
                let mut last = [0u8; 8];
                last[..rest.len()].copy_from_slice(rest);
                self.write_usize(u64::from_le_bytes(last) as usize);
            }
            return;
        }
        for &b in bytes {
            self.write_usize(usize::from(b));
        }
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        let h = (self.0.rotate_left(5) ^ n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 32);
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.write_usize(n as usize);
    }
    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.write_usize(n as usize);
    }
}

impl Host {
    /// A new list, open for recording.
    /// [`Host::new_list`] with its prelude made too: for lists made ahead,
    /// off the submitting thread, which would otherwise make the prelude
    /// when the list is sent.
    pub(crate) fn new_list_ready(&self) -> windows::core::Result<HostList> {
        self.new_list_ready_of(two_queues::Engine::Direct)
    }

    /// [`Host::new_list_ready`] of the type `engine` runs.
    pub(crate) fn new_list_ready_of(&self, engine: two_queues::Engine) -> windows::core::Result<HostList> {
        let list = self.new_list_of(engine)?;
        let pool = prelude_pool_of(engine);
        let spare = lock(pool).len();
        if spare < PRELUDES_KEPT / 4
            && let Some(prelude) = self.make_state_prelude(engine)
        {
            lock(pool).push(prelude);
        }
        Ok(list)
    }

    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        self.new_list_of(two_queues::Engine::Direct)
    }

    /// A new list of the type `engine` runs ([`HostList::engine`]).
    pub(crate) fn new_list_of(&self, engine: two_queues::Engine) -> windows::core::Result<HostList> {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list(engine);
        // A new list is open and empty: its first stamp (`card_time`).
        #[cfg(feature = "ab")]
        if let Ok(list) = &list {
            list.stamp_start(true);
        }
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        // (May shrink while a list is made, on another thread's account:
        // added as it is, the sum is what counts.)
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    /// A list for a prelude of the type `engine` runs.
    pub(super) fn make_state_prelude(&self, engine: two_queues::Engine) -> Option<StatePrelude> {
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        match allocators::Pooled::new(&self.device, list_type(engine)) {
            Ok(prelude) => Some(std::sync::Arc::new(prelude)),
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-LIST-PRELUDE", "no host list for a prelude");
                None
            }
        }
    }

    /// An allocator and a closed list of its own.
    pub(super) fn make_prelude(&self) -> Option<Prelude> {
        self.make_prelude_of(two_queues::Engine::Direct)
    }

    /// [`Host::make_prelude`] of the type `engine` runs.
    pub(super) fn make_prelude_of(&self, engine: two_queues::Engine) -> Option<Prelude> {
        let kind = list_type(engine);
        // SAFETY: plain object creation.
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind)?;
                let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None)?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        match made {
            Ok(prelude) => Some(prelude),
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-LIST-PRELUDE", "no host list for a prelude");
                None
            }
        }
    }

    pub(super) fn make_list(&self, engine: two_queues::Engine) -> windows::core::Result<HostList> {
        let kind = list_type(engine);
        {
            let pooled = allocators::Pooled::new(&self.device, kind)?;
            let prelude = Mutex::new(if lazy_prelude() { None } else { self.make_state_prelude(engine) });
            #[cfg(feature = "diagnostics")]
            let notes = std::sync::Arc::<Mutex<Vec<Note>>>::default();
            let pipelines = std::sync::Arc::<Mutex<std::collections::BTreeSet<std::sync::Arc<str>>>>::default();
            #[cfg(feature = "diagnostics")]
            let indirects = indirects::Shared::default();
            if dred_on() || dred_light() {
                static NUMBER: AtomicU32 = AtomicU32::new(0);
                let number = NUMBER.fetch_add(1, Ordering::Relaxed);
                name(pooled.list(), || format!("victory host list {number}"));
                #[cfg(feature = "diagnostics")]
                {
                    let mut all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                    if number.is_multiple_of(256) {
                        all.retain(|_, l| l.0.strong_count() > 0);
                    }
                    all.insert(
                        number,
                        (
                            std::sync::Arc::downgrade(&notes),
                            std::sync::Arc::downgrade(&pipelines),
                            std::sync::Arc::downgrade(&indirects),
                        ),
                    );
                }
            }
            Ok(HostList {
                engine,
                list: rec::Rec::new(pooled),
                packed_draw_ticket: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
                workload: Mutex::new(None),
                warp_claim: Mutex::new(None),
                handoff: Mutex::new(None),
                deferred: Default::default(),
                scratch: Default::default(),
                states: Default::default(),
                twins: Default::default(),
                prelude,
                pipelines,
                #[cfg(feature = "diagnostics")]
                indirects,
                budget: Default::default(),
                card_budget: OnceLock::new(),
                indirect_args: Mutex::default(),
                batch_args: Mutex::default(),
                arena_state: Mutex::default(),
                card_fill: Mutex::default(),
                coming: Mutex::default(),
                epoch: std::sync::atomic::AtomicU64::new(next_epoch()),
                bound_seen: [const { std::sync::atomic::AtomicUsize::new(0) }; 8],
                heap_seen: std::sync::atomic::AtomicUsize::new(0),
                use_seen: [const { std::sync::atomic::AtomicUsize::new(0) }; 4],
                twins_writing: std::sync::atomic::AtomicBool::new(false),
                title_calls: std::sync::atomic::AtomicU64::new(0),
                indirect_run: Default::default(),
                mesh: Default::default(),
                holding: std::sync::atomic::AtomicBool::new(false),
                upscale: std::sync::atomic::AtomicU64::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                left_open: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
                _alive: Counted::new(),
                #[cfg(feature = "diagnostics")]
                notes,
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                resolved: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "ab")]
                list_stamps: OnceLock::new(),
                #[cfg(feature = "ab")]
                list_stamped: std::sync::atomic::AtomicU8::new(0),
                #[cfg(feature = "diagnostics")]
                marked: std::sync::atomic::AtomicBool::new(false),
            })
        }
    }
}

impl HostList {
    pub(crate) fn close(&self) {
        self.close_bookkeeping();
        if let Err(e) = self.list.close() {
            fail(format_args!(
                "a host command list did not close ({e}): a command recorded into it was invalid"
            ));
        }
    }

    /// [`HostList::close`] up to the D3D12 close: what the list's steps
    /// summarize to and the like, which the submission reads next. The list
    /// itself is closed by the caller (`VICTORY_RECORD_BEHIND`: by the send
    /// thread, after the commands it still has to record).
    pub(crate) fn close_bookkeeping(&self) {
        let _closing = crate::timeline::span("closing a host list");
        self.left_open[0].store(0, Ordering::Release);
        self.flush_indirect();
        // (A run of mesh work in a compute pass ends with the list.)
        self.list.end_compute();
        self.twins_to_depth();
        self.textures_back();
        self.own_back();
        if crate::copyback::armed() {
            let wrote = std::mem::take(&mut self.deferred().card_written);
            crate::copyback::at_close(self, wrote);
        }
        let scratch = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((scratch, _)) = scratch {
            self.indirect_common(&scratch);
        }
        self.batches_common();
        self.arena_common();
        self.card_fill_common();
        self.card_budget_out();
        if !coming_late() || self.shared_coming() {
            self.take_coming();
        }
        // The steps are final unless refreshes are still to come: what the
        // submissions would walk them for is made here, off their thread.
        self.summarize();
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
            self.resolved.store(true, Ordering::Release);
        }
        #[cfg(feature = "diagnostics")]
        self.close_mesh_stats();
        #[cfg(feature = "ab")]
        self.stamp_end();
    }

    /// A new host list for one of the title's lists (`crate::list::detach`),
    /// open and empty as it was made or reset: left so, for the title's next
    /// call on its list, a reset, which then has nothing to undo
    /// ([`fresh_open`]); or closed now, as before.
    ///
    /// Each of the title's lists got a new host list at every submission,
    /// closed at once on the submitting thread (an empty list's close, some
    /// 5 us in the driver, 200 a frame) and reset again by the title's reset
    /// (allocator and list) after the reset that made it ready for reuse.
    pub(crate) fn leave_open(&self) {
        if !fresh_open() {
            self.close();
            return;
        }
        // (The marks first: a reset that sees the list left open sees them.)
        self.left_open[1].store(self.epoch() + 1, Ordering::Relaxed);
        self.left_open[0].store(self.title_calls() + 1, Ordering::Release);
        FRESH_OPEN[0].fetch_add(1, Ordering::Relaxed);
    }

    /// A host list taken from one of the title's lists to run
    /// (`crate::list::detach`): closed first if it was left open
    /// ([`HostList::leave_open`]), as it is when the title submits its list
    /// again without a reset.
    pub(crate) fn close_if_left_open(&self) {
        if self.left_open[0].load(Ordering::Acquire) != 0 {
            FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
            self.close();
        }
    }

    /// Whether the list is as [`HostList::leave_open`] left it: nothing was
    /// recorded into it since, as far as its title calls and its epoch say.
    /// It is no longer marked so; one left open that something was recorded
    /// into is closed here, for the reset that follows.
    pub(super) fn still_left_open(&self) -> bool {
        let calls = self.left_open[0].swap(0, Ordering::AcqRel);
        let epoch = self.left_open[1].swap(0, Ordering::Relaxed);
        if calls == 0 {
            return false;
        }
        if calls == self.title_calls() + 1 && epoch == self.epoch() + 1 {
            return true;
        }
        FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
        // (Closed by the reset that follows, `rec::Rec::recycle`.)
        false
    }

    pub(crate) fn mesh(&self) -> std::sync::MutexGuard<'_, super::mesh_compute::Runs> {
        self.mesh.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Only after the list's last submission finished (every one is waited
    /// for).
    pub(crate) fn reset(&self) {
        // Before the epoch moves on below.
        let left_open = self.still_left_open();
        self.changed_something();
        for ticket in &self.packed_draw_ticket { ticket.store(0, Ordering::Relaxed); }
        if workload_receipt::enabled() { *self.workload.lock().unwrap_or_else(|e| e.into_inner()) = None; }
        if crate::fg_cam::warp_dispatch_receipts_enabled() { *self.warp_claim.lock().unwrap_or_else(|e| e.into_inner()) = None; }
        self.holding.store(false, Ordering::Relaxed);
        *self.indirect_run.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.mesh() = Default::default();
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // In the flight record a reset of 5 ms or more says what its thread did,
        // one that stands has its stack taken (`flight::sampler`), and its two
        // parts that call the driver are spans of their own from 1 ms on. No
        // allocator is reset here: that is at the list's next begin (`allocators`).
        let _watched = crate::flight::sampler::watch();
        let resetting = crate::timeline::span("resetting a host list");
        self._alive.used();
        crate::streamline::upscale_discarded(self.take_upscale());
        crate::streamline::hudless_discarded(self.take_hudless());
        let releasing = crate::freeze::call("reset: what the list held, let go", 0);
        *self.coming.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
        self.deferred().reset_with_storage(deferred_reuse::enabled() && !crate::residency::pressured());
        self.budget.reset();
        for seen in &self.bound_seen {
            seen.store(0, Ordering::Relaxed);
        }
        self.heap_seen.store(0, Ordering::Relaxed);
        for seen in &self.use_seen {
            seen.store(0, Ordering::Relaxed);
        }
        self.states.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *self.arena_state.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.card_fill.lock().unwrap_or_else(|e| e.into_inner()).reset(self.engine);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        drop(releasing);
        #[cfg(feature = "diagnostics")]
        self.indirects.lock().unwrap_or_else(|e| e.into_inner()).clear();
        #[cfg(feature = "diagnostics")]
        {
            self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.resolved.store(false, Ordering::Release);
        }
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            (scratch.current, scratch.used) = (0, 0);
            // Every submission of the list has run: nothing reads its
            // scratch memory any more, and the next list to ask takes it.
            if scratch_pool() {
                give_chunks(std::mem::take(&mut scratch.chunks));
            }
        }
        // Its prelude has run too: another list's next submission takes it.
        if prelude_pool()
            && let Some(prelude) = lock(&self.prelude).take()
        {
            prelude.recycle();
            let mut spare = lock(prelude_pool_of(self.engine));
            if spare.len() < PRELUDES_KEPT {
                spare.push(prelude);
            }
        }
        // (The handoff is a direct list whatever the list is.)
        if let Some(handoff) = lock(&self.handoff).take()
            && prelude_pool()
        {
            handoff.recycle();
            let mut spare = lock(&PRELUDES);
            if spare.len() < PRELUDES_KEPT {
                spare.push(handoff);
            }
        }
        // Empty since it was made or last reset: nothing was recorded
        // (`HostList::leave_open`).
        if left_open {
            FRESH_OPEN[1].fetch_add(1, Ordering::Relaxed);
        } else {
            let _call = crate::freeze::call("reset: the list recycled", 0);
            // (The list is not executing.)
            self.list.recycle();
        }
        // Open and empty either way: its first stamp, or the one it has.
        #[cfg(feature = "ab")]
        self.stamp_start(!left_open);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
        resetting.end();
    }

    /// Something changed in this list that bringing a draw's textures and
    /// buffers up to date depends on: a texture's state, a twin, what was
    /// refreshed.
    pub(crate) fn changed_something(&self) {
        self.epoch.store(next_epoch(), Ordering::Relaxed);
    }

    /// See [`HostList::changed_something`].
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// A title call that may record into the list (all but indirect
    /// executions and calls that only change what the next draw or dispatch
    /// binds, `crate::list`): the indirect execution held back, if one is,
    /// is recorded first ([`crate::indirect::merge`]).
    pub(crate) fn title_call(&self) {
        self.title_calls.fetch_add(1, Ordering::Relaxed);
        self.flush_indirect();
    }

    /// The title calls recorded into the list so far.
    pub(crate) fn title_calls(&self) -> u64 {
        self.title_calls.load(Ordering::Relaxed)
    }

    /// Records the indirect execution held back, if one is: before
    /// anything else is recorded into the list.
    pub(crate) fn flush_indirect(&self) {
        if self.holding.load(Ordering::Relaxed) {
            self.record_held(&mut self.indirect_run());
        }
    }

    /// As [`HostList::flush_indirect`], with the list's run in hand.
    pub(crate) fn record_held(
        &self,
        run: &mut Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>,
    ) {
        if let Some((run, held)) = run.as_mut()
            && let Some(held) = held.take()
        {
            self.holding.store(false, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                let traces = std::mem::take(&mut self.deferred().indirect_trace.held);
                for trace in traces {
                    trace.record_held(self, &held.buffer, run);
                }
            }
            #[cfg(feature = "diagnostics")]
            let stats = crate::indirect::stats::begin_held(self, held.stats.as_ref(), run.records);
            if held.record(&self.list, run) {
                self.workload_op(workload_receipt::INDIRECT, held.workload_owner,
                    &[run.kind as u64, run.records as u64, held.workload_stride as u64, run.step as u64, run.at, 0, 0],
                    Some(run.records as u64));
            }
            #[cfg(feature = "diagnostics")]
            self.end_mesh_stats(stats);
        }
    }

    /// The list's run of indirect executions ([`crate::indirect::merge`]).
    pub(crate) fn indirect_run(
        &self,
    ) -> crate::light::LightGuard<'_, Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>> {
        self.indirect_run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list's run holds its execution back from here on.
    pub(crate) fn hold_indirect(&self) {
        self.holding.store(true, Ordering::Relaxed);
    }

    /// Whether any deferred steps or texture state transitions have been
    /// recorded into this list since creation or its last [`HostList::reset`].
    pub(crate) fn has_recorded_work(&self) -> bool {
        !self.deferred().copies.is_empty()
            || !self.states.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// `wanted` (a host state) as this list may take it: as it is for a direct
    /// list; for a compute list only its compute bits, the pixel shader read
    /// as the non-pixel one ([`async_compute::for_compute`]).
    pub(super) fn for_engine(&self, wanted: u32) -> u32 {
        match self.engine {
            two_queues::Engine::Direct => wanted,
            two_queues::Engine::Compute => async_compute::for_compute(wanted),
        }
    }
}

impl HostList {
    /// At submission: the list that moves each texture this list uses from
    /// its real state to the one the list starts with; the textures' real
    /// states become those the list ends with. For depth textures with a
    /// colour twin it first copies the side the list uses as it finds it
    /// from the other, if a list submitted earlier left it behind. Title
    /// textures whose upload is decided at submission (`uploads`,
    /// `crate::texture::prelude_uploads`) are copied into their host copies
    /// here, right before the list runs (Belobug/VIctory-Belobug-AMD
    /// 5d6bd84).
    ///
    /// For a compute list (`VICTORY_ASYNC_COMPUTE`) the moves a compute queue
    /// may not make (out of or into a drawing state) of the textures the list
    /// names are recorded in another list, a direct one, which comes back
    /// first and runs ahead of the list on the direct queue; the prelude
    /// proper is a compute list. The moves of one texture stay in their
    /// order: a texture the list names is in a drawing state only if no
    /// earlier list of the submission named it (the lists of a compute queue
    /// leave every texture in a compute state). The copies (twins, uploads)
    /// are not split that way: a texture in a drawing state that a copy
    /// moves to a copy state and back is moved, copied and moved back by one
    /// direct list in place of the compute prelude, so that the copy runs
    /// with the texture in the copy state and behind the lists before it.
    ///
    /// With `later` behind (`VICTORY_RECORD_BEHIND`) and no uploads the
    /// recording itself (the allocator's reset, the moves, the twin and alias
    /// copies, the close) is the send thread's, at the start of the job that
    /// sends this list; every decision above it and the states' swap are made
    /// here, and the textures the commands name are held by the work (or by
    /// the list's states, which stay until the list is reset after landing).
    pub(super) fn prelude(
        &self,
        uploads: &[(crate::texture::PreludeUpload, bool)],
        later: &mut send_thread::Later,
        touched: &mut Vec<usize>,
    ) -> (Option<ID3D12CommandList>, Option<ID3D12CommandList>) {
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let host_state = |state: u32| D3D12_RESOURCE_STATES(state as i32);
        let compute = self.engine == two_queues::Engine::Compute;
        // The move, and whether a compute queue may make it.
        let moved = |texture: &ID3D12Resource, from: u32, to: u32| {
            (
                transition(texture, host_state(from), host_state(to)),
                async_compute::compute_legal(from) && async_compute::compute_legal(to),
            )
        };
        // Before the states' lock: `has_recorded_work` takes the two the
        // other way round.
        let (wrote, aliases) = if crate::copyskip::skip_on() {
            let deferred = self.deferred();
            (deferred.wrote.clone(), deferred.aliases.clone())
        } else {
            Default::default()
        };
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        // The copies (depth texture, twin, whether into the twin); the
        // sides are then as this list leaves them.
        let mut syncs = Vec::new();
        let twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        for u in twins.values() {
            let real = u.twin.behind.load(Ordering::Relaxed);
            let mut behind = [real & 1 != 0, real & 2 != 0];
            for side in [0, 1] {
                if u.needs[side] && behind[side] {
                    syncs.push((u.depth.clone(), u.twin.clone(), side == 1));
                    behind = [false; 2];
                }
            }
            let left = [0, 1].map(|side| u.behind[side].unwrap_or(behind[side]));
            let left = u32::from(left[0]) | (u32::from(left[1]) << 1);
            u.twin.behind.store(left, Ordering::Relaxed);
        }
        drop(twins);
        // The alias copies (`VICTORY_COPY_SKIP`): due unless neither
        // texture was written since the last copy into the view, as the
        // lists before this one in submission order left the stamps. What
        // this prelude itself writes first (the twin copies into a depth
        // texture or a colour twin, the uploads) counts for this list's
        // reads, which come after it; what the list's own commands write,
        // and a texture at rest in a write state (a shader may have written
        // it through a view no list saw), count for the lists after it.
        let mut due_aliases = Vec::new();
        if crate::copyskip::skip_on() {
            for (depth, twin, colour) in &syncs {
                if *colour { &twin.colour } else { depth }.mark_written();
            }
            for (upload, _) in uploads {
                upload.copy.mark_written();
            }
            for alias in aliases {
                if alias.due() {
                    crate::copyskip::alias_recorded();
                    due_aliases.push(alias);
                } else {
                    crate::copyskip::alias_skipped();
                }
            }
            for key in &wrote {
                if let Some((_, _, copy)) = states.get(key) {
                    copy.mark_written();
                }
            }
            // The state read here is the one the previous list left, as the
            // swap below has not run yet.
            for (_, _, copy) in states.values() {
                if crate::copyskip::writes(copy.state.load(Ordering::Relaxed)) {
                    copy.mark_written();
                }
            }
        }
        // A copy runs with its textures in the copy states: each moves
        // there from its real state, and from there to the state the list
        // starts with (back to its real state if the list does not use it).
        let mut to_copy = Vec::new();
        let mut barriers = Vec::new();
        let mut copying = std::collections::HashMap::new();
        let pairs = syncs
            .iter()
            .map(|(depth, twin, colour)| if *colour { (depth, &twin.colour) } else { (&twin.colour, depth) });
        for (from, to) in pairs {
            for (texture, state) in [(from, COPY_SOURCE), (to, COPY_DEST)] {
                let key = std::sync::Arc::as_ptr(texture) as usize;
                let real = texture.state.load(Ordering::Relaxed);
                copying.insert(key, state);
                if real != state {
                    to_copy.push(moved(&texture.texture, real, state));
                    if !states.contains_key(&key) {
                        barriers.push(moved(&texture.texture, state, real));
                    }
                }
            }
        }
        // The uploads decided at submission: each host copy to the copy
        // destination state, and from there to the state the list starts
        // with (back to its real state if the list does not use it).
        let mut aliasing = Vec::new();
        for (upload, first_upload) in uploads {
            let copy = &upload.copy;
            let key = std::sync::Arc::as_ptr(copy) as usize;
            // A texture cut from a block may lie where another did: what the
            // card holds of that one is done with before the first upload
            // into this one.
            if crate::pool::on() && *first_upload {
                aliasing.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: std::mem::ManuallyDrop::new(None),
                            // SAFETY: a borrowed pointer the barrier never releases.
                            pResourceAfter: unsafe { std::mem::transmute_copy(&copy.texture) },
                        }),
                    },
                });
            }
            let real = copying.get(&key).copied().unwrap_or_else(|| copy.state.load(Ordering::Relaxed));
            if real != COPY_DEST {
                to_copy.push(moved(&copy.texture, real, COPY_DEST));
                if !states.contains_key(&key) {
                    barriers.push(moved(&copy.texture, COPY_DEST, real));
                }
            }
            copying.insert(key, COPY_DEST);
        }
        // The alias copies come after the uploads in the recording (the
        // old path recorded them in the list, after the prelude's
        // uploads), each with its source and view in the copy states. A
        // texture already in the other copy state (an upload went into the
        // source, a view is the source of another alias) is moved for this
        // copy alone and back, so that every texture is moved once in the
        // first group of moves and none twice in one call.
        let mut alias_copies = Vec::new();
        for alias in due_aliases {
            let (mut before, mut after) = (Vec::new(), Vec::new());
            for (texture, state) in [(&alias.from, COPY_SOURCE), (&alias.to, COPY_DEST)] {
                let key = std::sync::Arc::as_ptr(texture) as usize;
                match copying.get(&key).copied() {
                    None => {
                        let real = texture.state.load(Ordering::Relaxed);
                        copying.insert(key, state);
                        if real != state {
                            to_copy.push(moved(&texture.texture, real, state));
                            if !states.contains_key(&key) {
                                barriers.push(moved(&texture.texture, state, real));
                            }
                        }
                    }
                    Some(now) if now == state => {}
                    Some(now) => {
                        before.push(transition(&texture.texture, host_state(now), host_state(state)));
                        after.push(transition(&texture.texture, host_state(state), host_state(now)));
                    }
                }
            }
            alias_copies.push((alias, before, after));
        }
        // With `VICTORY_ASYNC_READS`: what this prelude fills or moves for a copy of its own is not only sampled by
        // the submission ([`two_queues::Probe::reading`]).
        if async_compute::reads_on() {
            touched.extend(copying.keys().copied());
        }
        barriers.extend(states.iter().filter_map(|(key, (first, last, copy))| {
            let real = copy.state.swap(*last, Ordering::Relaxed);
            let real = copying.get(key).copied().unwrap_or(real);
            (real != *first).then(|| moved(&copy.texture, real, *first))
        }));
        // Not held while recording: a copy that stalls in the driver, and
        // the line `VICTORY_STALL_LOG` writes about it, are no reason to
        // keep the list's states from the threads that ask.
        drop(states);
        if barriers.is_empty() && syncs.is_empty() && alias_copies.is_empty() && uploads.is_empty() {
            return (None, None);
        }
        // The moves of a compute list a compute queue cannot make, apart. A
        // texture's move into the copy state and the move back out of it are
        // one unit: both are legal for a compute queue or neither is (they
        // share the real state, and the copy states are compute states), and
        // the copy between them has to run with the texture in the copy
        // state. Split into the handoff, which runs at the front of the
        // submission, and the compute prelude, which runs behind the lists
        // before it, the pair would put the texture back in its drawing
        // state before the copy. So when any move into a copy state is
        // illegal for compute, the whole prelude (the moves, the twin copies,
        // the uploads, the moves back) is a direct list in the place of the
        // compute prelude, in order, and the compute list waits for it
        // behind the usual signal between two segments.
        let direct_prelude = compute && to_copy.iter().any(|m| !m.1);
        let (to_copy, handoff_copy): (Vec<_>, Vec<_>) = if direct_prelude {
            (to_copy, Vec::new())
        } else {
            to_copy.into_iter().partition(|m| !compute || m.1)
        };
        let (barriers, handoff_barriers): (Vec<_>, Vec<_>) = if direct_prelude {
            (barriers, Vec::new())
        } else {
            barriers.into_iter().partition(|m| !compute || m.1)
        };
        let (to_copy, barriers): (Vec<_>, Vec<_>) =
            (to_copy.into_iter().map(|m| m.0).collect(), barriers.into_iter().map(|m| m.0).collect());
        let handoff: Vec<D3D12_RESOURCE_BARRIER> =
            handoff_copy.into_iter().chain(handoff_barriers).map(|m| m.0).collect();
        // (The twin copies and the uploads may need none of the moves above.)
        let handed = if handoff.is_empty() {
            None
        } else {
            let mut held = lock(&self.handoff);
            if held.is_none() {
                *held = lock(&PRELUDES).pop().or_else(|| host().and_then(|h| h.make_state_prelude(two_queues::Engine::Direct)));
            }
            let Some(prelude) = held.as_ref() else {
                fail(format_args!("no host list for a handoff to the compute queue"));
            };
            // The handoff is not executing (every submission is waited for).
            prelude.recycle();
            // SAFETY: an open list of ours; the textures are live.
            unsafe { prelude.begin().ResourceBarrier(&handoff) };
            let recorded = prelude.close();
            if let Err(e) = recorded {
                fail(format_args!("a host handoff did not record ({e})"));
            }
            async_compute::HANDOFFS.fetch_add(1, Ordering::Relaxed);
            prelude.list().cast().ok()
        };
        if to_copy.is_empty()
            && barriers.is_empty()
            && aliasing.is_empty()
            && syncs.is_empty()
            && alias_copies.is_empty()
            && uploads.is_empty()
        {
            return (handed, None);
        }
        // (A direct prelude of a compute list lives in the handoff's slot,
        // which is a direct list whatever the list is and is given back with
        // it.)
        if direct_prelude {
            async_compute::HANDOFFS.fetch_add(1, Ordering::Relaxed);
        }
        let mut held = lock(if direct_prelude { &self.handoff } else { &self.prelude });
        if held.is_none() {
            *held = if direct_prelude {
                lock(&PRELUDES).pop().or_else(|| host().and_then(|h| h.make_state_prelude(two_queues::Engine::Direct)))
            } else {
                let pool = prelude_pool_of(self.engine);
                lock(pool).pop().or_else(|| host().and_then(|h| h.make_state_prelude(self.engine)))
            };
        }
        let Some(prelude) = held.as_ref() else {
            fail(format_args!("no host list for a state prelude"));
        };
        if later.is_behind() && uploads.is_empty() {
            let prelude = prelude.clone();
            let sent = prelude.list().cast().ok();
            // Not held while the send thread records (it is held by this
            // list's slot until the list is reset, after it landed).
            drop(held);
            later.push(move |_| {
                // SAFETY: the prelude is not executing (this list's slot
                // holds it until the list is reset after its submission
                // finished); the textures are live (held by the work or by
                // the list's states).
                prelude.recycle();
                let list = prelude.begin();
                // SAFETY: the prelude is not executing (held by this list's slot until reset after
                // submission completes), and all referenced textures are live.
                unsafe {
                        if !aliasing.is_empty() {
                            list.ResourceBarrier(&aliasing);
                        }
                        if !to_copy.is_empty() {
                            list.ResourceBarrier(&to_copy);
                        }
                        for (depth, twin, colour) in &syncs {
                            record_twin_copy(list, &depth.texture, twin, *colour);
                        }
                        for (alias, before, after) in &alias_copies {
                            if !before.is_empty() {
                                list.ResourceBarrier(before);
                            }
                            alias.record(list);
                            if !after.is_empty() {
                                list.ResourceBarrier(after);
                            }
                        }
                        if !barriers.is_empty() {
                            list.ResourceBarrier(&barriers);
                        }
                }
                let recorded = prelude.close();
                if let Err(e) = recorded {
                    fail(format_args!("a host state prelude did not record ({e})"));
                }
            });
            return (handed, sent);
        }
        // SAFETY: the prelude is not executing (every submission is waited
        // for); the textures are live.
        prelude.recycle();
        let list = prelude.begin();
        // SAFETY: the prelude is not executing (every submission is waited for) and all
        // referenced textures are live.
        unsafe {
                // Its first stamp (`card_time`).
                #[cfg(feature = "ab")]
                self.stamp_prelude(list, false, direct_prelude || !compute);
                if !aliasing.is_empty() {
                    list.ResourceBarrier(&aliasing);
                }
                if !to_copy.is_empty() {
                    list.ResourceBarrier(&to_copy);
                }
                for (depth, twin, colour) in &syncs {
                    record_twin_copy(list, &depth.texture, twin, *colour);
                }
                for (upload, _) in uploads {
                    upload.record(list);
                }
                for (alias, before, after) in &alias_copies {
                    if !before.is_empty() {
                        list.ResourceBarrier(before);
                    }
                    alias.record(list);
                    if !after.is_empty() {
                        list.ResourceBarrier(after);
                    }
                }
                if !barriers.is_empty() {
                    list.ResourceBarrier(&barriers);
                }
                #[cfg(feature = "ab")]
                self.stamp_prelude(list, true, direct_prelude || !compute);
        }
        let recorded = prelude.close();
        if let Err(e) = recorded {
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        (handed, prelude.list().cast().ok())
    }
}
