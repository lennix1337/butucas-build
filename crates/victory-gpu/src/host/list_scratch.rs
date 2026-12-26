//! Scratch and upload space of one list: its upload heap, scratch chunks,
//! the card budget buffer, and the arena and indirect scratch states.
//! Used while a list records (list threads) and while it is prepared (submit
//! thread). Guards rule 3: bytes for a list land in the place it will read.
//! Neighbours: `memory_pools`, `lists`, `indirects`.

use super::*;

/// Indirect mesh dispatches since the last frame line: the largest group
/// count a record asked for, and the groups asked in all (from the lists'
/// budget buffers, a run late).
pub(super) static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Indirect records that ran empty for want of their list's budget, and the
/// largest cost of one (told from 2^22 on), likewise.
pub(super) static BUDGET_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a list's indirect-work budget lives in the card's own memory
/// (`VICTORY_INDIRECT_CARD_BUDGET=0` keeps it in memory the CPU maps, as
/// before). The clamp charges it with atomics, at least two in a row for
/// every clamp; in mapped memory on a card of its own each of them
/// crosses the bus.
pub(super) fn card_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_CARD_BUDGET").is_none_or(|v| v != "0"))
}

/// **A stock of budget buffers** (`VICTORY_BUDGET_STOCK`, on by default; `0`: each list makes its own at its first
/// indirect execution, and lets them go with it). Each is a committed resource of 256 bytes, and making one is a driver
/// call that stands when the driver does: 33 ms and 9 ms of a list thread in the first 7 s of play of
/// set1224-1224-1110. The thread that makes host lists ahead keeps [`STOCK`] of each ready ([`Host::stock_budgets`]),
/// and a list that ends gives its own back. A used one is as a new one: the mapped words are zeroed by the list's step at
/// each submission, the card's by the list itself before its first clamp.
const STOCK: usize = 16;
/// Kept at most.
const STOCK_MOST: usize = 64;

struct Stock {
    /// The mapped words, each with where the CPU reads them.
    words: Vec<(ID3D12Resource, usize)>,
    /// The words in the card's memory.
    card: Vec<ID3D12Resource>,
}

// SAFETY: D3D12 objects are free-threaded, and a mapping is used by the one list that holds its buffer.
unsafe impl Send for Stock {}

static BUDGETS: std::sync::Mutex<Stock> = std::sync::Mutex::new(Stock { words: Vec::new(), card: Vec::new() });

fn budgets() -> std::sync::MutexGuard<'static, Stock> {
    BUDGETS.lock().unwrap_or_else(|e| e.into_inner())
}

fn budget_stock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BUDGET_STOCK").is_none_or(|v| v != "0"))
}

/// One of `from`, and the thread that fills the stock woken when it runs low.
fn from_stock<T>(from: impl FnOnce(&mut Stock) -> &mut Vec<T>) -> Option<T> {
    if !budget_stock() {
        return None;
    }
    let (taken, left) = {
        let mut stock = budgets();
        let list = from(&mut stock);
        (list.pop(), list.len())
    };
    if left < STOCK / 2 {
        crate::list::top_up();
    }
    taken
}

impl Host {
    /// Fills the stock of budget buffers, with no lock held over a creation. On `victory-lists-ahead`.
    pub(crate) fn stock_budgets(&self) {
        if !budget_stock() {
            return;
        }
        while budgets().words.len() < STOCK {
            let Some((buffer, data)) = self.shared_buffer_listed(256) else { break };
            budgets().words.push((buffer, data as usize));
        }
        while card_budget() && budgets().card.len() < STOCK {
            let Some(buffer) = self.uav_buffer_queued(256) else { break };
            name(&buffer, || "indirect budget".to_owned());
            budgets().card.push(buffer);
        }
    }
}

fn batch_slot(cursor: u32, reuse: bool) -> (usize, u32, D3D12_RESOURCE_STATES) {
    let i = cursor % BATCHES;
    let buffer = if reuse { 0 } else { (cursor / BATCHES) as usize };
    let state = if cursor == 0 || (!reuse && i == 0) {
        D3D12_RESOURCE_STATE_COMMON
    } else {
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
    };
    (buffer, i, state)
}

