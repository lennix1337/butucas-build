//! The pools of upload, read-back, scratch and UAV buffers and the
//! constructors of buffers on the host: how bytes get a place before they
//! cross to the card (rule 3: one move per byte).
//! Called from the list, submit and send threads; every pool is behind one
//! short lock. Neighbours: `scratch_tier`, `idle_scratch`, `keep_policy`,
//! `list_scratch`.

use super::*;

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
pub(super) struct Counted {
    /// Not reset since it was made.
    pub(super) fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    pub(super) fn new() -> Counted {
        let alive = ALIVE[0].fetch_add(1, Ordering::Relaxed) + 1;
        ALIVE_PEAK.fetch_max(alive, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The list is reset: it is in use.
    pub(super) fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping.
pub(super) struct Chunk {
    pub(super) buffer: ID3D12Resource,
    pub(super) data: usize,
    /// The buffer's GPU address, asked once when the chunk is made (the
    /// constant buffer views of a list's scratch use it without asking for
    /// each: `VICTORY_DESCRIPTOR_FAST`).
    pub(super) gpu: u64,
    /// In card memory the CPU maps ([`scratch_on_card`]).
    pub(super) _card: Option<ScratchOnCard>,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
pub(super) struct Scratch {
    pub(super) chunks: Vec<(Chunk, u64)>,
    pub(super) current: usize,
    pub(super) used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

pub(super) const SCRATCH_CHUNK: u64 = 4 << 20;
/// A list's first chunk when the chunks are shared ([`scratch_pool`]): most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
pub(super) const SCRATCH_FIRST: u64 = 256 << 10;

/// The most bytes of chunks kept while no list holds them.
pub(super) const SPARE_MOST: u64 = 128 << 20;
/// The same with [`keep_freed`].
pub(super) const SPARE_KEPT: u64 = 1 << 30;
/// The same on a PC with 32 GB or less with `VICTORY_SPARE_CHUNKS_WIDE=1`
/// (off by default, flips with `VICTORY_AB`). At 128 MiB a frame's burst
/// of chunks given back went past it, and those chunks were made again,
/// each made resident and waited for: 88,500 chunks made in 7 minutes,
/// about 840 MB of new upload memory a second, the largest source of
/// waits for new memory left (wide1b-1128-0522). Memory pressure still
/// drops them all ([`trim_spare_chunks`]).
pub(super) const SPARE_WIDE: u64 = 512 << 20;

/// Whether lists share their scratch chunks: a list takes a chunk when it
/// first needs one, a small one first, and gives all of them back when it
/// is reset or dropped, for the next list. Before, a list kept every chunk
/// it ever took (4 MiB each) for as long as it lived, used or not, and the
/// host lists of held submissions, which live for one submission, each
/// made theirs anew: some 57 upload buffers of 4 MiB made, zeroed and
/// freed per frame of gameplay (run 60).
/// `VICTORY_SCRATCH_POOL=0`: chunks of 4 MiB kept by their list, as before.
pub(super) fn scratch_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_POOL").is_none_or(|v| v != "0"))
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
pub(super) struct Spare<T> {
    pub(super) kept: Vec<(T, u64)>,
    pub(super) bytes: u64,
    /// The first of `kept` nobody took since the last [`Spare::unused`].
    pub(super) untouched: usize,
}

impl<T> Spare<T> {
    pub(super) const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0, untouched: 0 }
    }

    /// What lay here since the last call without being taken: the rest is what the lists turn
    /// over, and would be made again at once.
    pub(super) fn unused(&mut self) -> Vec<(T, u64)> {
        let n = self.untouched.min(self.kept.len());
        let out: Vec<(T, u64)> = self.kept.drain(..n).collect();
        self.bytes -= out.iter().map(|(_, s)| *s).sum::<u64>();
        self.untouched = self.kept.len();
        out
    }

    /// A kept thing of `size` bytes, the one given last.
    pub(super) fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.untouched = self.untouched.min(at);
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    pub(super) fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Whether VRAM-backed scratch chunks are released from `SPARE` (and not
/// re-cached on return while over budget) when DXGI reports VRAM pressure
/// (`VICTORY_SCRATCH_BAR_VRAM_TRIM=0` disables).
fn scratch_bar_vram_trim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_BAR_VRAM_TRIM").is_none_or(|v| v != "0"))
}

/// Set by [`trim_card_spare_chunks`] while DXGI reports VRAM at or above
/// budget, so lists returning VRAM-backed scratch chunks release them at once
/// instead of keeping up to `VICTORY_SCRATCH_BAR_MB` pinned in `SPARE`.
static VRAM_OVER_BUDGET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Spare<Chunk> {
    /// Removes VRAM-backed (`_card.is_some()`) spare chunks, either across the
    /// whole pool (`all == true`) or only among the untouched prefix
    /// (`all == false`), preserving `bytes` and `untouched`.
    pub(super) fn take_card(&mut self, all: bool) -> Vec<(Chunk, u64)> {
        let limit = if all { self.kept.len() } else { self.untouched.min(self.kept.len()) };
        if limit == 0 || !self.kept[..limit].iter().any(|(c, _)| c._card.is_some()) {
            return Vec::new();
        }
        let mut freed = Vec::new();
        let mut kept = Vec::with_capacity(self.kept.len());
        let mut new_untouched = 0usize;
        let untouched = self.untouched.min(self.kept.len());
        for (idx, (chunk, size)) in self.kept.drain(..).enumerate() {
            if idx < limit && chunk._card.is_some() {
                self.bytes -= size;
                freed.push((chunk, size));
            } else {
                if idx < untouched {
                    new_untouched += 1;
                }
                kept.push((chunk, size));
            }
        }
        self.kept = kept;
        self.untouched = new_untouched;
        freed
    }
}

/// Scratch chunks no list holds.
pub(super) static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// Bytes of scratch chunks in card memory the CPU maps, counted while held.
pub(super) struct ScratchOnCard(pub(super) u64);

pub(super) static SCRATCH_ON_CARD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Drop for ScratchOnCard {
    fn drop(&mut self) {
        SCRATCH_ON_CARD.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// A scratch chunk in card memory the CPU maps (a resizable BAR), up to
/// `VICTORY_SCRATCH_BAR_MB` of them (0, the default: none) while a fifth of the
/// card's budget stays free. What a list writes there (its draws' constant
/// buffers, fills, indirect arguments) goes over the bus once, when the CPU
/// writes it, and not at every read a shader misses its cache with: 280 MB a
/// frame were read over the bus, at 89 W of the card's 220 (m5-1129-1426).
/// The CPU only writes it, as it does upload memory.
pub(super) fn scratch_on_card(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8, ScratchOnCard)> {
    static MOST: OnceLock<u64> = OnceLock::new();
    let vmem = host.video_memory();
    let most = *MOST.get_or_init(|| {
        let asked = crate::switch::parsed::<u64>("VICTORY_SCRATCH_BAR_MB").unwrap_or(0) << 20;
        if let Some([budget, ..]) = vmem
            && crate::residency::small_card(budget)
        {
            // On 8-10 GB cards, cap BAR scratch to 1/16 of the VRAM budget
            // (~450 MiB on 8 GB) to leave room for textures and targets.
            let capped = asked.min(budget / 16);
            if capped < asked {
                tracing::info!(
                    vram_budget_mb = budget >> 20,
                    asked_mb = asked >> 20,
                    capped_mb = capped >> 20,
                    "small card: capping VICTORY_SCRATCH_BAR_MB to leave VRAM for textures"
                );
            }
            return capped;
        }
        asked
    });
    if most == 0 {
        return None;
    }
    if let Some([budget, used, ..]) = vmem {
        let share = if crate::residency::small_card(budget) { 75 } else { 80 };
        if used + size > budget / 100 * share {
            return None;
        }
    }
    let counted = ScratchOnCard(size);
    if SCRATCH_ON_CARD.fetch_add(size, Ordering::Relaxed) + size > most {
        return None;
    }
    let (buffer, data) = host.mapped_card_buffer(size, false)?;
    Some((buffer, data, counted))
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`SPARE_MOST`] and
/// without the pool.
pub(super) fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    let mut freed_bytes = 0;
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let vram_over = VRAM_OVER_BUDGET.load(Ordering::Relaxed);
        for (chunk, size) in chunks {
            let back = if scratch_pool() && !(vram_over && chunk._card.is_some()) {
                let limit = if keep_freed() && !crate::residency::limited_host_ram() {
                    SPARE_KEPT
                } else if crate::asked_for!("VICTORY_SPARE_CHUNKS_WIDE") && !crate::residency::small_host_ram() {
                    SPARE_WIDE
                } else {
                    SPARE_MOST
                };
                spare.give(chunk, size, limit)
            } else {
                Some(chunk)
            };
            match back {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed_bytes += size;
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    scratch_tier::released(freed.len() as u64, freed_bytes);
    let _call = crate::freeze::call("release of scratch chunks given back", freed_bytes);
    drop(freed);
}

/// Whether the upload buffers of lists ([`HostList::upload`]: the zeros of
/// a new texture's levels, the source of a buffer to texture copy) are kept
/// when their list is reset and given to the next list that asks for one
/// of the class (`VICTORY_UPLOAD_POOL=1`; off by default: one committed
/// buffer made, made resident, mapped and freed for each copy, as before).
/// A run counted 125,000 of them in 4.5 minutes, every one a `MakeResident`
/// of 0.3 ms on average and up to 767 ms in a freeze (`ab-spread-1127-2307`,
/// 37.7 s in all, on list threads, which a frame waits behind).
pub(super) fn upload_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UPLOAD_POOL").is_some_and(|v| v == "1"))
}

/// Whether the read-back buffers of lists (a title's texture to buffer copy,
/// `list.rs` `read_back`, and the textures copied back, [`crate::texback`])
/// are made in the classes of [`upload_class`], kept when their list is
/// reset and given to the next copy that asks for one of the class
/// (`VICTORY_READBACK_POOL=1`; off by default: one committed read-back
/// buffer of the exact size made and freed for each copy, as before). A run
/// made about 65,000 of them in 7 minutes (spare1-1128-0554), some 5 a
/// frame, each a driver allocation with its residency inside
/// `CreateCommittedResource` on the recording or closing thread, and a free
/// on the thread that resets the list. What one costs was not measured
/// (the creation is not one of the waits [`resident`] times); a diagnostics
/// build times it in the read-back line ([`read_back_line`]).
pub(crate) fn readback_pool() -> bool {
    crate::asked_for!("VICTORY_READBACK_POOL")
}

/// The size a list's upload buffer is made with: four classes to each
/// octave (1.25, 1.5, 1.75 and 2 times a power of two) from 64 KiB to
/// 16 MiB (a copy only uses the first `size` bytes), so that buffers given
/// back fit the next ask and a buffer is at most a fifth bigger than the
/// ask (a power of two alone made 5 MiB into 8); larger ones are not pooled.
pub(super) fn upload_class(size: u64) -> Option<u64> {
    const MOST: u64 = 16 << 20;
    const LEAST: u64 = 64 << 10;
    if size > MOST {
        return None;
    }
    if size <= LEAST {
        return Some(LEAST);
    }
    // The classes of the octave `size` is in are an eighth of the power of
    // two over it, times 5, 6, 7 and 8.
    let step = size.next_power_of_two() / 8;
    Some(size.next_multiple_of(step).max(LEAST))
}

/// Kept things in buckets of (kind, class): a take is a pop, and a give
/// past the limit drops the oldest kept things (of any bucket) until it
/// fits.
pub(super) struct Pool<T> {
    pub(super) buckets: std::collections::HashMap<(bool, u64), std::collections::VecDeque<(u64, T)>>,
    pub(super) bytes: u64,
    /// Counts the gives, so that the oldest kept thing can be found.
    pub(super) seq: u64,
    /// `seq` at the last [`Pool::unused`].
    pub(super) looked: u64,
}

impl<T> Pool<T> {
    pub(super) fn new() -> Self {
        Pool {
            buckets: std::collections::HashMap::new(),
            bytes: 0,
            seq: 0,
            looked: 0,
        }
    }

    /// As [`Spare::unused`].
    pub(super) fn unused(&mut self) -> Vec<T> {
        let mut out = Vec::new();
        for (key, q) in &mut self.buckets {
            while q.front().is_some_and(|(n, _)| *n <= self.looked) {
                self.bytes -= key.1;
                out.extend(q.pop_front().map(|(_, t)| t));
            }
        }
        self.looked = self.seq;
        out
    }

    /// The thing of the bucket given last.
    pub(super) fn take(&mut self, kind: bool, class: u64) -> Option<T> {
        let got = self.buckets.get_mut(&(kind, class))?.pop_back()?;
        self.bytes -= class;
        Some(got.1)
    }

    /// Keeps `thing` (`class` bytes), dropping the oldest kept ones while
    /// the kept bytes would pass `most`. What comes back is for the caller
    /// to free outside the lock (`thing` itself if it alone is over `most`).
    pub(super) fn give(&mut self, kind: bool, class: u64, thing: T, most: u64) -> Vec<T> {
        let mut out = Vec::new();
        if class > most {
            out.push(thing);
            return out;
        }
        while self.bytes + class > most {
            // The few buckets (kinds times classes) are scanned, which
            // happens only on a give past the limit.
            let oldest = self
                .buckets
                .iter()
                .filter_map(|(k, q)| q.front().map(|(n, _)| (*n, *k)))
                .min()
                .map(|(_, k)| k);
            let Some(key) = oldest else { break };
            if let Some((_, old)) = self.buckets.get_mut(&key).and_then(|q| q.pop_front()) {
                self.bytes -= key.1;
                out.push(old);
            }
        }
        self.seq += 1;
        self.bytes += class;
        self.buckets.entry((kind, class)).or_default().push_back((self.seq, thing));
        out
    }

    /// Everything kept, for the caller to free outside the lock.
    pub(super) fn drain(&mut self) -> Vec<T> {
        self.bytes = 0;
        self.buckets.drain().flat_map(|(_, q)| q.into_iter().map(|(_, t)| t)).collect()
    }
}

/// Upload buffers no list holds, with their mapping (kept mapped). Two
/// kinds, each in buckets of its own: `false` plain upload heap buffers
/// ([`Host::upload_buffer`], generic-read state) and `true` the shared
/// write-back ones of `VICTORY_CARD_STEPS=2` ([`Host::shared_buffer`],
/// shader-writable, common state).
pub(super) static SPARE_UPLOADS: LazyLock<Mutex<Pool<(ID3D12Resource, usize)>>> = LazyLock::new(|| Mutex::new(Pool::new()));
/// The most bytes of upload buffers kept.
pub(super) const SPARE_UPLOADS_MOST: u64 = 256 << 20;
/// Made (a `MakeResident` paid) and taken from the pool (one avoided), since
/// the start: plain made, plain taken, shared made, shared taken.
pub(super) static UPLOAD_POOL: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A list was reset: its upload buffers are kept for the next lists when
/// the pool is on (and nothing else holds them), else freed. Any thread.
///
/// Contract: a buffer given here comes back with whatever its last list
/// left in it, so callers of [`HostList::upload`] write every byte they
/// then read (the zeros or the copied source), and never count on the
/// zeros of a new buffer. Its state is the one a new buffer starts in: an
/// upload buffer cannot leave generic-read, and a shared one decays to
/// common at the end of the submission that used it (buffers always do).
/// Its flights are done: the count of references is one only when no
/// step, descriptor or list still names it.
pub(super) fn give_uploads(uploads: Vec<(ID3D12Resource, usize, u64, bool)>) {
    if uploads.is_empty() || !upload_pool() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
        for (buffer, data, size, shared) in uploads {
            // A buffer a descriptor or another list still names stays theirs.
            if upload_class(size) != Some(size) || references(&buffer) != 1 {
                freed.push((buffer, data));
            } else {
                freed.extend(spare.give(shared, size, (buffer, data), SPARE_UPLOADS_MOST));
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

impl Host {
    /// A plain upload buffer of `size` bytes or more for something that is not one list's, one of the lists' pool where
    /// there is one ([`upload_pool`]): the buffer, its mapping, and the size to give it back with
    /// ([`done_with_upload`]). What it holds is what its last holder left in it.
    #[track_caller]
    pub(crate) fn upload_kept(&self, size: u64) -> Option<(ID3D12Resource, *mut u8, u64)> {
        let class = upload_pool().then(|| upload_class(size)).flatten();
        if let Some(class) = class {
            let kept = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner()).take(false, class);
            UPLOAD_POOL[usize::from(kept.is_some())].fetch_add(1, Ordering::Relaxed);
            if let Some((buffer, data)) = kept {
                return Some((buffer, data as *mut u8, class));
            }
        }
        let size = class.unwrap_or(size);
        let (buffer, data) = self.upload_buffer(size)?;
        Some((buffer, data, size))
    }
}

/// A buffer of [`Host::upload_kept`] that no list reads any more: back in the pool, or let go.
pub(crate) fn done_with_upload(buffer: ID3D12Resource, data: usize, size: u64) {
    give_uploads(vec![(buffer, data, size, false)]);
}

/// Read-back buffers no list holds ([`readback_pool`]), of one kind
/// (`false`) in the buckets of [`upload_class`]. They are in the PC's
/// memory (a read-back heap is CPU-cached system memory), not the card's.
pub(super) static SPARE_READBACKS: LazyLock<Mutex<Pool<ID3D12Resource>>> = LazyLock::new(|| Mutex::new(Pool::new()));
/// The most bytes of read-back buffers kept. A frame turns over some 5 of
/// them (two of 64 KiB for the exposure metering, the rest the ocean's of
/// about 384 to 768 KiB), so this is many frames' worth and bounds the commit.
pub(super) const SPARE_READBACKS_MOST: u64 = 32 << 20;
/// Since the last frame line, with [`readback_pool`]: read-back buffers
/// made in a class, taken from the pool, given back to it, and let go
/// (not of a class, still named elsewhere, or dropped past the limit).
pub(super) static READBACK_POOL: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// Since the last frame line, every read-back buffer made
/// ([`Host::read_back_buffer`], pooled or not): how many, and the
/// microseconds `CreateCommittedResource` took for them.
#[cfg(feature = "diagnostics")]
pub(super) static READBACK_MADE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a read-back buffer `width` bytes wide that `refs` references
/// name is kept for the pool, and in which class: only one made in a class
/// ([`Host::read_back_kept`]) and held by nothing else.
pub(super) fn keep_read_back(width: u64, refs: u32) -> Option<u64> {
    (upload_class(width) == Some(width) && refs == 1).then_some(width)
}

/// A list was reset (or let go): its read-back buffers are kept for the
/// next copies, with [`readback_pool`] on (the caller checks it first).
///
/// Contract. They are given back on the thread that resets the host list,
/// from [`Deferred`]'s drop: victory-late-wait in `land()` for flights
/// landed `bury_lag()` submissions ago, after `settle` waited for the
/// flight's fence; the queue thread after a submission it waited for; or the
/// title's thread in its list's reset (`list.rs`), which only comes after
/// the title's fence was signalled, and that signal follows [`read_backs`]
/// in the landing pass. So:
/// - no CPU read is under way: [`read_backs`] and `texback::land` hold the
///   list's `deferred()` lock across their loop, and the drop runs under
///   that same lock when the list's `Deferred` is replaced;
/// - no queued copy still writes one: a list recorded and not yet run
///   still holds its `Deferred`, a list that never ran (dropped in
///   recycle) wrote nothing, and the reset that drops it resets the D3D12
///   list right after, so its old recording never runs again.
///
/// A read-back buffer stays in the copy-destination state for life (its
/// heap allows no other), so the next list needs no transition. Its old
/// bytes stay in it, and that is harmless: both readers read only bytes
/// their own copy wrote ([`read_backs`] the `rows` rows of `row` bytes at a
/// pitch of 256, `Layout::tile` the texels of each footprint, never the
/// padding at the end of a row).
pub(super) fn give_read_backs(backs: impl Iterator<Item = ID3D12Resource>) {
    let mut freed = Vec::new();
    {
        let mut spare = SPARE_READBACKS.lock().unwrap_or_else(|e| e.into_inner());
        for buffer in backs {
            // SAFETY: a live buffer of ours; a description is no kernel call.
            let width = unsafe { buffer.GetDesc() }.Width;
            match keep_read_back(width, references(&buffer)) {
                Some(class) => {
                    READBACK_POOL[2].fetch_add(1, Ordering::Relaxed);
                    freed.extend(spare.give(false, class, buffer, SPARE_READBACKS_MOST));
                }
                None => freed.push(buffer),
            }
        }
    }
    READBACK_POOL[3].fetch_add(freed.len() as u64, Ordering::Relaxed);
    // Freed outside the lock.
    drop(freed);
}

/// [`READBACK_POOL`] and, in a diagnostics build, [`READBACK_MADE`], for
/// the frame-rate line.
pub(super) fn read_back_line(frames: f64) {
    let [made, taken, given, let_go] = [0, 1, 2, 3].map(|i| READBACK_POOL[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if made + taken + given + let_go > 0.0 {
        tracing::info!(
            "read-back buffers per frame (VICTORY_READBACK_POOL=1): {made:.1} made, {taken:.1} from the pool, {given:.1} given back, {let_go:.1} let go"
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let [count, us] = [0, 1].map(|i| READBACK_MADE[i].swap(0, Ordering::Relaxed) as f64 / frames);
        if count > 0.0 {
            tracing::info!(
                "read-back buffers made per frame, pooled or not: {count:.1}, {:.3} ms in CreateCommittedResource",
                us / 1000.0
            );
        }
    }
}

/// Whether the hash buffer of a copy in the card's memory (its "before",
/// made the first time shader writes are declared for it, in the card plan
/// of `Host::card_before`) is cut from a block of the card's buffer pool
/// (`crate::pool::card_buffer`) and not made as a committed buffer of its
/// own (`VICTORY_UAV_POOL=1`; off by default: a committed buffer, as before).
///
/// A committed one pays a `MakeResident` and a wait for the card to map it
/// ([`resident`], [`mapped`]) on victory-submit, under the card work and,
/// with the relay, the queue-order lock; a piece pays nothing per piece (its
/// 64 MiB block paid them once). In the window of cs2-1128-0757 these were
/// all the unordered-access buffers we made, 2.7 a second (0.08 a frame,
/// each 64 KiB for a few hundred bytes of hashes), from copies let go and
/// made again; about 0.025 ms a frame, so this is expected to be flat.
///
/// A piece comes back to the pool only when its last reference goes, and is
/// cut again only after [`buried`] passes the submission it was let go at
/// (`pool::release_piece`), so no flight still reads or writes it; the
/// blocks are bounded and trimmed under card pressure by `pool::room`. Its
/// old bytes are harmless: a "before" made now goes into the plan's `whole`
/// list, and the hash pass writes the hash of every piece of the copy
/// (`card_run(0, MAX)`, the shader's mode 0 stores without reading) before
/// any compare reads one; the slack entries past the last piece are never
/// read. Without the buffer pool (`VICTORY_BUFFER_POOL` off) or with no room
/// for a piece, the committed buffer is made as before.
///
/// The per-list indirect batch buffers (`HostList::batch_place`) and card
/// scratch chunks (`HostList::card_fill`) are cut the same way: each was
/// already reused with the last recording's bytes (the list keeps its
/// batches, `CARD_SPARE` keeps the chunks), every batch place is written by
/// its clamp pass and every chunk range by its copy before a draw reads it.
/// (A world entry on an RTX 3060, diagnostics log: 51.6 committed buffers a
/// frame made before, 0 to 0.23 after; not measured on the reference card.)
///
/// The other makers of [`Host::uav_buffer`] keep fresh, zeroed buffers:
/// the ambient buffers (they accumulate), and the
/// card side of a copy when no piece is to be had (its callers count on the
/// zeros). The bounce, alias, twin and budget buffers are written whole
/// before they are read, but are made only while loading.
pub(crate) fn uav_pool() -> bool {
    crate::asked_for!("VICTORY_UAV_POOL") || crate::pool::blocks_ahead() > 0
}

/// Since the last frame line: committed unordered-access buffers made
/// ([`Host::uav_buffer`], every caller), and, of the hash buffers of
/// [`uav_pool`], those cut from a block and those that fell back to a
/// committed buffer (counted in the first as well).
pub(super) static UAV_POOL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`UAV_POOL`], for the frame-rate line: with [`uav_pool`] on, or in a
/// diagnostics build (so both phases of an A/B show it).
pub(super) fn uav_line(frames: f64) {
    let [made, cut, fell] = [0, 1, 2].map(|i| UAV_POOL[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if (cfg!(feature = "diagnostics") || uav_pool()) && made + cut + fell > 0.0 {
        tracing::info!(
            "unordered-access buffers per frame (VICTORY_UAV_POOL=1): {made:.2} made committed, {cut:.2} cut from blocks, {fell:.2} fell back to committed"
        );
    }
}

/// Drops spare scratch chunks kept idle when host memory is pressured: those no list took since
/// the last second's call (`VICTORY_SPARE_LOW=0`: all of them, as before). All of them, each
/// second, were freed on the submitting thread (20 ms of it a second) and made again by the
/// lists of the next frames: with under 4 GiB of commit left one frame a second took 60 to
/// 130 ms (nb2-1130-1550), and no memory was won.
pub(super) fn trim_spare_chunks() {
    let _call = crate::freeze::call("release of spare scratch and uploads (host memory pressure)", 0);
    send::trim_idle();
    let low = crate::toggled!("VICTORY_SPARE_LOW");
    let idle_uploads = {
        let mut spare = SPARE_UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
        if low { spare.unused() } else { spare.drain() }
    };
    // Freed outside the lock.
    drop(idle_uploads);
    if readback_pool() {
        let idle_backs = {
            let mut spare = SPARE_READBACKS.lock().unwrap_or_else(|e| e.into_inner());
            if low { spare.unused() } else { spare.drain() }
        };
        READBACK_POOL[3].fetch_add(idle_backs.len() as u64, Ordering::Relaxed);
        // Freed outside the lock.
        drop(idle_backs);
    }
    let freed: Vec<(Chunk, u64)> = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if low {
            spare.unused()
        } else {
            spare.bytes = 0;
            spare.untouched = 0;
            std::mem::take(&mut spare.kept)
        }
    };
    let count = freed.len() as u64;
    let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    scratch_tier::trimmed(count, bytes);
    drop(freed);
}

/// The calm-time cut of the spare scratch chunks and spare upload buffers (on by default;
/// `VICTORY_SPARE_CALM_TRIM=0` or `VICTORY_MEM_IDLE_TRIM=0` leaves them to the pressure trim only).
/// Without host pressure, every [`CALM_WINDOW`] the stock that no list took in the whole window is
/// let go: [`Spare::unused`] keeps what lists turn over, and the part of the stock below the lowest
/// point it reached in the window is what no frame needed (146 MB of idle chunks in the world, 512 MB
/// allowed). The window is the hysteresis: a chunk is made again only by a need that comes less often
/// than every 15 s, never every few frames, and a burst that needs more makes them as it did before.
/// Chunks given back are idle by definition (their lists were reset after their submissions ran), so
/// nothing the card may read is freed. The frees are made on a thread of their own when they are many:
/// a driver free of a 4 MiB upload buffer takes about 0.3 ms.
pub(super) fn trim_spare_calm() {
    const CALM_WINDOW_MS: u64 = 15_000;
    static ON: OnceLock<bool> = OnceLock::new();
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !*ON.get_or_init(|| {
        std::env::var_os("VICTORY_SPARE_CALM_TRIM").is_none_or(|v| v != "0")
            && std::env::var_os("VICTORY_MEM_IDLE_TRIM").is_none_or(|v| v != "0")
    }) {
        return;
    }
    let now = crate::host::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if last == 0 {
        // The first call opens the first window.
        LAST.store(now.max(1), Ordering::Relaxed);
        return;
    }
    if now < last + CALM_WINDOW_MS || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    send::trim_idle();
    // a pool whose lock is taken waits for the next window; the other is still cut and counted.
    let uploads = SPARE_UPLOADS.try_lock().map(|mut spare| spare.unused()).unwrap_or_default();
    let chunks = SPARE.try_lock().map(|mut spare| spare.unused()).unwrap_or_default();
    let (count, bytes) = (chunks.len() as u64, chunks.iter().map(|(_, s)| *s).sum::<u64>());
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    scratch_tier::trimmed(count, bytes);
    if uploads.len() + chunks.len() > 8 {
        let _ = std::thread::Builder::new().name("victory-spare-calm".into()).spawn(move || drop((uploads, chunks)));
    }
}

/// Releases VRAM-backed (`_card.is_some()`) scratch chunks from `SPARE` when
/// DXGI reports local VRAM pressure (`>= 85%` trims untouched card chunks;
/// `>= 100%` drains all card chunks and stops caching returned ones until VRAM
/// drops back below 85%).
pub(super) fn trim_card_spare_chunks(memory: Option<[u64; 4]>) {
    if !scratch_bar_vram_trim() {
        VRAM_OVER_BUDGET.store(false, Ordering::Relaxed);
        return;
    }
    let Some([budget, used, ..]) = memory else { return };
    if budget == 0 {
        return;
    }
    let tight = used >= budget / 100 * 85;
    let over = used >= budget;
    if !tight {
        VRAM_OVER_BUDGET.store(false, Ordering::Relaxed);
        return;
    }
    if over {
        VRAM_OVER_BUDGET.store(true, Ordering::Relaxed);
    }
    let freed = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take_card(over);
    if freed.is_empty() {
        return;
    }
    let count = freed.len() as u64;
    let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    scratch_tier::trimmed(count, bytes);
    let _call = crate::freeze::call("release of spare scratch in card memory", bytes);
    drop(freed);
}

impl Host {
    /// Copies subresources of `texture` (in a state a copy reads, with no
    /// move) into a read-back buffer at their footprints (`parts`, offsets
    /// from the buffer's start; `total` its bytes), on our queue behind
    /// everything given to it so far, with a list, a fence and an event of
    /// its own (one such read at a time), and waits for it. The consumer
    /// receives the mapping while the dedicated buffer is live, before
    /// unmap. Our fences and submission numbers are not touched; the card's
    /// clock hears of the list as of any of ours. For
    /// `crate::mips::level_image`, on the thread that asks (a title thread
    /// that reads texels on the CPU; the wait is one small copy).
    pub(crate) fn read_now<R>(
        &self,
        texture: &ID3D12Resource,
        parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
        total: u64,
        consume: impl FnOnce(*const u8) -> R,
    ) -> Option<R> {
        struct Own {
            list: Prelude,
            fence: ID3D12Fence,
            event: HANDLE,
            sent: u64,
        }
        // SAFETY: D3D12 objects and an event handle, used under the lock.
        unsafe impl Send for Own {}
        static OWN: Mutex<Option<Own>> = Mutex::new(None);
        let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            let list = self.make_prelude_of(two_queues::Engine::Direct)?;
            // SAFETY: plain objects of our own.
            *own = unsafe {
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Own { list, fence, event, sent: 0 })
            };
        }
        let o = own.as_mut()?;
        let buffer = self.read_back_buffer(total)?;
        o.sent += 1;
        let ((allocator, list), fence, event, sent) = (&o.list, &o.fence, o.event, o.sent);
        // SAFETY: the list's last run was waited for under this lock; a live
        // texture and buffer, footprints inside the buffer, subresources of
        // the texture; the fence and the event are ours.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for (sub, footprint) in parts {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                list.Close()?;
                {
                    // In the order of the queue, as the relay's fetch.
                    let _order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    let _call = crate::freeze::call("ExecuteCommandLists (a mip level read back)", 0);
                    self.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
                }
                self.card_sent();
                self.queue.Signal(fence, sent)?;
                fence.SetEventOnCompletion(sent, event)?;
                let _phase = crate::freeze::enter("waiting for the card: a mip level read back");
                let _wait = crate::freeze::fence_wait("mip-readback", fence.as_raw() as usize, sent);
                WaitForSingleObject(event, INFINITE);
                Ok(())
            })()
        };
        if let Err(e) = ran {
            tracing::warn!(error = %e, id = "E-GPU-MIPS-READ-NOW", "mips: a level could not be read back from the card");
            return None;
        }
        struct Unmap<'a>(&'a ID3D12Resource);
        impl Drop for Unmap<'_> {
            fn drop(&mut self) {
                let written = D3D12_RANGE::default();
                // SAFETY: this guard owns the matching successful Map.
                unsafe { self.0.Unmap(0, Some(&raw const written)) };
            }
        }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: total as usize };
        // SAFETY: a dedicated readback, after the existing fence wait.
        unsafe { buffer.Map(0, Some(&raw const read), Some(&mut data)).ok()? };
        let _map = Unmap(&buffer);
        if data.is_null() { return None; }
        // Preserve serialization, mapping and COM owner throughout the
        // callback. Its pointer must not be dereferenced after return.
        Some(consume(data.cast::<u8>()))
    }

    /// The queue everything of ours runs on, for a call that must go to it
    /// in order with the lists (`crate::tiles`: a texture's levels are
    /// given memory ahead of the list that uploads them).
    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// A buffer in the upload heap, mapped for writing.
    /// A buffer of `size` bytes the card writes and we read (a read back),
    /// in the state copies into it need.
    #[track_caller]
    pub(crate) fn read_back_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _call = crate::freeze::call_from("CreateCommittedResource (a read-back buffer)", size, std::panic::Location::caller());
        // SAFETY: plain creation of a read-back buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        // Timed in diagnostics builds only, so that both sides of a
        // `VICTORY_READBACK_POOL` A/B show what the creations cost.
        #[cfg(feature = "diagnostics")]
        {
            READBACK_MADE[0].fetch_add(1, Ordering::Relaxed);
            READBACK_MADE[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-READ-BACK-BUFFER", "no read-back buffer");
                None
            }
        }
    }

    /// A read-back buffer for a copy of `size` bytes: with
    /// [`readback_pool`], one of its [`upload_class`] kept from a list that
    /// was reset, or a new one made in the class; otherwise (or past the
    /// largest class) a new one of `size`, as [`Host::read_back_buffer`].
    /// The pool's lock is taken and let go here, never with a list's
    /// `deferred()` held: the only order is `deferred()` then the pool
    /// (in [`Deferred`]'s drop). Any thread.
    #[track_caller]
    pub(crate) fn read_back_kept(&self, size: u64) -> Option<ID3D12Resource> {
        if !readback_pool() {
            return self.read_back_buffer(size);
        }
        let Some(class) = upload_class(size) else {
            return self.read_back_buffer(size);
        };
        let kept = SPARE_READBACKS.lock().unwrap_or_else(|e| e.into_inner()).take(false, class);
        if let Some(buffer) = kept {
            READBACK_POOL[1].fetch_add(1, Ordering::Relaxed);
            return Some(buffer);
        }
        READBACK_POOL[0].fetch_add(1, Ordering::Relaxed);
        self.read_back_buffer(class)
    }

    #[track_caller]
    pub(crate) fn upload_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.upload_buffer_with(size, false)
    }

    /// [`Host::upload_buffer`] for a buffer that only lists sent after it was
    /// made reach, by an address in the list or a copy in it (never a
    /// descriptor slot): no wait with `VICTORY_WAIT_RESIDENT=2`.
    #[track_caller]
    pub(crate) fn upload_buffer_listed(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.upload_buffer_with(size, true)
    }

    #[track_caller]
    pub(super) fn upload_buffer_with(&self, size: u64, listed: bool) -> Option<(ID3D12Resource, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let _call = crate::freeze::call_from("CreateCommittedResource (an upload buffer)", size, std::panic::Location::caller());
        // SAFETY: plain creation and mapping of an upload buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    if listed { not_resident_listed() } else { not_resident() },
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    if listed { resident_listed(&self.device, b) } else { resident(&self.device, b) }?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::memcensus::mapped_buffer("upload", std::panic::Location::caller(), data.cast(), size, b);
        }
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "an upload buffer".into());
            crate::copystat::mapped_in("upload", std::panic::Location::caller(), data.cast(), size);
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-UPLOAD-BUFFER", "no upload buffer");
                None
            }
        }
    }
}

