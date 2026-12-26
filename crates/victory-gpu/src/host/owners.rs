//! The memory owners line (`E-GPU-MEMORY-OWNERS`): the card's memory in use
//! and its budget, the process's commit, who of the layer holds what, and how
//! many objects are alive. Said in every build, at a warning, so that a
//! player's log of a long session says what grew.
//! Runs on the thread of the sweep (every [`EVERY_MS`]) and on the thread that
//! judges frames (at a severe drop). Atomics and locks taken only if free,
//! but for the allocators' and DXGI's own; no walk of memory.
//! Neighbours: `ram_audit` (the fuller line of `VICTORY_RAM_AUDIT=1`).

use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Between two lines of the sweep's.
const EVERY_MS: u64 = 180_000;
/// And the least time after any line before a severe drop says one.
const AT_DROP_MS: u64 = 60_000;

/// When the last line was said ([`coarse_ms`]).
static SAID_MS: AtomicU64 = AtomicU64::new(0);

/// From the sweep, once a second.
pub(super) fn periodic() {
    if due(EVERY_MS) {
        say("periodic");
    }
}

/// From a severe drop of the frame rate.
pub(crate) fn at_drop() {
    if due(AT_DROP_MS) {
        say("severe drop");
    }
}

/// Whether `every` ms have gone by since the last line; if so this caller says
/// the next one.
fn due(every: u64) -> bool {
    let (now, last) = (coarse_ms(), SAID_MS.load(Relaxed));
    now.saturating_sub(last) >= every && SAID_MS.compare_exchange(last, now, Relaxed, Relaxed).is_ok()
}

/// A count or bytes in MiB that may not have been read (its lock was held).
fn mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "?".into(), |b| (b >> 20).to_string())
}

fn number<T: std::fmt::Display>(n: Option<T>) -> String {
    n.map_or_else(|| "?".into(), |n| n.to_string())
}

