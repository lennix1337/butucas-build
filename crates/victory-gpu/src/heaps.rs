//! Pieces of heaps of ours that tiles of reserved buffers are mapped to (`crate::sparse`). Ported from the fork
//! CNF-Larp by recklessfish; the fork's placed buffers, cut from the same heaps, are not brought.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room for it, so that pieces gather in few heaps
//! and the others empty. A heap with every piece free is released, but for one spare of each kind. A [`Tiles`] is
//! dropped only once no tile is mapped to it and no submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces. The driver call that makes a heap is made
//! with that lock let go; the heap is installed under the lock afterwards ([`take`]). A heap that goes is let go by
//! the thread that buries, never by the one that gave its last piece back ([`put_back`]).

use std::collections::BTreeMap;
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;

/// A heap's size, and the largest piece cut from one.
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// A tile's size.
const STEP: u64 = 64 << 10;
const OOM_RETRY_MS: u64 = 500;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// The card's memory in heaps of [`SMALL_HEAP`], for the ray tracing structures' tiles and the positions' pool
    /// chunks (64 KiB and 1 MiB, let go in no order and never moved): in the 128 MiB heaps of the frame's other
    /// buffers they kept those from emptying, and a heap goes back only with its last piece. `VICTORY_RT_TILE_HEAPS=0`
    /// (or `VICTORY_MEM_RIGHTSIZE=0`) cuts them from [`Kind::Card`] as before.
    CardSmall = 1,
}

/// The heaps of [`Kind::CardSmall`]: 4 MiB, so that one empties as soon as its few pieces are given back and a heap
/// kept as the spare is 4 MiB and not 128.
const SMALL_HEAP: u64 = 4 << 20;
/// The largest piece cut from a [`Kind::CardSmall`] heap.
const SMALL_MOST: u64 = 1 << 20;

/// The kind a chunk of `len` bytes of a reserved buffer of ray tracing memory is cut from.
pub(crate) fn rt_kind(len: u64) -> Kind {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        std::env::var_os("VICTORY_RT_TILE_HEAPS").is_none_or(|v| v != "0")
            && std::env::var_os("VICTORY_MEM_RIGHTSIZE").is_none_or(|v| v != "0")
    });
    if on && len <= SMALL_MOST { Kind::CardSmall } else { Kind::Card }
}

impl Kind {
    /// A heap of the kind, in bytes.
    fn heap_size(self) -> u64 {
        match self {
            Kind::Card => HEAP,
            Kind::CardSmall => SMALL_HEAP,
        }
    }

    /// The largest piece cut from a heap of the kind.
    fn most(self) -> u64 {
        match self {
            Kind::Card => MOST,
            Kind::CardSmall => SMALL_MOST,
        }
    }

    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        crate::hostmem::Place::Card
    }
}

struct Heap {
    heap: ID3D12Heap,
    free: Free,
    /// Its bytes ([`Kind::heap_size`]).
    size: u64,
}

/// Free-list bookkeeping independent of the D3D12 heap's lifetime.
struct Free {
    /// Free pieces: offset to length, none touching another.
    pieces: BTreeMap<u64, u64>,
    /// Their bytes.
    bytes: u64,
}

impl Free {
    fn first_taken(size: u64, len: u64) -> Self {
        let mut pieces = BTreeMap::new();
        if size > len {
            pieces.insert(len, size - len);
        }
        Self { pieces, bytes: size - len }
    }

    fn fit(&self, len: u64) -> Option<(u64, u64)> {
        self.pieces.iter().find(|&(_, &n)| n >= len).map(|(&at, &n)| (at, n))
    }

    fn take(&mut self, at: u64, n: u64, len: u64) {
        self.pieces.remove(&at);
        if n > len {
            self.pieces.insert(at + len, n - len);
        }
        self.bytes -= len;
    }

