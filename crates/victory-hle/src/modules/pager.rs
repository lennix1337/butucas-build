//! The layer's allocator of streamed memory, in place of the title's pager (`VICTORY_STREAM_PAGER=1`, off without it,
//! read once at the start). Ported from the fork CNF-Larp by recklessfish.
//!
//! The title's pager hands streamed resources address ranges in two windows and maps pool pages under them. Here the
//! two windows are one arena of ordinary title memory (write-watched like any plain reservation), and the title's
//! five entry points into its pager are replaced whole (`apps/victory` `run.rs`): nothing is mapped or unmapped, so
//! every address the title derives from the windows is the arena address itself. Pages are committed where the
//! title's pager mapped pool pages and decommitted where it unmapped them, through the same calls the title's own
//! `VirtualAlloc` and `VirtualFree` take, so the GPU side hears of both (watch, final ranges, mapped notes).
//! Physical chunks also end their final ranges at release: small slots can be reused while their page stays mapped.
//!
//! Shapes, as the title's pager hands them out: a chunk over 61441 bytes gets a block of its own (64 KiB pages, a
//! power of two of them, from a buddy allocator, lowest address first); a smaller one gets 4 KiB slots of a small
//! page (CPU and GPU chunks never share one). The title's counters (used, budget, starved, peak) are kept as its
//! pager keeps them, under its own lock. A block a storage read still writes rests until the read is done.
//!
//! Every hand-out is from free space and every release is checked against what is live; a mismatch is refused and
//! said (`E-HLE-PAGER-BREACH`). `VICTORY_STREAM_BUDGET_MB` lowers the title's pool budget and its large category
//! budgets in the same ratio, retaining small category budgets up to the pool limit (off without it). It is no cache
//! limit: where the lowered budget binds, the title lowers the levels of low-priority entries (that these are its
//! streamed textures is an inference), and the picture would be coarser.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, PAGE_READWRITE};

