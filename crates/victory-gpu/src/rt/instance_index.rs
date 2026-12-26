//! Exact index for the host DXR TLAS instance rewrite. The sorted BLAS
//! directory remains the fallback; an entry is accepted only when both
//! halves of its guest address match. The index does not own any AS.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::structures::Live;

const PROBES: usize = 12;
const MIN_ENTRIES: usize = 128;
const MAX_ENTRIES: usize = 131_072;
const LIMIT: u64 = 32 << 20;
static IN_USE: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub(super) fn enabled() -> bool {
    // Exact index with sorted-table fallback. Set 0 to use only the sorted table.
    crate::toggled!("VICTORY_RT_INSTANCE_INDEX")
}

pub(super) fn batch_enabled() -> bool {
    // Set 0 for a separate instance output resource per build.
    crate::toggled!("VICTORY_RT_INSTANCE_BATCH")
}

/// Use one fresh resource for disjoint outputs in one recording. The
/// alignment exceeds the DXR instance descriptor and root UAV alignment.
pub(super) fn batch_layout(
    counts: impl Iterator<Item = Option<u32>>,
) -> Option<(Vec<Option<u64>>, u64)> {
    let mut offsets = Vec::new();
    let (mut bytes, mut used) = (0u64, 0);
    for count in counts {
        if let Some(count) = count.filter(|&count| count != 0) {
            offsets.push(Some(bytes));
            bytes = bytes.checked_add((u64::from(count) * 64).next_multiple_of(256))?;
            if bytes > 32 << 20 {
                return None;
            }
            used += 1;
        } else {
            offsets.push(None);
        }
    }
    (used > 1).then_some((offsets, bytes))
}

pub(super) fn batched(outputs: u64) {
    STATS[6].fetch_add(1, Ordering::Relaxed);
    STATS[7].fetch_add(outputs, Ordering::Relaxed);
}

fn hash(key: u64) -> u32 {
    let mut h = key as u32 ^ ((key >> 32) as u32).rotate_left(13) ^ 0x9e37_79b9;
    h = (h ^ (h >> 16)).wrapping_mul(0x7feb_352d);
    h = (h ^ (h >> 15)).wrapping_mul(0x846c_a68b);
    h ^ (h >> 16)
}

/// Return None rather than publishing a poorly shaped index. At most 12
/// probes per insertion; a lookup for an omitted row uses the sorted table.
fn build(table: &[u64]) -> Option<Vec<u32>> {
    if !table.len().is_multiple_of(2) {
        return None;
    }
    let count = table.len() / 2;
    if !(MIN_ENTRIES..=MAX_ENTRIES).contains(&count) {
        return None;
    }
    let mut slots = vec![0; count.next_power_of_two() * 2];
    let mask = slots.len() - 1;
    let mut previous = None;
    let mut placed = 0;
    for (index, row) in table.as_chunks::<2>().0.iter().enumerate() {
        let key = row[0];
        if previous.is_some_and(|prev| prev >= key) {
            return None;
        }
        previous = Some(key);
        let start = hash(key) as usize;
        if let Some(empty) = (0..PROBES)
            .map(|step| (start + step) & mask)
            .find(|&i| slots[i] == 0)
        {
            slots[empty] = index as u32 + 1;
            placed += 1;
        }
    }
    (placed * 100 >= count * 95).then_some(slots)
}

const PENDING_LIMIT: u64 = 4 << 20;
static PENDING_BYTES: AtomicU64 = AtomicU64::new(0);

enum PendingError {
    Full,
    Unsupported,
}

pub(super) struct PendingIndex {
    slots: Vec<u32>,
    _permit: Permit,
}

fn build_pending(table: &[u64], pending_bytes: &'static AtomicU64) -> Result<PendingIndex, PendingError> {
    let count = table.len() / 2;
    if !table.len().is_multiple_of(2) || !(MIN_ENTRIES..=MAX_ENTRIES).contains(&count) {
        return Err(PendingError::Unsupported);
    }
    // Charge CPU offsets before allocation, including indices being built on other lists.
    let bytes = (count.next_power_of_two() * 2 * size_of::<u32>()) as u64;
    let permit = Permit::take(bytes, pending_bytes, PENDING_LIMIT).ok_or(PendingError::Full)?;
    let slots = build(table).ok_or(PendingError::Unsupported)?;
    Ok(PendingIndex { slots, _permit: permit })
}

