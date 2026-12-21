//! The title's buffer copies, done on the card at their place in the list
//! (`VICTORY_COPIES_IN_PLACE`, on by default; `0`: all at submission, on the
//! CPU, as before).
//!
//! A buffer copy was done in title memory when its list was submitted, before
//! any draw of the submission ran, and the host copies refreshed after it.
//! That is another order than the list's: draws ahead of the copy read what
//! it put; of two copies to the same bytes with a draw behind each, both
//! draws read the second; a source that a dispatch of the same submission
//! writes first was read as it was before it; and a destination the
//! submissions in the air still read changed under them (where its host copy
//! has one side only, `crate::shadow::card_all`).
//!
//! Now the list copies, in the destination's host copy: out of the source's
//! host copy where shaders write that one, else out of upload memory of the
//! list that takes the source's bytes when the list is submitted (a source
//! shaders never wrote is the title's CPU's, or a copy's put there earlier in
//! the submission). What is written there is a shader's write from then on:
//! the bytes are declared, and what the card made of them is put into title
//! memory before the title is told of the submission.
//!
//! Title memory takes the copy at submission as well, as it did: fills of
//! upload memory, textures and host copies that lie over the same bytes read
//! it there. The reference of the destination's host copy takes the same
//! bytes ([`Shadow::placed_copy`]), so what the landing finds is what the card
//! made of them afterwards (a counter copied to zero and counted up; a source
//! that a shader wrote in between), and nothing is sent up over it. Where
//! flights in the air may write the source or the destination this is left to
//! the landing: what they wrote is not in title memory yet, and what they
//! will put there must not stand over this copy's bytes. If a step of the
//! submission reads the destination on the CPU, it waits for them instead
//! ([`Placed::waits`]).
//!
//! Copies to memory that has no host copy yet are done as before: nothing on
//! the card has read or written it. So are those of more than 8 MiB out of
//! memory shaders do not write (streaming).

use super::*;
use crate::shadow::Shadow;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_COPIES_IN_PLACE").is_none_or(|v| v != "0");
        crate::flight::read("VICTORY_COPIES_IN_PLACE", if on { "on" } else { "off" });
        on
    })
}

/// `VICTORY_PLACED_FORWARD` (off by default; live with `VICTORY_AB`, for lists
/// recorded from then on): a fill (a constant buffer's bytes, taken at
/// submission) behind a copy at its place in the same list that wrote all it
/// reads takes them from that copy's source. They are the same bytes, and
/// the source is the title's ring of constants, which no flight writes; the
/// destination is a buffer of the title's that the flight before it wrote
/// the same way, so the fill waited for that flight to land: some 55 waits of
/// 14 ms each in 5 s (g3names-1201-0930), a frame in four, for 32 to 560
/// bytes. Where a flight does write the source, the fill waits or is done on
/// the card as any other.
///
/// No bytes move that did not: the fill's memcpy reads another address.
pub(super) fn forward() -> bool {
    crate::toggled_off!("VICTORY_PLACED_FORWARD")
}

/// Fills forwarded since the last line that says so.
pub(super) static FORWARDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The most bytes copied out of memory shaders do not write.
const MOST: usize = 8 << 20;

/// Since the last frame-rate line: copies at their place, their bytes, those
/// out of a host copy, and texture copies out of one.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the CPU does at submission for a copy at its place in a list.
pub(super) struct Placed {
    pub(super) dst: usize,
    pub(super) src: usize,
    pub(super) len: usize,
    /// The destination's host copy.
    pub(super) shadow: std::sync::Arc<Shadow>,
    /// Upload memory the list copies from, to be given the source's bytes.
    from: Option<usize>,
}

impl Placed {
    /// Whether the list copies out of memory of its own, given the source's
    /// bytes at submission.
    #[cfg(feature = "ab")]
    pub(super) fn reads_cpu(&self) -> bool {
        self.from.is_some()
    }

    /// Whether flights that write `written` are waited for.
    pub(super) fn waits(&self, written: &[(usize, usize)]) -> Waits {
        let source = touches(written, self.src, self.src + self.len);
        if source && self.from.is_some() {
            return Waits::Yes;
        }
        match source || touches(written, self.dst, self.dst + self.len) {
            true => Waits::ForReaders,
            false => Waits::No,
        }
    }

