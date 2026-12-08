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

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below the eviction line, else [`SPARE`]. Asked once a second.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    let pressure = crate::residency::pressured();
    let critical = crate::residency::critical_commit();
    let limit = if critical { 0 } else { spares(memory, crate::host::keep_freed() && !pressure) };
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    let buried = crate::host::buried();
    let audit = retire_audit();
    let mut blocked = [(0, 0); 6];
    let mut released = [0u64; 6];
    if let Ok(mut pool) = TEXTURES.try_lock() {
        if audit { blocked[0] = pool.fenced_behind_front(tick, buried); }
        let before = if audit { pool.blocks() as u64 * pool.size() } else { 0 };
        pool.reclaim(tick, buried, limit, true);
        if audit { released[0] = before.saturating_sub(pool.blocks() as u64 * pool.size()); }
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

pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_TEXTURE_POOL")
}

/// How many blocks of textures are made ahead (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, new blocks used at once).
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| crate::switch::parsed("VICTORY_RIPE_BLOCKS").unwrap_or(12))
}

fn ripe_now() -> Ripe {
    let (started, finished) = crate::host::submissions();
    // Keep the usual size and age rules during a zero-spare sweep. The
    // allocator and background worker independently refuse speculative growth.
    Ripe { started, finished, ahead: ahead().min(SPARES.load(Ordering::Relaxed).max(SPARE)) }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

static TEXTURES: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE_KEPT));
static STAGING: LazyLock<Mutex<Pool<Upload>>> = LazyLock::new(|| Mutex::new(Pool::sized(STAGING_KEPT, staging_block())));
/// Staging that stays with its texture ([`staging_apart`]).
static STAGING_LASTING: LazyLock<Mutex<Pool<Upload>>> = LazyLock::new(|| Mutex::new(Pool::sized(STAGING_KEPT, staging_block())));

fn staging_pool(lasting: bool) -> &'static Mutex<Pool<Upload>> {
    if lasting && staging_apart() { &STAGING_LASTING } else { &STAGING }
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
        BLOCK / 100 * percent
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
    [textures.blocks() as u64 * BLOCK, HELD.load(Ordering::Relaxed) + textures.resting_bytes()]
}

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    (lock(&TEXTURES).blocks() as u64 * BLOCK).saturating_sub(HELD.load(Ordering::Relaxed))
}