struct Permit {
    bytes: u64,
    budget: &'static AtomicU64,
}

impl Permit {
    fn take(bytes: u64, budget: &'static AtomicU64, limit: u64) -> Option<Self> {
        budget
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|&next| next <= limit)
            })
            .ok()?;
        Some(Self { bytes, budget })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.budget.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Contains only the immutable upload allocation, not the BLAS owners.
/// Each list holds it through the same retirement path that protects its
/// scratch. The per-TLAS BLAS range/span/lease holds are unchanged.
pub(super) struct Upload {
    /// Of the lists' upload pool, with its mapping and size: back there when the last list that held it was reset
    /// (some 40 of these a second of play were each made and released).
    resource: Option<ID3D12Resource>,
    data: usize,
    size: u64,
    _permit: Permit,
    pub(super) table: u64,
    pub(super) offsets: u64,
    pub(super) mask: u32,
}

// SAFETY: D3D12 objects are free-threaded, and we keep no writable pointer
// after the upload is published.
unsafe impl Send for Upload {}
// SAFETY: as above.
unsafe impl Sync for Upload {}

impl Drop for Upload {
    fn drop(&mut self) {
        // (The last holder: every list that read it has been reset.)
        if let Some(resource) = self.resource.take() {
            crate::host::done_with_upload(resource, self.data, self.size);
        }
    }
}

#[derive(Default)]
pub(super) enum Cached {
    #[default]
    Cold,
    /// Reused once. Holds the built index while the upload budget is full,
    /// so a retry does not rebuild it on the host path.
    Seen(Option<PendingIndex>),
    Ready(Arc<Upload>),
    Legacy,
}

impl Cached {
    fn publish_upload(&mut self, create: impl FnOnce() -> Option<Upload>) -> Option<Arc<Upload>> {
        // A failed allocation leaves Seen intact so the next use can retry.
        let upload = Arc::new(create()?);
        *self = Self::Ready(upload.clone());
        Some(upload)
    }
}

pub(super) fn get(live: &Live) -> Option<Arc<Upload>> {
    if !enabled() || !(MIN_ENTRIES..=MAX_ENTRIES).contains(&live.offsets.len()) {
        return None;
    }
    // A competing list uses the legacy path rather than waiting for
    // creation. No map, lifetime or submission lock is taken here.
    let Ok(mut saved) = live.indexed.try_lock() else {
        return None;
    };
    match &*saved {
        Cached::Cold => {
            // Don't create an upload for snapshots consumed only once.
            *saved = Cached::Seen(None);
            return None;
        }
        Cached::Seen(_) => {}
        Cached::Ready(upload) => {
            STATS[1].fetch_add(1, Ordering::Relaxed);
            return Some(upload.clone());
        }
        Cached::Legacy => return None,
    }
    let built = match &mut *saved {
        Cached::Seen(index) => index.take(),
        _ => None,
    };
    let pending = match built.map_or_else(|| build_pending(&live.table, &PENDING_BYTES), Ok) {
        Ok(pending) => pending,
        // Leave Seen(None) intact to retry after another snapshot retires.
        Err(PendingError::Full) => return None,
        Err(PendingError::Unsupported) => {
            *saved = Cached::Legacy;
            return None;
        }
    };
    let index = &pending.slots;
    let table_bytes = live.table.len() * 8;
    let index_bytes = index.len() * size_of::<u32>();
    let offsets_at = (table_bytes + index_bytes).next_multiple_of(16);
    let marks_at = offsets_at + live.offsets.len() * 4;
    let total = marks_at + live.marks.len() * 32;
    // Charge committed-resource granularity. In-flight lists and snapshots share the budget.
    let Some(permit) = Permit::take((total as u64).next_multiple_of(64 << 10), &IN_USE, LIMIT) else {
        *saved = Cached::Seen(Some(pending));
        return None;
    };
    let upload = saved.publish_upload(|| {
        let (resource, data, size) = super::host()?.upload_kept(total as u64)?;
        // SAFETY: this private upload covers both tables and the directory.
        // Inputs are owned by the immutable live snapshot; only this call
        // writes the destination before publishing the GPU addresses.
        let gpu = unsafe {
            std::ptr::copy_nonoverlapping(live.table.as_ptr().cast::<u8>(), data, table_bytes);
            std::ptr::copy_nonoverlapping(
                index.as_ptr().cast::<u8>(),
                data.add(table_bytes),
                index_bytes,
            );
            std::ptr::copy_nonoverlapping(
                live.offsets.as_ptr().cast::<u8>(),
                data.add(offsets_at),
                live.offsets.len() * 4,
            );
            std::ptr::copy_nonoverlapping(live.marks.as_ptr().cast::<u8>(), data.add(marks_at), live.marks.len() * 32);
            resource.GetGPUVirtualAddress()
        };
        Some(Upload {
            resource: Some(resource),
            data: data as usize,
            size,
            _permit: permit,
            table: gpu,
            offsets: gpu + offsets_at as u64,
            mask: index.len() as u32 - 1,
        })
    });
    let Some(upload) = upload else {
        *saved = Cached::Seen(Some(pending));
        return None;
    };
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[2].fetch_add(total as u64, Ordering::Relaxed);
    Some(upload)
}

