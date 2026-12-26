//! Host copies of title buffers (decision 0007, step 3 and "Copies of title
//! memory"). Title buffers are title memory, which the host GPU cannot
//! read, so a buffer a draw uses gets a persistent host buffer of its size
//! on first use (system memory shaders may also write), and the ranges each
//! submission reads (vertex, index and constant data, buffer views) are
//! brought up to date from title memory before it runs: the 64 KiB pages
//! the title wrote since they were last copied ([`crate::watch`]: write
//! watching, or read-only guards on physical-page views), all of it where
//! neither works. A title GPU address inside the buffer is the same offset
//! in its copy. Ranges shaders write go back to title memory after the
//! submission ([`Shadow::gpu_writes`]).
//!
//! shortcut: only the ranges draws are known to read are brought up to
//! date (vertex and index buffer views, constant buffers in tables, root
//! descriptors, buffer views in tables); buffers read through directly
//! indexed heaps keep what their first use copied.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

mod fanout;
pub(crate) mod backing_audit;
mod card_room;
mod card_sent;
mod relay_prep;
mod snapshot_pool;
mod diff;
mod wide;
mod snapshots;
mod merge_back;
mod write_combined;
mod word_runs;
mod shadow_keep;
mod stale;
mod let_go;
mod hot_move;
mod copy_back;
mod under_writes;
mod update;
mod card_side;
mod land_pieces;
mod registry;
mod lookup;
mod pretake;
mod loose;
pub(crate) use self::card_room::*;
pub(crate) use self::card_sent::*;
pub(crate) use self::relay_prep::*;
pub(crate) use self::snapshot_pool::*;
use self::diff::*;
pub(crate) use self::wide::*;
pub(crate) use self::snapshots::*;
pub(crate) use self::merge_back::*;
pub(crate) use self::write_combined::*;
pub use self::write_combined::title_memory_write_combined;
pub(crate) use self::word_runs::*;
use self::shadow_keep::*;
use self::stale::*;
pub(crate) use self::let_go::*;
pub(crate) use self::hot_move::*;
pub(crate) use self::registry::*;
pub(crate) use self::lookup::*;
pub(crate) use self::pretake::*;
pub(crate) use self::loose::*;

