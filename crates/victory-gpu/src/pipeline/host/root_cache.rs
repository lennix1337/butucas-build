//! Sharing the immutable root signature objects made by pipeline workers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, Result};

const MAX_ENTRIES: usize = 2048;
const MAX_KEY_BYTES: usize = 4 << 20;
const MAX_STRUCTURAL_KEY_BYTES: usize = 1 << 20;

type Root = (ID3D12RootSignature, Arc<[u8]>);

#[derive(Default)]
struct Entries {
    roots: HashMap<Arc<[u8]>, ID3D12RootSignature>,
    key_bytes: usize,
    // An alias of an admitted serialized key, not another blob or driver object.
    structures: HashMap<Box<[u32]>, Arc<[u8]>>,
    structural_key_bytes: usize,
}

impl Entries {
    fn root(&self, bytes: &[u8]) -> Option<Root> {
        self.roots.get_key_value(bytes).map(|(key, root)| (root.clone(), key.clone()))
    }

    fn structural(&self, key: &[u32]) -> Option<Root> {
        self.root(self.structures.get(key)?)
    }

    fn remember_structure(&mut self, key: Box<[u32]>, bytes: &Arc<[u8]>) {
        let size = std::mem::size_of_val(&*key);
        if self.structures.len() < MAX_ENTRIES
            && size <= MAX_STRUCTURAL_KEY_BYTES - self.structural_key_bytes
            && !self.structures.contains_key(&*key)
            && let Some((stored, _)) = self.roots.get_key_value(&**bytes)
        {
            self.structures.insert(key, stored.clone());
            self.structural_key_bytes += size;
        }
    }
}

struct RootCache {
    // Keep the device alive with its cache, so its interface identity cannot
    // be recycled. Other devices never consult these entries.
    device: ID3D12Device,
    entries: Mutex<Entries>,
}

impl RootCache {
    fn new(device: &ID3D12Device) -> Self {
        Self { device: device.clone(), entries: Mutex::default() }
    }

    fn create(&self, device: &ID3D12Device, bytes: Arc<[u8]>) -> Result<Root> {
        if self.device.as_raw() != device.as_raw() || bytes.len() > MAX_KEY_BYTES {
            return Ok((make(device, &bytes)?, bytes));
        }
        if let Some(root) = self.entries.lock().unwrap().root(&bytes) {
            return Ok(root);
        }
        // Driver creation may be slow. Never serialize it across workers.
        // Two concurrent misses may create twice; both use the same cached
        // object if admitted. Errors are never entered into the cache.
        let made = make(device, &bytes)?;
        let mut entries = self.entries.lock().unwrap();
        if let Some(root) = entries.root(&bytes) {
            return Ok(root);
        }
        if entries.roots.len() < MAX_ENTRIES && bytes.len() <= MAX_KEY_BYTES - entries.key_bytes {
            entries.roots.insert(bytes.clone(), made.clone());
            entries.key_bytes += bytes.len();
        }
        Ok((made, bytes))
    }

    fn get_or_create(
        &self,
        device: &ID3D12Device,
        key: Option<Box<[u32]>>,
        serialize: impl FnOnce() -> Result<Arc<[u8]>>,
    ) -> Result<Root> {
        if self.device.as_raw() != device.as_raw() {
            return self.create(device, serialize()?);
        }
        if let Some(key) = &key
            && let Some(root) = self.entries.lock().unwrap().structural(key)
        {
            return Ok(root);
        }
        // Neither serialization nor driver creation runs under the cache lock.
        let root = self.create(device, serialize()?)?;
        if let Some(key) = key {
            self.entries.lock().unwrap().remember_structure(key, &root.1);
        }
        Ok(root)
    }
}

