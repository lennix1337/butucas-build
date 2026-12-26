//! Host memory for the textures the title fills, their staging buffers, and
//! pooled title-memory copies, cut from blocks made once.
//!
//! `VICTORY_TEXTURE_POOL=0` disables texture/staging pooling.
//! `VICTORY_BUFFER_POOL=1` enables pooled title-memory copy/card buffers.

mod allocator;
mod reclaim;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

pub(crate) use allocator::BLOCK;
use allocator::{ONLY_REST, Piece, Pool, Ripe};
use reclaim::Kind;

/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory.
const STAGING_KEPT: usize = SPARE;
/// Empty staging blocks kept when [`pool_spares_lean`] is on (32 MiB per
/// staging pool at 8 MiB/block, instead of `SPARE_KEPT` = 512 MiB each).
const STAGING_LEAN: usize = 4;

/// `VICTORY_POOL_SPARES_LEAN=1` (off by default, read once): cap empty blocks
/// kept in the PC-RAM pools (`STAGING`, `STAGING_LASTING`, `MAPPED`) instead
/// of reusing `SPARE_KEPT` (64, sized for 64 MiB VRAM texture blocks).
/// Keeps up to `STAGING_LEAN` (4 × 8 MiB = 32 MiB) empty blocks in each
/// staging pool and `SPARE * scale_of(copy_block())` (128 MiB, matching `BAR`
/// and `VICTORY_BLOCKS_AHEAD=2`) in `MAPPED`. Leaves `TEXTURES` untouched.
fn pool_spares_lean() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_SPARES_LEAN").is_some_and(|v| v == "1"))
}

/// `VICTORY_POOL_RETIRE_AUDIT=1` (off by default): once at the pool's
/// periodic sweep, count fence-retired pieces hidden behind a FIFO head.
/// Counts are logical bytes, not released OS heap memory.
fn retire_audit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_RETIRE_AUDIT").is_some_and(|v| v == "1"))
}

/// `VICTORY_POOL_MAPPED_PRESSURE_ZERO=1` (off by default): while the host's
/// hysteretic physical/commit pressure is active, retain no completely
/// empty PC-mapped copy blocks. The allocator still uses an existing
/// fitting range before trimming, and live/resting pieces are unchanged.
/// Keep staging's existing mild-pressure spare (needed for texture streaming)
/// and leave card-local and GPU-upload (BAR) pools unchanged.
fn mapped_pressure_zero() -> bool {
    crate::asked_for!("VICTORY_POOL_MAPPED_PRESSURE_ZERO")
}

fn mapped_spares_for(limit: usize, pressure: bool, zero: bool) -> usize {
    if pressure && zero { 0 } else { limit }
}

fn staging_spares_for(pressure: bool, critical: bool, texture_limit: usize) -> usize {
    if critical || texture_limit == 0 {
        0
    } else if pressure {
        1
    } else if pool_spares_lean() {
        STAGING_LEAN.min(texture_limit)
    } else {
        texture_limit
    }
}

fn buffer_spares_for(kind: BufferKind) -> usize {
    let limit = SPARES.load(Ordering::Relaxed);
    let base = if pool_spares_lean() { SPARE.min(limit) } else { limit };
    let limit = base * scale_of(kind.block_size());
    if matches!(kind, BufferKind::Mapped) {
        let pressure = crate::residency::pressured();
        mapped_spares_for(limit, pressure, pressure && mapped_pressure_zero())
    } else {
        limit
    }
}

/// Bytes of a block of staging buffers: 8 MiB unless `VICTORY_STAGING_BLOCK_MB`
/// names another power of two from 1 to 64.
fn staging_block() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| staging_block_for(crate::switch::parsed("VICTORY_STAGING_BLOCK_MB")))
}

/// [`staging_block`] for a setting in MiB.
fn staging_block_for(mb: Option<u64>) -> u64 {
    block_for(mb, 8 << 20)
}

/// The bytes of a block for a setting in MiB: a power of two from 1 to 64,
/// else `default`. The one parser of the block switches
/// (`VICTORY_STAGING_BLOCK_MB`, `VICTORY_COPY_BLOCK_MB`, `VICTORY_BAR_BLOCK_MB`).
fn block_for(mb: Option<u64>, default: u64) -> u64 {
    match mb {
        Some(mb) if mb.is_power_of_two() && mb <= 64 => mb << 20,
        _ => default,
    }
}

/// How many empty blocks are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

// Sampled by the existing sweep; no DXGI query under the texture pool lock.
static TEXTURE_VRAM_TIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// VICTORY_TEXTURE_VIRGIN_VRAM_TRIM=1 (opt-in, with the lean virgin reserve):
/// stop making speculative texture heaps at the existing urgent 90% line;
/// resume below the existing 82% warning line to avoid cycling the reserve.
fn texture_vram_tight_for(was: bool, memory: Option<[u64; 4]>) -> bool {
    let Some([budget, used, ..]) = memory else { return was };
    if budget == 0 { return was; }
    let percent = if was { 82 } else { 90 };
    u128::from(used) * 100 >= u128::from(budget) * percent
}

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below the eviction line, else [`SPARE`]. Asked once a second.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    crate::heaps::trim_empty(memory);
    let pressure = crate::residency::pressured();
    let critical = crate::residency::critical_commit();
    let vram_tight = lean_virgin_texture_reserve() && crate::asked_for!("VICTORY_TEXTURE_VIRGIN_VRAM_TRIM")
        && texture_vram_tight_for(TEXTURE_VRAM_TIGHT.load(Ordering::Relaxed), memory);
    TEXTURE_VRAM_TIGHT.store(vram_tight, Ordering::Relaxed);
    let limit = if critical { 0 } else { spares(memory, crate::host::keep_freed() && !pressure) };
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    let buried = fence_floor();
    let audit = retire_audit();
    let mut blocked = [(0, 0); 6];
    let mut released = [0u64; 6];
    if let Ok(mut pool) = TEXTURES.try_lock() {
        if audit { blocked[0] = pool.fenced_behind_front(tick, buried); }
        let before = if audit { pool.blocks() as u64 * pool.size() } else { 0 };
        pool.reclaim(tick, buried, limit * texture_scale(), true);
        if audit { released[0] = before.saturating_sub(pool.blocks() as u64 * pool.size()); }
    }
    if lean_virgin_texture_reserve() {
        // The ahead worker suspends its reserve under host pressure. Keep
        // the same target here; otherwise two cold, never-cut heaps stay
        // committed for the entire pressure episode even though none is wanted.
        let keep = texture_ahead_target_for(ahead(), limit, pressure || vram_tight, critical) * texture_scale();
        let gone = TEXTURES.try_lock().ok().map(|mut pool| {
            pool.take_cold_virgin(tick, 30_000, keep, 4 * texture_scale())
        }).unwrap_or_default();
        if !gone.is_empty() {
            let bytes = gone.len() as u64 * texture_block_bytes();
            drop(gone);
            tracing::debug!(bytes, "cold never-cut texture heap reserve released (capacity)");
        }
    }
    let staging_limit = staging_spares_for(pressure, critical, limit);
    for (i, staging) in [&*STAGING, &*STAGING_LASTING].into_iter().enumerate() {
        if let Ok(mut pool) = staging.try_lock() {
            if audit { blocked[i + 1] = pool.fenced_behind_front(tick, buried); }
            let before = if audit { pool.blocks() as u64 * pool.size() } else { 0 };
            pool.reclaim(tick, buried, staging_limit, true);
            if audit { released[i + 1] = before.saturating_sub(pool.blocks() as u64 * pool.size()); }
        }
    }
    let mapped_limit = if pool_spares_lean() {
        if critical || limit == 0 {
            0
        } else if pressure {
            scale_of(copy_block())
        } else {
            SPARE * scale_of(copy_block())
        }
    } else {
        staging_limit * scale_of(copy_block())
    };
    let mapped_limit = mapped_spares_for(mapped_limit, pressure, pressure && mapped_pressure_zero());
    if let Ok(mut pool) = MAPPED.try_lock() {
        if audit { blocked[3] = pool.fenced_behind_front(tick, buried); }
        let before = if audit { pool.blocks() as u64 * pool.size() } else { 0 };
        pool.reclaim(tick, buried, mapped_limit, true);
        if audit { released[3] = before.saturating_sub(pool.blocks() as u64 * pool.size()); }
    }
    if let Ok(mut pool) = CARD.try_lock() {
        if audit { blocked[4] = pool.fenced_behind_front(tick, buried); }
        let before = if audit { pool.blocks() as u64 * pool.size() } else { 0 };
        pool.reclaim(tick, buried, SPARE.min(limit), true);
        if audit { released[4] = before.saturating_sub(pool.blocks() as u64 * pool.size()); }
    }
    if let Ok(mut pool) = BAR.try_lock() {
        if audit { blocked[5] = pool.fenced_behind_front(tick, buried); }
        let before = if audit { pool.blocks() as u64 * pool.size() } else { 0 };
        pool.reclaim(tick, buried, SPARE.min(limit) * scale_of(bar_block()), true);
        if audit { released[5] = before.saturating_sub(pool.blocks() as u64 * pool.size()); }
    }
    if audit {
        tracing::info!(
            frame = crate::frame::current(),
            pieces_ready_behind_fifo = blocked.iter().map(|x| x.0).sum::<u64>(),
            logical_ready_mib = blocked.iter().map(|x| x.1).sum::<u64>() >> 20,
            textures_ready_mib = blocked[0].1 >> 20,
            staging_ready_mib = (blocked[1].1 + blocked[2].1) >> 20,
            mapped_ready_mib = blocked[3].1 >> 20,
            card_ready_mib = blocked[4].1 >> 20,
            bar_ready_mib = blocked[5].1 >> 20,
            released_whole_blocks_mib = released.iter().sum::<u64>() >> 20,
            released_pc_blocks_mib = (released[1] + released[2] + released[3]) >> 20,
            "pool retired behind the FIFO head; logical candidates, not OS heap reclamation"
        );
    }
}

/// Whether staging that stays with its texture is cut from blocks of its
/// own, apart from staging made for one upload (on unless
/// `VICTORY_STAGING_APART=0`).
fn staging_apart() -> bool {
    crate::toggled!("VICTORY_STAGING_APART")
}

/// Many empty blocks stay only while the card is under the line where
/// textures start to be let go ([`crate::host::vram_keep_for`]). When either
/// reported video-memory segment reaches its budget, keep no empty blocks and
/// make none ahead. Live and resting pieces retain the same retirement rules.
fn spares(memory: Option<[u64; 4]>, keep: bool) -> usize {
    match memory {
        Some([budget, used, shared_budget, shared_used])
            if (budget != 0 && used >= budget) || (shared_budget != 0 && shared_used >= shared_budget) => 0,
        Some([budget, used, ..]) if budget != 0 && keep && crate::host::vram_keep_for(budget, used, false).1 == u64::MAX => {
            SPARE_KEPT
        }
        _ => SPARE,
    }
}

fn now() -> u64 {
    crate::host::now_ms()
}

/// The submission boundary the pools reclaim by ([`crate::host::buried`]),
/// and, beside it, word to the allocator of whether the submissions have
/// stalled. The fence rule of `allocator::fence_strict` frees a piece when the
/// boundary reaches the number it was given back with, and the boundary moves
/// only when submissions finish; a stall (a load, a menu, a frozen title)
/// would keep every piece given back until the next one, however much the
/// pools then needed. So that nothing is kept for ever, a piece is freed by
/// its age alone ([`allocator::REST`] after the give, the rule before this
/// one) while all of these hold, read live by whichever thread asks: no
/// submission has begun for [`stall_ms`]; none is running or queued
/// (`submissions().1 >= submissions().0` and `queue::queued() == 0`: the card
/// holds no work that names the memory). What this leaves is a list the title
/// recorded before the give and sends after the stall: no rule that knows
/// only submissions can tell it, and the old rule did not either.
/// `VICTORY_POOL_FENCE_STRICT=0` turns the whole of it off.
fn fence_floor() -> u64 {
    if allocator::fence_strict() {
        allocator::set_stalled(stalled());
    }
    crate::host::buried()
}

/// Newest submission begun at the last look of [`room`], and when it changed.
static STALL_STARTED: AtomicU64 = AtomicU64::new(0);
static STALL_SINCE: AtomicU64 = AtomicU64::new(0);