/// A title buffer's host copy.
pub(crate) struct Shadow {
    /// A buffer of pieces (`crate::pieces`, `VICTORY_PIECES`): memory of the card alone, with no title memory behind
    /// it. [`Shadow::in_place`] is true of it, so nothing copies, compares or lands it.
    pieced: bool,
    /// Title memory's pages of 4 KiB (from the one `start` lies in on), a bit
    /// each, that what shaders wrote was put into since a refresh last looked
    /// at them ([`Shadow::take_landed`]); empty until then.
    landings: Mutex<Vec<u64>>,
    /// Whether any is.
    landing: std::sync::atomic::AtomicBool,
    /// The bytes and UAV flag of `buffer`, once asked.
    info: std::sync::OnceLock<(u64, bool)>,
    pub(crate) buffer: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
    /// Where the title buffer starts and how long it is.
    start: u64,
    len: u64,
    /// Per page of title memory from `start`'s on: the write-watch asking
    /// after which it was last copied (0: never).
    copied: Mutex<Vec<u64>>,
    /// Two ranges of title memory taken whole, the last one and the longest,
    /// and the asking after which each was ([`Shadow::copy_stale`]). A page
    /// a range holds in part cannot say so in `copied`. Locked inside
    /// `copied`'s lock.
    ranged: Mutex<[(usize, usize, u64); 2]>,
    /// A range of title memory [`Shadow::nothing_new`] last found as it is
    /// in the copy, and the asking up to which that held (0: none), for
    /// [`Shadow::nothing_new_since`].
    memo: Mutex<(usize, usize, u64)>,
    /// Bytes the last refresh of this copy took from title memory, in 4 KiB
    /// (saturating), for [`Shadow::heat`]: what took a lot last time takes
    /// a lot again, and a flush starts such a span early.
    heat: std::sync::atomic::AtomicU32,
    /// Whether the memory is write-watched: unknown, yes, no.
    watched: AtomicU8,
    /// Ranges shaders of a submission not yet copied back may be writing:
    /// title memory there is older than the copy.
    pending: Mutex<Vec<(usize, usize)>>,
    /// With [`relay`]: how many submissions not yet copied back declared
    /// each range of `pending` ([`Flights`]). Locked inside `pending`'s
    /// lock.
    flights: Mutex<Flights>,
    /// The copy's bytes before the submission ran, for the ranges its
    /// shaders write (`pending`), each at its offset in the copy: what the
    /// GPU wrote differs. Room for the whole copy; only those ranges' bytes
    /// are set (and read).
    before: Mutex<Option<Vec<u8>>>,
    /// Held shared while pieces of the copy are landed (`crate::land`), each
    /// its own bytes of it on several threads, and alone while title bytes
    /// go in under shader writes ([`Shadow::merge_under_writes`]), which
    /// takes `before`'s lock too. Taken ahead of that one.
    merging: RwLock<()>,
    /// With snapshots kept ([`keeps`]): which 64 KiB pieces of the snapshot
    /// hold the copy's bytes as they are now, and whether the snapshot is
    /// counted in [`KEPT_BYTES`].
    kept: Mutex<(Vec<bool>, bool)>,
    /// When the copy was last asked for (`crate::host::moment`): a window
    /// outside buffers nothing asked for in a while, and nothing holds, is
    /// let go ([`let_go_idle`]).
    used: AtomicU64,
    /// The lowest and highest title address asked for in the copy (a
    /// window is 4 MiB whatever was asked: measured for the memory line).
    asked: [AtomicU64; 2],
    /// Asks for the copy that gave no length (root views: they read from
    /// their address to the copy's end, whatever lies there).
    unsized_asks: AtomicU64,
    /// Whether shaders were ever declared to write it.
    written: std::sync::atomic::AtomicBool,
    /// The write-behind pump ([`crate::dirty`]) is copying into it now. Set
    /// before the pump looks at `written` and cleared after its copy, both
    /// sequentially consistent; [`Shadow::writing`] (a submission declaring
    /// the first shader writes) waits for it to be clear after `written`
    /// was set. Either the pump sees the declaration and copies nothing, or
    /// the declaration waits for the pump's copy: no copy of title bytes
    /// runs beside shaders writing the same buffer.
    pumping: std::sync::atomic::AtomicU32,
    /// [`Shadow::shaders_cannot_write`]: 0 not looked at, 1 no, 2 yes.
    no_uav: AtomicU8,
    /// [`Shadow::writing`] was called: a range of this copy was declared
    /// written by shaders by any path (`gpu_writes`, which sets `written`, or
    /// the picked views, which do not). Set (sequentially consistent) before
    /// the declaration waits for `pumping`, and only when the pump's epochs
    /// are armed, so that `written` keeps the meaning other code reads it by.
    declared: std::sync::atomic::AtomicBool,
    /// A number no other copy has had. Its address is no name for a copy:
    /// one let go and another made may share it.
    id: u64,
    /// The last pass of refreshes that took it ([`crate::fresh`]).
    pub(crate) taken: crate::fresh::Taken,
    /// With [`cards`], for a big title buffer: `buffer` is in the card's
    /// own memory, and this is the rest of the copy.
    card: Option<Card>,
    /// A window of title memory outside buffers, not a title buffer's copy.
    window: bool,
    /// Of a copy with two sides: only the dwords the title changed go up,
    /// as with [`send_changed`] ([`by_address`]).
    changes_only: std::sync::atomic::AtomicBool,
    /// The title released its buffer (or the copy was let go in place): a
    /// thread's remembered answer ([`FOUND`]) of it is not handed out
    /// (`VICTORY_FOUND_KEEP`).
    dead: std::sync::atomic::AtomicBool,
    /// Whether its title memory is write-combined ([`Shadow::write_combined`]):
    /// 0 not known yet, 1 no, 2 yes.
    wc: AtomicU8,
    /// A window in card memory the CPU maps ([`window_mapped_for`]).
    mapped: bool,
    /// A copy of the by-address arenas ([`by_address`], [`by_address_direct`]):
    /// counted in [`WINDOW_CARD_BYTES`], not in what title windows have
    /// ([`window_title_card_bytes`]).
    arena: bool,
    /// With `crate::inplace`: not a copy at all. `buffer` is placed in a
    /// heap opened on the title memory itself, so shaders read and write
    /// the title's own bytes and nothing is copied either way. The heap,
    /// and the bytes from the buffer's first byte to `start` (the heap
    /// begins on a 64 KiB line; a title buffer need not).
    place: Option<(windows::Win32::Graphics::Direct3D12::ID3D12Heap, u64)>,
    /// The bytes from the buffer's first byte to `start`, for a copy made
    /// by [`exact`] that begins on a 256-byte line inside its buffer (0 for
    /// every other copy). Added to every offset taken in the buffer.
    bias: u64,
    /// With `VICTORY_HOT_ON_CARD` ([`hot_on`]), for a window: bytes asked of it
    /// since the last look ([`rebalance_hot`]), the bytes a look, smoothed, and
    /// the looks that saw it (restarted when its card side is made, so that a
    /// window just moved is not moved back at once), and the bytes the title
    /// rewrites in it (a card side saves nothing of what is rewritten).
    hot: [AtomicU64; 5],
    // (hot[3]: bytes the title's CPU rewrote in it since the last look,
    // counted where title bytes land in the copy ([`Shadow::changed`]);
    // hot[4]: the same, smoothed.)
    /// Its card side was let go by [`rebalance_hot`] and is counted in
    /// [`HOT_PENDING`] until this copy drops.
    hot_gone: AtomicBool,
    /// The parts of final ranges this copy holds ([`crate::finals`]).
    finals: Mutex<crate::finals::Taken>,
    /// With [`crate::lazy`]: what shaders wrote that stays on the card
    /// until the CPU touches it.
    pub(crate) lazy: crate::lazy::Held,
    /// Its pieces, for the compare on the card.
    pub(crate) hot_pieces: crate::host::hot::Pieces,
    /// The memory census (`VICTORY_MEM_CENSUS`): the sites that read the CPU side, as bits of [`crate::memcensus::SITES`], all
    /// and after 30 s of the copy's life, and when it was made.
    reads: AtomicU32,
    late_reads: AtomicU32,
    born: u64,
}

