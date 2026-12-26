//! Reuse only the driver's size query, never a build or a pending AS.
//! Key the complete ordered description, including exact GPU addresses.
//! Prebuild does not read the contents at those addresses.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;

const N: usize = 1024;
const MAX_GEOMETRIES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Audit,
    On,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    // On by default; 0 bypasses the cache, audit checks every hit.
    *MODE.get_or_init(|| match std::env::var("VICTORY_RT_PREBUILD_CACHE").as_deref() {
        Ok("0") => Mode::Off,
        Ok("audit") => Mode::Audit,
        _ => Mode::On,
    })
}

#[derive(Debug, Hash, PartialEq, Eq)]
struct Triangle {
    flags: i32,
    index_format: i32,
    vertex_format: i32,
    indices: u32,
    vertices: u32,
    stride: u64,
    addresses: [u64; 3],
}

impl Triangle {
    fn read(desc: &D3D12_RAYTRACING_GEOMETRY_DESC) -> Option<Self> {
        if desc.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            return None;
        }
        // SAFETY: the discriminator was checked.
        let t = unsafe { desc.Anonymous.Triangles };
        Some(Self {
            flags: desc.Flags.0,
            index_format: t.IndexFormat.0,
            vertex_format: t.VertexFormat.0,
            indices: t.IndexCount,
            vertices: t.VertexCount,
            stride: t.VertexBuffer.StrideInBytes,
            addresses: [
                t.Transform3x4,
                t.IndexBuffer,
                t.VertexBuffer.StartAddress,
            ],
        })
    }
}

#[derive(Debug, Hash, PartialEq, Eq)]
enum Kind {
    Top { instances: u32, address: u64 },
    One(Triangle),
    Many(Box<[Triangle]>),
}

#[derive(Debug, Hash, PartialEq, Eq)]
struct Key {
    // Exactly the D3D12 flags passed to the driver, including PERFORM_UPDATE
    // when requested. Full-build sizing with that bit cleared is a separate key.
    effective_flags: i32,
    kind: Kind,
}

impl Key {
    fn read(
        d: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
        geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    ) -> Option<Self> {
        if d.DescsLayout != D3D12_ELEMENTS_LAYOUT_ARRAY {
            return None;
        }
        let kind = if d.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
            && geometries.is_empty()
        {
            // SAFETY: the discriminator is TOP_LEVEL.
            Kind::Top {
                instances: d.NumDescs,
                // SAFETY: `d.Type` is `TOP_LEVEL`, so `InstanceDescs` is the active union field.
                address: unsafe { d.Anonymous.InstanceDescs },
            }
        } else if d.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
            && d.NumDescs as usize == geometries.len()
            && (1..=MAX_GEOMETRIES).contains(&geometries.len())
            // SAFETY: the discriminator and descriptor layout were checked.
            && unsafe { d.Anonymous.pGeometryDescs == geometries.as_ptr() }
        {
            match geometries {
                [one] => Kind::One(Triangle::read(one)?),
                many => Kind::Many(many.iter().map(Triangle::read).collect::<Option<_>>()?),
            }
        } else {
            return None;
        };
        Some(Self {
            effective_flags: d.Flags.0,
            kind,
        })
    }

    fn slot(&self) -> usize {
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        hash.finish() as usize & (N - 1)
    }
}

type Sizes = [u64; 3];

pub(super) struct Cache {
    // Fixed for this device cache. No caller can use On against an Audit cache.
    mode: Mode,
    // The bool marks an entry the driver confirmed on its first reuse.
    slots: Box<[Mutex<Option<(Key, Sizes, bool)>>]>,
    disabled: AtomicBool,
    stats: [AtomicU64; 4],
}

impl Cache {
    pub(super) fn new() -> Self {
        Self::for_mode(mode())
    }