/// How long nothing may be submitted before age alone frees a piece: the time a
/// piece rested before the fence rule, and the same under pressure on the PC
/// or the commit (where waiting costs a block); twice that otherwise.
fn stall_ms() -> u64 {
    if crate::residency::pressured() || crate::residency::critical_commit() {
        allocator::REST
    } else {
        2 * allocator::REST
    }
}

/// When the newest submission begun changes, the stall starts again. Read
/// at every look, by whichever thread asks, so no sweep has to run for the
/// stall to be seen.
fn note_stall(now: u64) {
    let started = crate::host::submissions().0;
    if STALL_STARTED.swap(started, Ordering::Relaxed) != started {
        STALL_SINCE.store(now, Ordering::Relaxed);
    }
}

fn stalled() -> bool {
    let now = now();
    note_stall(now);
    let (started, finished) = crate::host::submissions();
    finished >= started
        && crate::queue::queued() == 0
        && now.saturating_sub(STALL_SINCE.load(Ordering::Relaxed)) >= stall_ms()
}

pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_TEXTURE_POOL")
}

/// `VICTORY_TEXTURE_VIRGIN_LEAN=1` (opt-in): on hosts with at most 32 GiB
/// cap the never-used ahead reserve at four blocks (256 MiB). Previously
/// used empty blocks retain the title's existing protection. Both the
/// synchronous and background ahead paths use this same cap.
fn lean_virgin_texture_reserve() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("VICTORY_TEXTURE_VIRGIN_LEAN") && crate::residency::limited_host_ram())
}

/// How many blocks of textures are made ahead (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, new blocks used at once).
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| {
        let wanted = crate::switch::parsed::<usize>("VICTORY_RIPE_BLOCKS").unwrap_or(12);
        ahead_for(wanted, lean_virgin_texture_reserve())
    })
}

fn ahead_for(wanted: usize, lean: bool) -> usize {
    if lean { wanted.min(4) } else { wanted }
}

/// The same virgin reserve target for creation and cold reserve retirement.
fn texture_ahead_target_for(wanted: usize, limit: usize, pressure: bool, critical: bool) -> usize {
    if pressure || critical { 0 } else { wanted.min(limit) }
}

fn ripe_now() -> Ripe {
    let (started, finished) = crate::host::submissions();
    // Keep the usual size and age rules during a zero-spare sweep. The
    // allocator and background worker independently refuse speculative growth.
    Ripe { started, finished, ahead: ahead().min(SPARES.load(Ordering::Relaxed).max(SPARE)) * texture_scale() }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

/// Blocks of host textures cut from the pool. The block is [`texture_block_bytes`]
/// (32 MiB on a card under 10 GiB, else 64 MiB), chosen on first use; every
/// count of blocks below (spares, ahead, kept) is in blocks of 64 MiB and is
/// scaled by [`texture_scale`], as the buffer pools do ([`scale_of`]).
static TEXTURES: LazyLock<Mutex<Pool<ID3D12Heap>>> =
    LazyLock::new(|| Mutex::new(Pool::sized(SPARE_KEPT * texture_scale(), texture_block_bytes())));
/// The bytes of a block of host textures, chosen once per run before the first
/// block is made. From VODKA 7132b81 (`texheap.rs` `select_block_size`),
/// GPL-3.0-or-later, without its other two arms: 32 MiB when the DXGI local
/// budget is under 10 GiB (heaps of 64 MiB strand up to 63 MiB each behind
/// one long-lived texture, and a card under 10 GiB is where that decides
/// whether the textures fit), else [`BLOCK`] exactly as before.
/// `VICTORY_TEXTURE_BLOCK_MB=32` or `=64` forces one. Textures over half a
/// block (over a whole block while blocks are made ahead) are not pooled and
/// get memory of their own, which is exact-size: at 32 MiB that is a texture
/// of 32 to 64 MiB, whose count is the count of such textures alive, not a
/// growing number, and whose bytes are no more than the block it would
/// have taken. Read once.
pub(crate) fn texture_block_bytes() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        let budget = if cfg!(test) { None } else { crate::host::host().and_then(|h| h.video_memory()).map(|m| m[0]) };
        let size = texture_block_for(crate::switch::parsed::<u64>("VICTORY_TEXTURE_BLOCK_MB"), budget);
        if size != BLOCK {
            tracing::info!(mb = size >> 20, "blocks of host textures are {} MiB (budget {} MiB)", size >> 20, budget.unwrap_or(0) >> 20);
        }
        size
    })
}

fn texture_block_for(mb: Option<u64>, budget: Option<u64>) -> u64 {
    match mb {
        Some(32) => 32 << 20,
        Some(64) => BLOCK,
        _ => match budget {
            Some(b) if b > 0 && b < 10 << 30 => 32 << 20,
            _ => BLOCK,
        },
    }
}

/// How many texture blocks hold what one of 64 MiB does.
fn texture_scale() -> usize {
    scale_of(texture_block_bytes())
}

static STAGING: LazyLock<Mutex<Pool<Upload>>> = LazyLock::new(|| Mutex::new(Pool::sized(STAGING_KEPT, staging_block())));
/// Staging that stays with its texture ([`staging_apart`]).
static STAGING_LASTING: LazyLock<Mutex<Pool<Upload>>> = LazyLock::new(|| Mutex::new(Pool::sized(STAGING_KEPT, staging_block())));
static STAGING_GROWTH: Mutex<()> = Mutex::new(());
static STAGING_LASTING_GROWTH: Mutex<()> = Mutex::new(());

fn staging_pool(lasting: bool) -> (&'static Mutex<Pool<Upload>>, &'static Mutex<()>) {
    if lasting && staging_apart() { (&STAGING_LASTING, &STAGING_LASTING_GROWTH) } else { (&STAGING, &STAGING_GROWTH) }
}

fn grow_outside_for(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

/// `VICTORY_TEXTURE_GROW_OUTSIDE=0` restores inline growth under `TEXTURES`.
/// Default-on: driver heap creation, residency, and GPU mapping run outside
/// `TEXTURES`, serialized with `nudge_blocks` on `BUFFER_GROWTH[Texture]`.
fn texture_grow_outside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| grow_outside_for(std::env::var_os("VICTORY_TEXTURE_GROW_OUTSIDE").as_deref()))
}

/// `VICTORY_STAGING_GROW_OUTSIDE=0` restores inline growth under `STAGING` /
/// `STAGING_LASTING`. Default-on: upload buffer creation runs outside the
/// pool lock. No ahead worker or new reserve is introduced.
fn staging_grow_outside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| grow_outside_for(std::env::var_os("VICTORY_STAGING_GROW_OUTSIDE").as_deref()))
}

/// Blocks of the copies of title memory ([`copy_buffer`], [`card_buffer`]).
static MAPPED: LazyLock<Mutex<Pool<ID3D12Heap>>> = LazyLock::new(|| Mutex::new(Pool::sized(STAGING_KEPT * scale_of(copy_block()), copy_block())));
static CARD: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE));
/// Blocks of card memory the CPU maps (GPU upload heaps), for the windows of
/// title memory kept there ([`bar_buffer`], `VICTORY_BAR_POOL=1`).
static BAR: LazyLock<Mutex<Pool<ID3D12Heap>>> = LazyLock::new(|| Mutex::new(Pool::sized(SPARE * scale_of(bar_block()), bar_block())));

/// The block size of the pool of copies and windows in the PC's memory
/// (`VICTORY_COPY_BLOCK_MB`) and of the pool of windows in card memory the
/// CPU maps (`VICTORY_BAR_BLOCK_MB`): a power of two from 1 to 64 MiB, 64
/// (as before) for anything else or unset. Read once.
///
/// Where the bytes are: a window is a piece of a block, and a block goes
/// back to the system only when every piece of it has. Windows come and go
/// all through a run (5,000 let go in 150 s) beside many that stay (4,252
/// alive, 4,023 held by a list or slot), so a block of 64 MiB is nearly never
/// empty: the diagnostics run of 2/12 had 51 blocks (3,264 MB) for 1,796 MB
/// of windows in card memory the CPU maps, and run memon8 of 27/11 48 blocks
/// of PC memory with 1,271 MB of 3,072 MB free in holes, none empty. A block
/// of 8 MiB pins 8 MiB per surviving window, not 64, but the allocator cuts
/// from the smallest fitting hole and does not cluster by age, so how much
/// empties is unproven: the memory line of holes says. (The test
/// `lasting_staging_pieces_apart_keep_few_blocks` compares 64 MiB mixed with
/// 8 MiB with the long-lived pieces in a pool of their own: it shows what
/// keeping them apart gains, not the block size.)
///
/// A piece over half a block is not pooled: it is made on its own, as one
/// over 32 MiB was, before the pool lock is taken. The empty blocks kept,
/// and the blocks the worker of `VICTORY_BLOCKS_AHEAD` keeps ready, are
/// counted in the bytes they were at 64 MiB ([`scale_of`]); blocks are made
/// by `CreateHeap` with the pool's lock held (the ahead worker takes the
/// first blocks off it), so expect up to 64 / N times the creations of a
/// block-size N run, each cheaper only in the bytes zeroed, not in the call.
/// The bytes of the empty blocks kept are the same; the holes are what
/// changes. No title byte moves differently: only which heap a window's
/// buffer is placed in.
fn copy_block() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| block_for(crate::switch::parsed("VICTORY_COPY_BLOCK_MB"), BLOCK))
}

/// See [`copy_block`]: `VICTORY_BAR_BLOCK_MB`.
fn bar_block() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| block_for(crate::switch::parsed("VICTORY_BAR_BLOCK_MB"), BLOCK))
}

/// How many blocks of `size` bytes hold what a block of [`BLOCK`] does: what
/// the limits of empty blocks kept and made ahead, which count blocks of 64
/// MiB, are multiplied by for a pool of smaller ones.
fn scale_of(size: u64) -> usize {
    (BLOCK / size.clamp(1, BLOCK)) as usize
}

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// The block of each texture in one, by the texture's address.
static PLACED: Mutex<Option<std::collections::HashMap<usize, usize>>> = Mutex::new(None);

/// Called by [`reclaim`] when the last COM reference to a placed resource drops.
fn release_piece(piece: Piece, resource: usize, kind: Kind) {
    let after = crate::host::next_submission();
    match kind {
        Kind::Texture => {
            HELD.fetch_sub(piece.len, Ordering::Relaxed);
            if let Some(placed) = lock(&PLACED).as_mut() {
                placed.remove(&resource);
            }
            lock(&TEXTURES).give(piece, now(), after);
        }
        Kind::Mapped => lock(&MAPPED).give(piece, now(), after),
        Kind::Card => lock(&CARD).give(piece, now(), after),
        Kind::Bar => lock(&BAR).give(piece, now(), after),
    }
}

/// A placement failed before anyone could record or bind its resource.
/// Destroy it first, then return the piece through the failed-creation
/// rest path; no GPU submission can own the unpublished resource.
fn reject_unpublished<B: Clone, R>(pool: &Mutex<Pool<B>>, piece: Piece, resource: R) {
    drop(resource);
    pool.lock().unwrap_or_else(|e| e.into_inner()).give(piece, now(), ONLY_REST);
}

/// For each texture (by address) the bytes its block holds, so that textures
/// are let go from the emptiest blocks first and a block empties and goes
/// back to the system.
pub(crate) fn blocks_held(textures: &[usize]) -> Vec<u64> {
    let blocks: Vec<Option<usize>> = {
        let placed = lock(&PLACED);
        textures.iter().map(|t| placed.as_ref().and_then(|p| p.get(t).copied())).collect()
    };
    let pool = lock(&TEXTURES);
    blocks.into_iter().map(|b| b.map_or(0, |b| pool.held(b))).collect()
}

/// `VICTORY_POOL_RELOCATE=<percent>` (1 to 75; unset or 0: off, read once):
/// the bytes under which a block of textures counts as sparse. Textures cut
/// from a sparse block are made again in a fuller one
/// ([`crate::resource::relocate_from_sparse_blocks`]), and a new texture is
/// cut from a sparse block only when no fuller one has a range that fits it
/// (the same line, `Pool::avoid_below`), so that a sparse block empties and
/// goes back to the system. The holes of the blocks stood at 1.9 to 2.1 GB
/// in the census of runs vram2 and sweep1 with all but a few host copies
/// held by descriptor slots, which the sweep cannot let go.
pub(crate) fn relocate_line() -> u64 {
    static LINE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LINE.get_or_init(|| {
        let percent = crate::switch::parsed::<u64>("VICTORY_POOL_RELOCATE").unwrap_or(0).min(75);
        if percent > 0 {
            tracing::info!(percent, "textures in blocks under {percent} % full are made again in fuller ones (VICTORY_POOL_RELOCATE)");
        }
        texture_block_bytes() / 100 * percent
    })
}