/// Whether the place batch `cursor` takes is read by nothing inside a run of converted draws that began with
/// `at_start` batches opened. The run reads the batch opened last before it and those opened since; with the places
/// used again, batch `cursor` has the place of batch `cursor - BATCHES`.
fn batch_unread(cursor: u32, at_start: u32, reuse: bool) -> bool {
    !reuse || cursor - at_start.saturating_sub(1) < BATCHES
}

fn batch_buffers(count: u32, reuse: bool) -> usize {
    if reuse { usize::from(count != 0) } else { count.div_ceil(BATCHES) as usize }
}

#[test]
fn scratch_wrap_keeps_state_across_passes_and_resets_only_at_close() {
        for i in 0..(3 * BATCHES + 1) {
            let (buffer, slot, before) = batch_slot(i, true);
            assert_eq!((buffer, slot), (0, i % BATCHES));
            assert_eq!(before, if i == 0 { D3D12_RESOURCE_STATE_COMMON } else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT });
            let (buffer, slot, before) = batch_slot(i, false);
            assert_eq!((buffer, slot), ((i / BATCHES) as usize, i % BATCHES));
            assert_eq!(before, if slot == 0 { D3D12_RESOURCE_STATE_COMMON } else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT });
        }
        assert_eq!(batch_buffers(0, true), 0);
        assert_eq!(batch_buffers(0, false), 0);
        assert_eq!(batch_buffers(3 * BATCHES + 1, true), 1);
        assert_eq!(batch_buffers(3 * BATCHES + 1, false), 4);
}

impl HostList {
    /// The list ends: its budget buffers go back to the stock. (Its submissions have run, or it could not go at all.)
    pub(super) fn give_budgets(&mut self) {
        if !budget_stock() {
            return;
        }
        let words = self.budget.take();
        let card = self.card_budget.take().flatten();
        let mut stock = budgets();
        if let Some(words) = words
            && stock.words.len() < STOCK_MOST
            && references(&words.0) == 1
        {
            stock.words.push(words);
        }
        if let Some(card) = card
            && stock.card.len() < STOCK_MOST
            && references(&card) == 1
        {
            stock.card.push(card);
        }
    }