fn say(why: &str) {
    let Some(host) = host() else { return };
    let video = host.video_memory();
    let [budget, used, shared_budget, shared_used] = video.unwrap_or_default();
    let free = crate::residency::free_and_commit_left();

    // The card's memory by owner. Texture heaps hold the title's filled
    // textures and the mip handles'; the targets are what is left of the host
    // textures and lie outside them. (A filled texture outside the blocks, as a
    // cast alias view or one the pool does not take, is in "the rest".)
    let [textures, staging, staging_lasting, mapped, card, bar] = crate::pool::audit_capacity();
    let capacity = |p: Option<[u64; 4]>| p.map(|p| p[0]);
    // (A block's bytes no piece holds are memory in use all the same: the
    // free ranges and the empty blocks.)
    let held = |p: Option<[u64; 4]>| p.map(|p| p[1]);
    // What the texture queue counts against its line beside `used`: reserves,
    // not memory (`?` without the system's numbers or under
    // `VICTORY_TEXTURE_BUDGET_MB`).
    let terms = crate::resource::room_terms(video);
    let term = |i: usize| number(terms.map(|t| t[i]));
    let [host_count, host_bytes] = crate::resource::HOST_TEXTURES.each_ref().map(|n| n.load(Relaxed));
    let [filled_count, filled_bytes] = [0, 1].map(|i| crate::resource::KINDS[i].load(Relaxed));
    let targets = host_bytes.saturating_sub(filled_bytes);
    let [copies, windows, arenas] = crate::shadow::card_copies_now();
    let (sparse_heaps, geometry) = crate::hostmem::now(crate::hostmem::Pool::Geometry);
    let (_, rays) = crate::hostmem::now(crate::hostmem::Pool::RayTracing);
    let sparse = crate::heaps::room_now();
    let sparse_of = |kind: usize, i: usize| mib(sparse.map(|s| s[kind][i]));
    let slabs = crate::rt::slab_bytes_now();
    let alive = |i: usize| ALIVE[i].load(Relaxed);
    let scratch_on_card = memory_pools::SCRATCH_ON_CARD.load(Relaxed);
    // What none of the owners above counts: the driver's own (pipelines, lists),
    // Streamline and DLSS, ray tracing's scratch, buffers of their own. The
    // copies of title memory are left out of the sum: they lie in the blocks
    // above or on their own, and which is not counted.
    let named = [capacity(textures), capacity(card), capacity(bar), slabs]
        .into_iter()
        .flatten()
        .fold(targets + sparse_heaps + scratch_on_card, u64::saturating_add);

    let (records, placed) = crate::resource::records_now();
    let mips = crate::mips::owned_now();
    // The pool's "held" less these and the title-filled copies is a floor under what else lies in its blocks: textures
    // of released mip handles that a descriptor slot still shows and what waits to be let go among it. Loose (textures
    // too large for a block are subtracted too); under zero it says nothing.
    let [mips_alive, mips_alive_bytes] = crate::texevents::alive_now();
    let structures = crate::rt::alive_now();
    let [_, _, allocators_idle, allocators_held] = allocators::memory_counts();
    let retiring = RETIRED.try_lock().ok().map(|q| q.waiting());

    tracing::warn!(
        id = "E-GPU-MEMORY-OWNERS",
        "memory owners ({why}, at {at} s; MiB): card {used} of {budget} (shared {shared_used} of {shared_budget}); commit {commit}, \
         RAM free {ram_free}, commit left {commit_left} | card by owner: texture heaps {heaps} ({heaps_held} held, {heaps_empty} \
         empty), targets {targets}, buffer blocks {card_blocks} ({card_held} held), CPU-mapped blocks {bar_blocks} ({bar_held} \
         held), geometry and structure heaps \
         {sparse_heaps} (geometry {geometry}, structures {rays}; of 128 MiB {large} with {large_free} free, of 4 MiB \
         {small} with {small_free} free), structure slabs {slabs}, list scratch {scratch_on_card}, \
         the rest {rest}; of the above or on their own: buffer copies {copies}, window copies {windows}, by-address \
         arenas {arenas} | the texture queue: line {line}, kept from it for buffer copies not made {copies_kept}, for render \
         targets not made {targets_kept} | PC memory: staging blocks {staging}+{staging_lasting}, copy blocks {mapped} \
         ({mapped_held} held), list scratch {scratch} \
         (idle, the card's too: {scratch_idle}), list uploads {uploads} | counts: {host_count} host textures ({host_mb}), {filled_count} of them \
         title-filled ({filled_mb}), {records} title texture records ({placed} of memory views), mips {stored} stored, {kept} of \
         them kept ({kept_mb}), {handles} handles, {mips_alive} mip textures alive ({mips_alive_mb}), {structures} ray structures ({structure_mb}), pipelines made {pipelines} and let go idle {let_go}, \
         {shaders} shader containers ({shaders_mb}), {lists} host lists (peak {lists_peak}), {allocators_idle} allocators idle and \
         {allocators_held} held, {retiring} objects waiting to be let go, {queued} submissions in the line",
        at = coarse_ms() / 1000,
        used = used >> 20,
        budget = budget >> 20,
        shared_used = shared_used >> 20,
        shared_budget = shared_budget >> 20,
        commit = mib(try_private_bytes()),
        ram_free = mib(free.map(|f| f.0)),
        commit_left = mib(free.map(|f| f.1)),
        heaps = mib(capacity(textures)),
        heaps_held = mib(held(textures)),
        heaps_empty = mib(textures.map(|p| p[3])),
        targets = targets >> 20,
        card_blocks = mib(capacity(card)),
        card_held = mib(held(card)),
        bar_blocks = mib(capacity(bar)),
        bar_held = mib(held(bar)),
        line = term(5),
        copies_kept = term(3),
        targets_kept = term(4),
        mapped_held = mib(held(mapped)),
        sparse_heaps = sparse_heaps >> 20,
        geometry = geometry >> 20,
        rays = rays >> 20,
        large = sparse_of(0, 0),
        large_free = sparse_of(0, 1),
        small = sparse_of(1, 0),
        small_free = sparse_of(1, 1),
        slabs = mib(slabs),
        scratch_on_card = scratch_on_card >> 20,
        rest = used.saturating_sub(named) >> 20,
        copies = copies >> 20,
        windows = windows >> 20,
        arenas = arenas >> 20,
        staging = mib(capacity(staging)),
        staging_lasting = mib(capacity(staging_lasting)),
        mapped = mib(capacity(mapped)),
        scratch = alive(2).saturating_sub(scratch_on_card) >> 20,
        scratch_idle = alive(4) >> 20,
        uploads = alive(7) >> 20,
        host_mb = host_bytes >> 20,
        filled_mb = filled_bytes >> 20,
        records = number(records),
        placed = number(placed),
        stored = number(mips.map(|m| m.0)),
        kept = number(mips.map(|m| m.1)),
        kept_mb = mib(mips.map(|m| m.2)),
        handles = number(mips.map(|m| m.3)),
        mips_alive_mb = mips_alive_bytes >> 20,
        structures = number(structures.map(|s| s.0)),
        structure_mb = mib(structures.map(|s| s.1)),
        pipelines = crate::pipeline::host_made_count()[0],
        let_go = crate::pipeline::host_made_count()[1],
        shaders = crate::pipeline::kept()[0],
        shaders_mb = crate::pipeline::kept()[1] >> 20,
        lists = alive(0),
        lists_peak = ALIVE_PEAK.load(Relaxed),
        queued = crate::queue::queued(),
        retiring = number(retiring),
    );
}