/// Blocks of textures with something in them and under [`relocate_line`]
/// bytes, and the bytes they hold.
pub(crate) fn sparse_blocks() -> (usize, u64) {
    let line = relocate_line();
    if line == 0 {
        return (0, 0);
    }
    let textures = lock(&TEXTURES);
    textures
        .blocks
        .iter()
        .flatten()
        .filter(|b| b.held > 0 && b.held < line)
        .fold((0, 0), |(n, held), b| (n + 1, held + b.held))
}

/// The texture blocks' bytes, and of them the bytes taken: held by a texture,
/// or given back and resting (`allocator::REST`, or until no submission
/// can read them). A resting piece is not free space: no texture is cut from
/// it before it rests, so what is taken is what no new texture can have now
/// (`crate::texheap::bytes`, the drop rule of the card-only mip levels).
pub(crate) fn texture_bytes() -> [u64; 2] {
    let textures = lock(&TEXTURES);
    [textures.blocks() as u64 * texture_block_bytes(), HELD.load(Ordering::Relaxed) + textures.resting_bytes()]
}

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    (lock(&TEXTURES).blocks() as u64 * texture_block_bytes()).saturating_sub(HELD.load(Ordering::Relaxed))
}

/// A physical heap capacity snapshot, by pool in order: texture, staging,
/// lasting staging, mapped, card, BAR. Each row is [capacity, live pieces,
/// resting pieces, empty-block capacity]. None means the pool was busy;
/// these capacities are not additive with logical resource or DXGI counts.
pub(crate) fn audit_capacity() -> [Option<[u64; 4]>; 6] {
    fn one<B: Clone>(p: &Mutex<Pool<B>>) -> Option<[u64; 4]> {
        let p = p.try_lock().ok()?;
        Some([
            p.blocks() as u64 * p.size(),
            p.blocks.iter().flatten().map(|b| b.held).sum(),
            p.resting_bytes(),
            p.empty_blocks() as u64 * p.size(),
        ])
    }
    [one(&TEXTURES), one(&STAGING), one(&STAGING_LASTING), one(&MAPPED), one(&CARD), one(&BAR)]
}

/// Subset of empty texture capacity that has never supplied a placed resource.
pub(crate) fn virgin_texture_capacity() -> Option<u64> {
    TEXTURES.try_lock().ok().map(|p| p.virgin_blocks() as u64 * p.size())
}

/// For the memory line: blocks of textures and of staging buffers, in MiB;
/// the MiB textures hold in theirs, how many of theirs are empty, and the
/// MiB given back that rest.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 5] {
    let textures = lock(&TEXTURES);
    let empty = textures.empty_blocks() as u64;
    [
        textures.blocks() as u64 * (texture_block_bytes() >> 20),
        [&*STAGING, &*STAGING_LASTING]
            .iter()
            .map(|p| {
                let staging = lock(p);
                (staging.blocks() as u64 * staging.size()) >> 20
            })
            .sum(),
        HELD.load(Ordering::Relaxed) >> 20,
        empty,
        textures.resting_bytes() >> 20,
    ]
}

/// For the memory line: where the free bytes of the texture blocks lie, by
/// how full their block is (under a quarter, a half, three quarters, more)
/// as `[blocks, free MB]`, and the MB of free ranges under 1 MiB and the
/// largest free range in MiB.
#[cfg(feature = "diagnostics")]
pub(crate) fn holes() -> ([[u64; 2]; 4], u64, u64) {
    let textures = lock(&TEXTURES);
    let (mut by, mut small, mut largest) = ([[0u64; 2]; 4], 0u64, 0u64);
    for b in textures.blocks.iter().flatten() {
        let free: u64 = b.free.0.values().sum();
        let block = texture_block_bytes();
        if free == block {
            continue;
        }
        let i = ((block - free) * 4 / block).min(3) as usize;
        by[i][0] += 1;
        by[i][1] += free;
        for &size in b.free.0.values() {
            if size < 1 << 20 {
                small += size;
            }
            largest = largest.max(size);
        }
    }
    for c in &mut by {
        c[1] >>= 20;
    }
    (by, small >> 20, largest >> 20)
}

/// For the memory line, of the pool of copies and windows in the PC's memory
/// and of the pool in card memory the CPU maps (in that order): bytes of its
/// blocks in MB, the MB its pieces hold, the MB given back that rest, its
/// blocks, the empty ones, and the bytes of a block in MiB. The blocks less
/// what is held and rests are the holes (and the spare empty blocks): what
/// `VICTORY_COPY_BLOCK_MB` and `VICTORY_BAR_BLOCK_MB` cut.
#[cfg(feature = "diagnostics")]
pub(crate) fn copy_blocks() -> [[u64; 6]; 2] {
    let one = |pool: &Mutex<Pool<ID3D12Heap>>| {
        let pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        let held: u64 = pool.blocks.iter().flatten().map(|b| b.held).sum();
        [
            (pool.blocks() as u64 * pool.size()) >> 20,
            held >> 20,
            pool.resting_bytes() >> 20,
            pool.blocks() as u64,
            pool.empty_blocks() as u64,
            pool.size() >> 20,
        ]
    };
    [one(&MAPPED), one(&BAR)]
}

/// Part of a block of mapped upload memory, back in its pool when dropped.
pub(crate) struct StagingPiece(Piece, &'static Mutex<Pool<Upload>>);

impl Drop for StagingPiece {
    fn drop(&mut self) {
        lock(self.1).give(self.0, now(), ONLY_REST);
    }
}

/// Whether a staging piece the detiling is known to write whole may be
/// handed out as it is, its zeros left to the detiling or to a fill where
/// a copy from it is recorded (`VICTORY_STAGING_NO_ZERO=1`, off by
/// default; see `crate::texture::Staging::zero_if_unwritten`). Without it
/// every piece cut from a part of a block used before is zero-filled when
/// it is handed out, and the detiling then writes the same bytes again:
/// upload memory written twice per texture byte (46-75 MB a frame with the
/// title's ray tracing while the world streams in), on the thread that
/// makes the staging buffer and under the texture module's staging lock.
/// It saves thread time of the texture pass and bytes written, not frame
/// time: most passes stop at their time cap, so judge it by microseconds
/// per upload, not by the totals.
pub(crate) fn no_zero() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGING_NO_ZERO").is_some_and(|v| v == "1"))
}

/// `bytes` of upload memory: the buffer it lies in, where in that buffer,
/// its mapping, and whether the piece was used before. All zeros, unless
/// `leave` and it was used before ([`no_zero`]): then it holds what it held,
/// and the caller sees to every byte a copy reads from it. `None`: not
/// pooled. `lasting`: it stays with its texture, not only for one upload
/// ([`staging_apart`]).
pub(crate) fn staging(
    host: &crate::host::Host,
    bytes: u64,
    lasting: bool,
    leave: bool,
) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8, bool)> {
    if !on() {
        return None;
    }
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let (from, growth) = staging_pool(lasting);
    let block = staging_block();
    let spares = || staging_spares_for(
        crate::residency::pressured(),
        crate::residency::critical_commit(),
        SPARES.load(Ordering::Relaxed),
    );
    let make = || {
        // Only gate speculative bindless prefetch on staging-pool growth
        // headroom; table-bound textures and decoration bakes are sampled
        // immediately and would otherwise read uninitialized/reused VRAM.
        let speculative = crate::texture::PICKING.get().is_some() && !crate::texture::BAKING.get();
        if speculative && !crate::residency::allow_staging_growth(false) {
            return None;
        }
        let (buffer, data) = host.upload_buffer(block)?;
        crate::host::name(&buffer, || "staging of textures (a block)".into());
        Some(Upload(buffer, data))
    };
    let taken = if staging_grow_outside() {
        // Recheck free ranges after taking the per-pool growth gate and
        // again after creation. Only a still-needed block is published.
        take_buffer_outside(from, growth, bytes, 512, || (now(), fence_floor(), spares()), make)
    } else {
        lock(from).take(bytes, 512, now(), fence_floor(), spares(), make)
    }?;
    let owned = StagingPiece(taken.piece, from);
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { taken.memory.1.add(taken.piece.start as usize) };
    if taken.again && !leave {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, taken.memory.0, taken.piece.start, data, taken.again))
}

/// Whether eligible textures are placed at multiples of 4 KiB in their
/// block (`VICTORY_POOL_SMALL=0`: the host's default alignment).
///
/// Ported from Belobug/VIctory-Belobug-AMD c278f0d, where 64 KiB multiples
/// are the default: the two device losses of the night of 2026-11-25 with
/// the pool in that fork's report (runs steps-ab2 and start-3) faulted in
/// the same kind of texture: 256x256, block-compressed, 7 levels, placed at
/// a 4 KiB multiple that is no 64 KiB one (offsets 0x406000 and 0x3fe6000 of
/// their blocks), never used before, read by the card the moment its slot
/// was made; the descriptor's base of both lies 0xa000 into the piece, on a
/// 64 KiB multiple, and its first level of 32 KiB from there ends 0x2000
/// past the piece. Why the card faulted there is not proven; textures at
/// 64 KiB multiples have none of that, for some memory (at most 60 KiB a
/// small texture).
fn small_placement() -> bool {
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_POOL_SMALL") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_SMALL").is_none_or(|v| v != "0"))
}

/// The documented small-alignment test: mip zero occupies at most sixteen
/// near-square/cubic 4 KiB tiles. Array slices and lower mips do not count.
/// Unknown/packed formats retain the default alignment rather than probing
/// the device with an invalid 4 KiB request.
fn small_alignment(desc: &D3D12_RESOURCE_DESC) -> bool {
    if desc.Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN
        || desc.SampleDesc.Count != 1
        || desc.SampleDesc.Quality != 0
        || desc.Flags.0 & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) != 0
        || desc.Width == 0 || desc.Height == 0 || desc.DepthOrArraySize == 0
        || matches!(desc.Format.0, 68 | 69)
    {
        return false;
    }
    let Some((bytes, block)) = crate::resource::element(desc.Format.0 as u32) else { return false };
    if !matches!(bytes, 1 | 2 | 4 | 8 | 16) {
        return false;
    }
    let (axes, size) = match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D if block == 1 => (1u32, [desc.Width, 1, 1]),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => (2, [desc.Width.div_ceil(block), u64::from(desc.Height).div_ceil(block), 1]),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => (3, [desc.Width.div_ceil(block), u64::from(desc.Height).div_ceil(block), u64::from(desc.DepthOrArraySize)]),
        _ => return false,
    };
    // Distribute the power-of-two element count over the axes, widest first.
    let bits = 12 - bytes.ilog2();
    let tiles = (0..axes).fold(1u64, |tiles, axis| {
        let side = 1u64 << ((bits + axes - 1 - axis) / axes);
        tiles.saturating_mul(size[axis as usize].div_ceil(side))
    });
    tiles <= 16
}

/// The allocation query describes the native texture. Linear copy footprints
/// and vendor-specific descriptor bits do not establish its heap bounds.
#[cfg(any(feature = "diagnostics", test))]
fn allocation_in_piece(info: &D3D12_RESOURCE_ALLOCATION_INFO, piece: Piece, heap_bytes: u64) -> bool {
    info.SizeInBytes != 0 && info.SizeInBytes != u64::MAX
        && info.Alignment.is_power_of_two()
        && piece.start.is_multiple_of(info.Alignment)
        && info.SizeInBytes <= piece.len
        && piece.start.checked_add(piece.len).is_some_and(|end| end <= heap_bytes)
}

#[cfg(feature = "diagnostics")]
fn check_placement(heap: &ID3D12Heap, piece: Piece, info: &D3D12_RESOURCE_ALLOCATION_INFO) -> bool {
    // SAFETY: the pool owns this live heap.
    let bytes = unsafe { heap.GetDesc() }.SizeInBytes;
    let fits = allocation_in_piece(info, piece, bytes);
    if !fits {
        tracing::error!(
            piece_start = format_args!("{:#x}", piece.start),
            piece_len = format_args!("{:#x}", piece.len),
            allocation_bytes = format_args!("{:#x}", info.SizeInBytes),
            alignment = info.Alignment,
            heap_bytes = bytes,
            id = "E-GPU-POOL-PLACEMENT-INVALID",
            "texture allocation does not fit its aligned piece and heap"
        );
    }
    fits
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

// `VICTORY_TEXTURE_RECENT_SHARDS=0` disables sharding (on by default, read once): the
// producer and every reader of a pointer share one of 32 independent
// queues. No approximate membership or eviction of unexpired records.
const RECENT_SHARDS: usize = 32;
static SHARDED_RECENT: [Mutex<VecDeque<(usize, u64)>>; RECENT_SHARDS] =
    [const { Mutex::new(VecDeque::new()) }; RECENT_SHARDS];

fn recent_shards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_RECENT_SHARDS").is_none_or(|v| v != "0"))
}

