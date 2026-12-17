//! Optional deterministic sampler registration before other host roots exist.
//! Adapted from VODKA (skuza-oss), larp #1858/#3431: NVIDIA cached PSOs
//! can retain process-specific static sampler indices. The inventory here
//! is learned from effective host descriptors, outside the source tree.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, Result};

type Words = [u32; 10];
const LIMIT: usize = 256;
const FILE_LIMIT: usize = LIMIT * 128;

/// VICTORY_STATIC_SAMPLER_PRIME=1: learn and prime the samplers from
/// VICTORY_STATIC_SAMPLER_INVENTORY (an absolute external file path).
/// A missing inventory is learned on the first run; only the complete
/// successful startup snapshot can qualify a PSO for reuse on later runs.
pub(super) fn requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STATIC_SAMPLER_PRIME").is_some_and(|v| v == "1"))
}

struct Primed {
    device: ID3D12Device,
    inventory: BTreeSet<Words>,
    tag: Option<[u8; 32]>,
    // Keep the driver's registrations alive, even after a partial failure.
    _roots: Vec<ID3D12RootSignature>,
    path: PathBuf,
    seen: Mutex<BTreeSet<Words>>,
}

static PRIMED: OnceLock<Primed> = OnceLock::new();

fn words(s: &D3D12_STATIC_SAMPLER_DESC) -> Words {
    [
        s.Filter.0 as u32, s.AddressU.0 as u32, s.AddressV.0 as u32, s.AddressW.0 as u32,
        s.MipLODBias.to_bits(), s.MaxAnisotropy, s.ComparisonFunc.0 as u32,
        s.BorderColor.0 as u32, s.MinLOD.to_bits(), s.MaxLOD.to_bits(),
    ]
}

fn decode(text: &str) -> Option<BTreeSet<Words>> {
    let mut inventory = BTreeSet::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let mut entry = [0; 10];
        for word in &mut entry {
            *word = u32::from_str_radix(fields.next()?, 16).ok()?;
        }
        if fields.next().is_some() {
            return None;
        }
        inventory.insert(entry);
        if inventory.len() > LIMIT {
            return None;
        }
    }
    Some(inventory)
}

fn encode(entry: &Words) -> String {
    entry.iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>().join(" ") + "\n"
}

fn load(path: &Path) -> Option<BTreeSet<Words>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(BTreeSet::new()),
        Err(_) => return None,
    };
    let mut text = String::new();
    file.take((FILE_LIMIT + 1) as u64).read_to_string(&mut text).ok()?;
    if text.len() > FILE_LIMIT || !text.is_empty() && !text.ends_with('\n') {
        return None;
    }
    decode(&text)
}

fn fingerprint(inventory: &BTreeSet<Words>) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"static sampler inventory v1");
    for entry in inventory {
        for word in entry {
            h.update(&word.to_le_bytes());
        }
    }
    *h.finalize().as_bytes()
}

fn native_nvidia(device: &ID3D12Device) -> bool {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    // SAFETY: query the already loaded system module and the adapter identity.
    unsafe {
        let Ok(module) = GetModuleHandleW(windows::core::w!("ntdll.dll")) else {
            return false;
        };
        if GetProcAddress(module, windows::core::s!("wine_get_version")).is_some() {
            return false;
        }
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
            .and_then(|a| a.GetDesc1())
            .is_ok_and(|d| d.VendorId == 0x10de)
    }
}

fn root(device: &ID3D12Device, w: &Words) -> Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        ..Default::default()
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumStaticSamplers: 1,
        pStaticSamplers: &sampler,
        ..Default::default()
    };
    // SAFETY: the sampler lives through serialization and the returned
    // blob remains alive through synchronous root creation.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

/// Called by host initialization before any other root signature is created.
pub(super) fn prime(device: &ID3D12Device) {
    if !requested() || !native_nvidia(device) {
        return;
    }
    let Some(path) = std::env::var_os("VICTORY_STATIC_SAMPLER_INVENTORY").map(PathBuf::from)
        .filter(|p| p.is_absolute() && victory_core::ensure_outside_repo(p).is_ok()) else {
        tracing::info!("static sampler priming: no external inventory path; library bypass");
        return;
    };
    let Some(inventory) = load(&path) else {
        tracing::info!("static sampler priming: invalid inventory; library bypass");
        return;
    };
    let mut roots = Vec::with_capacity(inventory.len());
    for w in &inventory {
        match root(device, w) {
            Ok(root) => roots.push(root),
            Err(_) => break,
        }
    }
    let tag = (!inventory.is_empty() && roots.len() == inventory.len()).then(|| fingerprint(&inventory));
    tracing::info!(samplers = inventory.len(), made = roots.len(), reusable = tag.is_some(), "static sampler priming");
    let seen = Mutex::new(inventory.clone());
    let _ = PRIMED.set(Primed { device: device.clone(), inventory, tag, _roots: roots, path, seen });
}

fn all_known(inventory: &BTreeSet<Words>, entries: &[D3D12_STATIC_SAMPLER_DESC]) -> bool {
    entries.iter().all(|s| inventory.contains(&words(s)))
}

/// Only roots whose effective static samplers were all registered at startup
/// can use the tagged library names. Newly observed samplers are recorded for
/// the next process, never admitted to this process's startup snapshot.
pub(super) fn cache_tag(device: &ID3D12Device, samplers: &[D3D12_STATIC_SAMPLER_DESC]) -> Option<[u8; 32]> {
    let primed = PRIMED.get().filter(|p| p.device.as_raw() == device.as_raw())?;
    if samplers.is_empty() {
        return None;
    }
    if all_known(&primed.inventory, samplers) {
        return primed.tag;
    }
    let mut seen = primed.seen.lock().unwrap_or_else(|e| e.into_inner());
    for s in samplers {
        let w = words(s);
        if seen.len() < LIMIT && seen.insert(w) {
            let recorded = std::fs::OpenOptions::new().create(true).append(true).open(&primed.path)
                .and_then(|mut f| f.write_all(encode(&w).as_bytes()));
            if recorded.is_err() {
                tracing::info!("static sampler inventory: could not record an entry");
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_order_is_stable_and_unknown_does_not_qualify() {
        let a = D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER_MIN_MAG_MIP_POINT, ..Default::default() };
        let b = D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR, ..a };
        let c = D3D12_STATIC_SAMPLER_DESC { MipLODBias: 0.25, ..a };
        let ab = decode(&(encode(&words(&a)) + &encode(&words(&b)))).unwrap();
        let ba = decode(&(encode(&words(&b)) + &encode(&words(&a)) + &encode(&words(&a)))).unwrap();
        assert_eq!(ab, ba);
        assert_eq!(fingerprint(&ab), fingerprint(&ba));
        assert!(all_known(&ab, &[a, b]));
        assert!(!all_known(&ab, &[a, c]));
        assert_ne!(fingerprint(&ab), fingerprint(&BTreeSet::from([words(&a)])));
        assert!(decode("1 2 3").is_none());
    }
}
