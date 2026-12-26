//! Replay experiment `VICTORY_REPLAY_ROOT` (replay only, diagnostics): the recorded root signatures with the data
//! of their constant and shader-resource views declared static while set at execute, as `VICTORY_ROOT_DATA_STATIC`
//! does in the layer. Bits: 1 constant buffer views, 2 shader resource views (root descriptors and the ranges of
//! tables), 4 the same for stages that store (a replay root signature is shared by many stages and does not know
//! which: any set bit among 2 and 4 turns both on). The picture can be wrong where a program reads through a view
//! what it writes through another view of the same memory: compare the render targets.

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// The blob again with the flags changed, or `None` where nothing changed or the blob was not understood.
pub(super) fn restyle(blob: &[u8], bits: u32) -> Option<Vec<u8>> {
    // SAFETY: the deserializer reads the supplied blob and owns its returned description, parameter and range
    // arrays until it is dropped; the new description points into this function's vectors, which outlive the
    // serialization call. No device is made.
    unsafe {
        let mut d: Option<ID3D12VersionedRootSignatureDeserializer> = None;
        D3D12CreateVersionedRootSignatureDeserializer(
            blob.as_ptr().cast(),
            blob.len(),
            &<ID3D12VersionedRootSignatureDeserializer as Interface>::IID,
            std::ptr::from_mut(&mut d).cast(),
        )
        .ok()?;
        let d = d?;
        let desc = d.GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1).ok()?;
        let desc = &desc.as_ref()?.Anonymous.Desc_1_1;
        let n = desc.NumParameters as usize;
        let params = if n == 0 { &[] } else { std::slice::from_raw_parts(desc.pParameters, n) };
        let cbv = bits & 1 != 0;
        let srv = bits & 6 != 0;
        let mut ranges: Vec<Vec<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
        let mut out: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
        let mut changed = false;
        for p in params {
            let mut q = *p;
            match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_CBV | D3D12_ROOT_PARAMETER_TYPE_SRV => {
                    let on = if p.ParameterType == D3D12_ROOT_PARAMETER_TYPE_CBV { cbv } else { srv };
                    let r = &mut q.Anonymous.Descriptor;
                    if on && r.Flags.0 & D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE.0 != 0 {
                        r.Flags = D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
                        changed = true;
                    }
                }
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                    let t = &p.Anonymous.DescriptorTable;
                    let src = std::slice::from_raw_parts(t.pDescriptorRanges, t.NumDescriptorRanges as usize);
                    let mut v = src.to_vec();
                    for r in &mut v {
                        let on = match r.RangeType {
                            D3D12_DESCRIPTOR_RANGE_TYPE_CBV => cbv,
                            D3D12_DESCRIPTOR_RANGE_TYPE_SRV => srv,
                            _ => false,
                        };
                        if on && r.Flags.0 & D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE.0 != 0 {
                            r.Flags = D3D12_DESCRIPTOR_RANGE_FLAGS(
                                (r.Flags.0 & !D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE.0)
                                    | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE.0,
                            );
                            changed = true;
                        }
                    }
                    ranges.push(v);
                    q.Anonymous.DescriptorTable.pDescriptorRanges = ranges.last()?.as_ptr();
                }
                _ => {}
            }
            out.push(q);
        }
        if !changed {
            return None;
        }
        let new = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: out.len() as u32,
                    pParameters: out.as_ptr(),
                    NumStaticSamplers: desc.NumStaticSamplers,
                    pStaticSamplers: desc.pStaticSamplers,
                    Flags: desc.Flags,
                },
            },
        };
        let mut b: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&new, &mut b, None).ok()?;
        let b = b?;
        Some(std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()).to_vec())
    }
}

/// `VICTORY_REPLAY_LATE` (`late.rs`): the blob with one more root constant at its end, in a register space of
/// `space`'s own, which no program reads. The parameters the lists set keep their places; the driver has never seen it.
pub(super) fn another(blob: &[u8], space: u32) -> Option<Vec<u8>> {
    // SAFETY: as `restyle`.
    unsafe {
        let mut d: Option<ID3D12VersionedRootSignatureDeserializer> = None;
        D3D12CreateVersionedRootSignatureDeserializer(
            blob.as_ptr().cast(),
            blob.len(),
            &<ID3D12VersionedRootSignatureDeserializer as Interface>::IID,
            std::ptr::from_mut(&mut d).cast(),
        )
        .ok()?;
        let d = d?;
        let desc = d.GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1).ok()?;
        let desc = &desc.as_ref()?.Anonymous.Desc_1_1;
        let n = desc.NumParameters as usize;
        let mut params = if n == 0 { Vec::new() } else { std::slice::from_raw_parts(desc.pParameters, n).to_vec() };
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: space, Num32BitValues: 1 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        let new = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    NumStaticSamplers: desc.NumStaticSamplers,
                    pStaticSamplers: desc.pStaticSamplers,
                    Flags: desc.Flags,
                },
            },
        };
        let mut b: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&new, &mut b, None).ok()?;
        let b = b?;
        Some(std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()).to_vec())
    }
}