    /// A mapped upload buffer of `size` bytes, alive until the list is
    /// reset.
    ///
    /// shortcut: one buffer per copy; pool them once uploads are frequent.
    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        // With [`card_steps`] the card may be the one that fills it: the
        // buffer is then a shared one (write-back, shader-writable).
        let shared = card_steps::stage() > 1;
        if upload_pool()
            && let Some(class) = upload_class(size)
        {
            // A buffer of the class and kind a list gave back, else a new one.
            let kept = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner()).take(shared, class);
            let at = usize::from(shared) * 2 + usize::from(kept.is_some());
            UPLOAD_POOL[at].fetch_add(1, Ordering::Relaxed);
            let n: u64 = UPLOAD_POOL.iter().map(|c| c.load(Ordering::Relaxed)).sum();
            if n.is_multiple_of(20_000) {
                let c = |i: usize| UPLOAD_POOL[i].load(Ordering::Relaxed);
                tracing::info!(
                    "list uploads (VICTORY_UPLOAD_POOL=1), since the start: plain {} from the pool (MakeResident avoided), {} made; shared {} from the pool, {} made",
                    c(1),
                    c(0),
                    c(3),
                    c(2)
                );
            }
            let (buffer, data) = match kept {
                Some((buffer, data)) => (buffer, data as *mut u8),
                None => {
                    let made = if shared { host.shared_buffer_listed(class)? } else { host.upload_buffer_listed(class)? };
                    name(&made.0, || format!("list upload {class:#x}"));
                    made
                }
            };
            self.deferred().hold_upload(buffer.clone(), data, class, shared);
            return Some((buffer, data));
        }
        let (buffer, data) = if shared { host.shared_buffer_listed(size)? } else { host.upload_buffer_listed(size)? };
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), data, size, shared);
        Some((buffer, data))
    }

    /// `len` bytes of upload memory (256-byte aligned) until the list is
    /// reset: the host GPU address and the CPU pointer.
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        let (buffer, at, data, _) = self.scratch_at(len)?;
        // SAFETY: a live buffer.
        Some((unsafe { buffer.GetGPUVirtualAddress() } + at, data))
    }

    /// [`HostList::scratch`] and the buffer it lies in, for a descriptor
    /// slot to hold: the slot outlives the list's use of it.
    pub(crate) fn scratch_held(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let (buffer, at, data, base) = self.scratch_at(len)?;
        Some((buffer, base + at, data))
    }

    /// [`HostList::scratch_held`] with the buffer's own GPU address too (so
    /// `gpu - base` is the offset in it), from what the chunk kept, with no
    /// call on the buffer (`VICTORY_DESCRIPTOR_FAST`).
    pub(crate) fn scratch_held_based(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8, u64)> {
        let (buffer, at, data, base) = self.scratch_at(len)?;
        Some((buffer, base + at, data, base))
    }

    /// [`HostList::scratch_held_based`] without a clone of the buffer for each
    /// call (`VICTORY_CBV_FAST`): the caller's `cache` holds the buffer of
    /// the last chunk given, and is filled again (one clone) only when the
    /// chunk is another. Returns the bytes' GPU address, the CPU pointer and
    /// the buffer's GPU address; the buffer is `cache`'s.
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn scratch_cached(
        &self,
        len: u64,
        cache: &mut Option<(ID3D12Resource, u64)>,
    ) -> Option<(u64, *mut u8, u64)> {
        let (buffer, at, data, base) = self.scratch_at_with(len, cache.as_ref().map(|c| c.1))?;
        if let Some(buffer) = buffer {
            *cache = Some((buffer, base));
        }
        Some((base + at, data, base))
    }

    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(super) fn scratch_at(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8, u64)> {
        let (buffer, at, data, base) = self.scratch_at_with(len, None)?;
        Some((buffer?, at, data, base))
    }

    /// [`HostList::scratch`]: the buffer (`None` if it is the one of `known`,
    /// a GPU address the caller holds the buffer of), the offset in it, the
    /// CPU pointer and the buffer's GPU address.
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(super) fn scratch_at_with(&self, len: u64, known: Option<u64>) -> Option<(Option<ID3D12Resource>, u64, *mut u8, u64)> {
        let host = host()?;
        let mut s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let len = len.max(1).next_multiple_of(256);
        if len > SCRATCH_CHUNK {
            let (buffer, data) = host.upload_buffer(len)?;
            name(&buffer, || format!("list scratch {len:#x}"));
            self.deferred().hold_upload(buffer.clone(), data, len, false);
            // SAFETY: a live buffer.
            let base = unsafe { buffer.GetGPUVirtualAddress() };
            #[cfg(feature = "diagnostics")]
            crate::census::scratch(std::panic::Location::caller(), len, false);
            return Some((Some(buffer), 0, data, base));
        }
        // The chunk in use while `len` fits in what is left of it, else the
        // next one (a list's first chunk may be a small one).
        while s.current < s.chunks.len() && s.used + len > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
        }
        if s.current == s.chunks.len() {
            let selection = scratch_tier::select(scratch_pool(), s.chunks.last().map(|c| c.1), len);
            let size = selection.size;
            let chunk = take_chunk(host, size, Some(selection))?;
            s.chunks.push((chunk, size));
            s.used = 0;
        }
        let (data, base) = (s.chunks[s.current].0.data, s.chunks[s.current].0.gpu);
        let buffer = (known != Some(base)).then(|| s.chunks[s.current].0.buffer.clone());
        let at = s.used;
        s.used += len;
        #[cfg(feature = "diagnostics")]
        crate::census::scratch(std::panic::Location::caller(), len, s.chunks[s.current].0._card.is_some());
        Some((buffer, at, (data + at as usize) as *mut u8, base))
    }

    /// The bytes of scratch chunks the list holds now (after a reset:
    /// none while lists share their chunks).
    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    /// Whether [`HostList::budget`] records nothing more: the budget's zeroing is on the list already.
    pub(crate) fn budget_zeroed(&self) -> bool {
        self.deferred().budget_zeroed
    }

    /// The host address of the list's indirect-work budget, zeroed at each
    /// submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<u64> {
        let (buffer, data) = self
            .budget
            .get_or_make(|| {
                if let Some(kept) = from_stock(|s| &mut s.words) {
                    return Some(kept);
                }
                let (b, d) = host()?.shared_buffer_listed(256)?;
                Some((b, d as usize))
            })?;
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; the records refused, the
            // largest cost; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            let notes = Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                let (refused, biggest) = (words.add(3).read_volatile(), words.add(4).read_volatile());
                BUDGET_NOTES[0].fetch_add(u64::from(refused), Ordering::Relaxed);
                BUDGET_NOTES[1].fetch_max(u64::from(biggest), Ordering::Relaxed);
                crate::indirect::take_census(words);
            });
            deferred.copies.push(Step::Host(notes, (0, 0)));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer.
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    /// The budget's words in the card's own memory ([`card_budget`]), if
    /// the list can zero them itself (`WriteBufferImmediate`).
    pub(super) fn make_card_budget(&self) -> Option<ID3D12Resource> {
        if !card_budget() {
            return None;
        }
        self.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        if let Some(kept) = from_stock(|s| &mut s.card) {
            return Some(kept);
        }
        let buffer = host()?.uav_buffer_queued(256)?;
        name(&buffer, || "indirect budget".to_owned());
        Some(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    pub(super) fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list.cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = crate::indirect::zero_words(at);
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording.
        unsafe {
            // (Held where the list joins barriers: with the title's own wait
            // before, and with the first clamp's after.)
            self.list.barriers(&[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            // What is held goes before the write through the other interface.
            let _: &ID3D12GraphicsCommandList = &self.list;
            list2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list.barriers(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common.
    pub(super) fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(Some(card)), Some((mapped, _))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            self.list.barriers(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            self.list.CopyBufferRegion(mapped, 4, card, 4, crate::indirect::noted_bytes());
            self.list.barriers(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    /// A device-local unordered-access buffer of at least `size` bytes for
    /// clamped indirect arguments, reused across executions and resets of the
    /// list. Smaller buffers replaced mid-list stay alive until
    /// [`HostList::reset`].
    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        let buffer = host()?.uav_buffer_queued(alloc)?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, _)) = old {
            // It ends the list common, as every scratch buffer does.
            self.indirect_common(&old_buf);
            self.keep_resource(&old_buf);
        }
        Some(buffer)
    }

    /// Where the next batch of clamped records goes: a device-local buffer
    /// the list keeps from recording to recording, the batch's place in it
    /// and the state the buffer is in. With reuse a new batch overwrites old
    /// slots: State::batched discards the previous batch and flushes its held
    /// execution before open_batch, and record_after's full INDIRECT_ARGUMENT
    /// -> UAV transition orders every preceding read (a pass recorded ahead of
    /// a run of converted draws takes no slot the run reads,
    /// [`HostList::next_batch_unread_by_run`]). The table remains
    /// unique in upload memory and the resource stays list-owned until
    /// completion/reset. No title memory moves here.
    pub(crate) fn batch_place(&self) -> Option<(ID3D12Resource, u32, D3D12_RESOURCE_STATES)> {
        use crate::indirect::batch::{JOBS, SLOT};
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let (buffer, i, state) = batch_slot(args.1, crate::indirect::batch::reuse_scratch());
        if buffer == args.0.len() {
            let size = u64::from(BATCHES * JOBS * SLOT);
            let h = host()?;
            let made = if uav_pool() { h.hash_buffer(size)? } else { h.uav_buffer_queued(size)? };
            name(&made, || format!("indirect batches {size:#x}"));
            args.0.push(made);
            crate::indirect::batch::scratch_allocated();
        }
        args.1 += 1;
        // The first batch finds the resource as batches_common left it.
        Some((args.0[buffer].clone(), i * JOBS * SLOT, state))
    }

    /// A run of converted mesh draws begins (`Rec::cut`): what [`HostList::next_batch_unread_by_run`] counts from.
    pub(crate) fn batches_run_start(&self) {
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        args.2 = args.1;
    }

    /// With a run open: whether nothing inside it reads the place the next batch of clamped records takes, so that
    /// its pass may be recorded ahead of the run ([`batch_unread`]).
    pub(crate) fn next_batch_unread_by_run(&self) -> bool {
        let args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        batch_unread(args.1, args.2, crate::indirect::batch::reuse_scratch())
    }

    /// Before the list closes: the scratch buffers of the batched clamps go
    /// back to the common state, where the next recording expects them.
    pub(super) fn batches_common(&self) {
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let count = std::mem::take(&mut args.1);
        let used = batch_buffers(count, crate::indirect::batch::reuse_scratch());
        crate::indirect::batch::scratch_closed(count, batch_buffers(count, false), used);
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = args.0[..used]
            .iter()
            .map(|b| transition(b, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON))
            .collect();
        if !barriers.is_empty() {
            // SAFETY: an open list and live buffers this recording left in
            // `INDIRECT_ARGUMENT`.
            unsafe { self.list.barriers(&barriers) };
        }
    }

    /// Transitions the unified BVH arena buffer between `UNORDERED_ACCESS`
    /// (builder writes) and `NON_PIXEL_SHADER_RESOURCE` (`SLOT_ARENA` root SRV
    /// reads) inside this list, starting from implicit promotion out of `COMMON`.
    pub(crate) fn arena_use(&self, resource: &ID3D12Resource, wanted: D3D12_RESOURCE_STATES) {
        let mut guard = self.arena_state.lock().unwrap_or_else(|e| e.into_inner());
        let before = match &mut *guard {
            Some((res, state)) if res.as_raw() == resource.as_raw() => {
                if *state == wanted {
                    return;
                }
                let prev = *state;
                *state = wanted;
                Some(prev)
            }
            slot => {
                let prev = slot.replace((resource.clone(), wanted));
                if let Some((old_res, old_state)) = prev {
                    let b = transition(&old_res, old_state, D3D12_RESOURCE_STATE_COMMON);
                    // SAFETY: an open list and live arena buffer.
                    unsafe { self.list.ResourceBarrier(&[b]) };
                }
                None
            }
        };
        drop(guard);
        if let Some(prev) = before {
            let b = transition(resource, prev, wanted);
            // SAFETY: an open list and live arena buffer transitioning between UAV and SRV.
            unsafe { self.list.ResourceBarrier(&[b]) };
        }
    }

    /// Returns the unified BVH arena buffer to `COMMON` before closing the list
    /// so later lists in the same `ExecuteCommandLists` batch (`VICTORY_JOIN_PARTS`)
    /// see coherent UAV writes through `SLOT_ARENA` SRV reads.
    pub(super) fn arena_common(&self) {
        let Some((res, state)) = self.arena_state.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let b = transition(&res, state, D3D12_RESOURCE_STATE_COMMON);
        // SAFETY: an open list and live arena buffer leaving UAV/SRV state back to COMMON.
        unsafe { self.list.barriers(&[b]) };
    }

    /// Moves `scratch` back to the common state if a clamp left it readable
    /// as indirect arguments ([`HostList::indirect_readable`]): where the
    /// list's first clamp expects it. Done before the list closes and before
    /// a bigger scratch buffer replaces it: one barrier per list (where
    /// there was one per indirect execution), and the list ends as it
    /// begins however it is submitted.
    pub(super) fn indirect_common(&self, scratch: &ID3D12Resource) {
        {
            let mut deferred = self.deferred();
            if deferred.indirect_readable != scratch.as_raw() as usize {
                return;
            }
            deferred.indirect_readable = 0;
        }
        let barrier = transition(
            scratch,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COMMON,
        );
        // SAFETY: an open list and a live buffer this recording left in
        // `INDIRECT_ARGUMENT`.
        unsafe { self.list.barriers(&[barrier]) };
    }

    /// The state the list's indirect scratch buffer `scratch` is in at this
    /// point of the recording: indirect arguments if a clamp in this
    /// recording left it so ([`HostList::indirect_readable`]), otherwise
    /// common: the state a buffer is made in, and the one a recording
    /// leaves it in when it closes or replaces it ([`HostList::indirect_common`]).
    pub(crate) fn indirect_state(&self, scratch: &ID3D12Resource) -> D3D12_RESOURCE_STATES {
        if self.deferred().indirect_readable == scratch.as_raw() as usize {
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
        } else {
            D3D12_RESOURCE_STATE_COMMON
        }
    }

    /// A clamp recorded in this list left `scratch` readable as indirect
    /// arguments. It stays so for every execution that reads it, until the
    /// next clamp moves it back to unordered access.
    pub(crate) fn indirect_readable(&self, scratch: &ID3D12Resource) {
        self.deferred().indirect_readable = scratch.as_raw() as usize;
    }
}