    /// Whether the copy's source already lives in `native_r2`'s card memory (no upload scratch
    /// to fill on the CPU, and `to.gpu_writes` already declared `dst` for copy-back).
    pub(super) fn on_card_source(&self) -> bool {
        self.from.is_none() && crate::native_r2::owns(self.src as u64, self.len as u64)
    }

    /// At submission, in the order of the steps: the list's upload memory
    /// takes the source's bytes and, if `free` (no flight in the air may write
    /// source or destination), title memory at the destination does. Gives
    /// the bytes if it took them.
    pub(super) fn prepare(&self, free: bool) -> Option<Vec<u8>> {
        if !free && self.from.is_none() {
            return None;
        }
        let mut bytes = vec![0u8; self.len];
        // (What is not there reads as zeros, as any copy's source.)
        copy_mapped(bytes.as_mut_ptr(), self.src as *const u8, self.len, false);
        if let Some(to) = self.from {
            // SAFETY: the list's own upload memory of that many bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, self.len) };
        }
        if !free {
            return None;
        }
        copy_mapped(self.dst as *mut u8, bytes.as_ptr(), self.len, true);
        crate::watch::wrote_by(self.dst, self.len, self.shadow.id());
        // Title memory that is not all there was left alone.
        let mut there = vec![0u8; self.len];
        (read_into(self.dst as *const u8, &mut there) && there == bytes).then_some(bytes)
    }
}

/// Whether a copy waits for flights before its submission is prepared: not;
/// yes, as it takes a source on the CPU that they may write; or only if
/// another step of the submission reads its destination on the CPU.
pub(super) enum Waits {
    No,
    ForReaders,
    Yes,
}

/// Whether a step of `runs` reads one of `ranges` on the CPU.
pub(super) fn read_by(runs: &[&HostList], mut ranges: Vec<(usize, usize)>) -> bool {
    join_ranges(&mut ranges, []);
    runs.iter().any(|list| {
        list.deferred().copies.iter().any(|step| match step {
            &Step::Copy(_, src, len) | &Step::Fill(_, src, len, _) => touches(&ranges, src, src + len),
            Step::Texture(staging) => {
                let (at, len) = staging.memory();
                touches(&ranges, at, at + len)
            }
            &Step::Plane((at, len), _) => touches(&ranges, at, at.saturating_add(len)),
            Step::Host(_, (from, to)) => touches(&ranges, *from, *to),
            Step::Placed(p) => p.from.is_some() && touches(&ranges, p.src, p.src + p.len),
            _ => false,
        })
    })
}

/// Everything recorded so far is done, and seen, before what follows.
///
/// # Safety
/// An open list.
unsafe fn wait_for_all(host: &Host, list: &ID3D12GraphicsCommandList) {
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    let enhanced = *ENHANCED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    });
    // SAFETY: the caller's.
    unsafe {
        if enhanced && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() {
            let all = [D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            }];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: all.as_ptr(),
                },
            }]);
            return;
        }
        let alias = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    pResourceAfter: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        let uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        list.ResourceBarrier(&[alias, uav]);
    }
}

/// The host copy of `[src, src + len)` if shaders write it: what it holds at
/// a place in a list is not what title memory holds at submission.
fn shaders_own(src: usize, len: usize) -> Option<std::sync::Arc<Shadow>> {
    crate::shadow::peek(src as u64, len as u64).filter(|s| s.written() && !s.in_place())
}

/// The buffer placed over `[src, src + len)` if it lies in the card's own mapped heap (`crate::native_r2`): the card
/// reads it where it is.
fn arena_source(src: usize, len: usize) -> Option<std::sync::Arc<Shadow>> {
    if !crate::native_r2::owns(src as u64, len as u64) {
        return None;
    }
    crate::shadow::find(src as u64, len as u64).filter(|s| s.arena_backed())
}

/// Whether the host copy `from` has to be brought up to date for `[src, src + len)` before the card copies out of it: not when it
/// is title memory in place, nor when the range lies in the card's mapped heap (the heap's buffer is the card's side of it).
fn needs_refresh(from: &Shadow, src: usize, len: usize) -> bool {
    !from.in_place() && !(from.arena_backed() && crate::native_r2::owns(src as u64, len as u64))
}

/// How many bytes the chunks of a list's card scratch hold ([`HostList::card_fill`]): a list's first chunk is small (a list
/// of the street save fills 45 KB on average, and 88 lists a frame each made a whole megabyte new every frame, 66 GB of
/// committed buffers in a minute, because only 16 went back to the spare pool), the ones after it large.
const CARD_CHUNK_FIRST: u64 = 128 << 10;
const CARD_CHUNK: u64 = 1 << 20;
/// How many of each size wait in the spare pool: a frame's lists, three frames in flight.
const SPARE_FIRST: usize = 384;
const SPARE_LARGE: usize = 32;