fn recent_shard(raw: usize) -> usize {
    ((raw >> 4) ^ (raw >> 12)) & (RECENT_SHARDS - 1)
}

fn note_recent(recent: &mut VecDeque<(usize, u64)>, raw: usize, now: u64) {
    while recent.front().is_some_and(|r| r.1 + 1000 < now) {
        recent.pop_front();
    }
    recent.push_back((raw, now));
}

fn is_recent(recent: &VecDeque<(usize, u64)>, raw: usize, since: u64) -> bool {
    recent.iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    if recent_shards() {
        let recent = lock(&SHARDED_RECENT[recent_shard(raw)]);
        return is_recent(&recent, raw, now().saturating_sub(1000));
    }
    let since = now().saturating_sub(1000);
    is_recent(&lock(&RECENT), raw, since)
}

fn made_now(texture: &ID3D12Resource) {
    let raw = texture.as_raw() as usize;
    if recent_shards() {
        let mut recent = lock(&SHARDED_RECENT[recent_shard(raw)]);
        // Take the time under the same lock as insertion so concurrent
        // makers cannot put timestamps in the wrong order in this shard.
        note_recent(&mut recent, raw, now());
    } else {
        let now = now();
        note_recent(&mut lock(&RECENT), raw, now);
    }
    if !crate::descriptor::host::show_new_later() {
        return;
    }
    let begun = crate::host::submissions().0;
    NEWEST_BEGUN.fetch_max(begun, Ordering::Relaxed);
    let mut unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    let finished = crate::host::submissions().1;
    // Those every submission begun before them has left behind are no
    // one's concern any more (and a raw pointer may come again).
    unseen.retain(|_, b| *b > finished);
    unseen.insert(raw, begun);
}

/// Pooled textures made while submissions begun before them may still run:
/// the submissions begun when each was made (with
/// `crate::descriptor::host::show_new_later` only). Ported from
/// Belobug/VIctory-Belobug-AMD 4cd2d13.
static UNSEEN: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, u64>>> = std::sync::LazyLock::new(Default::default);
/// The newest of those numbers (nothing to look up once it has finished).
static NEWEST_BEGUN: AtomicU64 = AtomicU64::new(0);

/// Whether a texture was made in a block while a submission begun before
/// it may still run ([`begun_before`]).
fn any_unseen() -> bool {
    NEWEST_BEGUN.load(Ordering::Relaxed) > crate::host::submissions().1
}

/// The submissions begun when `texture` was made in a block, if one of
/// those may still be on the card: lists already sent then must not find it
/// in a slot they read by index (`crate::descriptor::host::show_new_later`).
/// Every device loss with the pool in the report of
/// Belobug/VIctory-Belobug-AMD (runs n08, n11, n15, steps-ab2, start-3 and a
/// user's play-1125-2107) was a page fault at the first byte of a texture
/// made that very millisecond, its title slot changed "at once" while lists
/// sent before it read that slot by index.
pub(crate) fn begun_before(texture: &ID3D12Resource) -> Option<u64> {
    if !any_unseen() {
        return None;
    }
    let finished = crate::host::submissions().1;
    let raw = texture.as_raw() as usize;
    let unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    unseen.get(&raw).copied().filter(|&begun| begun > finished)
}

/// Makes `texture` give `piece` back when the last reference to it goes.
/// The caller owns the resource throughout, including the accounting.
fn give_back_with(texture: &ID3D12Resource, piece: Piece) -> bool {
    if !reclaim::attach(texture, piece, Kind::Texture) {
        return false;
    }
    let at = texture.as_raw() as usize;
    HELD.fetch_add(piece.len, Ordering::Relaxed);
    lock(&PLACED).get_or_insert_with(Default::default).insert(at, piece.block);
    true
}

thread_local! {
    /// The textures this thread makes now may not make blocks ([`only_holes`]).
    static IN_HOLES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// One was not made for that: no free range fitted it.
    static NO_HOLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Textures not made for want of a free range while blocks could not be
/// made ([`only_holes`]), since the start.
pub(crate) static NO_HOLE_FOR: AtomicU64 = AtomicU64::new(0);

/// Textures this thread makes are cut only from the free ranges of the blocks
/// there are while `only` is true (no new block).
pub(crate) fn only_holes(only: bool) {
    IN_HOLES.set(only);
}

/// Ends [`only_holes`] for the thread when dropped.
pub(crate) struct OnlyHoles;

impl Drop for OnlyHoles {
    fn drop(&mut self) {
        IN_HOLES.set(false);
        NO_HOLE.set(false);
    }
}

/// Whether a texture just asked for was not made for want of a free range
/// ([`only_holes`]); asking clears it.
pub(crate) fn no_hole() -> bool {
    NO_HOLE.replace(false)
}

/// The same without clearing.
pub(crate) fn no_hole_now() -> bool {
    NO_HOLE.get()
}

/// A block of memory for textures, resident and mapped when this returns.
fn texture_block(device: &ID3D12Device) -> Option<ID3D12Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: texture_block_bytes(),
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    let _call = crate::freeze::call("CreateHeap (a block of texture memory)", desc.SizeInBytes);
    // SAFETY: plain creation.
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, id = "E-GPU-POOL-BLOCK-TEXTURE-MEMORY", "no block of texture memory");
    }
    if let Some(h) = &heap
        && let Err(e) = crate::host::resident(device, h).and_then(|()| crate::host::mapped(device))
    {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, id = "E-GPU-POOL-BLOCK-TEXTURE-MEMORY-RESIDENT", "a block of texture memory is not resident");
        return None;
    }
    heap
}

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused, or no free range fits it while
/// blocks may not be made ([`only_holes`]).
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    // SAFETY: the caller supplies the live resource description required by texture_in.
    unsafe { texture_in(device, desc, state, None) }
}

/// The caller owns the source COM resource for the whole allocation, so its
/// block index cannot be recycled. No fallback to a new heap is allowed.
pub(crate) fn texture_fuller(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, source: &ID3D12Resource, limit: u64) -> Option<ID3D12Resource> {
    let from = *lock(&PLACED).as_ref()?.get(&(source.as_raw() as usize))?;
    // SAFETY: live description provided by the mip texture's constructor.
    unsafe { texture_in(device, desc, D3D12_RESOURCE_STATE_COPY_DEST, Some((from, limit))) }
}

unsafe fn texture_in(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    fuller: Option<(usize, u64)>,
) -> Option<ID3D12Resource> {
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = if small_placement() && small_alignment(&d) {
        u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT)
    } else {
        0
    };
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if d.Alignment != 0 && (info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment) {
        d.Alignment = 0;
        // SAFETY: live device; plain allocation-info query with default alignment.
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    let grow = fuller.is_none() && !IN_HOLES.get();
    let ripe = ripe_now();
    let avoid_below = relocate_line();
    // With `VICTORY_WAIT_RESIDENT=2` the blocks kept empty ahead are made
    // by the worker of [`blocks_ahead`], resident and mapped before they
    // join the pool. Under host pressure that worker's target is zero:
    // likewise do not grow the optional reserve inline, even while the
    // pool is allowed to keep two existing spares. Demand cuts and their
    // normal growth retain the same size, age and retirement rules.
    let ahead_apart = crate::host::resident_for_slots_only()
        || crate::residency::pressured() || crate::residency::critical_commit()
        || TEXTURE_VRAM_TIGHT.load(Ordering::Relaxed);
    let (taken, ahead_wanted) = if let Some((from, limit)) = fuller {
        if info.SizeInBytes > limit { return None; }
        let mut pool = lock(&TEXTURES);
        pool.avoid_below = avoid_below;
        pool.ahead_apart = ahead_apart;
        (pool.take_fuller(from, info.SizeInBytes, info.Alignment.max(1), ripe), false)
    } else if grow && texture_grow_outside() {
        take_texture_outside(
            &TEXTURES,
            &BUFFER_GROWTH[BufferKind::Texture.index()],
            info.SizeInBytes,
            info.Alignment.max(1),
            avoid_below,
            ahead_apart,
            ripe,
            || (now(), fence_floor(), SPARES.load(Ordering::Relaxed) * texture_scale()),
            || texture_block(device),
        )
    } else {
        let mut pool = lock(&TEXTURES);
        pool.avoid_below = avoid_below;
        pool.ahead_apart = ahead_apart;
        let taken = pool.take_ripe(
            info.SizeInBytes,
            info.Alignment.max(1),
            now(),
            fence_floor(),
            SPARES.load(Ordering::Relaxed) * texture_scale(),
            ripe,
            grow,
            || texture_block(device),
        );
        let ahead_wanted = pool.ahead_apart && grow && pool.empty_blocks() < ripe.ahead;
        (taken, ahead_wanted)
    };
    if ahead_wanted {
        nudge_blocks(device, BufferKind::Texture);
    }
    let Some(taken) = taken else {
        if fuller.is_none() && !grow && info.SizeInBytes <= ripe.most(texture_block_bytes()) {
            NO_HOLE.set(true);
            NO_HOLE_FOR.fetch_add(1, Ordering::Relaxed);
        }
        return None;
    };
    if taken.unripe {
        let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
        }
    }
    let (piece, heap) = (taken.piece, taken.memory);
    #[cfg(feature = "diagnostics")]
    let again = taken.again;
    #[cfg(feature = "diagnostics")]
    if !check_placement(&heap, piece, &info) {
        lock(&TEXTURES).give(piece, now(), ONLY_REST);
        return None;
    }
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            if !give_back_with(&made, piece) {
                reject_unpublished(&TEXTURES, piece, made);
                return None;
            }
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                crate::book::block(&heap, &made, piece.start, texture_block_bytes());
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        (_, made) => {
            reject_unpublished(&TEXTURES, piece, made);
            None
        }
    }
}

/// Whether copies of title memory are cut from blocks ([`copy_buffer`],
/// [`card_buffer`]): `VICTORY_BUFFER_POOL=1`; off by default, on in unit tests.
fn buffers_on() -> bool {
    cfg!(test) || (crate::toggled_off!("VICTORY_BUFFER_POOL") && !crate::residency::small_host_ram())
}

/// Pool kind of blocks made ahead by the worker of [`blocks_ahead`]: the two
/// buffer pools of placed buffers and, with `VICTORY_WAIT_RESIDENT=2`, the
/// pool of textures.
#[derive(Clone, Copy)]
enum BufferKind {
    Mapped,
    Card,
    Texture,
    /// Card memory the CPU maps ([`bar_buffer`]); made ahead by the worker once the pools of copies have started it.
    Bar,
}

impl BufferKind {
    fn pool(self) -> &'static Mutex<Pool<ID3D12Heap>> {
        match self {
            BufferKind::Mapped => &MAPPED,
            BufferKind::Card => &CARD,
            BufferKind::Texture => &TEXTURES,
            BufferKind::Bar => &BAR,
        }
    }

    /// The bytes of one block of this kind.
    fn block_size(self) -> u64 {
        match self {
            BufferKind::Mapped => copy_block(),
            BufferKind::Bar => bar_block(),
            BufferKind::Texture => texture_block_bytes(),
            _ => BLOCK,
        }
    }

    fn index(self) -> usize {
        match self {
            BufferKind::Mapped => 0,
            BufferKind::Card => 1,
            BufferKind::Texture => 2,
            BufferKind::Bar => 3,
        }
    }

    fn reclaim_kind(self) -> Kind {
        match self {
            BufferKind::Mapped => Kind::Mapped,
            BufferKind::Card => Kind::Card,
            BufferKind::Texture => Kind::Texture,
            BufferKind::Bar => Kind::Bar,
        }
    }

    /// A block of this kind, resident and mapped when this returns.
    fn block(self, device: &ID3D12Device) -> Option<ID3D12Heap> {
        match self {
            BufferKind::Texture => texture_block(device),
            _ => buffer_block(device, self.heap_properties(), self.block_size()),
        }
    }

    /// How many empty blocks the worker keeps in the pool now.
    fn target(self) -> usize {
        match self {
            BufferKind::Texture => texture_ahead_target_for(
                ahead(),
                SPARES.load(Ordering::Relaxed),
                crate::residency::pressured() || TEXTURE_VRAM_TIGHT.load(Ordering::Relaxed),
                crate::residency::critical_commit(),
            ) * texture_scale(),
            _ => ahead_target() * scale_of(self.block_size()),
        }
    }

    fn heap_properties(self) -> D3D12_HEAP_PROPERTIES {
        match self {
            BufferKind::Texture => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            BufferKind::Mapped => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            BufferKind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            BufferKind::Bar => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        }
    }
}

