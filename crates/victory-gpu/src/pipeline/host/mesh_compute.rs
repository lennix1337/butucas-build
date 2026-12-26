//! The compute side of a mesh pipeline whose program's work a compute pass does (`VICTORY_MESH_COMPUTE`): its own
//! root signature, the graphics one's parameters as the mesh stage sees them, and its pipeline.

use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::{root_dword_cost, root_signature, static_samplers, while_memory_is_spent};
use crate::host::Host;

pub(crate) struct MeshCompute {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
    /// (graphics root parameter, compute root parameter) of every argument the mesh stage sees.
    pub(crate) arguments: Vec<(u32, u32)>,
    /// Its program takes a texture ([`victory_shader::emit::MeshCompute::takes_textures`]).
    pub(crate) takes_textures: bool,
    /// The root parameter of the buffer's view and of the draw's row: (graphics, compute).
    pub(crate) out: (u32, u32),
    pub(crate) row: (u32, u32),
}

fn view(register: u8, visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(register),
                RegisterSpace: victory_shader::emit::ROOT_CBV_SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: visibility,
    }
}

/// Makes the compute side for `forms` and, if it can be made, adds the two views the mesh stage reads to the
/// graphics parameters `params`. `None` with `params` as they were: the draw then runs the program as it is without
/// the option. The descriptor ranges `params` point at must be alive.
pub(super) fn make(
    host: &Host,
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    forms: &victory_shader::emit::MeshCompute,
) -> Option<MeshCompute> {
    let code = &forms.code[..];
    use victory_shader::emit::{SLOT_MESH_OUT, SLOT_MESH_ROW};
    let seen = |v: D3D12_SHADER_VISIBILITY| v == D3D12_SHADER_VISIBILITY_MESH || v == D3D12_SHADER_VISIBILITY_ALL;
    // A root signature holds 64 dwords; a root view is two.
    if root_dword_cost(params).is_none_or(|cost| cost + 4 > 64) {
        tracing::warn!(id = "E-GPU-MESH-COMPUTE-ROOT-FULL", "a listed mesh pipeline has no room for two more root views: it runs as without VICTORY_MESH_COMPUTE");
        return None;
    }
    // (Before a pipeline that reads it: without the buffer a converted draw could not run at all.)
    crate::host::mesh_compute::buffer()?;
    let read = [view(SLOT_MESH_OUT, D3D12_SHADER_VISIBILITY_MESH), view(SLOT_MESH_ROW, D3D12_SHADER_VISIBILITY_MESH)];
    // `victory preload` names a pipeline before it makes it, by the first name the making comes to: that has to be
    // the graphics pipeline's, so the compute side is neither made nor named here. Named by it, the preload took
    // all the graphics pipelines of one program for one and could certify none of them in its library.
    if super::super::library::naming() {
        params.extend(read);
        return None;
    }
    let mut arguments = Vec::new();
    let mut own = Vec::new();
    for (at, param) in params.iter().enumerate().filter(|(_, p)| seen(p.ShaderVisibility)) {
        arguments.push((at as u32, own.len() as u32));
        own.push(D3D12_ROOT_PARAMETER1 { ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL, ..*param });
    }
    let out = (params.len() as u32, own.len() as u32);
    let row = (out.0 + 1, out.1 + 1);
    own.push(view(SLOT_MESH_OUT, D3D12_SHADER_VISIBILITY_ALL));
    own.push(view(SLOT_MESH_ROW, D3D12_SHADER_VISIBILITY_ALL));
    let own_samplers: Vec<_> = samplers
        .iter()
        .filter(|s| seen(s.ShaderVisibility))
        .map(|s| D3D12_STATIC_SAMPLER_DESC { ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL, ..*s })
        .collect();
    let made = (|| -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>, ID3D12PipelineState)> {
        let (root, blob) = root_signature(&host.device, &own, &own_samplers, true)?;
        let _samplers = super::super::library::with_static_samplers(
            !own_samplers.is_empty(),
            static_samplers::requested(),
            static_samplers::cache_tag(&host.device, &own_samplers),
        );
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let name = super::super::library::name("mesh compute", &blob, &[code], "");
        let made = while_memory_is_spent(|| {
            super::super::library::pipeline(
                &name,
                // SAFETY: the description points at live data.
                |library, name| unsafe { library.LoadComputePipeline(name, &desc) },
                // SAFETY: as above.
                || unsafe { host.device.CreateComputePipelineState(&desc) },
            )
        })?;
        Ok((root, blob, made.pso))
    })();
    let (root, _, pso) = match made {
        Ok(made) => made,
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-MESH-COMPUTE-PIPELINE-REFUSED", "the compute side of a listed mesh pipeline was refused: it runs as without VICTORY_MESH_COMPUTE");
            host.log_messages();
            return None;
        }
    };
    params.extend(read);
    Some(MeshCompute { root, pso, arguments, takes_textures: forms.takes_textures, out, row })
}