pub(super) fn dispatched(indexed: bool, instances: u32, legacy_bytes: u64) {
    if enabled() {
        STATS[if indexed { 3 } else { 4 }].fetch_add(u64::from(instances), Ordering::Relaxed);
        if indexed {
            STATS[5].fetch_add(legacy_bytes, Ordering::Relaxed);
        }
    }
}

pub(super) fn report() {
    if !enabled() && !batch_enabled() {
        return;
    }
    let [
        made,
        reused,
        upload,
        indexed,
        legacy,
        otherwise,
        batches,
        outputs,
    ] = STATS.each_ref().map(|s| s.load(Ordering::Relaxed));
    tracing::info!(
        "RT instance index totals: {made} snapshots published, {reused} reused; {indexed} indexed / {legacy} legacy instances; {upload} B uploaded / {otherwise} B of legacy table writes replaced; {} B reserved; {outputs} outputs across {batches} shared allocations",
        IN_USE.load(Ordering::Relaxed),
    );
}

/// Keep the same byte-for-byte instance rewrite, flags, miss handling and
/// resource bindings. t1's canonical 16-byte rows are followed by u32 slots.
pub(super) fn shader(legacy: &str) -> String {
    const START: &str = "        uint lo = 0u;";
    const END: &str = "        if (found) {\n            copy =";
    let (before, rest) = legacy.split_once(START).expect("instance search start");
    let (old, after) = rest.split_once(END).expect("instance search end");
    // Reuse the original fallback and its result variable, for missing
    // or deliberately unindexed addresses and for every collision miss.
    let old = old.replacen("        bool found = false;\n", "", 1);
    format!(
        "{before}{INDEX}\n        if (!found) {{\n            lo = 0u;{old}        }}\n{END}{after}"
    )
}