/// For the memory line: blocks of textures and of staging buffers, in MiB;
/// the MiB textures hold in theirs, how many of theirs are empty, and the
/// MiB given back that rest.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 5] {
    let textures = lock(&TEXTURES);
    let empty = textures.empty_blocks() as u64;
    [
        textures.blocks() as u64 * (BLOCK >> 20),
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
        if free == BLOCK {
            continue;
        }
        let i = ((BLOCK - free) * 4 / BLOCK).min(3) as usize;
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
    let from = staging_pool(lasting);
    let mut pool = lock(from);
    let block = pool.size();
    let staging_spare = staging_spares_for(
        crate::residency::pressured(),
        crate::residency::critical_commit(),
        SPARES.load(Ordering::Relaxed),
    );
    let taken = pool.take(bytes, 512, now(), crate::host::buried(), staging_spare, || {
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
    })?;
    drop(pool);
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

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let raw = texture.as_raw() as usize;
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        while recent.front().is_some_and(|r| r.1 + 1000 < now) {
            recent.pop_front();
        }
        recent.push_back((raw, now));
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
fn give_back_with(texture: &ID3D12Resource, piece: Piece) {
    let at = texture.as_raw() as usize;
    lock(&PLACED).get_or_insert_with(Default::default).insert(at, piece.block);
    if !reclaim::attach(texture, piece, Kind::Texture)
        && let Some(placed) = lock(&PLACED).as_mut()
    {
        placed.remove(&at);
    }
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
        SizeInBytes: BLOCK,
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
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    let grow = !IN_HOLES.get();
    let ripe = ripe_now();
    let mut pool = lock(&TEXTURES);
    pool.avoid_below = relocate_line();
    // With `VICTORY_WAIT_RESIDENT=2` the blocks kept empty ahead are made
    // by the worker of [`blocks_ahead`], resident and mapped before they
    // join the pool, so a texture cut from one is in memory the system has
    // mapped already; only a call that finds no block with room makes one
    // here, as a fallback that waits (and is counted).
    pool.ahead_apart = crate::host::resident_for_slots_only();
    let taken = pool.take_ripe(
        info.SizeInBytes,
        info.Alignment.max(1),
        now(),
        crate::host::buried(),
        SPARES.load(Ordering::Relaxed),
        ripe,
        grow,
        || texture_block(device),
    );
    let ahead_wanted = pool.ahead_apart && grow && pool.empty_blocks() < ripe.ahead;
    drop(pool);
    if ahead_wanted {
        nudge_blocks(device, BufferKind::Texture);
    }
    let Some(taken) = taken else {
        if !grow && info.SizeInBytes <= ripe.most(BLOCK) {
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
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            give_back_with(&made, piece);
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                crate::book::block(&heap, &made, piece.start, BLOCK);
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
        _ => {
            lock(&TEXTURES).give(piece, now(), ONLY_REST);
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
            BufferKind::Texture => {
                if crate::residency::critical_commit() || crate::residency::pressured() {
                    0
                } else {
                    ahead().min(SPARES.load(Ordering::Relaxed))
                }
            }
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
    if blocks_ahead() > 0 && !matches!(kind, BufferKind::Bar) {
        // The first piece of either pool fills both, before the world needs them.
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            nudge_blocks(device, BufferKind::Mapped);
            nudge_blocks(device, BufferKind::Card);
        });
    }
    const ALIGN: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
    let pool = kind.pool();
    let properties = kind.heap_properties();
    let len = size.max(1).next_multiple_of(ALIGN);
    let mut held = crate::slowmake::timed(crate::slowmake::POOL_LOCK, || lock(pool));
    let taken = held.take(len, ALIGN, now(), crate::host::buried(), buffer_spares_for(kind), || {
        crate::slowmake::timed(crate::slowmake::BLOCK_MADE, || buffer_block(device, properties, kind.block_size()))
    });
    let empty = if blocks_ahead() > 0 { held.empty_blocks() } else { usize::MAX };
    drop(held);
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
            reclaim::attach(&made, taken.piece, kind.reclaim_kind());
            BUFFER_COUNTS.pieces_cut.fetch_add(1, Ordering::Relaxed);
            Some((made, taken.again))
        }
        _ => {
            lock(pool).give(taken.piece, now(), ONLY_REST);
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
    crate::memcensus::mapped_in("copies of title memory, PC (pool)", std::panic::Location::caller(), data.cast(), size);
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
            lock(&STAGING).reclaim(u64::MAX, crate::host::buried(), SPARES.load(Ordering::Relaxed), false);
            let (piece, _, _, data, again) = staging(host, 4096, false, false).unwrap();
            assert!(again);
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // Left as it was (`VICTORY_STAGING_NO_ZERO`): what it held, and
            // said to have been used before.
            std::ptr::write_bytes(data, 0xCD, 4096);
            drop(piece);
            lock(&STAGING).reclaim(u64::MAX, crate::host::buried(), SPARES.load(Ordering::Relaxed), false);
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
        lock(&MAPPED).reclaim(u64::MAX, crate::host::buried(), SPARES.load(Ordering::Relaxed), false);
        let held: Vec<_> = (0..8).map(|_| copy_buffer(device, 100_000).unwrap()).collect();
        assert!(held.iter().all(|(c, _)| va_of(c) != va), "held by a reference, not cut again");
        drop((other, held));
        lock(&MAPPED).reclaim(u64::MAX, crate::host::buried(), SPARES.load(Ordering::Relaxed), false);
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
        lock(&CARD).reclaim(u64::MAX, crate::host::buried(), SPARES.load(Ordering::Relaxed), false);
        let cards: Vec<_> = (0..8).map(|_| card_buffer(device, 65536).unwrap()).collect();
        assert!(cards.iter().any(|(e, _)| va_of(e) == vd));
        assert!(cards.iter().all(|(e, used)| va_of(e) != vd || *used), "a card piece cut again is said to be used");
        assert!(copy_buffer(device, BLOCK).is_none());
        // SAFETY: plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        drop((b, again, cards));
    }
}