    fn for_mode(configured: Mode) -> Self {
        let slots = if configured == Mode::Off {
            Box::default()
        } else {
            (0..N).map(|_| Mutex::new(None)).collect()
        };
        Self {
            mode: configured,
            slots,
            disabled: AtomicBool::new(false),
            stats: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    /// No driver call under a lock. Contention, unsupported descriptions
    /// and failed sizing all use the original path. Audit compares every exact
    /// hit; On compares the first reuse of each entry and serves it only after
    /// the driver agreed. A changed address is a miss, not a confirmed hit.
    /// Any difference disables the cache. A valid miss may replace a
    /// colliding key in the single slot.
    fn get(&self, key: Key, driver: impl FnOnce() -> Sizes) -> Sizes {
        if self.mode == Mode::Off || self.disabled.load(Ordering::Acquire) {
            return driver();
        }
        let slot = &self.slots[key.slot()];
        let old = slot.try_lock().ok().and_then(|entry| {
            entry
                .as_ref()
                .filter(|(before, _, _)| *before == key)
                .map(|(_, sizes, verified)| (*sizes, *verified))
        });
        if let Some((old, verified)) = old {
            self.stats[0].fetch_add(1, Ordering::Relaxed);
            if self.mode == Mode::On && verified {
                return old;
            }
            // The compared call returns the driver's sizes, never the sample.
            self.stats[2].fetch_add(1, Ordering::Relaxed);
            let actual = driver();
            if actual != old {
                self.stats[3].fetch_add(1, Ordering::Relaxed);
                if !self.disabled.swap(true, Ordering::AcqRel) {
                    tracing::info!(?old, ?actual, "RT prebuild cache disabled: driver sizing changed for identical inputs");
                }
            } else if self.mode == Mode::On
                && let Ok(mut entry) = slot.try_lock()
                && let Some((before, sizes, verified)) = entry.as_mut()
                && *before == key
                && *sizes == old
            {
                *verified = true;
            }
            return actual;
        }
        self.stats[1].fetch_add(1, Ordering::Relaxed);
        let sizes = driver();
        if sizes[0] != 0
            && let Ok(mut entry) = slot.try_lock()
        {
            *entry = Some((key, sizes, false));
        }
        sizes
    }

    pub(super) fn query(
        &self,
        device: &ID3D12Device5,
        top: bool,
        flags: u32,
        count: u32,
        geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
        instances: u64,
    ) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
        let inputs = super::describe::host_inputs(top, flags, count, geometries, instances);
        let driver = || {
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            // SAFETY: the callers' host descriptors stay live through the
            // call. No GPU allocation or memory is dereferenced by prebuild.
            unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
            [
                info.ResultDataMaxSizeInBytes,
                info.ScratchDataSizeInBytes,
                info.UpdateScratchDataSizeInBytes,
            ]
        };
        let [result, scratch, update] = if self.slots.is_empty() {
            driver()
        } else if let Some(key) = Key::read(&inputs, geometries) {
            self.get(key, driver)
        } else {
            driver()
        };
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
            ResultDataMaxSizeInBytes: result,
            ScratchDataSizeInBytes: scratch,
            UpdateScratchDataSizeInBytes: update,
        }
    }