/// The complete version-1.1 description, in order, without pointer values or
/// padding. Keep exact equality rather than trusting a digest collision.
/// # Safety
/// Each table parameter with a nonzero range count must point at
/// that many live, initialized ranges, and each parameter's tag selects
/// its initialized union member.
unsafe fn structural_key(
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
) -> Option<Box<[u32]>> {
    let mut key = vec![flags.0 as u32, u32::try_from(params.len()).ok()?];
    for p in params {
        key.extend([p.ParameterType.0 as u32, p.ShaderVisibility.0 as u32]);
        // SAFETY: the caller supplies the active union arms and live ranges.
        unsafe {
            match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                    let t = p.Anonymous.DescriptorTable;
                    key.push(t.NumDescriptorRanges);
                    if t.NumDescriptorRanges != 0 {
                        if t.pDescriptorRanges.is_null() {
                            return None;
                        }
                        for r in std::slice::from_raw_parts(t.pDescriptorRanges, t.NumDescriptorRanges as usize) {
                            key.extend([
                                r.RangeType.0 as u32, r.NumDescriptors, r.BaseShaderRegister,
                                r.RegisterSpace, r.Flags.0 as u32, r.OffsetInDescriptorsFromTableStart,
                            ]);
                        }
                    }
                }
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                    let c = p.Anonymous.Constants;
                    key.extend([c.ShaderRegister, c.RegisterSpace, c.Num32BitValues]);
                }
                D3D12_ROOT_PARAMETER_TYPE_CBV | D3D12_ROOT_PARAMETER_TYPE_SRV | D3D12_ROOT_PARAMETER_TYPE_UAV => {
                    let d = p.Anonymous.Descriptor;
                    key.extend([d.ShaderRegister, d.RegisterSpace, d.Flags.0 as u32]);
                }
                _ => return None,
            }
        }
    }
    key.push(u32::try_from(samplers.len()).ok()?);
    for s in samplers {
        key.extend([
            s.Filter.0 as u32, s.AddressU.0 as u32, s.AddressV.0 as u32, s.AddressW.0 as u32,
            s.MipLODBias.to_bits(), s.MaxAnisotropy, s.ComparisonFunc.0 as u32, s.BorderColor.0 as u32,
            s.MinLOD.to_bits(), s.MaxLOD.to_bits(), s.ShaderRegister, s.RegisterSpace, s.ShaderVisibility.0 as u32,
        ]);
    }
    Some(key.into_boxed_slice())
}

fn make(device: &ID3D12Device, bytes: &[u8]) -> Result<ID3D12RootSignature> {
    // SAFETY: the serialized root signature bytes remain live throughout
    // this synchronous D3D12 call.
    let result = unsafe { device.CreateRootSignature(0, bytes) };
    if let Err(e) = &result {
        tracing::warn!(error = %e, serialized_bytes = bytes.len(), "CreateRootSignature refused a serialized root signature");
    }
    result
}