/// Counters for pooled buffer blocks.
struct BufferCounts {
    blocks_made: AtomicU64,
    pieces_cut: AtomicU64,
}

static BUFFER_COUNTS: BufferCounts = BufferCounts {
    blocks_made: AtomicU64::new(0),
    pieces_cut: AtomicU64::new(0),
};

/// A block of `properties` for buffers, resident and mapped.
fn buffer_block(device: &ID3D12Device, properties: D3D12_HEAP_PROPERTIES, size: u64) -> Option<ID3D12Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: properties,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    let _call = crate::freeze::call("CreateHeap (a block of buffer memory)", desc.SizeInBytes);
    // SAFETY: plain creation.
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, id = "E-GPU-POOL-BLOCK-BUFFER-MEMORY", "no block of buffer memory");
        return None;
    }
    let heap = heap?;
    if let Err(e) = crate::host::resident(device, &heap).and_then(|()| crate::host::mapped(device)) {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, id = "E-GPU-POOL-BLOCK-BUFFER-MEMORY-RESIDENT", "a block of buffer memory is not resident");
        return None;
    }
    // This is the physical backing heap, not a placed buffer inside it.
    if let Some(priority) = crate::residency::for_buffer_heap_properties(&properties) {
        crate::residency::set_heap(device, &heap, priority);
    }
    let n = BUFFER_COUNTS.blocks_made.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(
        "a block of {} MiB for copies of title memory (VICTORY_BUFFER_POOL=1), {:?}: {n} made since the start, {} pieces cut",
        size >> 20,
        properties.Type,
        BUFFER_COUNTS.pieces_cut.load(Ordering::Relaxed)
    );
    Some(heap)
}

/// `VICTORY_BLOCKS_AHEAD=<n>` (1 to 2; unset or 0: off, read once): a worker
/// thread keeps `n` empty blocks in each of the buffer pools ([`copy_buffer`],
/// [`card_buffer`]), made, made resident and mapped on its own thread ahead
/// of need, and the hash buffers of copies in the card's memory are cut from
/// the card pool (as `VICTORY_UAV_POOL=1` does). Off, a pool with no room
/// makes its next block on the thread that asked, victory-submit, in
/// `MakeResident` and the wait for the card to map it (50 to 300 ms a block
/// while loading), and each hash buffer is a committed buffer of its own that
/// pays the same. The first world frame of a long freeze made 79 of them in
/// one frame. Not run in the game yet. Two is the most: the pools keep no
/// more empty blocks than `SPARE` and let the rest go.
///
/// With `VICTORY_WAIT_RESIDENT=2` it is at least 1, and the worker keeps the
/// pool of textures stocked too (up to `VICTORY_RIPE_BLOCKS`), so that the
/// wait for new memory that a descriptor slot may show is the worker's.
pub(crate) fn blocks_ahead() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let n = crate::switch::parsed::<usize>("VICTORY_BLOCKS_AHEAD").unwrap_or(0).min(SPARE);
        if crate::host::resident_for_slots_only() { n.max(1) } else { n }
    })
}

/// Whether a request for blocks of a pool is already with the worker.
static WANTED: [std::sync::atomic::AtomicBool; 4] = [const { std::sync::atomic::AtomicBool::new(false) }; 4];

/// Per pool, the millisecond (since the first nudge) before which the worker
/// does not try again after a block failed to be made, as the normal path
/// waits after a failed growth.
static AHEAD_NOT_BEFORE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn ahead_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// How many empty blocks the worker keeps in the pool of `kind` now: the
/// same limits `room` gives the pool, and none when the card or the commit is
/// tight, so that the worker never makes a block the next tick lets go.
fn ahead_target() -> usize {
    if crate::residency::critical_commit() || crate::residency::pressured() {
        return 0;
    }
    blocks_ahead().min(SPARES.load(Ordering::Relaxed))
}

static AHEAD_WORKER: Mutex<Option<std::sync::mpsc::Sender<(BufferKind, ID3D12Device)>>> = Mutex::new(None);

/// `VICTORY_BUFFER_GROW_OUTSIDE=0` restores inline growth under `MAPPED`,
/// `CARD`, and `BAR`. Default-on: only growth misses take this second gate;
/// driver allocation/residency/mapping happens without the pool's ownership
/// lock. Ahead and demand share the gate, so concurrent misses cannot allocate
/// duplicate blocks while reusable pieces are available. Existing range
/// selection, piece retirement and zeroing stay unchanged.
fn buffer_grow_outside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| grow_outside_for(std::env::var_os("VICTORY_BUFFER_GROW_OUTSIDE").as_deref()))
}

static BUFFER_GROWTH: [Mutex<()>; 4] = [const { Mutex::new(()) }; 4];

/// Outside-lock growth for `TEXTURES`: preserves `Ripe` admission, age
/// (`made = ripe.started`), `avoid_below`, `growth_failed` 500 ms backoff,
/// `taken.unripe` reporting, and ahead-reserve creation (`!ahead_apart`)
/// without holding the pool mutex across driver heap creation.
/// Returns `(taken, ahead_wanted)` where `ahead_wanted` tells `texture_in`
/// to nudge the background ahead worker when `ahead_apart` is true.
#[allow(clippy::too_many_arguments)]
fn take_texture_outside<B: Clone>(
    pool: &Mutex<Pool<B>>,
    growth: &Mutex<()>,
    len: u64,
    align: u64,
    avoid_below: u64,
    ahead_apart: bool,
    ripe: Ripe,
    limits: impl Fn() -> (u64, u64, usize),
    mut make: impl FnMut() -> Option<B>,
) -> (Option<allocator::Taken<B>>, bool) {
    let ahead_target = |held: &Pool<B>, spares: usize| -> usize {
        if ripe.ahead > 0 && spares != 0 && !ahead_apart {
            ripe.ahead.min(spares).min(held.most())
        } else {
            0
        }
    };
    let try_take = |held: &mut Pool<B>| {
        held.avoid_below = avoid_below;
        held.ahead_apart = ahead_apart;
        let (now, buried, spares) = limits();
        let taken = held.take_ripe(len, align, now, buried, spares, ripe, false, || unreachable!("no inline growth"));
        (taken, now, spares)
    };
    let mut taken = {
        let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
        held.avoid_below = avoid_below;
        held.ahead_apart = ahead_apart;
        if len == 0 || len > ripe.most(held.size()) {
            let ahead_wanted = ahead_apart && held.empty_blocks() < ripe.ahead;
            return (None, ahead_wanted);
        }
        let (taken, now, spares) = try_take(&mut held);
        if let Some(piece) = taken {
            let target = ahead_target(&held, spares);
            if target == 0 || held.empty_blocks() >= target || !held.growth_allowed(now) {
                let ahead_wanted = ahead_apart && held.empty_blocks() < ripe.ahead;
                return (Some(piece), ahead_wanted);
            }
            Some(piece)
        } else {
            None
        }
    };
    // Acquire the per-pool growth mutex only when no pool mutex is held.
    let _growth = growth.lock().unwrap_or_else(|e| e.into_inner());
    let mut ahead_checked = false;
    if taken.is_none() {
        let (recheck, allowed, ahead_wanted) = {
            let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
            let (recheck, now, _) = try_take(&mut held);
            let allowed = recheck.is_none() && held.growth_allowed(now);
            let ahead_wanted = ahead_apart && held.empty_blocks() < ripe.ahead;
            (recheck, allowed, ahead_wanted)
        };
        if let Some(piece) = recheck {
            taken = Some(piece);
        } else if !allowed {
            return (None, ahead_wanted);
        } else {
            let mut made = make();
            let (got, ahead_wanted) = {
                let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
                let (retry, now, spares) = try_take(&mut held);
                if made.is_none() {
                    held.growth_failed(now);
                }
                let got = if let Some(piece) = retry {
                    if let Some(memory) = made.take() {
                        let target = ahead_target(&held, spares);
                        if target > 0 {
                            made = held.add_ahead(memory, ripe.started, now, target);
                            ahead_checked = true;
                        } else {
                            made = Some(memory);
                        }
                    }
                    Some(piece)
                } else if let Some(memory) = made.take() {
                    held.add(memory, ripe.started, now);
                    try_take(&mut held).0
                } else {
                    None
                };
                let ahead_wanted = ahead_apart && held.empty_blocks() < ripe.ahead;
                (got, ahead_wanted)
            };
            // Drop any unused allocation outside the pool mutex.
            drop(made);
            if got.is_none() {
                return (None, ahead_wanted);
            }
            taken = got;
        }
    }
    // When `ahead_apart` is false and an ahead reserve block is needed,
    // create that second block outside the pool lock under the same growth
    // mutex and publish it with `add_ahead`.
    if !ahead_apart && !ahead_checked {
        let need_ahead = {
            let held = pool.lock().unwrap_or_else(|e| e.into_inner());
            let (now, _, spares) = limits();
            let target = ahead_target(&held, spares);
            target > 0 && held.empty_blocks() < target && held.growth_allowed(now)
        };
        if need_ahead {
            let memory = make();
            let unused = {
                let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
                let (now, _, spares) = limits();
                let target = ahead_target(&held, spares);
                match memory {
                    Some(memory) => held.add_ahead(memory, ripe.started, now, target),
                    None => {
                        held.growth_failed(now);
                        None
                    }
                }
            };
            drop(unused);
        }
    }
    let ahead_wanted = ahead_apart && pool.lock().unwrap_or_else(|e| e.into_inner()).empty_blocks() < ripe.ahead;
    (taken, ahead_wanted)
}

/// The same allocator as the inline path, but `make` runs outside the
/// allocator lock. A successful driver allocation is unpublished until a
/// recheck finds that no existing range can satisfy the request. In that
/// case the new heap is installed and a real piece reserved atomically.
fn take_buffer_outside<B: Clone>(
    pool: &Mutex<Pool<B>>, growth: &Mutex<()>, len: u64, align: u64,
    limits: impl Fn() -> (u64, u64, usize), make: impl FnOnce() -> Option<B>,
) -> Option<allocator::Taken<B>> {
    let take = |pool: &mut Pool<B>| {
        let (now, buried, spares) = limits();
        pool.take_ripe(len, align, now, buried, spares, Ripe::ALL, false, || unreachable!("no inline growth"))
    };
    {
        let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
        // Match take_ripe's Ripe::ALL admission before any driver call.
        if len == 0 || len > Ripe::ALL.most(held.size()) { return None; }
        if let Some(piece) = take(&mut held) { return Some(piece); }
    }
    let _growth = growth.lock().unwrap_or_else(|e| e.into_inner());
    {
        let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(piece) = take(&mut held) { return Some(piece); }
        if !held.growth_allowed(limits().0) { return None; }
    }
    let mut made = make();
    let taken = {
        let mut held = pool.lock().unwrap_or_else(|e| e.into_inner());
        if made.is_none() { held.growth_failed(limits().0); }
        if let Some(piece) = take(&mut held) {
            Some(piece)
        } else if let Some(memory) = made.take() {
            held.add(memory, 0, limits().0);
            take(&mut held)
        } else {
            None
        }
    };
    // The unused allocation has never been published. Release it without
    // the ownership lock; all live pieces keep their original heap/index.
    drop(made);
    taken
}