    pub(super) fn report(&self) {
        if !self.slots.is_empty() {
            let [hit, miss, checked, mismatch] =
                self.stats.each_ref().map(|s| s.load(Ordering::Relaxed));
            tracing::info!(
                "RT prebuild cache totals: {hit} hits, {miss} misses, {checked} driver audits, {mismatch} differences"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32G32B32_FLOAT,
    };

    fn triangle(address: u64) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: DXGI_FORMAT_R16_UINT,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: 30,
                    VertexCount: 30,
                    IndexBuffer: address,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: address,
                        StrideInBytes: 12,
                    },
                },
            },
        }
    }

    fn key(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC], flags: u32) -> Key {
        Key::read(
            &super::super::describe::host_inputs(false, flags, 0, geometries, 0),
            geometries,
        )
        .unwrap()
    }

    #[test]
    fn cache_key_covers_exact_addresses_and_ordered_inputs() {
        let normal = triangle(0x1000);
        let relocated = triangle(0x2000);
        let reference = key(&[normal], 1);
        assert_ne!(reference, key(&[relocated], 1));
        assert_ne!(reference, key(&[triangle(0)], 1));
        assert_ne!(reference, key(&[normal], 2));
        let mut changed = normal;
        changed.Flags = D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE;
        assert_ne!(reference, key(&[changed], 1));
        changed = normal;
        changed.Anonymous.Triangles.Transform3x4 = 0x1000;
        assert_ne!(reference, key(&[changed], 1));
        changed = normal;
        changed.Anonymous.Triangles.VertexCount = 31;
        assert_ne!(reference, key(&[changed], 1));
        assert_ne!(key(&[normal, changed], 1), key(&[changed, normal], 1));
        let input = |n, at| super::super::describe::host_inputs(true, 0, n, &[], at);
        assert_ne!(Key::read(&input(6, 64), &[]), Key::read(&input(6, 128), &[]));
        assert_ne!(Key::read(&input(6, 64), &[]), Key::read(&input(6, 0), &[]));
        assert_ne!(Key::read(&input(6, 64), &[]), Key::read(&input(7, 64), &[]));
    }

    #[test]
    fn confirmed_entry_cannot_answer_a_relocated_query() {
        let cache = Cache::for_mode(Mode::On);
        let original = || key(&[triangle(0x1000)], 0);
        let relocated = || key(&[triangle(0x2000)], 0);
        assert_eq!(cache.get(original(), || [11, 4, 7]), [11, 4, 7]);
        assert_eq!(cache.get(original(), || [11, 4, 7]), [11, 4, 7]);
        assert_eq!(cache.get(relocated(), || [12, 5, 8]), [12, 5, 8]);
    }

    #[test]
    fn collisions_and_invalid_sizes_cannot_answer_a_different_query() {
        let cache = Cache::for_mode(Mode::On);
        let top = |n| Key {
            effective_flags: 0,
            kind: Kind::Top {
                instances: n,
                address: 64,
            },
        };
        let other = (1..).find(|&n| top(n).slot() == top(0).slot()).unwrap();
        assert_eq!(cache.get(top(0), || [32, 1, 2]), [32, 1, 2]);
        assert_eq!(cache.get(top(other), || [33, 4, 5]), [33, 4, 5]);
        assert_eq!(cache.get(top(other), || [33, 4, 5]), [33, 4, 5]);
        assert_eq!(cache.get(top(other), || unreachable!()), [33, 4, 5]);
        assert_eq!(cache.get(top(0), || [0, 0, 0]), [0, 0, 0]);
        assert_eq!(cache.get(top(0), || [36, 1, 2]), [36, 1, 2]);
    }

    #[test]
    fn full_build_and_update_do_not_share_sizes() {
        use super::super::describe::{PERFORM_UPDATE, host_inputs};
        let cache = Cache::for_mode(Mode::On);
        let key = |flags| Key::read(&host_inputs(true, flags, 4, &[], 64), &[]).unwrap();
        let flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
        assert_ne!(key(flags), key(flags | PERFORM_UPDATE));
        assert_eq!(cache.get(key(flags), || [11, 4, 7]), [11, 4, 7]);
        assert_eq!(cache.get(key(flags | PERFORM_UPDATE), || [12, 5, 8]), [12, 5, 8]);
    }

    #[test]
    fn audit_first_hit_returns_driver_sizes() {
        let cache = Cache::for_mode(Mode::Audit);
        let top = || Key {
            effective_flags: 1,
            kind: Kind::Top { instances: 4, address: 64 },
        };
        assert_eq!(cache.get(top(), || [11, 4, 7]), [11, 4, 7]);
        assert_eq!(cache.get(top(), || [12, 5, 8]), [12, 5, 8]);
        assert!(cache.disabled.load(Ordering::Acquire));
        assert_eq!(cache.get(top(), || [22, 8, 3]), [22, 8, 3]);
        assert_eq!(cache.stats[2].load(Ordering::Relaxed), 1);
        assert_eq!(cache.stats[3].load(Ordering::Relaxed), 1);
    }

    #[test]
    fn on_mode_serves_an_entry_only_after_the_driver_confirmed_it() {
        let cache = Cache::for_mode(Mode::On);
        let top = || Key {
            effective_flags: 0,
            kind: Kind::Top { instances: 4, address: 64 },
        };
        assert_eq!(cache.get(top(), || [11, 4, 7]), [11, 4, 7]);
        // First reuse: a different driver answer wins and disables the cache.
        assert_eq!(cache.get(top(), || [12, 5, 8]), [12, 5, 8]);
        assert!(cache.disabled.load(Ordering::Acquire));
        assert_eq!(cache.get(top(), || [13, 6, 9]), [13, 6, 9]);

        let cache = Cache::for_mode(Mode::On);
        assert_eq!(cache.get(top(), || [11, 4, 7]), [11, 4, 7]);
        assert_eq!(cache.get(top(), || [11, 4, 7]), [11, 4, 7]);
        assert_eq!(cache.get(top(), || unreachable!()), [11, 4, 7]);
        assert!(!cache.disabled.load(Ordering::Acquire));
        assert_eq!(cache.stats[2].load(Ordering::Relaxed), 1);
    }
}
