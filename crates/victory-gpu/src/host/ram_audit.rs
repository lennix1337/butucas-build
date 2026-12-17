//! Periodic release-build memory accounting. Logical resources, heap
//! capacities and OS counters are different measures; never sum these fields.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `VICTORY_RAM_AUDIT=1` (off): sample on the existing sweep, once per 10 s.
pub(super) fn sample() {
    static ON: OnceLock<bool> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_RAM_AUDIT").is_some_and(|v| v == "1")) {
        return;
    }
    let now = coarse_ms();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now.saturating_add(10_000), Relaxed, Relaxed).is_err() {
        return;
    }
    let Some(h) = host() else { return };
    let video = h.video_memory_groups();
    let [made, trimmed, idle, held] = allocators::memory_counts();
    let kept = crate::pipeline::kept();
    let [upload_count, upload_bytes] = crate::texture::live_upload_memory();
    let spare_upload = SPARE_UPLOADS.try_lock().ok().map(|p| p.bytes);
    let spare_readback = SPARE_READBACKS.try_lock().ok().map(|p| p.bytes);
    let alive = |i: usize| ALIVE[i].load(Relaxed);
    tracing::info!(
        elapsed_ms = now,
        frame = crate::frame::current(),
        private_bytes = ?try_private_bytes(),
        heap = ?crate::memcensus::heap_sample(),
        dxgi = ?video,
        shadow_card_span = crate::shadow::live_span_bytes(),
        idle_snapshots = ?crate::shadow::idle_snapshot_audit(),
        staging_logical = crate::texture::live_staging_bytes(),
        upload_count,
        upload_bytes,
        texture_logical = crate::resource::HOST_TEXTURES[1].load(Relaxed),
        texture_filled_logical = crate::resource::KINDS[1].load(Relaxed),
        pools = ?crate::pool::audit_capacity(),
        texture_virgin_bytes = ?crate::pool::virgin_texture_capacity(),
        scratch_total = alive(2),
        scratch_idle = alive(4),
        card_fill_spare = ?place::card_spare_bytes(),
        list_upload_total = alive(7),
        ?spare_upload,
        ?spare_readback,
        send_idle = send::LEAN[3].load(Relaxed),
        allocator_made = made,
        allocator_trimmed = trimmed,
        allocator_pool_idle = idle,
        allocator_pool_held = held,
        allocator_affinity_open_same_displaced_full = ?allocators::affinity_counts(),
        shader_containers = kept[1],
        shader_containers_backed_total = crate::pipeline::backed_shader_bytes(),
        shader_stock_shared_total = crate::pipeline::shared_stock_bytes(),
        shader_stock_clones_avoided = ?crate::pipeline::pieces::stock_shared_census(),
        shader_stock_cache_payloads = ?crate::pipeline::pieces::stock_cache_audit(),
        shader_translations = kept[3],
        bcpack_fused_avx2 = ?victory_formats::bcpack::fused_avx2_receipt(),
        bcpack_fused_bc7 = ?victory_formats::bcpack::fused_bc7_receipt(),
        mip_reader_avoided_pairs = ?crate::mips::reader_avoided(),
        finished_mip_readbacks_avoided = ?crate::mips::finished_reader_avoided(),
        pipeline_file = kept[4],
        "RAM audit (bytes; logical and backing fields overlap; DXGI local/nonlocal [budget, usage, available for reservation, reservation])"
    );
}