/// The pager's page and a small page's slot.
const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// The pool budget `VICTORY_STREAM_BUDGET_MB` asks for, in bytes; 0 for the title's own.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Nonzero only if the requested budget actually lowered the title's pool.
static LOWERED: AtomicU64 = AtomicU64::new(0);
/// The arena's start and length, from [`open`].
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// Where the title keeps what the allocator works with. Call before the title runs.
pub fn configure(title: Title) {
    let _ = TITLE.set(title);
    let asked = std::env::var("VICTORY_STREAM_BUDGET_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
    ASKED.store(asked.unwrap_or(0).saturating_mul(1 << 20), Relaxed);
}

/// The budget asked for takes the place of the title's, with the large category budgets lowered in its ratio. Only lower:
/// one at or above the title's leaves the title's. Called from [`open`]: the title's init has set the budgets and
/// no hand-out comes before the pager's init returns. A budget is a multiple of 64 KiB, as the title counts its use.
fn lower_budget() {
    let asked = ASKED.load(Relaxed) & !0xFFFF;
    if asked == 0 {
        return;
    }
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own == 0 || asked >= own {
        println!("stream pager:  the budget asked for is not below the title's {} MB, which stays", own >> 20);
        return;
    }
    for i in 0..CATEGORIES {
        let at = (t.categories + i * 8) as *mut u64;
        // SAFETY: the title's ten budgets, eight bytes each, in its mapped image; its init thread is in the pager's
        // init and nothing reads them before a hand-out.
        unsafe {
            let own_category = at.read_volatile();
            let budget = category_budget(own_category, asked, own);
            if budget != own_category {
                at.write_volatile(budget);
            }
        }
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    LOWERED.store(asked, Relaxed);
    println!("stream pager:  the title's pool budget lowered from {} MB to {} MB", own >> 20, asked >> 20);
}

/// Small categories keep their own limits: proportionally lowering them
/// can starve the map screen even when the pool itself has room.
fn category_budget(category: u64, asked: u64, own: u64) -> u64 {
    if category <= 16 << 20 {
        category.min(asked)
    } else {
        ((u128::from(category) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF
    }
}

#[cfg(test)]
#[test]
fn lowered_pool_preserves_small_category_budgets() {
    const MIB: u64 = 1 << 20;
    let (own, asked) = (4000 * MIB, 2000 * MIB);
    for category in [0, MIB, 8 * MIB, 16 * MIB] {
        assert_eq!(category_budget(category, asked, own), category);
    }
    assert_eq!(category_budget(16 * MIB, 8 * MIB, own), 8 * MIB);
    for category in [17 * MIB, 100 * MIB, 257 * MIB + 65536] {
        assert_eq!(category_budget(category, asked, own), (category / 2) & !0xFFFF);
    }
}

/// The arena `[base, base + len)` was reserved (in place of `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let pages = (len / PAGE) as u32;
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(pages as usize * PAGE, Relaxed);
    *state() = Some(State::new(base, pages));
    victory_gpu::pieces::arena(base, pages as usize * PAGE);
    lower_budget();
    tracing::info!(base = format_args!("{base:#x}"), len = format_args!("{len:#x}"), "stream pager: arena open");
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is configured before the title runs")
}

/// Where the title keeps what the allocator works with: addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// The pool's used count, budget (eight bytes each), starved flag (a byte) and the used count's peak.
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// The streaming category budgets: [`CATEGORIES`] of eight bytes each.
    pub categories: usize,
}

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// Where the title keeps the allocator's lock and counters ([`configure`]).
static TITLE: OnceLock<Title> = OnceLock::new();

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, and which of its 16 slots are
/// handed out.
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
    /// Released slots that a storage read still writes, while neighbours
    /// keep the page alive. Not live, not free: out of reuse until no read
    /// meets them ([`State::settle_slots`]). Only `used` is live.
    resting: u16,
}

impl Small {
    /// The slots no hand-out may take: live and resting.
    fn occupied(self) -> u16 {
        self.used | self.resting
    }
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at.is_multiple_of(1 << k) && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them.
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Small pages with at least one resting slot, once each.
    resting_small: Vec<u32>,
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle`]).
    resting: Vec<(u32, usize, u32)>,
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting_small: Vec::new(),
            resting: Vec::new(),
            counted: 0,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = (off / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes the block of 2^`order` pages at `page` (the storage queue's lock is
    /// taken under this allocator's; the queue never calls into the allocator).
    fn written(&self, page: u32, order: usize) -> bool {
        super::dstorage::destination_in_flight(self.address(page), PAGE << order)
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, goes back to the free ones and its pages to the system,
    /// unless a storage read still writes it: then it rests as it is.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.decommit(page, committed);
            self.buddy.give(page, order);
        }
    }

    /// The resting blocks whose reads are done go back to the free ones.
    fn settle(&mut self) {
        if self.resting.is_empty() {
            return;
        }
        let resting = std::mem::take(&mut self.resting);
        for (page, order, committed) in resting {
            if self.written(page, order) {
                self.resting.push((page, order, committed));
            } else {
                self.decommit(page, committed);
                self.buddy.give(page, order);
            }
        }
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the free ones; false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        let (at, len) = (self.address(page), pages as usize * PAGE);
        if super::xmem::XMemVirtualAlloc(at as *mut _, len, MEM_COMMIT, 0, PAGE_READWRITE).is_null() {
            tracing::error!(id = "E-HLE-PAGER-COMMIT", at = format_args!("{at:#x}"), len, "stream pager: the host refused to commit pages of the arena");
            return false;
        }
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The committed pages of a block that goes back to the free ones go back to the system, by the path of the
    /// title's own `VirtualFree` (what the GPU side noted of them goes with them).
    fn decommit(&self, page: u32, pages: u32) {
        let (at, len) = (self.address(page), pages as usize * PAGE);
        if super::xmem::title_virtual_free(at as *mut _, len, MEM_DECOMMIT) == 0 {
            tracing::error!(id = "E-HLE-PAGER-DECOMMIT", at = format_args!("{at:#x}"), len, "stream pager: the host refused to decommit pages of the arena");
            return;
        }
        COMMITTED.fetch_sub(len as u64, Relaxed);
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB).
    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        let order = order_for(bytes);
        self.settle();
        let Some(page) = self.buddy.take(order) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        let committed = (round64k(bytes) / PAGE as u64) as u32;
        if !self.commit(page, committed) {
            self.buddy.give(page, order);
            add(REFUSED_ROOM, 1);
            return None;
        }
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        self.counted += round64k(bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind || (PAGE << b.order) < round64k(bytes) as usize {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        self.blocks.remove(&page);
        // A physical chunk stops being final when its hand-out ends, even if
        // another chunk keeps the surrounding arena pages committed.
        if kind == Kind::Gpu {
            victory_core::finals::end(address, bytes as usize);
        }
        // Invalidate the piece and finish any certified deferred read before
        // decommit or reuse. Lock order: pager, then pieces.
        victory_gpu::pieces::released(address, PAGE << b.order);
        self.give(page, b.order as usize, b.committed);
        self.counted = self.counted.saturating_sub(round64k(bytes));
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let occupied = s.occupied();
        let run = if occupied == u16::MAX { 0 } else { longest_free(occupied).1 } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// Whether a storage read still writes `[at, at + len)`: the question of [`State::written`] for any range.
    fn written_range(at: usize, len: usize) -> bool {
        super::dstorage::destination_in_flight(at, len)
    }

    /// The slots of `mask` a storage read still writes. The answer comes from the reads themselves, so
    /// overlapping, failed and cancelled ones need no count here. The range is split only when it meets one read,
    /// so unrelated slots stay reusable.
    fn written_slots(&self, page: u32, mask: u16) -> u16 {
        let base = self.address(page);
        let first = mask.trailing_zeros() as usize;
        let end = 16 - mask.leading_zeros() as usize;
        if mask == 0 || !Self::written_range(base + first * SLOT, (end - first) * SLOT) {
            return 0;
        }
        if end == first + 1 {
            return mask;
        }
        let mut written = 0;
        for i in first..end {
            let bit = 1 << i;
            if mask & bit != 0 && Self::written_range(base + i * SLOT, SLOT) {
                written |= bit;
            }
        }
        written
    }

    /// Frees the resting slots of the class that no read writes any more.
    fn settle_slots(&mut self, gpu: bool) {
        let mut pages = std::mem::take(&mut self.resting_small);
        pages.retain(|&page| {
            let mut s = self.small[&page];
            if s.gpu == gpu {
                let still = self.written_slots(page, s.resting);
                if still != s.resting {
                    s.resting = still;
                    self.set_small(page, s);
                }
            }
            s.resting != 0
        });
        self.resting_small = pages;
    }

    /// The lowest small page of the class with `n` free slots in a row.
    fn page_with_run(&self, n: u32, gpu: bool) -> Option<u32> {
        (n as usize..=16).filter_map(|run| self.runs[usize::from(gpu)][run].first().copied()).min()
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget.
    fn slots(&mut self, t: &Locked, n: u32, gpu: bool) -> Option<usize> {
        if n <= 15 {
            let mut found = self.page_with_run(n, gpu);
            // Each ask takes the storage scheduler's lock under ours: only when the class would need another page.
            // A whole-page take never needs it (a page with resting slots has owners).
            if found.is_none() && !self.resting_small.is_empty() {
                self.settle_slots(gpu);
                found = self.page_with_run(n, gpu);
            }
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.occupied(), n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        if t.used() == t.budget() {
            add(REFUSED_BUDGET, 1);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        if !self.commit(page, 1) {
            self.buddy.give(page, 0);
            add(REFUSED_ROOM, 1);
            return None;
        }
        t.set_used(t.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16, resting: 0 });
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count.
    /// With `published` false the slots were never shown to the title (a refused map's): no read can write them.
    fn unslot(&mut self, t: &Locked, address: usize, n: u32, what: &str, published: bool) {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return;
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > 16 || !address.is_multiple_of(SLOT) {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return;
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX, resting: 0 });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return;
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return;
        }
        s.used &= !mask;
        // A freed slot can be reused while its 64 KiB page is still live, so
        // decommit notifications alone cannot invalidate a final range.
        if s.gpu {
            victory_core::finals::end(address, n as usize * SLOT);
        }
        victory_gpu::pieces::released(address, (n as usize) << 12);
        if s.used != 0 {
            // A neighbour keeps the page: a slot a read still writes must not be handed out again meanwhile.
            let written = if published { self.written_slots(page, mask) } else { 0 };
            if written != 0 {
                if s.resting == 0 {
                    self.resting_small.push(page);
                }
                s.resting |= written;
                add(RESTED_SLOTS, u64::from(written.count_ones()));
            }
            self.set_small(page, s);
            return;
        }
        // The whole page goes through give's check of the block.
        if s.resting != 0 {
            self.resting_small.retain(|&p| p != page);
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        t.set_used(t.used().wrapping_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
unsafe fn alloc_map(map: *mut u8) -> bool {
    line();
    let t = Locked::take();
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
    // KiB pages they would fill together.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(s));
        }
    }
    let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    if t.used().wrapping_add(total) > t.budget() {
        t.starve();
        add(REFUSED_BUDGET, 1);
        return false;
    }
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return false;
    };
    let mut done = 0;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let at = if s < BIG {
            st.slots(&t, slots_for(s), gpu)
        } else {
            st.block(round64k(s), if gpu { Kind::Gpu } else { Kind::Cpu })
        };
        let Some(at) = at else { break };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if done < count {
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                st.unslot(&t, at, slots_for(s), "a refused map's hand-out back", false);
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock(at, round64k(s), kind, "a refused map's hand-out back");
            }
        }
        add(REFUSED_MAPS, 1);
        return false;
    }
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        if s >= BIG {
            t.set_used(t.used().wrapping_add(round64k(s)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    true
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, 16) as u32
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
unsafe fn free_map(map: *mut u8) {
    let t = Locked::take();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        trim(st, &t, at, size, kept);
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            st.unslot(&t, at, slots_for(size), "a map's small chunk", true);
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let bytes = round64k(size);
        if st.unblock(at, bytes, if gpu { Kind::Gpu } else { Kind::Cpu }, "a map's chunk").is_none() {
            continue;
        }
        t.set_used(t.used().wrapping_sub(bytes));
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
    }
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
fn trim(st: &mut State, t: &Locked, at: usize, size: u64, kept: u16) {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        if b.order != 0 || gone != 0 {
            // The title's trim writer trims chunks of at most 64 KiB, which
            // are one page.
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return;
        }
        if kept & 0xF != 0 {
            st.unslot(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim", true);
        }
        return;
    }
    // A chunk of slots: the slots past the kept ones go back. Under 61441
    // bytes the title's own arithmetic would also give back a range of
    // pages that is not there (its 64 KiB rounding of the size is 0 and of
    // the kept slots is not).
    if gone != 0 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        st.unslot(t, at + (usize::from(kept) << 12), n - u32::from(kept), "a trim of a small chunk", true);
    }
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!(id = "E-HLE-PAGER-BREACH", "stream pager: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!(id = "E-HLE-PAGER-BREACH", "stream pager: further broken invariants are counted in the report only");
    }
}

// Counts of the minute, for the line.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 4;
const FREED_GPU: usize = 5;
const FREED_SLOTS_CPU: usize = 6;
const FREED_SLOTS_GPU: usize = 7;
const SMALL_PAGES: usize = 8;
const SMALL_EMPTIED: usize = 9;
const MADE_SMALL: usize = 10;
const TRIMS: usize = 11;
const REFUSED_BUDGET: usize = 12;
const REFUSED_MAPS: usize = 13;
const REFUSED_ROOM: usize = 14;
const RESTED: usize = 15;
/// Slots given back while a storage read wrote them, on a page with other owners.
const RESTED_SLOTS: usize = 16;
const COUNTS: usize = 17;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
static STARVED_SAID: AtomicBool = AtomicBool::new(false);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    COUNT[i].fetch_add(n, Relaxed);
}

/// A few refusals at startup are normal; warn only for a lowered pool and
/// at least ten thousand budget refusals in a reporting interval. Arena
/// exhaustion and map allocation failures are counted separately.
fn starved_by_lowered_budget(lowered: u64, refused_budget: u64) -> bool {
    lowered != 0 && refused_budget >= 10_000
}

/// The allocator's line, once a minute, written by the hand-out that finds it due.
fn line() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|l| l.elapsed().as_secs() < 60) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let lowered = LOWERED.load(Relaxed);
    if starved_by_lowered_budget(lowered, c[REFUSED_BUDGET]) && !STARVED_SAID.swap(true, Relaxed) {
        tracing::warn!(id = "E-HLE-PAGER-BUDGET-STARVED", budget_mb = lowered >> 20, refused = c[REFUSED_BUDGET],
            "stream pager: the lowered streaming budget refused thousands of resource maps in the reporting interval; models or textures may remain missing or lower-detail. If memory permits, raise VICTORY_STREAM_BUDGET_MB or leave it unset for the title's budget");
    }
    let (counted, resting, resting_small) = state().as_ref().map_or((0, 0, 0), |s| (s.counted, s.resting.len(), s.resting_small.len()));
    // The title's own pool, used of budget. Its count takes these hand-outs (the CPU's chunks too) and what the level
    // changes of its mips add and give back: used less "MB handed out" is the mip levels at the console's sizes. The
    // used figure alone says nothing of card memory or of levels. Read without the title's lock: a figure for the log.
    let t = title();
    // SAFETY: the title's pool count and budget, eight bytes each in its mapped image.
    let [pool_used, pool_budget] = [t.used, t.budget].map(|at| unsafe { (at as *const u64).read_volatile() });
    println!(
        "stream pager:  last minute: blocks {}/{} given back {}/{} (cpu/gpu), slot runs {}/{} given back {}/{}, small pages {} new {} emptied {} made, \
         {} trims; refused {} budget {} maps {} room; {} blocks rested under a read ({resting} resting now), {} slots of shared pages ({resting_small} pages with some now); {} MB handed out, {} MB committed; {} broken invariants; the title's pool {} MB of {} MB",
        c[BLOCKS_CPU], c[BLOCKS_GPU], c[FREED_CPU], c[FREED_GPU], c[SLOTS_CPU], c[SLOTS_GPU], c[FREED_SLOTS_CPU], c[FREED_SLOTS_GPU],
        c[SMALL_PAGES], c[SMALL_EMPTIED], c[MADE_SMALL], c[TRIMS], c[REFUSED_BUDGET], c[REFUSED_MAPS], c[REFUSED_ROOM], c[RESTED], c[RESTED_SLOTS],
        counted >> 20, COMMITTED.load(Relaxed) >> 20, BREACHES.load(Relaxed), pool_used >> 20, pool_budget >> 20,
    );
}

#[cfg(test)]
#[test]
fn starvation_warning_requires_applied_budget_and_budget_refusals() {
    let lowered = 2600u64 << 20;
    assert!(!starved_by_lowered_budget(0, 1_000_000));
    assert!(!starved_by_lowered_budget(lowered, 0));
    assert!(!starved_by_lowered_budget(lowered, 9_999));
    assert!(starved_by_lowered_budget(lowered, 10_000));
    assert!(starved_by_lowered_budget(lowered, 28_000_000));
}

/// Offsets in the image of the title functions the read-back's destination calls.
#[derive(Clone, Copy, Debug)]
pub struct ReadbackCalls {
    pub substitute: usize,
    pub blocks: usize,
    pub bits: usize,
    pub getter: usize,
    pub set_getter: usize,
    pub copy_wanted: usize,
    pub new16: usize,
    pub plain_size: usize,
}

struct Readback {
    base: usize,
    calls: ReadbackCalls,
}

static READBACK: OnceLock<Readback> = OnceLock::new();

/// The title's windows: A's base, the size, B's base, the boot's prereserved base and size (addresses).
static WINDOWS: OnceLock<[usize; 5]> = OnceLock::new();

/// What the read-back's replacement calls, and the windows' globals. Call before the title runs.
pub fn configure_calls(base: usize, calls: ReadbackCalls, windows: [usize; 5]) {
    let _ = READBACK.set(Readback { base, calls });
    let _ = WINDOWS.set(windows);
}

/// In place of `xmem_pager_init(window_size, pool_size)`: the arena, of the window's size (the prereserved window's,
/// which overrides the argument as in the title's code), in the title's window's address range (XMem flags 0x21),
/// published as both windows; no pool, no pool view, no queue. 0 if the windows are set already or the arena cannot
/// be reserved.
///
/// The boot's two prereserved windows (A at `prereserved`, B in the qword after it; read by the title's init alone)
/// are given back first, so that the arena stands where the title's window would. Kept, they push it 32 to 48 GiB up,
/// into the card's virtual addresses, and then no ray-tracing structure buffer has a name outside streamed memory's
/// range (`victory_gpu::rt`, `structure_buffer`).
pub extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let &[window_a, size_at, window_b, prereserved, prereserved_size] = WINDOWS.get().expect("set before the hooks");
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(prereserved), read(prereserved_size));
    let mut size = window_size as usize;
    if pre != 0 && pre_size != 0 {
        size = pre_size as usize;
        for window in [prereserved, prereserved + 8] {
            let held = read(window) as usize;
            if held != 0 && super::xmem::title_virtual_free(held as *mut _, 0, MEM_RELEASE) == 0 {
                tracing::warn!(at = format_args!("{held:#x}"), "stream pager: a prereserved window was not released");
            }
        }
        // SAFETY: the title's globals, as above; nothing else of the title reads them.
        unsafe {
            for global in [prereserved, prereserved + 8, prereserved_size] {
                (global as *mut u64).write_volatile(0);
            }
        }
    }
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_TOP_DOWN: u32 = 0x0010_0000;
    // With host ray tracing on, place the streamed-memory window at the top of the 40-bit range
    // (~992 GiB) so it stays far clear of NVIDIA/D3D12 low GPU virtual addresses (which otherwise
    // collide with `victory_gpu::rt::blocks::structure_buffer`'s `meets_window` check).
    let reserve_kind = if victory_gpu::bvh::on() { MEM_RESERVE | MEM_TOP_DOWN } else { MEM_RESERVE };
    let arena = super::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, reserve_kind, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        tracing::error!(id = "E-HLE-PAGER-ARENA", size, "stream pager: the arena could not be reserved; the title's windows stay unset");
        return 0;
    }
    open(arena as usize, size);
    if victory_gpu::pieces::wanted() && victory_gpu::pieces::INTEGRATED {
        // The pieces' addresses: a range beside the arena, reserved and never backed.
        let range = super::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, reserve_kind, 0x21, PAGE_READWRITE);
        if range.is_null() {
            victory_gpu::pieces::not_reserved(size);
        } else {
            victory_gpu::pieces::open(range as usize, size);
        }
    }
    // SAFETY: the title's globals, as above; no title thread reads them before the init returns.
    unsafe {
        (size_at as *mut u64).write_volatile(size as u64);
        (window_b as *mut u64).write_volatile(arena as u64);
        (window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`.
/// # Safety
/// Called by the title only: `map` is its resource map.
pub unsafe extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { alloc_map(map) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`.
/// # Safety
/// As [`pager_alloc_map`].
pub unsafe extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { free_map(map) }
}

/// In place of `xmem_pager_span_encode(address, size)`: no span of pool pages, so every read names its destination
/// by address.
pub extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)`: it sizes the item and says where the CPU reads the texture,
/// as the title's does, with two differences: the copy into a block of the general heap is made whenever the title's
/// own test says so (its further test that window A is not window B is gone: the card's memory is apart from the
/// processor's here), and the texture's address is taken as it is (the arena is both windows).
///
/// The item (`rage_tex_readback_item`): +8 its descriptor (width +8, height
/// +0xA, depth +0xC, dimension +0xE, format +0xF), +0x18 the CPU's source,
/// +0x24 the size, +0x30 the texture, +0x38 the getter, +0x40 the mip
/// (eight bytes copied), +0x48 the kind, +0x50 the copy's destination,
/// +0x58 the row pitch. The texture (`rage_gpu_resource`): +8 the count,
/// +0xC the stride (low 12 bits), +0xE the bind flags, +0x10 the memory
/// flags, +0x18 the memory, +0x20 the resource, +0x30 the attribute list,
/// +0x38 its descriptor, whose byte +0xC (+0x44) holds the flags.
/// # Safety
/// Called by the title only: `item` is its read-back item.
pub unsafe extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let g = READBACK.get().expect("set before the replacements are placed");
    let calls = &g.calls;
    let at = |rva: usize| g.base + rva;
    // SAFETY: the title's functions at their offsets in this build, with
    // the signatures read in their disassembly.
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    // SAFETY: the item the title passed and its texture, alive for the call,
    // at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats (BC1 to BC5, BC6H and BC7, and 121 to 124):
        // a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        // Bits times width, in bytes (per row of blocks for a compressed
        // format), on 256 bytes, at least 256.
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth =
            if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // The getter's block: the texture's descriptor (its first 14
        // bytes), the memory flags' low two bits, the item's mip (eight
        // bytes), the bind flags, the kind. The title leaves byte 15 and
        // the last three as its stack held them; here they are 0.
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { plain_size(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}