/// What a copy in the card's memory ([`cards`]) has beside the buffer
/// shaders see.
struct Card {
    /// The CPU's side, in the PC's memory: what `data` maps. Title memory
    /// is copied into it as into any copy, and what changed in it goes to
    /// the card's side before the next submission. `None` for direct-dirty
    /// copies ([`by_address_direct`]) that upload only through `send::Own`.
    staging: Option<ID3D12Resource>,
    /// The card side's bytes as they were when the submission's shaders
    /// started, in the card's memory too: made when shader writes are
    /// first declared for the copy, and compared with the card's side, on
    /// the card, after each submission that declares some.
    before: Mutex<Option<ID3D12Resource>>,
    /// Offsets of the copy whose bytes changed on the CPU's side and have
    /// not gone to the card's side yet.
    dirty: Mutex<Vec<(usize, usize)>>,
    /// With [`relay`]: the offsets that went from `dirty` to the card's
    /// side, each with the number of the send that took it
    /// ([`card_dirty`]), kept until a fetch sent after it has been merged.
    /// Locked inside `dirty`'s lock.
    sent: Mutex<SentRuns>,
    /// Whether something was put into `dirty` since it was last taken.
    touched: std::sync::atomic::AtomicBool,
    /// The buffers' bytes (the title buffer's, rounded up to 64 KiB).
    size: u64,
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent mapping
// written only on the submitting thread.
unsafe impl Send for Shadow {}
// SAFETY: as above.
unsafe impl Sync for Shadow {}

impl Shadow {
    /// The host GPU address of a title address inside the buffer.
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// The title memory the copy is of: its start and length.
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    /// The offset of a title address in the copy, if it lies in it.
    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address.checked_sub(self.start).filter(|&at| at < self.len)
    }