impl Host {
    /// A buffer in system memory that the CPU maps (write-back, so reading
    /// it is fast too) and shaders read and write: for host copies of title
    /// memory that shaders write, which upload memory cannot be. Starts in
    /// the common state (buffers move out of it implicitly).
    #[track_caller]
    pub(crate) fn shared_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.shared_buffer_with(size, false)
    }

    /// [`Host::shared_buffer`] for a buffer that only lists sent after it was
    /// made reach, by an address in the list (never a descriptor slot): no
    /// wait with `VICTORY_WAIT_RESIDENT=2`.
    #[track_caller]
    pub(crate) fn shared_buffer_listed(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.shared_buffer_with(size, true)
    }

    #[track_caller]
    pub(super) fn shared_buffer_with(&self, size: u64, listed: bool) -> Option<(ID3D12Resource, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let _call = crate::freeze::call_from("CreateCommittedResource (a shared buffer)", size, std::panic::Location::caller());
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    if listed { not_resident_listed() } else { not_resident() },
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    if listed {
                        resident_listed(&self.device, b)?;
                        mapped_listed(&self.device)?;
                    } else {
                        resident(&self.device, b)?;
                        mapped(&self.device)?;
                    }
                    b.Map(0, None, Some(&mut data))
                })
        };
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::memcensus::mapped_buffer("shared", std::panic::Location::caller(), data.cast(), size, b);
        }
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "a shared buffer".into());
            crate::copystat::mapped_in("shared", std::panic::Location::caller(), data.cast(), size);
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-SHARED-BUFFER", "no shared buffer");
                None
            }
        }
    }

    /// Whether buffers can lie in the card's memory and be mapped by the CPU
    /// (`D3D12_HEAP_TYPE_GPU_UPLOAD`: a resizable BAR, and a system and driver
    /// that offer it); logged once.
    pub(crate) fn mapped_card_memory(&self) -> bool {
        static THERE: OnceLock<bool> = OnceLock::new();
        *THERE.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS16,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.GPUUploadHeapSupported.as_bool();
            // D3D12 GPU upload availability depends on Windows and the driver as well as
            // the BAR aperture. A missing feature is not evidence that ReBAR is off.
            tracing::info!(supported, gpu_upload = if !ok { "unknown" } else if supported { "on" } else { "off" }, "card memory the CPU maps (D3D12 GPU upload heaps; physical ReBAR not probed)");
            supported
        })
    }

    /// Card memory mapped by the CPU, read by shaders and writable with
    /// `written`. CPU reads cross the bus a few bytes at a time; only write.
    #[track_caller]
    pub(crate) fn mapped_card_buffer(&self, size: u64, written: bool) -> Option<(ID3D12Resource, *mut u8)> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        if !self.mapped_card_memory() {
            return None;
        }
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if written {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let _call = crate::freeze::call_from("CreateCommittedResource (card memory the CPU maps)", size, std::panic::Location::caller());
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    resident(&self.device, b)?;
                    mapped(&self.device)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::memcensus::mapped_buffer("card, mapped", std::panic::Location::caller(), data.cast(), size, b);
        }
        #[cfg(feature = "diagnostics")]
        if made.is_ok() {
            crate::copystat::mapped_in("card, mapped", std::panic::Location::caller(), data.cast(), size);
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-BUFFER-CARD-MEMORY-CPU", "no buffer in card memory the CPU maps");
                None
            }
        }
    }

    /// [`Host::mapped_card_buffer`] for a window of title memory, cut from a
    /// block (64 MiB, or `VICTORY_BAR_BLOCK_MB`; `VICTORY_BAR_POOL=1`, [`crate::pool::bar_buffer`]);
    /// `None` when the pool is off or has no piece, and the caller makes its
    /// own.
    #[track_caller]
    pub(crate) fn mapped_card_piece(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if !self.mapped_card_memory() {
            return None;
        }
        let made = crate::pool::bar_buffer(&self.device, size)?;
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        crate::memcensus::mapped_buffer("card, mapped (block)", std::panic::Location::caller(), made.1.cast(), size, &made.0);
        #[cfg(feature = "diagnostics")]
        {
            crate::copystat::mapped_in("card, mapped (block)", std::panic::Location::caller(), made.1.cast(), size);
            crate::book::made(&made.0, || "a window in a block of card memory the CPU maps".into());
        }
        Some(made)
    }

    /// A device-local buffer shaders may write (unordered access) and indirect
    /// execution may read, starting in the common state.
    #[track_caller]
    pub(crate) fn uav_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        self.uav_buffer_made(size, false, false)
    }

    /// [`Host::uav_buffer`] for a buffer that only lists recorded after it
    /// was made reach, by its address or in copies, and only on a queue that
    /// calls [`paged_before`]: never in a descriptor slot, a raw arena or
    /// memory the CPU maps. With [`resident_async`] its residency is enqueued
    /// ([`enqueue_resident`]) and nothing is waited for here; with
    /// `VICTORY_WAIT_RESIDENT=2` it is made with no wait at all
    /// ([`not_resident_listed`]); else it is [`Host::uav_buffer`].
    #[track_caller]
    pub(crate) fn uav_buffer_queued(&self, size: u64) -> Option<ID3D12Resource> {
        if resident_async() {
            return self.uav_buffer_made(size, true, false);
        }
        if resident_for_slots_only() {
            return self.uav_buffer_made(size, false, true);
        }
        self.uav_buffer(size)
    }

    /// The buffer of [`Host::uav_buffer`]; `queued`: made resident by
    /// [`enqueue_resident`] in place of [`resident`] and [`mapped`];
    /// `listed`: no wait (`VICTORY_WAIT_RESIDENT=2`, memory only lists sent
    /// after it reach).
    #[track_caller]
    pub(super) fn uav_buffer_made(&self, size: u64, queued: bool, listed: bool) -> Option<ID3D12Resource> {
        #[cfg(feature = "diagnostics")]
        made_by(std::panic::Location::caller(), 1);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        uav_made_by(std::panic::Location::caller(), size);
        UAV_POOL[0].fetch_add(1, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let _call = crate::freeze::call_from("CreateCommittedResource (a buffer in the card's memory)", size, std::panic::Location::caller());
        // SAFETY: plain creation of a device-local buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                if listed { not_resident_listed() } else { not_resident() },
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        #[cfg(feature = "diagnostics")]
        if let Some(b) = &buffer {
            crate::book::made(b, || "an unordered access buffer".into());
        }
        let made = if queued {
            made.and_then(|()| buffer.as_ref().map_or(Ok(()), |b| enqueue_resident(&self.device, b)))
        } else if listed {
            made.and_then(|()| buffer.as_ref().map_or(Ok(()), |b| resident_listed(&self.device, b))).and_then(|()| mapped_listed(&self.device))
        } else {
            made.and_then(|()| buffer.as_ref().map_or(Ok(()), |b| resident(&self.device, b))).and_then(|()| mapped(&self.device))
        };
        match made {
            Ok(()) => buffer,
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, id = "E-GPU-HOST-UNORDERED-ACCESS-BUFFER", "no unordered-access buffer");
                None
            }
        }
    }

    /// [`Host::shared_buffer`] for a copy of title memory (`crate::shadow`):
    /// a piece of a block where it can be ([`crate::pool::copy_buffer`]).
    #[track_caller]
    pub(crate) fn copy_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let Some((buffer, data)) = crate::pool::copy_buffer(&self.device, size) else {
            return self.shared_buffer(size);
        };
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "a shared buffer in a block".into());
        Some((buffer, data))
    }

    /// [`Host::uav_buffer`] for a copy's card side (`crate::shadow`): a piece
    /// of a block where it can be ([`crate::pool::card_buffer`]); true: its
    /// memory was used before and is not zeros.
    #[track_caller]
    pub(crate) fn card_buffer(&self, size: u64) -> Option<(ID3D12Resource, bool)> {
        let Some((buffer, again)) = crate::pool::card_buffer(&self.device, size) else {
            return self.uav_buffer(size).map(|b| (b, false));
        };
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "an unordered access buffer in a block".into());
        Some((buffer, again))
    }

    /// The hash buffer of a copy in the card's memory with [`uav_pool`] on:
    /// a piece of a block where it can be, with whatever bytes it held
    /// before (the caller hashes every piece into it before it is read),
    /// else a committed buffer ([`Host::uav_buffer`]). victory-submit, in
    /// the card plan.
    #[track_caller]
    pub(super) fn hash_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        let Some((buffer, _)) = crate::pool::card_buffer(&self.device, size) else {
            UAV_POOL[2].fetch_add(1, Ordering::Relaxed);
            return self.uav_buffer(size);
        };
        UAV_POOL[1].fetch_add(1, Ordering::Relaxed);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "hashes of a copy's pieces in a block".into());
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_class_rounds_to_quarter_octave_within_bounds() {
        const KIB: u64 = 1024;
        const MIB: u64 = 1024 * 1024;
        assert_eq!(upload_class(0), Some(64 * KIB));
        assert_eq!(upload_class(1), Some(64 * KIB));
        assert_eq!(upload_class(64 * KIB), Some(64 * KIB));
        assert_eq!(upload_class(64 * KIB + 1), Some(80 * KIB));
        assert_eq!(upload_class(80 * KIB), Some(80 * KIB));
        assert_eq!(upload_class(96 * KIB), Some(96 * KIB));
        assert_eq!(upload_class(112 * KIB), Some(112 * KIB));
        assert_eq!(upload_class(128 * KIB), Some(128 * KIB));
        assert_eq!(upload_class(5 * MIB), Some(5 * MIB));
        assert_eq!(upload_class(16 * MIB), Some(16 * MIB));
        assert_eq!(upload_class(16 * MIB + 1), None);
    }

    #[test]
    fn keep_read_back_requires_class_size_and_unique_ref() {
        const KIB: u64 = 1024;
        assert_eq!(keep_read_back(64 * KIB, 1), Some(64 * KIB));
        assert_eq!(keep_read_back(64 * KIB, 2), None);
        assert_eq!(keep_read_back(64 * KIB, 0), None);
        assert_eq!(keep_read_back(65 * KIB, 1), None);
        assert_eq!(keep_read_back(16 * KIB * KIB + 1, 1), None);
    }

    #[test]
    fn spare_lifo_take_limit_and_unused_prefix() {
        let mut spare: Spare<u32> = Spare::new();
        assert!(spare.unused().is_empty());
        assert_eq!(spare.take(64), None);

        assert_eq!(spare.give(1, 64, 128), None);
        assert_eq!(spare.give(2, 64, 128), None);
        assert_eq!(spare.give(3, 64, 128), Some(3));
        assert_eq!(spare.bytes, 128);

        // First unused() marks current entries as untouched without draining them.
        assert!(spare.unused().is_empty());
        assert_eq!(spare.untouched, 2);

        // Taking index 1 reduces untouched to 1; entry 0 remains untouched.
        assert_eq!(spare.take(64), Some(2));
        assert_eq!(spare.bytes, 64);
        assert_eq!(spare.untouched, 1);

        // Adding a fresh item keeps it past untouched.
        assert_eq!(spare.give(4, 32, 128), None);
        let drained = spare.unused();
        assert_eq!(drained, vec![(1, 64)]);
        assert_eq!(spare.bytes, 32);
        assert_eq!(spare.untouched, 1);

        // Calling unused again with no takes drains the previously fresh item.
        assert_eq!(spare.unused(), vec![(4, 32)]);
        assert_eq!(spare.bytes, 0);
        assert_eq!(spare.untouched, 0);
    }

    #[test]
    fn pool_evicts_oldest_across_buckets_and_tracks_unused() {
        let mut pool: Pool<u32> = Pool::new();
        assert!(pool.unused().is_empty());
        assert_eq!(pool.take(false, 64), None);

        // Single item larger than limit comes straight back without touching pool.
        assert_eq!(pool.give(false, 256, 99, 128), vec![99]);
        assert_eq!(pool.bytes, 0);

        assert!(pool.give(false, 64, 1, 128).is_empty());
        assert!(pool.give(true, 64, 2, 128).is_empty());
        // Adding a third 64-byte item evicts the oldest across buckets (1).
        assert_eq!(pool.give(false, 64, 3, 128), vec![1]);
        assert_eq!(pool.bytes, 128);

        // LIFO within bucket.
        assert_eq!(pool.take(false, 64), Some(3));
        assert_eq!(pool.bytes, 64);

        // First unused() advances looked to seq without draining item 2? No, item 2 has seq=2 > looked=0.
        assert!(pool.unused().is_empty());
        // Fresh item 4 has seq=4 > looked=3, so only item 2 drains next.
        assert!(pool.give(false, 32, 4, 128).is_empty());
        assert_eq!(pool.unused(), vec![2]);
        assert_eq!(pool.bytes, 32);
        assert_eq!(pool.unused(), vec![4]);
        assert_eq!(pool.bytes, 0);
    }
}