/// Asks the worker of [`blocks_ahead`] to top up the pool of `kind`, once
/// until it has done so. Any thread; never waits for the card.
fn nudge_blocks(device: &ID3D12Device, kind: BufferKind) {
    if blocks_ahead() == 0
        || ahead_ms() < AHEAD_NOT_BEFORE[kind.index()].load(Ordering::Relaxed)
        || kind.target() == 0
        || WANTED[kind.index()].swap(true, Ordering::AcqRel)
    {
        return;
    }
    let mut worker = AHEAD_WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if worker.is_none() {
        let (tx, rx) = std::sync::mpsc::channel::<(BufferKind, ID3D12Device)>();
        let spawned = std::thread::Builder::new().name("victory-blocks-ahead".into()).spawn(move || {
            crate::host::waits_off_path();
            for (kind, device) in rx {
                while lock(kind.pool()).empty_blocks() < kind.target() {
                    // Serialize demand misses and ahead-block creation on the
                    // same per-pool growth mutex when outside-lock growth is on.
                    let grow_outside = match kind {
                        BufferKind::Texture => texture_grow_outside(),
                        _ => buffer_grow_outside(),
                    };
                    let _growth = if grow_outside {
                        Some(BUFFER_GROWTH[kind.index()].lock().unwrap_or_else(|e| e.into_inner()))
                    } else { None };
                    if lock(kind.pool()).empty_blocks() >= kind.target() { break; }
                    // A block of textures counts from the submission before
                    // it was made, as one made by a call does ([`texture`]).
                    let started = crate::host::submissions().0;
                    let Some(heap) = kind.block(&device) else {
                        AHEAD_NOT_BEFORE[kind.index()].store(ahead_ms() + 500, Ordering::Relaxed);
                        break;
                    };
                    let made = if matches!(kind, BufferKind::Texture) { started } else { crate::host::submissions().0 };
                    let unused = {
                        let mut pool = lock(kind.pool());
                        pool.add_ahead(heap, made, now(), kind.target())
                    };
                    // Pressure can change during the driver call. Release
                    // the unneeded block outside the pool lock.
                    drop(unused);
                }
                WANTED[kind.index()].store(false, Ordering::Release);
            }
        });
        if spawned.is_err() {
            WANTED[kind.index()].store(false, Ordering::Release);
            return;
        }
        *worker = Some(tx);
    }
    if let Some(tx) = worker.as_ref()
        && tx.send((kind, device.clone())).is_err()
    {
        WANTED[kind.index()].store(false, Ordering::Release);
    }
}