    /// Bytes from a title address to the buffer's end.
    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    /// Whether the copy was let go for good: no ask finds it again.
    pub(crate) fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }

    /// Whether the memory behind the copy turned out not to be write-watched:
    /// every refresh then copies its whole range.
    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    /// Whether a submission asks the kernel about the copy's ranges ahead:
    /// not of memory that is not watched, nor of view memory, which the
    /// kernel would refuse (and with it the ranges asked about together).
    pub(crate) fn asked_ahead(&self) -> bool {
        let watched = self.watched.load(Ordering::Relaxed);
        watched != NOT_WATCHED && (watched != GUARDED || !crate::watch::light())
    }

    /// The copy's own number (see the field).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Where shaders read the copy from, for the bus census
    /// (`crate::census`): 0 title memory in place, 1 a window in card memory
    /// the CPU maps, 2 a copy with a card side, 3 a window in the PC's
    /// memory only, 4 a buffer's copy in the PC's memory only.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn side(&self) -> usize {
        if self.in_place() {
            0
        } else if self.mapped {
            1
        } else if self.carded() {
            2
        } else if self.window {
            3
        } else {
            4
        }
    }

    /// A window in card memory the CPU maps ([`window_mapped_for`]).
    pub(crate) fn mapped(&self) -> bool {
        self.mapped
    }

    /// Whether it is no copy but title memory in place (`crate::inplace`).
    pub(crate) fn in_place(&self) -> bool {
        self.place.is_some() || self.pieced
    }

    /// Whether the card's own mapped memory (`crate::native_r2`) is under it: in place, or the heap's buffer that goes on
    /// past it with a copy of the rest. For the part that lies in the mapped heap nothing is refreshed or read.
    pub(crate) fn arena_backed(&self) -> bool {
        self.in_place() || crate::native_r2::is_whole(&self.buffer)
    }

    /// The first title address a refresh of the copy is for: above its start only for the heap's buffer, whose first
    /// bytes have no memory on the card ([`crate::native_r2::untiled_below`]). They are not asked about, copied or
    /// sent. `VICTORY_RING_UNSENT=0` (on unless 0; read here, live with `VICTORY_AB`) takes them again, which the card
    /// drops all the same. Run set1224-1224-1833: 4.9 MB a frame of the 11.6 copied into the heap's copy were these
    /// (15 MB a frame sent up in all).
    fn refreshed_from(&self) -> usize {
        let floor = crate::native_r2::untiled_below(&self.buffer);
        if floor != 0 && crate::toggled!("VICTORY_RING_UNSENT") { floor } else { 0 }
    }

    /// Offset of a title address from the buffer's start.
    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start + self.bias + self.place.as_ref().map_or(0, |place| place.1)
    }

    /// Title memory `[start, start + len)` in place: `placed` is a buffer
    /// over it in a heap opened on it. Shaped as a copy so that everything
    /// that binds, views or keeps a copy works on it unchanged; what
    /// copies does nothing ([`Shadow::update`], [`Shadow::gpu_writes`]).
    fn placed(placed: crate::inplace::Placed, start: u64, len: u64, window: bool) -> Shadow {
        crate::host::name(&placed.buffer, || format!("title memory {start:#x}+{len:#x} in place"));
        let mut shadow = Shadow::new(placed.buffer, start as *mut u8, placed.gpu, start, len);
        // Not a copy: not counted with them, and nothing asks what the
        // title wrote there.
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(len, Ordering::Relaxed);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.place = Some((placed.heap, placed.bias));
        shadow
    }

    /// The host copy object of a buffer of pieces: `buffer` holds the pieces at addresses `[start, start + len)`.
    /// Shaped as a copy so that everything that binds, views or keeps one works on it unchanged; it is in no table
    /// of copies ([`crate::pieces::answer`] hands it out).
    pub(crate) fn of_pieces(buffer: ID3D12Resource, start: u64, len: u64) -> Shadow {
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, 0);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        shadow.len = len;
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.pieced = true;
        shadow
    }

        /// The buffer of pieces went (its slots are free): no remembered answer hands it out.
    pub(crate) fn pieces_gone(&self) {
        self.dead.store(true, Ordering::Release);
        pieces_changed();
    }

    /// Brings `len` bytes at `address` up to date when `list` is submitted,
    /// and keeps the copy alive until the list is reset.
    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        // A buffer of pieces: its bytes go up on the copy queue, nothing is refreshed; the list holds it.
        if self.pieced {
            hold_pieces(list, self);
            return;
        }
        let len = len.min(self.start + self.len - address);
        // `VICTORY_REFRESH_SKIP_R2=1` (off by default, live with `VICTORY_AB`): a range inside
        // `native_r2`'s card arena is already in VRAM (`Shadow::update` skips `owns_range` too),
        // so skip pushing a deferred refresh span on the list thread and walking it on submit.
        if self.arena_backed()
            && crate::native_r2::owns(address, len)
            && crate::toggled_off!("VICTORY_REFRESH_SKIP_R2")
        {
            return;
        }
        #[cfg(feature = "diagnostics")]
        victory_core::ring::referenced(list as *const HostList as usize, address as usize, (address + len) as usize);
        list.defer_refresh(self, address as usize, len as usize);
    }

    /// What a constant buffer view of `address` needs of the host buffer
    /// without asking it (`GetGPUVirtualAddress`, `GetDesc`): the byte offset
    /// of `address` in it and its width. `None` for a copy made without a
    /// GPU address of its own (the field is 0), which the caller asks the
    /// buffer about as before. Used with `VICTORY_DESCRIPTOR_FAST`.
    pub(crate) fn view_known(&self, address: u64) -> Option<(u64, u64)> {
        if self.gpu == 0 {
            return None;
        }
        // (`gpu` is the address of the title memory's first byte: past the
        // buffer's own start by the bias when placed in place.)
        let base = self.gpu - self.bias - self.place.as_ref().map_or(0, |place| place.1);
        Some((self.gpu(address) - base, self.width()))
    }

    /// Whether no shader can write the host buffer: it was made without
    /// unordered access, which a view that stores needs. What it holds was
    /// put there by copies (the title's CPU bytes, sent up), never by a
    /// shader of the title's, so a record in it is one the title computed on
    /// its CPU (`VICTORY_CLAMP_GONE`). The flags are the buffer's own and do
    /// not change: no race with lists recorded or declared later.
    pub(crate) fn shaders_cannot_write(&self) -> bool {
        // 0 unknown, 1 no, 2 yes.
        match self.no_uav.load(Ordering::Relaxed) {
            0 => {
                // SAFETY: a live buffer.
                let flags = unsafe { self.buffer.GetDesc() }.Flags;
                let yes = !self.in_place() && flags.0 & windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0;
                self.no_uav.store(if yes { 2 } else { 1 }, Ordering::Relaxed);
                yes
            }
            2 => true,
            _ => false,
        }
    }

    /// Whether shaders were declared to write it (`written`, `declared`) so
    /// far: sticky, set as lists are translated (census of `VICTORY_CLAMP_GONE`).
    pub(crate) fn shaders_wrote(&self) -> bool {
        self.written.load(Ordering::SeqCst) || self.declared.load(Ordering::SeqCst)
    }

    /// The host GPU base address of `self.buffer` (offset 0), without a COM call.
    #[inline]
    pub(crate) fn gpu_base(&self) -> u64 {
        self.gpu - self.bias - self.place.as_ref().map_or(0, |place| place.1)
    }

    /// Cached `(width, allows_uav)` of the host buffer (one `GetDesc` per copy).
    #[inline]
    fn desc_info(&self) -> (u64, bool) {
        *self.info.get_or_init(|| {
            // SAFETY: a live buffer.
            let d = unsafe { self.buffer.GetDesc() };
            (
                d.Width,
                d.Flags.0 & windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0,
            )
        })
    }

    /// The bytes of the host buffer.
    #[inline]
    pub(crate) fn width(&self) -> u64 {
        self.desc_info().0
    }

    /// Whether the host buffer was created with `D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`.
    #[inline]
    pub(crate) fn allows_uav(&self) -> bool {
        self.desc_info().1
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        Shadow {
            landings: Mutex::default(),
            landing: Default::default(),
            info: Default::default(),
            buffer,
            data,
            gpu,
            start,
            len,
            copied: Mutex::new(vec![0; pages as usize]),
            ranged: Mutex::default(),
            memo: Mutex::default(),
            heat: std::sync::atomic::AtomicU32::new(0),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            flights: Mutex::default(),
            before: Mutex::default(),
            merging: RwLock::default(),
            kept: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            written: Default::default(),
            pumping: Default::default(),
            no_uav: AtomicU8::new(0),
            declared: Default::default(),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            taken: Default::default(),
            card: None,
            window: false,
            changes_only: Default::default(),
            dead: Default::default(),
            wc: AtomicU8::new(0),
            mapped: false,
            arena: false,
            place: None,
            bias: 0,
            hot: Default::default(),
            hot_gone: AtomicBool::new(false),
            finals: Default::default(),
            lazy: Default::default(),
            pieced: false,
            hot_pieces: Default::default(),
            reads: AtomicU32::new(0),
            late_reads: AtomicU32::new(0),
            born: crate::host::moment(),
        }
    }

    /// The census: `n` bytes of the CPU side were read at `site` ([`crate::memcensus::SITES`]).
    #[inline]
    fn note_read(&self, site: usize, n: usize) {
        backing_audit::record(self, if matches!(site, 8 | 9) { backing_audit::Use::LandingReference } else { backing_audit::Use::OtherRead }, n);
        if !crate::memcensus::on() {
            return;
        }
        self.reads.fetch_or(1 << site, Ordering::Relaxed);
        if crate::host::long_ago(self.born, 30_000, 0) {
            self.late_reads.fetch_or(1 << site, Ordering::Relaxed);
        }
        crate::memcensus::read(site, n, self.len >= 64 << 20);
    }

    /// Notes every page as taken at [`FRESH_TAKEN`], before the copy is
    /// shared: a copy of fresh zeroed memory whose two sides begin as zeros
    /// ([`by_address`]). Its first refresh then takes only pages the write
    /// watch names, cut to their written parts and compared by dwords
    /// against the zeros of the CPU's side, as every later refresh does.
    fn start_fresh(&mut self) {
        for at in self.copied.get_mut().unwrap_or_else(|e| e.into_inner()).iter_mut() {
            *at = FRESH_TAKEN;
        }
    }

    /// `[address, address + len)` cut to the buffer, as offsets in the copy.
    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

}

