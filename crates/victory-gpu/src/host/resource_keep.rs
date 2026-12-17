//! Exact, bounded memo of typed resource references held by one recording.

use std::sync::{OnceLock, atomic::{AtomicU64, Ordering}};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

const SLOTS: usize = 512;
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIST_RESOURCE_KEEP").is_some_and(|v| v == "1"))
}

pub(super) struct Cache {
    keys: [usize; SLOTS],
    hits: u64,
    misses: u64,
}

impl Default for Cache {
    fn default() -> Self {
        Self { keys: [0; SLOTS], hits: 0, misses: 0 }
    }
}

impl Cache {
    fn slot(key: usize) -> usize {
        ((key >> 4) ^ (key >> 13) ^ (key >> 22)) & (SLOTS - 1)
    }

    fn contains(&mut self, key: usize) -> bool {
        if key != 0 && self.keys[Self::slot(key)] == key {
            self.hits += 1;
            true
        } else {
            self.misses += 1;
            false
        }
    }

    fn remember(&mut self, key: usize) {
        self.keys[Self::slot(key)] = key;
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        HITS.fetch_add(self.hits, Ordering::Relaxed);
        MISSES.fetch_add(self.misses, Ordering::Relaxed);
    }
}

impl super::Deferred {
    fn keep_resource_exact(&mut self, resource: &ID3D12Resource) {
        let key = resource.as_raw() as usize;
        let cache = self.resource_kept.get_or_insert_with(Default::default);
        if cache.contains(key) {
            return;
        }
        // The owned interface-hierarchy upcast to IUnknown preserves the
        // exact typed interface pointer (not QueryInterface's canonical
        // identity); clone owns its AddRef. The existing kept vector is
        // never drained before Deferred is replaced, so the memo cannot
        // mistake a reused address for a live reference. On collision the
        // previous strong reference stays kept and a later miss is safe.
        self.kept.push(resource.clone().into());
        cache.remember(key);
    }
}

impl super::HostList {
    /// Typed resource hold, only deduplicated for this recording's lifetime.
    pub(crate) fn keep_resource(&self, resource: &ID3D12Resource) {
        if on() {
            self.deferred().keep_resource_exact(resource);
        } else {
            self.keep(resource);
        }
    }
}

pub(super) fn report() {
    if on() {
        tracing::debug!(
            hits = HITS.load(Ordering::Relaxed),
            misses = MISSES.load(Ordering::Relaxed),
            "typed resource holds, cumulative completed/discarded recordings"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn collision_is_a_miss_and_reset_is_empty() {
        let a = 16;
        let b = (32..1_000_000).step_by(16).find(|&b| Cache::slot(a) == Cache::slot(b)).unwrap();
        let mut cache = Cache::default();
        assert!(!cache.contains(a));
        cache.remember(a);
        assert!(cache.contains(a));
        assert!(!cache.contains(b));
        cache.remember(b);
        assert!(!cache.contains(a));
        assert!(cache.contains(b));
        let mut reset = Cache::default();
        assert!(!reset.contains(b));
        assert!(!reset.contains(0));
    }

    #[test]
    fn actual_resource_kept_until_deferred_reset() {
        let Ok(adapter) = super::super::warp_adapter() else { return };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: the WARP adapter and output pointer are valid.
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }.unwrap();
        let device = device.unwrap();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 4096, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: valid buffer description and output pointer.
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) }.unwrap();
        let buffer = buffer.unwrap();
        let mut deferred = super::super::Deferred::default();
        let before = super::super::references(&buffer);
        deferred.keep_resource_exact(&buffer);
        deferred.keep_resource_exact(&buffer);
        assert_eq!(deferred.kept.len(), 1);
        assert_eq!(deferred.kept[0].as_raw(), buffer.as_raw());
        assert_eq!(super::super::references(&buffer), before + 1);
        deferred = Default::default();
        assert_eq!(super::super::references(&buffer), before);
        assert!(deferred.resource_kept.is_none());
        deferred.keep_resource_exact(&buffer);
        assert_eq!(deferred.kept.len(), 1);
    }
}