/// VICTORY_ROOT_SIGNATURE_CACHE=0 disables reuse of exactly equal serialized
/// root signatures on the host device. On by default, read once. The process
/// has one host device; cache-only strong references and key bytes are
/// bounded, and new layouts beyond either limit use the original path.
/// VICTORY_ROOT_SIGNATURE_STRUCTURAL=1 (off by default) also skips
/// serialization of known descriptions. It adds at most 2048 aliases and
/// 1 MiB of structural keys, sharing the serialized cache's bytes and roots.
/// # Safety
/// Same description validity requirements as `structural_key`.
pub(super) unsafe fn create(
    device: &ID3D12Device,
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    serialize: impl FnOnce() -> Result<Arc<[u8]>>,
) -> Result<Root> {
    static ON: OnceLock<bool> = OnceLock::new();
    static STRUCTURAL: OnceLock<bool> = OnceLock::new();
    static CACHE: OnceLock<RootCache> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("VICTORY_ROOT_SIGNATURE_CACHE").is_none_or(|v| v != "0")) {
        let cache = CACHE.get_or_init(|| RootCache::new(device));
        let key = if cache.device.as_raw() == device.as_raw()
            && *STRUCTURAL.get_or_init(|| std::env::var_os("VICTORY_ROOT_SIGNATURE_STRUCTURAL").is_some_and(|v| v == "1"))
        {
            // SAFETY: forwarded from this function's caller.
            unsafe { structural_key(flags, params, samplers) }
        } else {
            None
        };
        return cache.get_or_create(device, key, serialize);
    }
    let bytes = serialize()?;
    Ok((make(device, &bytes)?, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_keys_compare_fields_not_addresses_or_padding() {
        let range = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 2,
            BaseShaderRegister: 3,
            RegisterSpace: 4,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let a = [range];
        let b = [range];
        let table = |ranges: &[D3D12_DESCRIPTOR_RANGE1]| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: ranges.len() as u32,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let constants = |n| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 1, RegisterSpace: 2, Num32BitValues: n },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let root = |flags| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 5, RegisterSpace: 6, Flags: flags },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxAnisotropy: 1,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;
        let d = D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE;
        let key = |flags, params: &[D3D12_ROOT_PARAMETER1], samplers: &[D3D12_STATIC_SAMPLER_DESC]| {
            // SAFETY: the fixtures keep their tagged parameters and range arrays alive.
            unsafe { structural_key(flags, params, samplers).unwrap() }
        };
        let params = [table(&a), constants(4), root(d)];
        let base = key(flags, &params, &[sampler]);
        assert_eq!(base, key(flags, &[table(&b), constants(4), root(d)], &[sampler]));
        assert_ne!(base, key(D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, &params, &[sampler]));
        assert_ne!(base, key(flags, &[constants(4), table(&a), root(d)], &[sampler]));
        assert_ne!(base, key(flags, &[table(&a), constants(8), root(d)], &[sampler]));
        assert_ne!(base, key(flags, &[table(&a), constants(4), root(D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC)], &[sampler]));
        let changed = [D3D12_DESCRIPTOR_RANGE1 { RegisterSpace: 9, ..range }];
        assert_ne!(base, key(flags, &[table(&changed), constants(4), root(d)], &[sampler]));
        let mut visible = params;
        visible[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        assert_ne!(base, key(flags, &visible, &[sampler]));
        let different = D3D12_STATIC_SAMPLER_DESC { MipLODBias: -0.0, ..sampler };
        assert_ne!(base, key(flags, &params, &[different]));
        assert_ne!(base, key(flags, &params, &[]));
    }

    #[test]
    fn exact_root_bytes_share_only_one_entry() {
        let Some(host) = crate::host::host() else { return };
        let (_, compute) = super::super::root_signature(&host.device, &[], &[], true).unwrap();
        let (_, graphics) = super::super::root_signature(&host.device, &[], &[], false).unwrap();
        assert_ne!(compute, graphics);
        let cache = RootCache::new(&host.device);
        let (a, bytes_a) = cache.create(&host.device, compute.clone()).unwrap();
        let (b, bytes_b) = cache.create(&host.device, Arc::from(&*compute)).unwrap();
        let (c, _) = cache.create(&host.device, graphics.clone()).unwrap();
        assert_eq!(a.as_raw(), b.as_raw());
        assert!(Arc::ptr_eq(&bytes_a, &bytes_b));
        assert_ne!(a.as_raw(), c.as_raw());
        let key = vec![1u32].into_boxed_slice();
        let (first, first_bytes) = cache.get_or_create(&host.device, Some(key.clone()), || Ok(compute.clone())).unwrap();
        let (hit, hit_bytes) = cache.get_or_create(&host.device, Some(key), || panic!("structural hit serialized")).unwrap();
        assert_eq!(first.as_raw(), hit.as_raw());
        assert!(Arc::ptr_eq(&first_bytes, &hit_bytes));
        // A description for a refused/unadmitted blob cannot create an alias.
        let mut entries = cache.entries.lock().unwrap();
        entries.remember_structure(vec![2].into_boxed_slice(), &Arc::from(&b"unknown"[..]));
        assert!(entries.structural(&[2]).is_none());
        entries.remember_structure(vec![3; MAX_STRUCTURAL_KEY_BYTES / 4 + 1].into_boxed_slice(), &compute);
        assert_eq!(entries.structures.len(), 1);
        assert_eq!(entries.structural_key_bytes, 4);
        assert_eq!(entries.roots.len(), 2);
        assert_eq!(entries.key_bytes, compute.len() + graphics.len());
    }
}