/// What a list moves on the card out of the card's own memory ([`HostList::card_fill`]): device-local chunks, each
/// with what is used of it and the state the main list leaves it in (common until a fill is made into it, then the
/// read states), and the list of the copies themselves.
///
/// The copies are not recorded in the list that reads them. A chunk that earlier draws of a list still read cannot go
/// back to copy destination without the card draining those draws, and a fill made at the place of its draw did that
/// for every constant buffer of the frame (stack4: the card at 74 ms of a 19 ms frame). The copies go into a list of
/// their own, run in front of the list ([`HostList::card_copies`]); every chunk is written there, once, from common, and
/// moved to its read states by one barrier at the end of that list. The list that reads a chunk finds it in the read
/// states from its first command and moves it back to common at its end: no transition of a chunk that a draw reads
/// comes before the last of its readers, and none is made inside the list at all.
#[derive(Default)]
pub(super) struct CardFill {
    chunks: Vec<(ID3D12Resource, u64, D3D12_RESOURCE_STATES, u64, u64)>,
    /// The list of the copies, open while the list records; taken from the preludes' pool.
    copies: Option<StatePrelude>,
    /// The list of copies is closed (the list closed): no fill is made from then on.
    shut: bool,
    /// `VICTORY_CARD_FILL_ONCE`: what this list filled already, by (address, length), and the list's epoch it
    /// stands at. The copies run in front of the list, after the title submitted, so every ask of the same bytes
    /// in one epoch reads the same bytes: one copy answers them all.
    seen: std::collections::HashMap<(u64, u64), (ID3D12Resource, u64, u64), std::hash::BuildHasherDefault<AddressHash>>,
    seen_epoch: u64,
    /// `VICTORY_CARD_FILL_MERGE`: the copy of the last fill, not recorded yet (see [`FillRun`]).
    run: Option<FillRun>,
}

/// A copy into the last chunk that the next fill may still extend. Recorded into the copies' list by
/// [`CardFill::flush`]: before a fill that does not continue it, before a new chunk, and when the list closes
/// ([`HostList::card_fill_common`]), that is before any barrier on its chunk and before the list can be run. Holds
/// the source buffer by its own reference until then (the title's memory keeps it for the copy as before; this
/// only makes the wait for the recording safe).
struct FillRun {
    from: ID3D12Resource,
    from_at: u64,
    to_at: u64,
    len: u64,
}

/// `VICTORY_CARD_FILL_MERGE=0` turns off the joining of fills: on, a fill whose source follows the last fill's with
/// the same stride as its place in the chunk (they stood one after the other in the title's heap, each rounded up
/// to 256 bytes as the chunk rounds them) is one `CopyBufferRegion` with the last, not another. Read once.
/// Where the bytes are: the same buffer of the card, the same chunk; one copy where there were two. What is added:
/// the padding between the two fills (under 256 bytes a fill, inside the buffer: it lies between two ranges the
/// fills were checked against) is copied too, into the chunk's own padding; a view that reads there reads the
/// title's bytes of that place, where it read what the chunk held before. Order: the copies are only ever written into the copies' list, in the order of the fills; a
/// run is recorded before anything that follows it, and no copy overlaps another's destination.
fn card_fill_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_FILL_MERGE").is_none_or(|v| v != "0"))
}