    fn give_back(&mut self, mut at: u64, mut len: u64) {
        self.bytes += len;
        if let Some((&before, &n)) = self.pieces.range(..at).next_back()
            && before + n == at
        {
            self.pieces.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.pieces.get(&(at + len)) {
            self.pieces.remove(&(at + len));
            len += n;
        }
        self.pieces.insert(at, len);
    }

    fn empty(&self, size: u64) -> bool {
        self.bytes == size
    }
}

impl Heap {
    fn empty(&self) -> bool {
        self.free.empty(self.size)
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// A non-memory failure disables new heaps of this kind.
    refused: bool,
    /// A temporary allocation failure backs off growth, not existing pieces.
    retry_at: u64,
}

impl Pool {
    fn can_grow(&self, now: u64) -> bool {
        !self.refused && now >= self.retry_at
    }

    fn refuse(&mut self, now: u64, out_of_memory: bool) -> bool {
        // Heap creation runs outside POOLS. A permanent refusal from an
        // already-running creation still matters during another one's OOM
        // cooldown; only repeated transient refusals are folded together.
        if self.refused || (out_of_memory && now < self.retry_at) {
            return false;
        }
        if out_of_memory {
            self.retry_at = now.saturating_add(OOM_RETRY_MS);
        } else {
            self.refused = true;
        }
        true
    }
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: Mutex<[Pool; 2]> = Mutex::new([
    Pool { heaps: Vec::new(), refused: false, retry_at: 0 },
    Pool { heaps: Vec::new(), refused: false, retry_at: 0 },
]);

/// By [`Kind`], held while a heap of it is made: a second taker short of room waits and cuts from that one, and does not
/// make a second. Never held together with `POOLS` across the driver call.
static GROWING: [Mutex<()>; 2] = [Mutex::new(()), Mutex::new(())];

fn pools() -> std::sync::MutexGuard<'static, [Pool; 2]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with it let go, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Of the takes short of room at once, one makes the heap
/// of its kind and the others wait for it ([`GROWING`]).
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    // A piece of what is there; `Some(None)`: none, and no heap is to be made.
    let cut = || {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.free.fit(len)?;
                Some((h.free.bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.take(at, n, len);
            return Some(Some((h.heap.clone(), i, at)));
        }
        (!pool.can_grow(crate::host::coarse_ms())).then_some(None)
    };
    if let Some(found) = cut() {
        return found;
    }
    let _growing = GROWING[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = cut() {
        return found;
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: kind.heap_size(),
        Properties: match kind {
            Kind::Card | Kind::CardSmall => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let made = {
        let _call = crate::freeze::call("CreateHeap (tiles of reserved buffers)", kind.heap_size());
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&desc, &mut heap) }
    };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        let error = made.err();
        let out_of_memory = error.as_ref().is_some_and(|e| e.code() == windows::Win32::Foundation::E_OUTOFMEMORY);
        if let Some(e) = &error {
            crate::residency::allocation_error(e);
        }
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        if pool.refuse(crate::host::coarse_ms(), out_of_memory) {
            tracing::warn!(kind = kind as usize, ?error, out_of_memory, id = "E-GPU-SPARSE-HEAP", "no heap for the tiles of reserved buffers: new heap creation refused");
        }
        return None;
    };
    crate::hostmem::heap_of_pieces(kind.place(), kind.heap_size());
    crate::residency::set_heap(device, &heap, crate::residency::Priority::Critical);
    crate::host::name(&heap, || "a heap of reserved buffers' tiles".into());
    let made = Heap { heap: heap.clone(), free: Free::first_taken(kind.heap_size(), len), size: kind.heap_size() };
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: usize, heap: usize, at: u64, len: u64) {
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free.give_back(at, len);
        let other_empty = || pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
        if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && other_empty() {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    // Not here: a piece goes back on whichever thread let it go, a list's reset among them, and the release of a heap
    // is a call into the driver's kernel side. The thread that buries makes it.
    if let Some(h) = released {
        crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Card, h.size);
        crate::host::retire(h.heap);
    }
}

/// For the memory owners line: by [`Kind`], the bytes of its heaps and the
/// bytes of them no piece holds. `None` while the table is taken. The tiles
/// counted by pool (`crate::hostmem`) do not say which size of heap they lie
/// in, so they do not say how much of either stands free.
pub(crate) fn room_now() -> Option<[[u64; 2]; 2]> {
    let pools = POOLS.try_lock().ok()?;
    Some(pools.each_ref().map(|p| p.heaps.iter().flatten().fold([0, 0], |[all, free], h| [all + h.size, free + h.free.bytes])))
}

fn spare_pressure(memory: Option<[u64; 4]>) -> bool {
    memory.is_some_and(|[budget, used, ..]| budget != 0 && used.saturating_add(HEAP) > budget / 10 * 8)
}

/// VICTORY_SPARSE_SPARE_TRIM=1 (off, live under AB): when the existing pool
/// sweep reports little local headroom, drop the unused sparse heap too.
/// `Tiles::drop` has already returned every piece; no mapping is changed.
/// The sample is read-only, with no budget reservation and no DXGI call
/// under POOLS. The ordinary return path keeps its one-spare rule.
pub(crate) fn trim_empty(memory: Option<[u64; 4]>) {
    if !crate::asked_for!("VICTORY_SPARSE_SPARE_TRIM") || !spare_pressure(memory) {
        return;
    }
    let released = {
        let mut pools = pools();
        let pool = &mut pools[Kind::Card as usize];
        pool.heaps.iter_mut().find(|h| h.as_ref().is_some_and(Heap::empty)).and_then(Option::take)
    };
    if let Some(heap) = released {
        crate::hostmem::heap_of_pieces_gone(crate::hostmem::Place::Card, heap.size);
        drop(heap);
    }
}

#[test]
fn spare_pressure_requires_a_known_budget() {
    let gib = 1u64 << 30;
    assert!(!spare_pressure(None));
    assert!(!spare_pressure(Some([0, 0, 0, 0])));
    assert!(!spare_pressure(Some([8 * gib, 6 * gib, 0, 0])));
    assert!(spare_pressure(Some([8 * gib, 7 * gib, 0, 0])));
    assert!(spare_pressure(Some([8 * gib, u64::MAX, 0, 0])));
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > kind.most() {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_pieces_split_and_merge_on_both_sides() {
        let mut free = Free::first_taken(8 * STEP, 2 * STEP);
        let (at, n) = free.fit(2 * STEP).unwrap();
        assert_eq!(at, 2 * STEP);
        free.take(at, n, 2 * STEP);
        let (at, n) = free.fit(2 * STEP).unwrap();
        free.take(at, n, 2 * STEP);
        assert_eq!(free.bytes, 2 * STEP);
        free.give_back(2 * STEP, 2 * STEP);
        assert!(free.fit(3 * STEP).is_none());
        free.give_back(4 * STEP, 2 * STEP);
        assert_eq!(free.fit(6 * STEP), Some((2 * STEP, 6 * STEP)));
        free.give_back(0, 2 * STEP);
        assert!(free.empty(8 * STEP));
        assert_eq!(free.pieces, BTreeMap::from([(0, 8 * STEP)]));
    }

    #[test]
    fn memory_failure_allows_growth_again_after_backoff() {
        let mut pool = Pool::default();
        assert!(pool.can_grow(100));
        assert!(pool.refuse(100, true));
        assert!(!pool.can_grow(599));
        assert!(!pool.refuse(599, true));
        assert!(pool.can_grow(600));
        assert!(pool.refuse(600, true));
        assert!(pool.can_grow(1100));
        assert!(pool.refuse(1100, false));
        assert!(!pool.can_grow(u64::MAX));
    }

    #[test]
    fn a_concurrent_permanent_refusal_is_not_hidden_by_memory_backoff() {
        let mut pool = Pool::default();
        assert!(pool.refuse(100, true));
        assert!(pool.refuse(101, false));
        assert!(!pool.can_grow(600));
        assert!(!pool.can_grow(u64::MAX));
        assert!(!pool.refuse(102, true));
    }
}