const INDEX: &str = r"
        bool found = false;
        uint h = blas.x ^ ((blas.y << 13u) | (blas.y >> 19u)) ^ 0x9e3779b9u;
        h = (h ^ (h >> 16u)) * 0x7feb352du;
        h = (h ^ (h >> 15u)) * 0x846ca68bu;
        h ^= h >> 16u;
        uint indexed_row = 0u;
        [loop]
        for (uint step = 0u; step < 12u; ++step) {
            uint value = table.Load(16u * entries + 4u * ((h + step) & unused));
            if (value == 0u || value > entries) break;
            uint row = value - 1u;
            const uint4 entry = table.Load4(16u * row);
            if (all(entry.xy == blas)) {
                d3.zw = entry.zw;
                indexed_row = row;
                found = true;
                break;
            }
        }
        uint lo = indexed_row;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_indices_across_snapshots_respect_the_cpu_budget_and_retry() {
        static BYTES: AtomicU64 = AtomicU64::new(0);
        let table: Vec<_> = (0..MAX_ENTRIES as u64).flat_map(|i| [i, 0]).collect();
        let retained: Vec<_> = (0..PENDING_LIMIT / (1 << 20))
            .map(|_| build_pending(&table, &BYTES).ok().expect("space for a pending index"))
            .collect();
        assert!(matches!(build_pending(&table, &BYTES), Err(PendingError::Full)));
        drop(retained);
        assert_eq!(BYTES.load(Ordering::Acquire), 0);
        assert!(build_pending(&table, &BYTES).is_ok());
    }

    #[test]
    fn failed_upload_leaves_snapshot_eligible_for_retry() {
        let mut saved = Cached::Seen(None);
        assert!(saved.publish_upload(|| None).is_none());
        assert!(matches!(saved, Cached::Seen(None)));
    }

    fn find(table: &[u64], slots: &[u32], key: u64) -> (Option<usize>, usize) {
        let start = hash(key) as usize;
        let mut probes = 0;
        for step in 0..PROBES {
            probes += 1;
            let slot = slots[(start + step) & (slots.len() - 1)];
            let Some(row) = slot.checked_sub(1).map(|v| v as usize) else {
                break;
            };
            let Some(&name) = table.get(row * 2) else {
                break;
            };
            if name == key {
                return (Some(row), probes);
            }
        }
        // The shader uses the same lower bound on every index miss.
        let mut lo = 0;
        let mut hi = table.len() / 2;
        while lo < hi {
            probes += 1;
            let mid = (lo + hi) / 2;
            if table[2 * mid] < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        ((table.get(2 * lo) == Some(&key)).then_some(lo), probes)
    }

    #[test]
    fn exact_index_matches_binary_search_including_fallback_and_high_addresses() {
        let table: Vec<_> = (0..16_384u64)
            .flat_map(|i| [0xabcdef00_00000000 + i * 256, 0x300000 + i * 1792])
            .collect();
        let slots = build(&table).expect("bounded index for a typical aligned table");
        for (i, row) in table.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(find(&table, &slots, row[0]).0, Some(i));
            assert_eq!(find(&table, &slots, row[0] + 1).0, None);
        }
        let empty = vec![0; slots.len()];
        assert_eq!(find(&table, &empty, table[2410]).0, Some(1205));
        let mut invalid = slots;
        invalid[hash(table[812]) as usize & (empty.len() - 1)] = u32::MAX;
        assert_eq!(find(&table, &invalid, table[812]).0, Some(406));
    }

    #[test]
    fn instance_batches_are_disjoint_aligned_and_bounded() {
        assert_eq!(batch_layout([Some(5)].into_iter()), None);
        assert_eq!(batch_layout([Some(u32::MAX), Some(1)].into_iter()), None);
        assert_eq!(
            batch_layout([None, Some(1), Some(7), Some(0), Some(5)].into_iter()),
            Some((vec![None, Some(0), Some(256), None, Some(768)], 1280))
        );
        let counts: Vec<_> = (0..125u32)
            .map(|i| (i % 4 != 0).then_some(i * 9 + 1))
            .collect();
        let (offsets, end) = batch_layout(counts.iter().copied()).unwrap();
        let mut next = 0;
        for (count, offset) in counts.into_iter().zip(offsets) {
            if let Some(count) = count {
                let offset = offset.unwrap();
                assert_eq!(offset, next);
                next = offset + (u64::from(count) * 64).next_multiple_of(256);
            } else {
                assert_eq!(offset, None);
            }
        }
        assert_eq!(next, end);
    }

    #[test]
    fn generated_source_keeps_the_slow_lookup_and_identical_outputs() {
        let code = shader(super::super::passes::INSTANCES);
        assert_eq!(code.matches("bool found = false;").count(), 1);
        assert!(code.contains("if (!found) {\n            lo = 0u;"));
        assert!(code.contains("bool before(uint2"));
        assert!(code.contains("copy = copies.Load(4u * lo);"));
        assert!(code.contains("misses.InterlockedAdd(0, 1u, was);"));
    }

    #[test]
    fn indexed_instances_compile_at_the_production_fxc_profile() {
        use windows::Win32::Graphics::Direct3D::{Fxc::D3DCompile, ID3DBlob};
        let src = shader(super::super::passes::INSTANCES);
        let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        // SAFETY: inputs, names and result slots are valid for the compile.
        let result = unsafe {
            D3DCompile(
                src.as_ptr().cast(),
                src.len(),
                windows::core::PCSTR::null(),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(error) = result {
            let message = errors
                .map(|blob| {
                    // SAFETY: the blob holds these bytes while it lives.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            blob.GetBufferPointer().cast::<u8>(),
                            blob.GetBufferSize(),
                        )
                    };
                    String::from_utf8_lossy(bytes).into_owned()
                })
                .unwrap_or_default();
            panic!("{error}: {message}");
        }
        assert!(code.is_some());
    }
}