/// `VICTORY_CARD_FILL_ONCE=1` (off by default, read live with `VICTORY_AB`): a list fills the same card bytes
/// once while it writes no title memory (the epoch stands), not at every draw that names them. Where the bytes
/// are: the heap's card memory, one copy to the list's chunk, as before; only the repeats of a copy go. Who reads:
/// the shaders of the draws, through views of the one chunk place. Counted: fills left out per frame, in the
/// native r2 line.
fn card_fill_once() -> bool {
    crate::toggled_off!("VICTORY_CARD_FILL_ONCE")
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for CardFill {}

/// Chunks no list holds, in the common state.
static CARD_SPARE: Mutex<[idle_scratch::ColdSpare<ID3D12Resource>; 2]> = Mutex::new([idle_scratch::ColdSpare::new(), idle_scratch::ColdSpare::new()]);

/// Only returned common-state buffers, no list custody or fence changes.
/// Keep a warm reserve, and never release COM references under the lock.
pub(super) fn trim_card_spare(pressure: bool) {
    if !idle_scratch::card_fill_on() { return; }
    let Ok(mut spare) = CARD_SPARE.try_lock() else { return };
    let now = coarse_ms();
    let small = spare[0].cold(now, pressure, 96);
    let large = spare[1].cold(now, pressure, 8);
    drop(spare);
    let bytes = small.len() as u64 * CARD_CHUNK_FIRST + large.len() as u64 * CARD_CHUNK;
    drop((small, large));
    if bytes != 0 {
        tracing::debug!(bytes, "cold card-fill scratch released (resource capacity, not DXGI residency)");
    }
}

pub(super) fn card_spare_bytes() -> Option<u64> {
    let spare = CARD_SPARE.try_lock().ok()?;
    Some(spare[0].len() as u64 * CARD_CHUNK_FIRST + spare[1].len() as u64 * CARD_CHUNK)
}

impl CardFill {
    /// Records the pending copy of [`FillRun`], if there is one, into the copies' list: the run belongs to the last
    /// chunk (a new chunk flushes first).
    fn flush(&mut self) {
        let Some(run) = self.run.take() else { return };
        let (Some(copies), Some(chunk)) = (self.copies.as_ref(), self.chunks.last()) else { return };
        // SAFETY: the copies' list is open (it closes after this flush, in `card_fill_common`); live buffers (the
        // run holds the source, the list keeps the chunk), ranges inside them as checked when each fill was made.
        unsafe {
            copies.begin().CopyBufferRegion(&chunk.0, run.to_at, &run.from, run.from_at, run.len);
        }
    }

    /// At the list's reset: chunks that the recording left common go back for the next list; others (a list never
    /// closed) are let go.
    pub(super) fn reset(&mut self, engine: two_queues::Engine) {
        // Every submission of the list has run: the copies' list is done with, and an open one is closed by `recycle`.
        if let Some(copies) = self.copies.take() {
            copies.recycle();
            let mut spare = lock(prelude_pool_of(engine));
            if spare.len() < PRELUDES_KEPT {
                spare.push(copies);
            }
        }
        self.shut = false;
        self.run = None;
        self.seen.clear();
        let mut spare = CARD_SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (buffer, _, state, cap, _) in self.chunks.drain(..) {
            let (pool, most) = if cap == CARD_CHUNK_FIRST { (0, SPARE_FIRST) } else { (1, SPARE_LARGE) };
            if state == D3D12_RESOURCE_STATE_COMMON && spare[pool].len() < most {
                spare[pool].give(buffer, coarse_ms());
            }
        }
    }
}

impl HostList {
    /// The host address of `len` bytes of scratch memory that hold the title memory at `src` as of the list's
    /// submission: one fill for every ask until the list next writes title memory. Out of the card's own memory the
    /// card moves them, at this place of the list ([`HostList::card_fill_at`]): no step, nothing read.
    pub(crate) fn fill_scratch(&self, src: *const u8, len: u64) -> Option<u64> {
        let key = (src as usize, len as usize);
        let known = self.deferred().filled.get(&key).copied();
        if known.is_some() {
            return known;
        }
        if let Some((_, gpu)) = self.card_fill_at(src as u64, len) {
            self.deferred().filled.insert(key, gpu);
            return Some(gpu);
        }
        let (gpu, to) = self.scratch(len)?;
        self.defer_fill(to, src, len as usize);
        self.deferred().filled.insert(key, gpu);
        Some(gpu)
    }

    /// `len` bytes of the card's own memory (`crate::native_r2`) at `address`, whose placed buffer is `from`, moved on
    /// the card, at this place of the list, into a device-local scratch the list's draws read: its buffer and address
    /// on the card (256-aligned). `None` if they are too big for a chunk or the card has no room: the caller reads
    /// them on the CPU, which is counted.
    ///
    /// Where the bytes are: in the card's memory, written by the title's CPU through the BAR; one copy of the card's
    /// own takes them to a buffer of ours in the card's memory, and nothing crosses the bus. The copy is recorded in
    /// the list's own list of copies ([`CardFill`]), run in front of it: the heap's buffer stays common and is
    /// promoted to a copy source (a buffer in a GPU upload heap keeps its initial state); the chunk is promoted from
    /// common to copy destination by its first copy, goes to the read states by the one barrier that ends the copies'
    /// list, and back to common at the end of this list ([`HostList::card_fill_common`]). The bytes are read from the
    /// heap when the copies run, after the title submitted (it writes them until then and not after). Recorded on the
    /// thread that records the list.
    fn card_fill_based(&self, from: &Shadow, address: u64, len: u64, answer_at: Option<u64>) -> Option<(ID3D12Resource, u64, u64)> {
        if !from.arena_backed() {
            return None;
        }
        self.card_fill_from(from, address, len, answer_at)
    }

    /// Like [`Self::card_fill`], accepting any host `Shadow` buffer (including
    /// non-`native_r2` shader-written buffers) so promoted root-SRV constants
    /// copy on the GPU instead of stalling `victory-submit` on a CPU readback.
    pub(crate) fn card_fill_any(&self, from: &Shadow, address: u64, len: u64) -> Option<(ID3D12Resource, u64)> {
        self.keep(&from.buffer);
        self.card_fill_from(from, address, len, None).map(|(b, gpu, _)| (b, gpu))
    }

    /// `answer_at`: the list's epoch when the ask was made, with `VICTORY_CARD_FILL_ONCE`: the answer is kept for the
    /// repeats of the ask in the same lock that makes the fill (one lock a fill, not two).
    fn card_fill_from(
        &self,
        from: &Shadow,
        address: u64,
        len: u64,
        answer_at: Option<u64>,
    ) -> Option<(ID3D12Resource, u64, u64)> {
        let host = host()?;
        let asked = len;
        let len = len.max(1);
        let size = len.next_multiple_of(256);
        if size > CARD_CHUNK || from.offset_in(address).is_none() || from.left(address) < len {
            return None;
        }
        let mut card = self.card_fill.lock().unwrap_or_else(|e| e.into_inner());
        if card.shut {
            return None;
        }
        if card.copies.is_none() {
            let taken = lock(prelude_pool_of(self.engine)).pop().or_else(|| host.make_state_prelude(self.engine));
            card.copies = Some(taken?);
        }
        if card.chunks.last().is_none_or(|c| c.1 + size > c.3) {
            // (A run belongs to the chunk it was made in.)
            card.flush();
        }
        let CardFill { chunks, copies, run, .. } = &mut *card;
        let copies = copies.as_ref()?;
        if chunks.last().is_none_or(|c| c.1 + size > c.3) {
            // The first chunk of a list is small unless what it asks for does not fit.
            let cap = if chunks.is_empty() && size <= CARD_CHUNK_FIRST { CARD_CHUNK_FIRST } else { CARD_CHUNK };
            let spare = CARD_SPARE.lock().unwrap_or_else(|e| e.into_inner())[usize::from(cap == CARD_CHUNK)].take();
            let buffer = match spare {
                Some(b) => b,
                None => {
                    let b = if super::uav_pool() {
                        host.hash_buffer(cap)?
                    } else {
                        host.uav_buffer(cap)?
                    };
                    name(&b, || "list card scratch".into());
                    b
                }
            };
            self.keep(&buffer);
            // SAFETY: live D3D12 buffer kept by the list until reset.
            let base_gpu = unsafe { buffer.GetGPUVirtualAddress() };
            chunks.push((buffer, 0, D3D12_RESOURCE_STATE_COMMON, cap, base_gpu));
        }
        let (buffer, used, state, _, base_gpu) = chunks.last_mut()?;
        let at = *used;
        // The read states of a compute list are fewer than a direct list's (no pixel shader read): GENERIC_READ is
        // not a state its queue may record, so the chunk is left in the compute bits of it.
        let read = D3D12_RESOURCE_STATES(self.for_engine(D3D12_RESOURCE_STATE_GENERIC_READ.0 as u32) as i32);
        let source = from.offset(address);
        // `VICTORY_CARD_FILL_MERGE`: this fill continues the pending copy if it reads the same buffer at the same
        // stride as it writes the chunk (the earlier fill's place and size, 256-rounded, lead to this one's in both),
        // so one copy brings both: the bytes of each fill are the same ones, in the same place; the copies' list
        // holds the copies in the order of the fills and a run is recorded before the next thing is.
        let joined = match run {
            Some(r) if card_fill_merge() && r.from.as_raw() == from.buffer.as_raw() && source >= r.from_at && at >= r.to_at && source - r.from_at == at - r.to_at => {
                r.len = (at - r.to_at) + len;
                true
            }
            _ => false,
        };
        if !joined {
            // SAFETY: the copies' list is open (it closes with this list, and a fill after that is refused above); live
            // buffers (the list keeps the chunk, the title's memory keeps the heap's, a run holds its source), ranges
            // inside them. The chunk is common until the copies' list ends, and a copy into a common buffer promotes
            // it to copy destination. A pending run is of this chunk (a new chunk flushed it above).
            unsafe {
                if let Some(r) = run.take() {
                    copies.begin().CopyBufferRegion(&*buffer, r.to_at, &r.from, r.from_at, r.len);
                }
                if card_fill_merge() {
                    *run = Some(FillRun { from: from.buffer.clone(), from_at: source, to_at: at, len });
                } else {
                    copies.begin().CopyBufferRegion(&*buffer, at, &from.buffer, source, len);
                }
            }
        }
        let base = *base_gpu;
        let gpu = base + at;
        *state = read;
        *used += size;
        crate::native_r2::card_filled(len);
        let made = (buffer.clone(), gpu, base);
        if let Some(epoch) = answer_at
            && card.seen_epoch == epoch
            && card.seen.len() < 4096
        {
            // (The epoch may have moved under a title call on another thread: then the answer is not kept.)
            card.seen.insert((address, asked), made.clone());
        }
        Some(made)
    }

    /// Before the list closes: the chunks of [`HostList::card_fill`] go back to the common state, where the next
    /// recording expects them.
    pub(super) fn card_fill_common(&self) {
        let mut card = self.card_fill.lock().unwrap_or_else(|e| e.into_inner());
        card.shut = true;
        // The last copy, still pending, goes into the copies' list before the barrier that ends it.
        card.flush();
        // The end of the copies' list: every chunk that was written goes to the read states its draws use, in one
        // barrier, and the list closes. (Its chunks are not read by anything in it.)
        if let Some(copies) = &card.copies {
            let to_read: Vec<D3D12_RESOURCE_BARRIER> = card
                .chunks
                .iter()
                .filter(|c| c.2 != D3D12_RESOURCE_STATE_COMMON)
                .map(|c| transition(&c.0, D3D12_RESOURCE_STATE_COPY_DEST, c.2))
                .collect();
            let list = copies.begin();
            if !to_read.is_empty() {
                // SAFETY: an open list and live chunks, written by the copies recorded into it.
                unsafe { list.ResourceBarrier(&to_read) };
            }
            crate::native_r2::card_list(to_read.len() as u64);
            if let Err(e) = copies.close() {
                fail(format_args!("the list of a host list's card fills did not close ({e})"));
            }
        }
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = card
            .chunks
            .iter_mut()
            .filter(|c| c.2 != D3D12_RESOURCE_STATE_COMMON)
            .map(|c| {
                let b = transition(&c.0, c.2, D3D12_RESOURCE_STATE_COMMON);
                c.2 = D3D12_RESOURCE_STATE_COMMON;
                b
            })
            .collect();
        if !barriers.is_empty() {
            // SAFETY: an open list and live buffers this recording left readable.
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
    }

    /// The list of the copies of [`HostList::card_fill`], closed, to run on the queue just before this list (None
    /// if the list made no fill).
    pub(crate) fn card_copies(&self) -> Option<ID3D12CommandList> {
        let card = self.card_fill.lock().unwrap_or_else(|e| e.into_inner());
        card.copies.as_ref().filter(|_| card.shut).and_then(|c| c.list().cast().ok())
    }

    /// [`HostList::card_fill`] for the card's own memory at `address` (the title's constants or vertices): finds the
    /// buffer placed over it.
    pub(crate) fn card_fill_at(&self, address: u64, len: u64) -> Option<(ID3D12Resource, u64)> {
        self.card_fill_at_based(address, len).map(|(b, gpu, _)| (b, gpu))
    }

    /// Like [`Self::card_fill_at`], also returning the chunk's cached base GPU
    /// address so view creation avoids calling `GetGPUVirtualAddress()` again.
    pub(crate) fn card_fill_at_based(&self, address: u64, len: u64) -> Option<(ID3D12Resource, u64, u64)> {
        if !crate::native_r2::owns(address, len) {
            return None;
        }
        let once = card_fill_once();
        let epoch = self.epoch();
        if once {
            let mut card = self.card_fill.lock().unwrap_or_else(|e| e.into_inner());
            if card.seen_epoch != epoch {
                card.seen_epoch = epoch;
                card.seen.clear();
            } else if let Some((buffer, gpu, base)) = card.seen.get(&(address, len)) {
                crate::native_r2::card_fill_same();
                return Some((buffer.clone(), *gpu, *base));
            }
        }
        let shadow = crate::shadow::find(address, len)?;
        self.card_fill_based(&shadow, address, len, once.then_some(epoch))
    }

    /// A copy of the title's to or from a piece's address (`crate::pieces`): neither side is memory, so it is made on
    /// the card at its place in the list, from the source's host copy into the destination's. A side that is title
    /// memory is handled as a shader's read or write of its copy: brought up to date before the lists, or declared
    /// written and put back into title memory after the submission. False if neither side is a piece's. Where there is
    /// no copy of a side (a piece released) it is refused and counted.
    pub(crate) fn pieces_copy(&self, dst: usize, src: usize, len: usize) -> bool {
        if len == 0 || !(crate::pieces::holds(dst as u64, len as u64) || crate::pieces::holds(src as u64, len as u64)) {
            return false;
        }
        let found = (
            crate::shadow::find(src as u64, len as u64),
            crate::shadow::find(dst as u64, len as u64),
            host(),
        );
        let (Some(from), Some(to), Some(host)) = found else {
            crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
            return true;
        };
        if from.left(src as u64) < len as u64 || to.left(dst as u64) < len as u64 {
            crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
            return true;
        }
        from.refresh(self, src as u64, len as u64);
        to.refresh(self, dst as u64, len as u64);
        let (offset, at) = (from.offset(src as u64), to.offset(dst as u64));
        // SAFETY: an open list; live buffers (the list holds the copies), ranges inside them (checked above).
        unsafe {
            wait_for_all(host, &self.list);
            if from.buffer.as_raw() == to.buffer.as_raw() {
                // One buffer: through one of the list's own.
                let Some(between) = self.between(host, len as u64) else {
                    crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
                    return true;
                };
                self.list.CopyBufferRegion(&between, 0, &from.buffer, offset, len as u64);
                self.workload_buffer(0, offset, len as u64);
                self.list.ResourceBarrier(&[
                    transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(&to.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                self.list.CopyBufferRegion(&to.buffer, at, &between, 0, len as u64);
                self.workload_buffer(at, 0, len as u64);
            } else {
                self.list.CopyBufferRegion(&to.buffer, at, &from.buffer, offset, len as u64);
                self.workload_buffer(at, offset, len as u64);
            }
            self.list.ResourceBarrier(&[transition(&to.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            wait_for_all(host, &self.list);
        }
        to.gpu_writes(self, dst as u64, len as u64);
        if !crate::pieces::holds(dst as u64, len as u64) {
            self.deferred().title_written(dst, dst + len);
        }
        self.changed_something();
        true
    }

    /// Copies `len` bytes of title memory at `src` to `dst`, at this place of
    /// the list (see the file). `false` if it is to be done at submission.
    pub(crate) fn place_copy(&self, dst: usize, src: usize, len: usize) -> bool {
        if !on() {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        let Some(to) = crate::shadow::peek(dst as u64, len as u64).filter(|s| !s.in_place() && !(s.arena_backed() && crate::native_r2::owns(dst as u64, len as u64))) else {
            return false;
        };
        // Memory of the card (`crate::native_r2`) is its own host copy: the card copies out of the buffer placed over it,
        // nothing is read on the CPU for the card's side (a read across the bus is 0.5 to 1.6 microseconds a stall).
        let own = shaders_own(src, len).or_else(|| arena_source(src, len));
        let scratch = match &own {
            Some(_) => None,
            None if len <= MOST => match self.scratch_at(len as u64) {
                Some(scratch) => Some(scratch),
                None => return false,
            },
            None => return false,
        };
        let at = to.offset(dst as u64);
        // What the title's CPU wrote around and under it so far goes first.
        to.refresh(self, dst as u64, len as u64);
        // SAFETY (both): an open list; live buffers (the list holds the
        // copies and its scratch memory), ranges inside them.
        unsafe { wait_for_all(host, &self.list) };
        match (&own, &scratch) {
            (Some(from), _) => {
                if needs_refresh(from, src, len) {
                    from.refresh(self, src as u64, len as u64);
                }
                let offset = from.offset(src as u64);
                if from.buffer.as_raw() == to.buffer.as_raw() {
                    let Some(between) = self.between(host, len as u64) else {
                        return false;
                    };
                    unsafe {
                        self.list.CopyBufferRegion(&between, 0, &from.buffer, offset, len as u64);
                self.workload_buffer(0, offset, len as u64);
                        // The same title buffer changes from the first
                        // copy's source to the second copy's destination.
                        self.list.ResourceBarrier(&[
                            transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                            transition(&to.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                        ]);
                        self.list.CopyBufferRegion(&to.buffer, at, &between, 0, len as u64);
                self.workload_buffer(at, 0, len as u64);
                    }
                } else {
                    unsafe { self.list.CopyBufferRegion(&to.buffer, at, &from.buffer, offset, len as u64) };
                    self.workload_buffer(at, offset, len as u64);
                }
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
            (None, Some((from, offset, _, _))) => unsafe {
                self.list.CopyBufferRegion(&to.buffer, at, from, *offset, len as u64);
                self.workload_buffer(at, *offset, len as u64);
            },
            (None, None) => return false,
        }
        // A global wait does not release the legacy COPY_DEST promotion.
        // The next draw, or the compare list in this ExecuteCommandLists,
        // must be able to promote the buffer for its own access.
        unsafe {
            self.list.ResourceBarrier(&[transition(&to.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            // VICTORY_PLACE_COPY_TRANSITION_ONLY=1 (off by default, live
            // with VICTORY_AB): the transition waits for COPY before ALL,
            // finishing the source read as well as publishing the write.
            // Since the preceding global wait only copies have run; the
            // bytes and their hops stay the same without another global.
            if !crate::toggled_off!("VICTORY_PLACE_COPY_TRANSITION_ONLY") {
                wait_for_all(host, &self.list);
            }
        }
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::origin::copied_to(dst, len);
        to.gpu_writes(self, dst as u64, len as u64);
        let mut deferred = self.deferred();
        if forward() {
            deferred.unforward(dst, dst + len);
            deferred.forward.push((dst, dst + len, src));
        }
        deferred.copies.push(Step::Placed(Placed {
            dst,
            src,
            len,
            shadow: to,
            from: scratch.map(|s| s.2 as usize),
        }));
        deferred.title_written(dst, dst + len);
        self.changed_something();
        true
    }

    /// For a copy of `[src, src + len)` into a texture: a buffer (readable by
    /// copies) that holds what shaders wrote there, at this place of the list.
    /// `None` where shaders do not write it.
    pub(crate) fn place_source(&self, src: usize, len: usize) -> Option<ID3D12Resource> {
        if !on() {
            return None;
        }
        let host = host()?;
        let from = shaders_own(src, len).or_else(|| arena_source(src, len))?;
        let between = self.between(host, len as u64)?;
        if needs_refresh(&from, src, len) {
            from.refresh(self, src as u64, len as u64);
        }
        STATS[3].fetch_add(1, Ordering::Relaxed);
        // SAFETY: an open list; live buffers, ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&between, 0, &from.buffer, from.offset(src as u64), len as u64);
            if workload_receipt::enabled() { self.workload_buffer(0, from.offset(src as u64), len as u64); }
            self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            wait_for_all(host, &self.list);
        }
        Some(between)
    }

    /// A buffer on the card for this recording alone.
    fn between(&self, host: &Host, len: u64) -> Option<ID3D12Resource> {
        let buffer = host.uav_buffer_queued(len.next_multiple_of(1 << 16))?;
        name(&buffer, || "bytes between copies".into());
        self.keep(&buffer);
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    /// What copies with two sides cost to make (ignored: a measurement for
    /// `VICTORY_CARD_ALL`): buffers of 64 KiB on the card and in the PC's
    /// memory.
    #[test]
    #[ignore]
    fn small_buffers_cost() {
        let Some(host) = super::host() else {
            return;
        };
        const N: usize = 1000;
        let used = || host.video_memory().map_or(0, |m| m[1] >> 20);
        let before = used();
        let t = std::time::Instant::now();
        let card: Vec<_> = (0..N).map(|_| host.uav_buffer(1 << 16)).collect();
        let card_us = t.elapsed().as_micros() as f64 / N as f64;
        let after = used();
        let t = std::time::Instant::now();
        let pc: Vec<_> = (0..N).map(|_| host.shared_buffer(1 << 16)).collect();
        let pc_us = t.elapsed().as_micros() as f64 / N as f64;
        println!(
            "{N} buffers of 64 KiB: on the card {card_us:.0} us each, {} MB of its memory; in the PC's memory {pc_us:.0} us each",
            after.saturating_sub(before)
        );
        drop((card, pc));
    }
}