fn placed_buffer(device: &ID3D12Device, size: u64, kind: BufferKind) -> Option<(ID3D12Resource, bool)> {
    // (The pool of card memory the CPU maps has a switch of its own.)
    if !matches!(kind, BufferKind::Bar) && !buffers_on() {
        return None;
    }
    const ALIGN: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
    let len = size.max(1).checked_next_multiple_of(ALIGN)?;
    if blocks_ahead() > 0 && !matches!(kind, BufferKind::Bar) {
        // The first piece of either pool fills both, before the world needs them.
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            nudge_blocks(device, BufferKind::Mapped);
            nudge_blocks(device, BufferKind::Card);
        });
    }
    let pool = kind.pool();
    let properties = kind.heap_properties();
    let make = || {
        crate::slowmake::timed(crate::slowmake::BLOCK_MADE, || buffer_block(device, properties, kind.block_size()))
    };
    let (taken, empty) = if buffer_grow_outside() {
        let taken = take_buffer_outside(pool, &BUFFER_GROWTH[kind.index()], len, ALIGN,
            || (now(), fence_floor(), buffer_spares_for(kind)), make);
        let empty = if blocks_ahead() > 0 { lock(pool).empty_blocks() } else { usize::MAX };
        (taken, empty)
    } else {
        let mut held = crate::slowmake::timed(crate::slowmake::POOL_LOCK, || lock(pool));
        let taken = held.take(len, ALIGN, now(), fence_floor(), buffer_spares_for(kind), make);
        let empty = if blocks_ahead() > 0 { held.empty_blocks() } else { usize::MAX };
        (taken, empty)
    };
    if empty < blocks_ahead() * scale_of(kind.block_size()) {
        nudge_blocks(device, kind);
    }
    let taken = taken?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of it is taken.
    let result = unsafe {
        device.CreatePlacedResource(&taken.memory, taken.piece.start, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    match (result, made) {
        (Ok(()), Some(made)) => {
            if !reclaim::attach(&made, taken.piece, kind.reclaim_kind()) {
                reject_unpublished(pool, taken.piece, made);
                return None;
            }
            BUFFER_COUNTS.pieces_cut.fetch_add(1, Ordering::Relaxed);
            Some((made, taken.again))
        }
        (_, made) => {
            reject_unpublished(pool, taken.piece, made);
            None
        }
    }
}

/// A buffer of `size` bytes in the PC's memory that the CPU maps (write
/// back) and shaders read and write, all zeros, cut from a block ([`buffers_on`]).
pub(crate) fn copy_buffer(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    // Over half a block: not pooled, so not worth the pool's lock.
    if size > copy_block() / 2 {
        return None;
    }
    let (buffer, again) = placed_buffer(device, size, BufferKind::Mapped)?;
    let mut data = std::ptr::null_mut();
    // SAFETY: a buffer the CPU may map; dropped (its piece back) if not.
    unsafe { buffer.Map(0, None, Some(&mut data)) }.ok()?;
    crate::memcensus::mapped_buffer("copies of title memory, PC (pool)", std::panic::Location::caller(), data.cast(), size, &buffer);
    if again {
        // SAFETY: the piece is ours alone, `size` bytes of it mapped.
        unsafe { std::ptr::write_bytes(data.cast::<u8>(), 0, size as usize) };
    }
    Some((buffer, data.cast()))
}

/// Whether the windows of title memory kept in card memory the CPU maps are
/// cut from blocks of 64 MiB, or `VICTORY_BAR_BLOCK_MB` ([`bar_buffer`]): `VICTORY_BAR_POOL=1`, off by
/// default, live with `VICTORY_AB`.
///
/// Where the bytes are: such a window is a committed buffer in a GPU upload
/// heap, and the driver cuts buffers under a few MiB from blocks of 32 MiB
/// of its own that it commits in PC memory too (the memory map's
/// write-combined blocks: the driver charges commit for every byte it puts
/// in the card's memory, probe outside the layer, 1 byte for 1 byte for
/// committed buffers and placed heaps alike). A block goes back only when
/// all its buffers have, and what is let go is kept in part: a churn of
/// 6,000 windows of 0.25 to 4 MiB with 900 MB alive left 1,326 MB committed
/// (1.47 times what lived; gm2 had 3,543 MB committed for 2,270 MB of
/// windows), and the same churn cut from our own blocks 1,027 MB (1.14
/// times), the card's own memory 126 MB more (970 against 1,096 MB: the
/// holes of our blocks are in the card, the driver's kept part is only
/// PC commit). It trades card memory for commit.
fn bar_pool() -> bool {
    crate::asked_for!("VICTORY_BAR_POOL")
}

/// A buffer of `size` bytes in card memory the CPU maps (written by the CPU,
/// read and written by shaders), cut from a block, or `None` for the caller
/// to make its own (the pool is off, the buffer is over half a block, no
/// block could be made). All zeros: a piece used before is cleared here, over
/// the bus.
pub(crate) fn bar_buffer(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if !bar_pool() || size > bar_block() / 2 {
        return None;
    }
    let (buffer, again) = placed_buffer(device, size, BufferKind::Bar)?;
    let mut data = std::ptr::null_mut();
    // SAFETY: a buffer the CPU may map; dropped (its piece back) if not.
    unsafe { buffer.Map(0, None, Some(&mut data)) }.ok()?;
    if again {
        // SAFETY: the piece is ours alone, `size` bytes of it mapped. Written
        // only, never read: a read of this mapping crosses the bus a few
        // bytes at a time.
        unsafe { std::ptr::write_bytes(data.cast::<u8>(), 0, size as usize) };
    }
    Some((buffer, data.cast()))
}

/// A buffer of `size` bytes in the card's own memory that shaders read and
/// write, cut from a block ([`buffers_on`]), and whether its memory was used
/// before.
pub(crate) fn card_buffer(device: &ID3D12Device, size: u64) -> Option<(ID3D12Resource, bool)> {
    placed_buffer(device, size, BufferKind::Card)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grow_outside_switches_default_on_with_zero_opt_out() {
        use std::ffi::OsStr;
        assert!(grow_outside_for(None));
        assert!(grow_outside_for(Some(OsStr::new("1"))));
        assert!(grow_outside_for(Some(OsStr::new("true"))));
        assert!(!grow_outside_for(Some(OsStr::new("0"))));
        assert!(texture_grow_outside());
        assert!(staging_grow_outside());
        assert!(buffer_grow_outside());
    }

    #[test]
    fn texture_outside_growth_keeps_pool_unlocked_and_preserves_ripe_and_ahead() {
        use std::sync::{Arc, mpsc::channel};
        use std::time::Duration;
        let pool = Arc::new(Mutex::new(Pool::<u32>::sized(4, 1024)));
        let growth = Arc::new(Mutex::new(()));
        let ripe = Ripe { started: 10, finished: 5, ahead: 1 };
        let (started, running) = channel();
        let (release, blocked) = channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let (p, g, c) = (pool.clone(), growth.clone(), calls.clone());
        let worker = std::thread::spawn(move || {
            take_texture_outside(&p, &g, 1024, 64, 0, false, ripe, || (1000, u64::MAX, 4), || {
                let n = c.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 {
                    started.send(()).unwrap();
                    blocked.recv().unwrap();
                }
                Some(n as u32)
            })
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        // Pool mutex must stay unlocked during driver heap creation so
        // concurrent frees, occupancy queries, and hits never stall.
        {
            let held = pool.try_lock().expect("TEXTURES must not be held during block creation");
            assert_eq!(held.blocks(), 0);
        }
        release.send(()).unwrap();
        let (taken, ahead_wanted) = worker.join().unwrap();
        let taken = taken.expect("full-block piece admitted when ripe.ahead > 0");
        assert!(!ahead_wanted);
        assert!(taken.unripe, "piece from newly made block with started > finished must report unripe");
        assert_eq!(calls.load(Ordering::Relaxed), 2, "demand block plus one ahead reserve block");
        let held = pool.lock().unwrap();
        assert_eq!(held.blocks(), 2);
        assert_eq!(held.empty_blocks(), 1);
        assert_eq!(held.blocks[taken.piece.block].as_ref().unwrap().made, 10);
    }

    #[test]
    fn texture_outside_growth_preserves_avoid_below_admission_and_backoff() {
        let pool = Mutex::new(Pool::<u32>::sized(4, 1024));
        let growth = Mutex::new(());
        // Admission with ripe.ahead == 0 rejects > half block without calling make.
        let (none, _) = take_texture_outside(
            &pool, &growth, 513, 64, 0, true, Ripe::ALL, || (1000, u64::MAX, 4), || panic!("over half"),
        );
        assert!(none.is_none());
        // Failure triggers 500 ms backoff.
        let (none, _) = take_texture_outside(
            &pool, &growth, 256, 64, 0, true, Ripe::ALL, || (1000, u64::MAX, 4), || None,
        );
        assert!(none.is_none());
        let (none, _) = take_texture_outside(
            &pool, &growth, 256, 64, 0, true, Ripe::ALL, || (1499, u64::MAX, 4), || panic!("backoff"),
        );
        assert!(none.is_none());
        // After 500 ms growth is allowed again.
        let (first, _) = take_texture_outside(
            &pool, &growth, 128, 64, 0, true, Ripe::ALL, || (1500, u64::MAX, 4), || Some(1),
        );
        let first = first.unwrap();
        assert_eq!(first.memory, 1);
        // Add a fuller ripe block (held = 512 >= avoid_below 256); block 0 is sparse (held = 128 < 256).
        {
            let mut held = pool.lock().unwrap();
            let b1 = held.add(2, 0, 1500);
            held.blocks[b1].as_mut().unwrap().free.take(512, 64).unwrap();
            held.blocks[b1].as_mut().unwrap().held = 512;
        }
        let (second, _) = take_texture_outside(
            &pool, &growth, 128, 64, 256, true, Ripe::ALL, || (1500, u64::MAX, 4), || panic!("existing block"),
        );
        assert_eq!(second.unwrap().memory, 2, "must prefer fuller block over sparse block below avoid_below");
    }

    #[test]
    fn texture_outside_growth_drops_unused_ahead_block_outside_pool_lock() {
        use std::sync::{Arc, mpsc::channel};
        use std::time::Duration;
        #[derive(Clone)]
        struct GuardedBlock {
            pool: Arc<Mutex<Pool<GuardedBlock>>>,
            drops: Arc<AtomicUsize>,
            token: Arc<()>,
        }
        impl Drop for GuardedBlock {
            fn drop(&mut self) {
                // Only check on the last reference (actual COM Release).
                if Arc::strong_count(&self.token) == 1 {
                    drop(self.pool.try_lock().expect("unused block must be dropped outside pool lock"));
                    self.drops.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let pool: Arc<Mutex<Pool<GuardedBlock>>> = Arc::new(Mutex::new(Pool::sized(4, 1024)));
        let growth = Arc::new(Mutex::new(()));
        let drops = Arc::new(AtomicUsize::new(0));
        let make_block = |d: Arc<AtomicUsize>| GuardedBlock { pool: pool.clone(), drops: d, token: Arc::new(()) };
        // Seed one ripe block with 512 free so demand hits, triggering ahead reserve creation.
        {
            let mut held = pool.lock().unwrap();
            let i = held.add(make_block(Arc::new(AtomicUsize::new(0))), 0, 1000);
            held.blocks[i].as_mut().unwrap().free.take(512, 64).unwrap();
            held.blocks[i].as_mut().unwrap().held = 512;
        }
        let ripe = Ripe { started: 10, finished: 10, ahead: 1 };
        let (started, running) = channel();
        let (release, blocked) = channel();
        let (p, g, d) = (pool.clone(), growth.clone(), drops.clone());
        let worker = std::thread::spawn(move || {
            take_texture_outside(&p, &g, 256, 64, 0, false, ripe, || (1000, u64::MAX, 4), || {
                started.send(()).unwrap();
                blocked.recv().unwrap();
                Some(GuardedBlock { pool: p.clone(), drops: d.clone(), token: Arc::new(()) })
            })
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        // Another thread satisfies the ahead target while `make` is blocked.
        {
            let mut held = pool.try_lock().expect("ahead creation must not hold pool lock");
            held.add(make_block(Arc::new(AtomicUsize::new(0))), 0, 1000);
        }
        release.send(()).unwrap();
        let (taken, _) = worker.join().unwrap();
        assert!(taken.is_some());
        assert_eq!(drops.load(Ordering::Relaxed), 1, "unused ahead block must drop outside pool lock");
        assert_eq!(pool.lock().unwrap().empty_blocks(), 1);
    }

    #[test]
    fn buffer_growth_does_not_hold_the_ownership_lock_and_reuses_late_space() {
        use std::sync::{Arc, mpsc::channel};
        use std::time::Duration;
        let pool = Arc::new(Mutex::new(Pool::<u32>::sized(2, 1024)));
        let growth = Arc::new(Mutex::new(()));
        let (started, running) = channel();
        let (release, blocked) = channel();
        let p = pool.clone();
        let g = growth.clone();
        let first = std::thread::spawn(move || {
            take_buffer_outside(&p, &g, 256, 64, || (1000, u64::MAX, 2), || {
                started.send(()).unwrap();
                blocked.recv().unwrap();
                Some(99)
            }).unwrap()
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        // The owner of the pool may publish/reclaim other memory while the
        // simulated driver is blocked. No lock is held across that call.
        pool.try_lock().expect("allocation must not hold pool lock").add(7, 0, 1000);
        let second = take_buffer_outside(&pool, &growth, 256, 64, || (1000, u64::MAX, 2), || panic!("existing space")) .unwrap();
        release.send(()).unwrap();
        let first = first.join().unwrap();
        assert_eq!((first.memory, second.memory), (7, 7));
        assert_ne!(first.piece.start, second.piece.start);
        assert_eq!(pool.lock().unwrap().blocks.iter().flatten().count(), 1);
    }

    #[test]
    fn concurrent_growth_misses_share_one_block_and_failure_backoff() {
        use std::sync::{Arc, Barrier};
        let pool = Arc::new(Mutex::new(Pool::<u32>::sized(2, 1024)));
        let growth = Arc::new(Mutex::new(()));
        let barrier = Arc::new(Barrier::new(3));
        let calls = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..2).map(|_| {
            let (p, g, b, c) = (pool.clone(), growth.clone(), barrier.clone(), calls.clone());
            std::thread::spawn(move || {
                b.wait();
                take_buffer_outside(&p, &g, 256, 64, || (1000, u64::MAX, 2), || {
                    c.fetch_add(1, Ordering::Relaxed);
                    Some(11)
                }).unwrap()
            })
        }).collect();
        barrier.wait();
        let mut pieces: Vec<_> = workers.into_iter().map(|w| w.join().unwrap().piece.start).collect();
        pieces.sort_unstable();
        assert_eq!(pieces, vec![0, 256]);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let empty = Mutex::new(Pool::<u32>::sized(2, 1024));
        assert!(take_buffer_outside(&empty, &growth, 256, 64, || (1000, u64::MAX, 2), || None).is_none());
        assert!(take_buffer_outside(&empty, &growth, 256, 64, || (1499, u64::MAX, 2), || panic!("backoff")).is_none());
        assert!(take_buffer_outside(&empty, &growth, 256, 64, || (1500, u64::MAX, 2), || Some(12)).is_some());
    }

    #[test]
    fn outside_staging_growth_uses_the_same_size_and_rest_policy() {
        use std::sync::{Arc, mpsc::channel};
        use std::time::Duration;
        let pool = Arc::new(Mutex::new(Pool::<u32>::sized(2, 1024)));
        let growth = Arc::new(Mutex::new(()));
        let tick = Arc::new(AtomicU64::new(1000));
        let take = |len| take_buffer_outside(&pool, &growth, len, 64, || (1000, u64::MAX, 0), || Some(7));
        assert!(take_buffer_outside(&pool, &growth, 0, 64, || (1000, u64::MAX, 0), || panic!("empty")).is_none());
        assert!(take_buffer_outside(&pool, &growth, 513, 64, || (1000, u64::MAX, 0), || panic!("over half")).is_none());
        let a = take(512).unwrap();
        let b = take(512).unwrap();
        assert_eq!((a.memory, b.memory), (7, 7));
        let (started, running) = channel();
        let (release, blocked) = channel();
        let (p, g, t) = (pool.clone(), growth.clone(), tick.clone());
        let worker = std::thread::spawn(move || {
            take_buffer_outside(&p, &g, 512, 64, || (t.load(Ordering::Relaxed), u64::MAX, 0), || {
                started.send(()).unwrap();
                blocked.recv().unwrap();
                Some(99)
            }).unwrap()
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        {
            let mut held = pool.try_lock().expect("staging return must not wait for the driver");
            held.give(a.piece, 1000, ONLY_REST);
            held.give(b.piece, 1000, ONLY_REST);
            assert_eq!(held.resting_bytes(), 1024);
            assert!(held.take_ripe(512, 64, 1000 + allocator::REST - 1, u64::MAX, 0, Ripe::ALL, false, || unreachable!()).is_none());
        }
        tick.store(1000 + allocator::REST, Ordering::Relaxed);
        let second = take_buffer_outside(&pool, &growth, 512, 64, || (tick.load(Ordering::Relaxed), u64::MAX, 0), || panic!("rested range already fits")).unwrap();
        release.send(()).unwrap();
        let first = worker.join().unwrap();
        assert_eq!((first.memory, second.memory), (7, 7));
        assert!(first.again && second.again);
        assert_ne!(first.piece.start, second.piece.start);
        let held = pool.lock().unwrap();
        assert_eq!(held.blocks(), 1);
        assert_eq!(held.resting_bytes(), 0);
    }

    #[test]
    fn recent_shards_keep_exact_identity_and_inclusive_expiration() {
        let mut shards: [VecDeque<(usize, u64)>; RECENT_SHARDS] = std::array::from_fn(|_| VecDeque::new());
        let a = 0x1000;
        let b = a + 16 * RECENT_SHARDS;
        let c = a + 16;
        assert_eq!(recent_shard(a), recent_shard(b));
        assert_ne!(recent_shard(a), recent_shard(c));
        note_recent(&mut shards[recent_shard(a)], a, 100);
        note_recent(&mut shards[recent_shard(b)], b, 200);
        assert!(is_recent(&shards[recent_shard(a)], a, 100));
        assert!(!is_recent(&shards[recent_shard(a)], a, 101));
        assert!(is_recent(&shards[recent_shard(b)], b, 101));
        assert!(!is_recent(&shards[recent_shard(c)], c, 0));
        note_recent(&mut shards[recent_shard(a)], a, 1201);
        assert_eq!(shards[recent_shard(a)].len(), 1);
        assert!(is_recent(&shards[recent_shard(a)], a, 201));
        assert!(!is_recent(&shards[recent_shard(b)], b, 201));
    }

    fn small_desc(width: u64, height: u32, format: i32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format),
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    #[test]
    fn small_alignment_checks_mip_zero_tiles_before_querying() {
        // Includes the live A8 and shared-exponent warnings, BC4/BC5, and a
        // narrow image whose unpadded bytes fit but whose tile count does not.
        for (width, height, format, fits) in [
            (1024, 1024, 65, false), (2048, 2048, 65, false),
            (256, 256, 65, true), (257, 256, 65, false),
            (480, 270, 67, false), (128, 128, 67, true),
            (512, 1, 28, true), (513, 1, 28, false),
            (256, 256, 80, true), (256, 256, 83, true),
            (260, 256, 83, false), (1024, 1024, 80, false),
            (64, 64, 2, true), (65, 64, 2, false),
            (1, 1, 6, false), (1, 1, 68, false), (1, 1, 0, false),
        ] {
            assert_eq!(small_alignment(&small_desc(width, height, format)), fits, "{width}x{height} f{format}");
        }
        let mut array = small_desc(256, 256, 65);
        array.MipLevels = 9;
        array.DepthOrArraySize = 2048;
        assert!(small_alignment(&array), "eligibility uses a mip-zero slice, not total allocation bytes");
    }

    #[test]
    fn small_alignment_checks_dimension_layout_and_flags() {
        let mut line = small_desc(16384, 1, 28);
        line.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE1D;
        line.DepthOrArraySize = 20;
        assert!(small_alignment(&line));
        line.Width += 1;
        assert!(!small_alignment(&line));
        let mut volume = small_desc(64, 32, 61);
        volume.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        volume.DepthOrArraySize = 32;
        assert!(small_alignment(&volume));
        volume.DepthOrArraySize = 33;
        assert!(!small_alignment(&volume));
        let base = small_desc(32, 32, 28);
        for flags in [D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL] {
            assert!(!small_alignment(&D3D12_RESOURCE_DESC { Flags: flags, ..base }));
        }
        assert!(!small_alignment(&D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..base }));
        assert!(!small_alignment(&D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, ..base }));
        assert!(!small_alignment(&D3D12_RESOURCE_DESC { Width: 0, ..base }));
        let mut msaa = base;
        msaa.SampleDesc.Count = 4;
        assert!(!small_alignment(&msaa));
    }

    #[test]
    fn texture_allocation_must_fit_its_piece_and_heap() {
        // The first live POOL report used these bounds but inferred a 93 GiB
        // offset by interpreting a NVIDIA descriptor as RDNA2. Bounds come
        // from the allocation query and heap, without decoding a descriptor.
        let info = D3D12_RESOURCE_ALLOCATION_INFO { SizeInBytes: 0xb0000, Alignment: 65536 };
        let piece = Piece { block: 0, start: 0x2070000, len: 0xb0000 };
        assert!(allocation_in_piece(&info, piece, BLOCK));
        assert!(!allocation_in_piece(&info, Piece { len: piece.len - 1, ..piece }, BLOCK));
        assert!(!allocation_in_piece(&info, Piece { start: piece.start + 1, ..piece }, BLOCK));
        assert!(!allocation_in_piece(&info, piece, piece.start + piece.len - 1));
        assert!(!allocation_in_piece(&D3D12_RESOURCE_ALLOCATION_INFO { Alignment: 0, ..info }, piece, BLOCK));
        assert!(!allocation_in_piece(&D3D12_RESOURCE_ALLOCATION_INFO { SizeInBytes: u64::MAX, ..info }, piece, u64::MAX));
        let tiny = D3D12_RESOURCE_ALLOCATION_INFO { SizeInBytes: 2, Alignment: 1 };
        assert!(!allocation_in_piece(&tiny, Piece { block: 0, start: u64::MAX - 1, len: 2 }, u64::MAX));
        let small = D3D12_RESOURCE_ALLOCATION_INFO { SizeInBytes: 0xc000, Alignment: 4096 };
        assert!(allocation_in_piece(&small, Piece { block: 0, start: 0x792000, len: 0xc000 }, BLOCK));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        const GIB: u64 = 1 << 30;
        assert_eq!(spares(Some([22 * GIB, 22 * GIB / 100 * 87, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([22 * GIB, 22 * GIB / 100 * 89, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([10 * GIB, 10 * GIB / 100 * 81, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([10 * GIB, 10 * GIB / 100 * 83, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([10 * GIB, GIB, 0, 0]), false), SPARE);
        assert_eq!(spares(None, true), SPARE);
    }

    #[test]
    fn lean_texture_ahead_preserves_explicit_smaller_reserves() {
        assert_eq!(ahead_for(12, false), 12);
        assert_eq!(ahead_for(12, true), 4);
        assert_eq!(ahead_for(2, true), 2);
        assert_eq!(ahead_for(0, true), 0);
    }

    #[test]
    fn local_vram_pressure_suspends_only_the_speculative_texture_target() {
        let sample = |used| Some([100, used, 0, 0]);
        assert!(!texture_vram_tight_for(false, sample(89)));
        assert!(texture_vram_tight_for(false, sample(90)));
        assert!(texture_vram_tight_for(true, sample(82)));
        assert!(!texture_vram_tight_for(true, sample(81)));
        assert!(texture_vram_tight_for(true, None));
        assert!(!texture_vram_tight_for(false, None));
        assert!(texture_vram_tight_for(true, Some([0; 4])));
        let tight = texture_vram_tight_for(false, sample(95));
        assert_eq!(texture_ahead_target_for(4, 2, tight, false), 0);
        assert_eq!(texture_ahead_target_for(4, 2, false, false), 2);
        // Ordinary spare/mandatory allocation limits are independent of this flag.
        assert_eq!(spares(sample(95), false), SPARE);
    }

    #[test]
    fn pressure_releases_cold_virgin_reserve_without_touching_used_or_recent() {
        use allocator::REST;
        let mut pool = Pool::sized(64, 1024);
        let used = pool.take(512, 1, 1, 0, 64, || Some(1)).unwrap();
        pool.give(used.piece, 2, ONLY_REST);
        pool.reclaim(REST + 2, 0, 64, true);
        pool.add(2, 0, 0);
        pool.add(3, 0, 1);
        let now = REST + 30_001;
        pool.add(4, 0, now - 1);
        // Normal policy preserves two empty blocks; only the cold excess is
        // eligible. Pressure suspends the same ahead target entirely.
        let normal = texture_ahead_target_for(4, 2, false, false);
        assert_eq!(normal, 2);
        let pressure = texture_ahead_target_for(4, 2, true, false);
        assert_eq!(pressure, 0);
        assert_eq!(texture_ahead_target_for(4, 2, false, true), 0);
        assert_eq!(texture_ahead_target_for(4, 0, false, false), 0);
        // With two old never-cut blocks, one previously used block and one
        // recent reserve, only the old virgin heaps may leave under pressure.
        assert_eq!(pool.take_cold_virgin(now, 30_000, pressure, 4), [2, 3]);
        assert_eq!(pool.empty_blocks(), 2);
        assert_eq!(pool.virgin_blocks(), 1);
        assert!(pool.take_cold_virgin(now, 30_000, pressure, 4).is_empty());
        let reused = pool.take(512, 1, now, 0, 64, || None).unwrap();
        assert_eq!(reused.memory, 1);
        assert!(reused.again);
        assert_eq!(pool.take_cold_virgin(now + 30_000, 30_000, pressure, 4), [4]);
        assert_eq!(pool.held(reused.piece.block), 512);
    }

    #[test]
    fn never_cut_texture_heaps_release_real_backing() {
        let Some(host) = crate::host::host() else { return };
        let mut pool = Pool::new(64);
        let before = host.video_memory().map(|m| m[1]);
        for _ in 0..3 {
            pool.add(texture_block(&host.device).expect("test texture heap"), 0, 0);
        }
        let allocated = host.video_memory().map(|m| m[1]);
        let gone = pool.take_cold_virgin(30_000, 30_000, 1, 4);
        assert_eq!(gone.len(), 2);
        assert_eq!(pool.virgin_blocks(), 1);
        drop(gone);
        let released = host.video_memory().map(|m| m[1]);
        println!("never-cut texture heaps DXGI local bytes: before={before:?} allocated={allocated:?} released={released:?}");
        assert_eq!(pool.empty_blocks(), 1);
        // The remaining heap is still usable; the operation does not change
        // allocation size, alignment, or resource retirement.
        let cut = pool.take(64 << 10, 64 << 10, 30_000, 0, 64, || None).expect("remaining heap");
        assert!(!cut.again);
        assert_eq!(pool.virgin_blocks(), 0);
        // SAFETY: live device, plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    #[test]
    fn exhausted_video_memory_leaves_no_spares_until_recovery() {
        const MIB: u64 = 1 << 20;
        let budget = 11102 * MIB;
        let shared = 15058 * MIB;
        assert_eq!(spares(Some([budget, 11711 * MIB, shared, 14994 * MIB]), true), 0);
        assert_eq!(spares(Some([budget, budget, shared, 0]), false), 0);
        assert_eq!(spares(Some([budget, 7000 * MIB, shared, shared]), true), 0);
        assert_eq!(spares(Some([budget, 7000 * MIB, shared, 3000 * MIB]), true), SPARE_KEPT);
        assert_eq!(spares(Some([0, 0, 0, 0]), true), SPARE);
        assert_eq!(staging_spares_for(true, false, 0), 0);
        assert_eq!(staging_spares_for(false, false, 0), 0);
    }

    #[test]
    fn mapped_pressure_zero_releases_only_empty_blocks_and_reuses_retired_pieces() {
        use allocator::REST;
        for size in [8 << 20, BLOCK] {
            let normal_limit = scale_of(size);
            let mut pool = Pool::sized(normal_limit, size);
            let a = pool.take(size / 2, 512, 0, 0, normal_limit, || Some(1)).unwrap();
            let b = pool.take(size / 2, 512, 0, 0, normal_limit, || None).unwrap();
            pool.give(b.piece, 0, ONLY_REST);
            for i in 0..normal_limit {
                pool.add(i + 2, 0, 0);
            }
            let off = mapped_spares_for(normal_limit, true, false);
            pool.reclaim(1, 0, off, true);
            assert_eq!(pool.blocks(), normal_limit + 1);
            let on = mapped_spares_for(normal_limit, true, true);
            pool.reclaim(1, 0, on, true);
            assert_eq!(pool.blocks(), 1);
            assert_eq!(pool.held(a.piece.block), size / 2);
            assert_eq!(pool.resting_bytes(), size / 2);
            let no_growth = || panic!("the retired range should be reused");
            let reused = pool.take(size / 2, 512, REST, 0, on, no_growth).unwrap();
            assert_eq!(reused.piece, b.piece);
            assert_eq!(reused.memory, a.memory);
            assert!(reused.again);
            pool.give(reused.piece, REST, ONLY_REST);
            pool.give(a.piece, REST, ONLY_REST);
            let recovered = mapped_spares_for(normal_limit, false, true);
            assert_eq!(recovered, normal_limit);
            pool.reclaim(2 * REST, 0, recovered, true);
            assert_eq!(pool.empty_blocks(), 1);
        }
    }

    #[test]
    fn the_staging_block_is_a_power_of_two_up_to_a_texture_block() {
        assert_eq!(staging_block_for(None), 8 << 20);
        assert_eq!(staging_block_for(Some(64)), BLOCK);
        assert_eq!(staging_block_for(Some(1)), 1 << 20);
        assert_eq!(staging_block_for(Some(3)), 8 << 20);
        assert_eq!(staging_block_for(Some(128)), 8 << 20);
        assert_eq!(staging_block_for(Some(0)), 8 << 20);
    }

    #[test]
    fn holes_in_the_blocks_are_no_room_for_a_block() {
        const MB: u64 = 1 << 20;
        let (budget, used, holes) = (10949 * MB, 11622 * MB, (9920 - 5941) * MB);
        assert!(used - holes < budget / 100 * 90);
        assert!(!crate::resource::blocks_room_for(budget, used, 0, 90));
        assert!(crate::resource::blocks_room_for(budget, 7000 * MB, 0, 90));
        assert!(!crate::resource::blocks_room_for(budget, 7000 * MB, 3072 * MB, 90));
    }

    #[test]
    fn rejected_placement_destroys_resource_before_returning_piece() {
        let pool = Mutex::new(Pool::sized(1, 64 << 10));
        let piece = pool.lock().unwrap().take(4096, 4096, 0, 0, 1, || Some(1u32)).unwrap().piece;
        struct Unpublished<'a>(&'a Mutex<Pool<u32>>, Piece);
        impl Drop for Unpublished<'_> {
            fn drop(&mut self) {
                let pool = self.0.try_lock().expect("resource dropped outside the pool lock");
                assert_eq!(pool.held(self.1.block), self.1.len);
                assert_eq!(pool.resting_bytes(), 0);
            }
        }
        reject_unpublished(&pool, piece, Unpublished(&pool, piece));
        let mut pool = pool.lock().unwrap();
        assert_eq!(pool.held(piece.block), 0);
        assert_eq!(pool.resting_bytes(), piece.len);
        assert_eq!(pool.resting.back().map(|&(_, after, _)| after), Some(ONLY_REST));
        pool.reclaim(u64::MAX, 0, 1, true);
        let again = pool.take(4096, 4096, u64::MAX, 0, 1, || None).unwrap();
        assert_eq!((again.piece.block, again.piece.start, again.piece.len), (piece.block, piece.start, piece.len));
        assert!(again.again);
    }

    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        let resting = || lock(&TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data, _) = staging(host, 4096, false, false).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&STAGING).reclaim(u64::MAX, fence_floor(), SPARES.load(Ordering::Relaxed), false);
            let (piece, _, _, data, again) = staging(host, 4096, false, false).unwrap();
            assert!(again);
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // Left as it was (`VICTORY_STAGING_NO_ZERO`): what it held, and
            // said to have been used before.
            std::ptr::write_bytes(data, 0xCD, 4096);
            drop(piece);
            lock(&STAGING).reclaim(u64::MAX, fence_floor(), SPARES.load(Ordering::Relaxed), false);
            let (_piece, _, _, data, again) = staging(host, 4096, false, true).unwrap();
            assert!(again);
            assert!((0..4096).all(|i| *data.add(i) == 0xCD));
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }

    #[test]
    fn copies_buffers_are_pieces_given_back_and_cleared() {
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        let Some((a, data)) = copy_buffer(device, 100_000) else { return };
        let (b, _) = copy_buffer(device, 4).unwrap();
        // SAFETY: plain queries of live buffers.
        let va_of = |b: &ID3D12Resource| unsafe { b.GetGPUVirtualAddress() };
        let va = va_of(&a);
        assert_eq!(va.abs_diff(va_of(&b)) % 65536, 0, "both placed at 64 KiB in a block");
        // SAFETY: plain query.
        assert_eq!(unsafe { a.GetDesc() }.Width, 100_000, "the size asked for, not the piece's");
        assert_eq!(crate::host::references(&a), 1, "what the buffer holds is no reference to it");
        // SAFETY: the mapping, 100,000 bytes of it ours.
        unsafe { std::ptr::write_bytes(data, 0xAB, 100_000) };
        let other = a.clone();
        drop(a);
        lock(&MAPPED).reclaim(u64::MAX, fence_floor(), SPARES.load(Ordering::Relaxed), false);
        let held: Vec<_> = (0..8).map(|_| copy_buffer(device, 100_000).unwrap()).collect();
        assert!(held.iter().all(|(c, _)| va_of(c) != va), "held by a reference, not cut again");
        drop((other, held));
        lock(&MAPPED).reclaim(u64::MAX, fence_floor(), SPARES.load(Ordering::Relaxed), false);
        let again: Vec<_> = (0..8).map(|_| copy_buffer(device, 100_000).unwrap()).collect();
        assert!(again.iter().any(|(c, _)| va_of(c) == va), "given back with its last reference");
        for (_, data) in &again {
            // SAFETY: the mapping, as above.
            assert!((0..100_000).all(|i| unsafe { *data.add(i) } == 0), "every piece begins as zeros");
        }
        // earlier tests may have returned this first piece to the shared pool.
        let (d, _) = card_buffer(device, 65536).unwrap();
        let vd = va_of(&d);
        drop(d);
        lock(&CARD).reclaim(u64::MAX, fence_floor(), SPARES.load(Ordering::Relaxed), false);
        let cards: Vec<_> = (0..8).map(|_| card_buffer(device, 65536).unwrap()).collect();
        assert!(cards.iter().any(|(e, _)| va_of(e) == vd));
        assert!(cards.iter().all(|(e, used)| va_of(e) != vd || *used), "a card piece cut again is said to be used");
        assert!(copy_buffer(device, BLOCK).is_none());
        // SAFETY: plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        drop((b, again, cards));
    }
}