/// For tests: copies with no host buffer behind them.
#[cfg(test)]
impl Shadow {
    /// A copy at `data` of title memory `[start, start + len)`, with a card
    /// side if `card`. It is never let go: there is no buffer to release.
    pub(crate) fn unbacked(start: u64, data: *mut u8, len: u64, card: bool) -> Arc<Shadow> {
        Shadow::unbacked_as(start, data, len, card, None)
    }

    /// As [`Shadow::unbacked`] with a card side, made as [`by_address`]
    /// makes a copy of fresh memory with `VICTORY_MEMORY_FRESH=1` (only
    /// dwords that changed go up, every page noted as taken) if `fresh`,
    /// or without the switch if not.
    pub(crate) fn unbacked_by_address(start: u64, data: *mut u8, len: u64, fresh: bool) -> Arc<Shadow> {
        Shadow::unbacked_as(start, data, len, true, Some(fresh))
    }

    /// `by_address`: made as [`by_address`] makes a copy, fresh or not.
    fn unbacked_as(start: u64, data: *mut u8, len: u64, card: bool, by_address: Option<bool>) -> Arc<Shadow> {
        // SAFETY: an interface pointer nothing calls.
        let none = || unsafe { std::mem::transmute::<usize, ID3D12Resource>(8) };
        let mut shadow = Shadow::new(none(), data, 0, start, len);
        if let Some(fresh) = by_address {
            shadow.changes_only.store(true, Ordering::Relaxed);
            if fresh {
                shadow.start_fresh();
            }
        }
        if card {
            shadow.card = Some(Card {
                staging: Some(none()),
                before: Mutex::default(),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: Default::default(),
                size: len.next_multiple_of(PIECE as u64),
            });
        }
        let shadow = Arc::new(shadow);
        std::mem::forget(shadow.clone());
        shadow
    }

    /// What shaders wrote goes into title memory ([`put_changed`]).
    pub(crate) fn put(at: usize, title: &[u8], merged: &[u8]) {
        put_changed(at, title, merged);
    }

    /// What is to go up to the card, noted as sent with `number`, as
    /// [`card_dirty`] does; notes of sends up to `merged` go.
    pub(crate) fn send_up(&self, number: u64, merged: u64) -> Vec<(usize, usize)> {
        let card = self.card.as_ref().unwrap();
        let mut dirty = card.dirty.lock().unwrap();
        let ranges = std::mem::take(&mut *dirty);
        let mut sent = card.sent.lock().unwrap();
        sent.forget(merged);
        sent.note(number, ranges.clone());
        ranges
    }

    /// What is to go up to the card, taken.
    pub(crate) fn take_dirty(&self) -> Vec<(usize, usize)> {
        std::mem::take(&mut *self.card.as_ref().unwrap().dirty.lock().unwrap())
    }
}
