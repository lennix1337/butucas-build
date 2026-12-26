//! Host D3D12 checks for emitted shaders: pipeline creation and, for
//! tests, drawing a full-screen triangle and reading the target back.

use std::ffi::CString;

use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR};

use super::HostShader;
use super::container::SigElement;
use crate::dxbc::{Container, FourCC};

pub struct Host {
    pub device: ID3D12Device,
    /// The last to go: the software renderer is one test's at a time ([`WARP`]).
    _turn: Option<std::sync::MutexGuard<'static, ()>>,
}

/// Several tests drawing on the system's software renderer at once end it: one of its own threads reads behind the end of
/// its own list (two of four runs of the drawing tests; none of 84 with one test alone).
static WARP: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What the stage declares that a pipeline must match.
fn sig(dxil: &[u8], fourcc: FourCC) -> Result<Vec<SigElement>, String> {
    let c = Container::parse(dxil).map_err(|e| e.to_string())?;
    match c.part(fourcc) {
        Some(p) => super::signature(p.data).map_err(|e| e.to_string()),
        None => Ok(Vec::new()),
    }
}

fn format(e: &SigElement) -> DXGI_FORMAT {
    let i = usize::from(e.cols.clamp(1, 4)) - 1;
    match e.comp {
        9 => [
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32G32_FLOAT,
            DXGI_FORMAT_R32G32B32_FLOAT,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
        ][i],
        4 => [
            DXGI_FORMAT_R32_SINT,
            DXGI_FORMAT_R32G32_SINT,
            DXGI_FORMAT_R32G32B32_SINT,
            DXGI_FORMAT_R32G32B32A32_SINT,
        ][i],
        _ => [
            DXGI_FORMAT_R32_UINT,
            DXGI_FORMAT_R32G32_UINT,
            DXGI_FORMAT_R32G32B32_UINT,
            DXGI_FORMAT_R32G32B32A32_UINT,
        ][i],
    }
}

fn target_format(e: &SigElement) -> DXGI_FORMAT {
    match e.comp {
        9 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        4 => DXGI_FORMAT_R32G32B32A32_SINT,
        _ => DXGI_FORMAT_R32G32B32A32_UINT,
    }
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

impl Host {
    /// The high-performance adapter, or WARP with `warp` (or `VICTORY_WARP=1`).
    pub fn new(warp: bool) -> Result<Self, String> {
        let warp = warp || std::env::var("VICTORY_WARP").is_ok_and(|v| v == "1");
        let turn = warp.then(|| WARP.lock().unwrap_or_else(|e| e.into_inner()));
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            // `VICTORY_D3D12_DEBUG`: the debug layer, whose messages a
            // refused pipeline's error then carries.
            if std::env::var_os("VICTORY_D3D12_DEBUG").is_some() {
                let mut debug: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(debug) = debug
                {
                    debug.EnableDebugLayer();
                }
            }
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                // Match the runtime on PCs whose integrated GPU is adapter 0.
                // Older DXGI versions retain the system's default selection.
                let adapter = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
                    .and_then(|factory| {
                        factory.EnumAdapterByGpuPreference::<IDXGIAdapter>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                    })
                    .and_then(|adapter| adapter.cast::<windows::core::IUnknown>())
                    .ok();
                D3D12CreateDevice(adapter.as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                // A machine without a graphics card gives the software
                // adapter as its default device (a hosted test runner,
                // whose first adapter is a display stub that cannot make a
                // device): that is no hardware device, and the tests that
                // ask for one skip it, as they do where there is none.
                if let Some(made) = &device {
                    let factory: IDXGIFactory4 =
                        CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                    if let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                        && let Ok(desc) = adapter.GetDesc1()
                        && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                    {
                        return Err("the selected device is the software adapter".to_owned());
                    }
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut sm).cast(),
                    size_of_val(&sm) as u32,
                )
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!(
                    "the device supports SM {:#x} only",
                    sm.HighestShaderModel.0
                ));
            }
            Ok(Host { device, _turn: turn })
        }
    }

    /// The root signature translated shaders expect: user data per stage
    /// at `b0`, immediate samplers per stage at `s<n>`, heaps directly
    /// indexed.
    pub fn root_signature(
        &self,
        vs: &HostShader,
        ps: &HostShader,
    ) -> Result<ID3D12RootSignature, String> {
        self.root_signature_for(&[
            (vs, D3D12_SHADER_VISIBILITY_VERTEX),
            (ps, D3D12_SHADER_VISIBILITY_PIXEL),
        ])
    }

    /// The root signature for these stages: user data of stage k is root
    /// parameter k, root views follow.
    pub fn root_signature_for(
        &self,
        stages: &[(&HostShader, D3D12_SHADER_VISIBILITY)],
    ) -> Result<ID3D12RootSignature, String> {
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = stages
            .iter()
            .map(|&(s, vis)| D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: super::USER_DATA_SPACE,
                        Num32BitValues: s.user_data_dwords().max(1),
                    },
                },
                ShaderVisibility: vis,
            })
            .collect();
        // By slot, then kind: 0 CBV, 1 SRV, 2 UAV.
        let mut views: Vec<(u8, u8)> = stages
            .iter()
            .flat_map(|(s, _)| {
                let cbvs = s.root_cbvs.iter().map(|&r| (r, 0));
                let srvs = s.root_srvs.iter().map(|&r| (r, 1));
                cbvs.chain(srvs).chain(s.root_uavs.iter().map(|&r| (r, 2)))
            })
            .collect();
        views.sort_unstable();
        views.dedup();
        for (slot, kind) in views {
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: match kind {
                    1 => D3D12_ROOT_PARAMETER_TYPE_SRV,
                    2 => D3D12_ROOT_PARAMETER_TYPE_UAV,
                    _ => D3D12_ROOT_PARAMETER_TYPE_CBV,
                },
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(slot),
                        RegisterSpace: super::ROOT_CBV_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
        }
        for &(s, vis) in stages {
            for reg in 0..s.table_cbvs.len() {
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: reg as u32,
                            RegisterSpace: super::TABLE_CBV_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                        },
                    },
                    ShaderVisibility: vis,
                });
            }
        }
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
        // SAFETY: the feature query writes the structure of the given size.
        // Older runtimes may not recognize OPTIONS19; that means no support.
        let aniso_point_mip_supported = unsafe {
            self.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS19,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        }
        .is_ok()
            && options.AnisoFilterWithPointMipSupported.as_bool();
        let mut samplers = Vec::new();
        for &(s, vis) in stages {
            for (n, d) in s.static_samplers.iter().enumerate() {
                let [u, v, w] = d.address.map(|a| D3D12_TEXTURE_ADDRESS_MODE(a as i32));
                samplers.push(D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(d.filter_for_host(aniso_point_mip_supported) as i32),
                    AddressU: u,
                    AddressV: v,
                    AddressW: w,
                    MipLODBias: d.mip_lod_bias,
                    MaxAnisotropy: d.max_anisotropy,
                    ComparisonFunc: D3D12_COMPARISON_FUNC(d.comparison as i32),
                    BorderColor: D3D12_STATIC_BORDER_COLOR(d.border as i32),
                    MinLOD: d.min_lod,
                    MaxLOD: d.max_lod,
                    ShaderRegister: n as u32,
                    RegisterSpace: super::SAMPLER_SPACE,
                    ShaderVisibility: vis,
                });
            }
        }
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    NumStaticSamplers: samplers.len() as u32,
                    pStaticSamplers: samplers.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                        | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: the description points at live arrays.
        unsafe {
            let mut blob = None;
            let mut error = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error))
                .map_err(err)?;
            let blob: ID3DBlob = blob.ok_or("no root signature blob")?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            self.device.CreateRootSignature(0, bytes).map_err(err)
        }
    }

    /// A compute pipeline; user data is root parameter 0.
    pub fn compute_pipeline(
        &self,
        cs: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature_for(&[(cs, D3D12_SHADER_VISIBILITY_ALL)])?;
        let pso = self.compute_pipeline_with(&root, &cs.dxil)?;
        Ok((root, pso))
    }

    pub fn compute_pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        cs: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the descriptor never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: cs.as_ptr().cast(),
                BytecodeLength: cs.len(),
            },
            ..Default::default()
        };
        // SAFETY: the description points at live data.
        unsafe { self.device.CreateComputePipelineState(&desc) }.map_err(|e| self.explained(e))
    }

    /// The error with the debug layer's messages since the last call, if
    /// the layer is on (`VICTORY_D3D12_DEBUG`).
    fn explained(&self, e: windows::core::Error) -> String {
        let mut text = err(e);
        let Ok(queue) = self.device.cast::<ID3D12InfoQueue>() else {
            return text;
        };
        // SAFETY: each message is read into a buffer of the size the queue
        // asks for, aligned for the message header.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut len).is_ok() {
                    let m = &*message;
                    let bytes = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    text.push_str(" | ");
                    text.push_str(&String::from_utf8_lossy(bytes));
                }
            }
            queue.ClearStoredMessages();
        }
        text
    }

    /// A graphics pipeline from a vertex and a pixel shader, with float or
    /// integer 32-bit targets as the pixel shader writes them.
    pub fn pipeline(
        &self,
        vs: &HostShader,
        ps: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature(vs, ps)?;
        let pso = self.pipeline_with(&root, &vs.dxil, &ps.dxil)?;
        Ok((root, pso))
    }

    /// For a piece vertex program with packed fetches, make the actual IA
    /// layout from its original element records, not the expanded signature.
    pub fn pipeline_piece(
        &self, source: &Container, vs: &HostShader, ps: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        if !crate::pieces::packed_fetch()
            || crate::pieces::packed_vertex_elements(source).map_err(|e| e.to_string())?.is_empty()
        {
            return self.pipeline(vs, ps);
        }
        self.pipeline_piece_topology(source, vs, ps, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, None)
    }

    fn pipeline_piece_topology(
        &self, source: &Container, vs: &HostShader, ps: &HostShader,
        topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE, gs: Option<&[u8]>,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        super::verify_packed_vertex_signature(source, &vs.dxil).map_err(|e| e.to_string())?;
        let elements = crate::pieces::piece_vertex_layout(source).map_err(|e| e.to_string())?;
        let names: Vec<CString> = elements.iter().map(|(e, _)| CString::new(e.name).unwrap()).collect();
        let layout: Vec<_> = elements.iter().zip(&names).map(|((e, fmt), name)| {
            let format = if e.matches_ia(name.as_bytes(), [*fmt, e.index, e.slot, e.offset], true, 0) {
                DXGI_FORMAT_R10G10B10A2_UINT
            } else {
                DXGI_FORMAT(*fmt as i32)
            };
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: e.index, Format: format, InputSlot: e.slot,
                AlignedByteOffset: e.offset,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            }
        }).collect();
        let root = self.root_signature(vs, ps)?;
        let pso = self.pipeline_layout(&root, &vs.dxil, gs, &ps.dxil, &layout, topology)?;
        Ok((root, pso))
    }

    /// A graphics pipeline with a geometry shader behind the vertex shader.
    pub fn geometry_pipeline(
        &self,
        vs: &HostShader,
        gs: &HostShader,
        ps: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature_for(&[
            (vs, D3D12_SHADER_VISIBILITY_VERTEX),
            (gs, D3D12_SHADER_VISIBILITY_GEOMETRY),
            (ps, D3D12_SHADER_VISIBILITY_PIXEL),
        ])?;
        let pso = self.pipeline_with_gs(&root, &vs.dxil, Some(&gs.dxil), &ps.dxil)?;
        Ok((root, pso))
    }

    /// A graphics pipeline with the given root signature; vertex inputs
    /// packed in register order.
    pub fn pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        vs: &[u8],
        ps: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        self.pipeline_with_gs(root, vs, None, ps)
    }

    /// As [`Host::pipeline_with`], with a geometry shader between the two
    /// (the rectangle stage, `rect_list_gs`).
    pub fn pipeline_with_gs(
        &self,
        root: &ID3D12RootSignature,
        vs: &[u8],
        gs: Option<&[u8]>,
        ps: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        let inputs = sig(vs, FourCC::ISG1)?;
        let names: Vec<CString> = inputs
            .iter()
            .map(|e| CString::new(e.name.clone()).unwrap())
            .collect();
        let layout: Vec<D3D12_INPUT_ELEMENT_DESC> = inputs
            .iter()
            .zip(&names)
            .filter(|(e, _)| e.kind == 0)
            .map(|(e, n)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(n.as_ptr().cast()),
                SemanticIndex: e.index,
                Format: format(e),
                InputSlot: 0,
                AlignedByteOffset: D3D12_APPEND_ALIGNED_ELEMENT,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            })
            .collect();
        self.pipeline_layout(root, vs, gs, ps, &layout, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE)
    }

    fn pipeline_layout(
        &self, root: &ID3D12RootSignature, vs: &[u8], gs: Option<&[u8]>, ps: &[u8],
        layout: &[D3D12_INPUT_ELEMENT_DESC], topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    ) -> Result<ID3D12PipelineState, String> {
        let outputs = sig(ps, FourCC::OSG1)?;
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the descriptor never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(root) },
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs.as_ptr().cast(),
                BytecodeLength: vs.len(),
            },
            PS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: ps.as_ptr().cast(),
                BytecodeLength: ps.len(),
            },
            GS: gs.map_or(D3D12_SHADER_BYTECODE::default(), |gs| D3D12_SHADER_BYTECODE {
                pShaderBytecode: gs.as_ptr().cast(),
                BytecodeLength: gs.len(),
            }),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: layout.as_ptr(),
                NumElements: layout.len() as u32,
            },
            PrimitiveTopologyType: topology,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        for rt in &mut desc.BlendState.RenderTarget {
            rt.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        }
        for o in outputs.iter().filter(|o| o.kind == 16) {
            let n = o.row.unwrap_or(0) as usize;
            desc.RTVFormats[n] = target_format(o);
            desc.NumRenderTargets = desc.NumRenderTargets.max(n as u32 + 1);
        }
        if outputs.iter().any(|o| matches!(o.kind, 17..=19)) {
            desc.DSVFormat = DXGI_FORMAT_D32_FLOAT;
            desc.DepthStencilState.DepthEnable = true.into();
            desc.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
            desc.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        }
        if outputs.iter().any(|o| o.kind == 20) {
            desc.DSVFormat = DXGI_FORMAT_D32_FLOAT_S8X24_UINT;
            desc.DepthStencilState.StencilEnable = true.into();
        }
        // SAFETY: the description points at live data.
        let pso = unsafe { self.device.CreateGraphicsPipelineState(&desc) };
        pso.map_err(|e| self.explained(e))
    }

    /// A mesh pipeline from a mesh and a pixel shader (user data of the mesh
    /// stage is root parameter 0, the pixel stage's 1).
    pub fn mesh_pipeline(
        &self,
        ms: &HostShader,
        ps: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature_for(&[
            (ms, D3D12_SHADER_VISIBILITY_MESH),
            (ps, D3D12_SHADER_VISIBILITY_PIXEL),
        ])?;
        let pso = self.mesh_pipeline_with(&root, &ms.dxil, &ps.dxil)?;
        Ok((root, pso))
    }

    /// A mesh pipeline with the given root signature: the pipeline-state
    /// stream form, with the targets [`Host::pipeline_with`] would use.
    pub fn mesh_pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        ms: &[u8],
        ps: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        /// A stream subobject: its type, then its description, pointer-aligned.
        #[repr(C, align(8))]
        struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
        #[repr(C)]
        struct Stream {
            root: Sub<*mut std::ffi::c_void>,
            ms: Sub<D3D12_SHADER_BYTECODE>,
            ps: Sub<D3D12_SHADER_BYTECODE>,
            blend: Sub<D3D12_BLEND_DESC>,
            mask: Sub<u32>,
            raster: Sub<D3D12_RASTERIZER_DESC>,
            depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
            targets: Sub<D3D12_RT_FORMAT_ARRAY>,
            dsv: Sub<DXGI_FORMAT>,
            samples: Sub<DXGI_SAMPLE_DESC>,
        }
        let outputs = sig(ps, FourCC::OSG1)?;
        let mut blend = D3D12_BLEND_DESC::default();
        for rt in &mut blend.RenderTarget {
            rt.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        }
        let mut targets = D3D12_RT_FORMAT_ARRAY::default();
        for o in outputs.iter().filter(|o| o.kind == 16) {
            let n = o.row.unwrap_or(0) as usize;
            targets.RTFormats[n] = target_format(o);
            targets.NumRenderTargets = targets.NumRenderTargets.max(n as u32 + 1);
        }
        let mut depth = D3D12_DEPTH_STENCIL_DESC::default();
        let mut dsv = DXGI_FORMAT_UNKNOWN;
        if outputs.iter().any(|o| matches!(o.kind, 17..=19)) {
            dsv = DXGI_FORMAT_D32_FLOAT;
            depth.DepthEnable = true.into();
            depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
            depth.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        }
        if outputs.iter().any(|o| o.kind == 20) {
            dsv = DXGI_FORMAT_D32_FLOAT_S8X24_UINT;
            depth.StencilEnable = true.into();
        }
        let code = |b: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: b.as_ptr().cast(),
            BytecodeLength: b.len(),
        };
        let mut stream = Stream {
            root: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                root.as_raw(),
            ),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(ms)),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, code(ps)),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
            raster: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
            ),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, depth),
            targets: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                targets,
            ),
            dsv: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                dsv,
            ),
            samples: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
            ),
        };
        let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: size_of::<Stream>(),
            pPipelineStateSubobjectStream: (&raw mut stream).cast(),
        };
        let device: ID3D12Device2 = self.device.cast().map_err(err)?;
        // SAFETY: the stream points at live data and outlives the call.
        unsafe { device.CreatePipelineState(&desc) }.map_err(err)
    }
}

/// A vertex shader that feeds `ps`'s inputs (zeros) and a position.
pub fn stub_vs(ps: &HostShader) -> Result<HostShader, String> {
    let inputs = sig(&ps.dxil, FourCC::ISG1)?;
    let mut outputs: Vec<SigElement> = inputs
        .into_iter()
        .filter(|e| matches!(e.kind, 0 | 3 | 6 | 7))
        .collect();
    if !outputs.iter().any(|e| e.kind == 3) {
        let row = outputs
            .iter()
            .filter_map(|e| e.row)
            .map(|r| r + 1)
            .max()
            .unwrap_or(0);
        outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(row),
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
            norm: 0,
        });
    }
    Ok(stub(false, outputs))
}

/// A pixel shader that reads nothing and writes target 0.
pub fn stub_ps() -> HostShader {
    let target = SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
        norm: 0,
    };
    stub(true, vec![target])
}

fn stub(pixel: bool, outputs: Vec<SigElement>) -> HostShader {
    use super::bitcode::{Attr, Term};
    let mut s = super::shader::Shader::new(pixel);
    let b = s.entry;
    for (id, e) in outputs.iter().enumerate() {
        for col in 0..e.cols {
            let (suffix, zero) = if e.comp == 9 {
                (".f32", s.m.f32(0))
            } else {
                (".i32", s.m.i32(0))
            };
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), zero];
            s.op(
                b,
                &format!("storeOutput{suffix}"),
                Attr::NoUnwind,
                s.t.void,
                5,
                &args,
            );
        }
    }
    s.outputs = outputs
        .into_iter()
        .map(|mut e| {
            e.usage = (1 << e.cols) - 1;
            e
        })
        .collect();
    s.m.terminate(b, Term::Ret);
    let (dxil, writes_buffers, stores_textures) = s.finish_noting();
    HostShader {
        stage: if pixel {
            crate::native::HwStage::Ps
        } else {
            crate::native::HwStage::Vs
        },
        dxil,
        writes_buffers,
        stores_textures,
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        heap_structures: false,
        table_cbvs: Vec::new(),
        root_indexed_views: Vec::new(),
        table_reads: Vec::new(),
        mesh_compute: None,
    }
}

/// A root argument for [`Host::draw`].
#[cfg(test)]
pub enum Root {
    Constants(Vec<u32>),
    /// A table starting at this heap index.
    Table {
        sampler: bool,
        index: usize,
    },
    /// A root CBV (or with `srv`, a root SRV) over a buffer of these
    /// dwords ([`Host::dispatch`] only).
    View {
        srv: bool,
        data: Vec<u32>,
    },
    /// A root UAV over a zeroed default buffer of `dwords` dwords
    /// ([`Host::dispatch`] only).
    Uav(u32),
}

/// Bindings for [`Host::draw`]: root arguments and the heap contents.
#[cfg(test)]
pub struct Draw<'a> {
    pub roots: Vec<(u32, Root)>,
    /// RGBA32F textures (width, height, texels) at view-heap indices 0..
    pub textures: &'a [(u32, u32, &'a [[f32; 4]])],
    /// Samplers at sampler-heap indices 0..
    pub samplers: &'a [D3D12_SAMPLER_DESC],
    /// Three vertices of stride bytes (none for position-free layouts).
    pub vertices: &'a [f32],
    pub stride: u32,
    pub size: (u32, u32),
    /// Mesh thread groups to dispatch instead of drawing (0: draw).
    pub mesh_groups: u32,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum RectCommand {
    Direct,
    Indexed,
    Indirect,
    IndirectIndexed,
}

#[cfg(test)]
impl Host {
    /// Draws one triangle into an RGBA32F target and returns its texels.
    pub fn draw(
        &self,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        d: &Draw,
    ) -> Result<Vec<[f32; 4]>, String> {
        self.draw_topology(root, pso, d, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3)
    }

    fn draw_topology(
        &self, root: &ID3D12RootSignature, pso: &ID3D12PipelineState, d: &Draw,
        topology: D3D_PRIMITIVE_TOPOLOGY, vertex_count: u32,
    ) -> Result<Vec<[f32; 4]>, String> {
        self.draw_topology_form(root, pso, d, topology, vertex_count, None)
    }

    fn draw_topology_form(
        &self, root: &ID3D12RootSignature, pso: &ID3D12PipelineState, d: &Draw,
        topology: D3D_PRIMITIVE_TOPOLOGY, vertex_count: u32, form: Option<RectCommand>,
    ) -> Result<Vec<[f32; 4]>, String> {
        let dev = &self.device;
        let (w, h) = d.size;
        // SAFETY: D3D12 calls with descriptions that outlive them; resources
        // are kept alive until the fence says the GPU is done.
        unsafe {
            let queue: ID3D12CommandQueue = dev
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(err)?;
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(err)?;
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, pso)
                .map_err(err)?;
            let tex_desc = |w: u32, h: u32, flags| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: flags,
                ..Default::default()
            };
            let buf_desc = |size: u64| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let heap = |t| D3D12_HEAP_PROPERTIES {
                Type: t,
                ..Default::default()
            };
            let make = |props: D3D12_HEAP_TYPE,
                        desc: &D3D12_RESOURCE_DESC,
                        state,
                        clear: Option<&D3D12_CLEAR_VALUE>| {
                let mut r: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(
                    &heap(props),
                    D3D12_HEAP_FLAG_NONE,
                    desc,
                    state,
                    clear.map(|c| c as *const _),
                    &mut r,
                )
                .map_err(err)?;
                r.ok_or_else(|| "no resource".to_string())
            };
            let target = make(
                D3D12_HEAP_TYPE_DEFAULT,
                &tex_desc(w, h, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                Some(&D3D12_CLEAR_VALUE {
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
                }),
            )?;
            let rtv_heap: ID3D12DescriptorHeap = dev
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .map_err(err)?;
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            dev.CreateRenderTargetView(&target, None, rtv);
            let views: ID3D12DescriptorHeap = dev
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: d.textures.len().max(1) as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(err)?;
            let sampler_heap: ID3D12DescriptorHeap = dev
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: d.samplers.len().max(1) as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(err)?;
            let view_size = dev
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let sampler_size =
                dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize;
            let mut keep = Vec::new();
            for (i, &(tw, th, texels)) in d.textures.iter().enumerate() {
                let tex = make(
                    D3D12_HEAP_TYPE_DEFAULT,
                    &tex_desc(tw, th, D3D12_RESOURCE_FLAG_NONE),
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                )?;
                let pitch = (tw as usize * 16).next_multiple_of(256);
                let upload = make(
                    D3D12_HEAP_TYPE_UPLOAD,
                    &buf_desc((pitch * th as usize) as u64),
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                )?;
                let mut p = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut p)).map_err(err)?;
                for y in 0..th as usize {
                    let row = &texels[y * tw as usize..(y + 1) * tw as usize];
                    std::ptr::copy_nonoverlapping(
                        row.as_ptr().cast::<u8>(),
                        p.cast::<u8>().add(y * pitch),
                        row.len() * 16,
                    );
                }
                upload.Unmap(0, None);
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                                Width: tw,
                                Height: th,
                                Depth: 1,
                                RowPitch: pitch as u32,
                            },
                        },
                    },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                list.ResourceBarrier(&[transition(
                    &tex,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                        | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
                let mut at = views.GetCPUDescriptorHandleForHeapStart();
                at.ptr += i * view_size;
                dev.CreateShaderResourceView(&tex, None, at);
                keep.push(tex);
                keep.push(upload);
            }
            for (i, s) in d.samplers.iter().enumerate() {
                let mut at = sampler_heap.GetCPUDescriptorHandleForHeapStart();
                at.ptr += i * sampler_size;
                dev.CreateSampler(s, at);
            }
            let vb = if d.vertices.is_empty() {
                None
            } else {
                let bytes = d.vertices.len() * 4;
                let vb = make(
                    D3D12_HEAP_TYPE_UPLOAD,
                    &buf_desc(bytes as u64),
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                )?;
                let mut p = std::ptr::null_mut();
                vb.Map(0, None, Some(&mut p)).map_err(err)?;
                std::ptr::copy_nonoverlapping(
                    d.vertices.as_ptr().cast::<u8>(),
                    p.cast::<u8>(),
                    bytes,
                );
                vb.Unmap(0, None);
                Some(vb)
            };
            list.SetDescriptorHeaps(&[Some(views.clone()), Some(sampler_heap.clone())]);
            list.SetGraphicsRootSignature(root);
            for (param, arg) in &d.roots {
                match arg {
                    Root::Constants(data) => list.SetGraphicsRoot32BitConstants(
                        *param,
                        data.len() as u32,
                        data.as_ptr().cast(),
                        0,
                    ),
                    Root::Table { sampler, index } => {
                        let (heap, size) = if *sampler {
                            (&sampler_heap, sampler_size)
                        } else {
                            (&views, view_size)
                        };
                        let mut at = heap.GetGPUDescriptorHandleForHeapStart();
                        at.ptr += (index * size) as u64;
                        list.SetGraphicsRootDescriptorTable(*param, at);
                    }
                    Root::View { .. } | Root::Uav(_) => return Err("root views in a draw".into()),
                }
            }
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            if topology == D3D_PRIMITIVE_TOPOLOGY_POINTLIST {
                list.ClearRenderTargetView(rtv, &[-1.0; 4], None);
            }
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: w as f32,
                Height: h as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                right: w as i32,
                bottom: h as i32,
                ..Default::default()
            }]);
            list.IASetPrimitiveTopology(topology);
            if let Some(vb) = &vb {
                list.IASetVertexBuffers(
                    0,
                    Some(&[D3D12_VERTEX_BUFFER_VIEW {
                        BufferLocation: vb.GetGPUVirtualAddress(),
                        SizeInBytes: (d.vertices.len() * 4) as u32,
                        StrideInBytes: d.stride,
                    }]),
                );
            }
            let signature_hold = if d.mesh_groups > 0 {
                let list6: ID3D12GraphicsCommandList6 = list.cast().map_err(err)?;
                list6.DispatchMesh(d.mesh_groups, 1, 1);
                None
            } else if let Some(form) = form {
                // Test three vertices after a poison prefix. Indexed uses
                // nonzero start index and base vertex; indirect also uses
                // nonzero byte offsets in both the record and count buffer.
                let upload = |words: &[u32]| -> Result<ID3D12Resource, String> {
                    let bytes = std::mem::size_of_val(words);
                    let r = make(D3D12_HEAP_TYPE_UPLOAD, &buf_desc(bytes as u64),
                        D3D12_RESOURCE_STATE_GENERIC_READ, None)?;
                    let mut p = std::ptr::null_mut();
                    r.Map(0, None, Some(&mut p)).map_err(err)?;
                    std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), p.cast::<u8>(), bytes);
                    r.Unmap(0, None);
                    Ok(r)
                };
                let indexed = matches!(form, RectCommand::Indexed | RectCommand::IndirectIndexed);
                if indexed {
                    let ib = upload(&[u32::MAX, 0, 1, 2])?;
                    list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
                        BufferLocation: ib.GetGPUVirtualAddress(), SizeInBytes: 16, Format: DXGI_FORMAT_R32_UINT,
                    }));
                    keep.push(ib);
                }
                match form {
                    RectCommand::Direct => { list.DrawInstanced(3, 1, 1, 2); None }
                    RectCommand::Indexed => { list.DrawIndexedInstanced(3, 1, 1, 1, 2); None }
                    RectCommand::Indirect | RectCommand::IndirectIndexed => {
                        let words = if indexed { vec![3, 1, 1, 1, 2] } else { vec![3, 1, 1, 2] };
                        let stride = words.len() as u32 * 4;
                        let argument = D3D12_INDIRECT_ARGUMENT_DESC {
                            Type: if indexed { D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED } else { D3D12_INDIRECT_ARGUMENT_TYPE_DRAW },
                            ..Default::default()
                        };
                        let desc = D3D12_COMMAND_SIGNATURE_DESC {
                            ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0,
                        };
                        let mut signature: Option<ID3D12CommandSignature> = None;
                        dev.CreateCommandSignature(&desc, None::<&ID3D12RootSignature>, &mut signature).map_err(err)?;
                        let signature = signature.ok_or_else(|| "no command signature".to_string())?;
                        let mut records = vec![u32::MAX];
                        records.extend(&words);
                        records.resize(records.len() + words.len(), 0);
                        let args = upload(&records)?;
                        let count = upload(&[0, 1])?;
                        list.ExecuteIndirect(&signature, 2, &args, 4, Some(&count), 4);
                        keep.extend([args, count]);
                        Some(signature)
                    }
                }
            } else {
                list.DrawInstanced(vertex_count, 1, 0, 0);
                None
            };
            list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let pitch = (w as usize * 16).next_multiple_of(256);
            let readback = make(
                D3D12_HEAP_TYPE_READBACK,
                &buf_desc((pitch * h as usize) as u64),
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
            )?;
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: pitch as u32,
                        },
                    },
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&target),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.Close().map_err(err)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
            queue.Signal(&fence, 1).map_err(err)?;
            while fence.GetCompletedValue() < 1 {
                if dev.GetDeviceRemovedReason().is_err() {
                    return Err(format!(
                        "device removed: {}",
                        err(dev.GetDeviceRemovedReason().unwrap_err())
                    ));
                }
                std::thread::yield_now();
            }
            if let Err(e) = dev.GetDeviceRemovedReason() {
                return Err(format!("device removed: {}", err(e)));
            }
            let mut p = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut p)).map_err(err)?;
            let mut out = Vec::with_capacity((w * h) as usize);
            for y in 0..h as usize {
                let row = std::slice::from_raw_parts(
                    p.cast::<u8>().add(y * pitch).cast::<[f32; 4]>(),
                    w as usize,
                );
                out.extend_from_slice(row);
            }
            readback.Unmap(0, None);
            drop(signature_hold);
            drop(keep);
            Ok(out)
        }
    }
}

#[cfg(test)]
fn packed_vertex_fixture(interp: u8) -> (Vec<u8>, HostShader, HostShader) {
    use super::barycentric_tests::element;
    use super::bitcode::{Attr, Term};
    use super::container::signature;
    use crate::native::{HwStage, NativeProgram, RootParam, RootType, StageIo, Usage, VsFetch, VsOutput, VERTEX_BUFFERS};

    assert!(crate::pieces::packed_fetch(), "set VICTORY_SHADER_PACKED_FETCH=1");
    // Independent synthetic program: fetch POSITION and one packed attribute
    // by the guest's vertex index plus base vertex, export both.
    let words: [u32; 14] = [
        0x3d << 26 | 2 << 18 | 8 << 6, 125 << 25, // s_load_dwordx4 s[8:11], s[0:1], 0
        0xbf8c_0000,
        0x25 << 25 | 2, // v_add_nc_u32 v0, s2, v0
        0x38 << 26 | 0xe << 18 | 1 << 13, 0x80 << 24 | 2 << 16 | 4 << 8,
        0x3a << 26 | 50 << 19 | 3 << 16 | 1 << 13 | 16, 0x80 << 24 | 2 << 16 | 8 << 8,
        0xbf8c_0000,
        0xf800_020f, 0x0b0a_0908, // exp param0, v8..v11
        0xf800_08cf, 0x0706_0504, // exp pos0, v4..v7, done
        0xbf81_0000,
    ];
    let native = NativeProgram {
        stage: HwStage::Vs, wave64: false, vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Other(VERTEX_BUFFERS), table_offset_dwords: 0,
            sgprs: 2, base_register: 0, user_data: 0, slot: u8::MAX,
        }],
        used: vec![],
        io: StageIo::Vs {
            inputs: vec![],
            outputs: vec![VsOutput { usage: Usage::Generic, row: 0, param: 0, fp16: false, pack2: false }],
            fetch: vec![
                VsFetch { row: 0, slot: 0, offset: 0, bytes: 16, format: 2 },
                VsFetch { row: 1, slot: 0, offset: 16, bytes: 4, format: 24 },
            ],
        },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    // Old piece draft: packed row absent from ISG1; recover its name/index
    // and exact location from the independent synthetic VPP1 layout records.
    let mut part = vec![0u8; 48 + 2 * 48];
    part[..4].copy_from_slice(crate::pieces::MAGIC);
    part[4] = 1;
    let put = |buf: &mut [u8], at: usize, n: u32| buf[at..at+4].copy_from_slice(&n.to_le_bytes());
    put(&mut part, 20, 2);
    put(&mut part, 32, 96);
    part[48..56].copy_from_slice(b"POSITION");
    put(&mut part, 48 + 36, 2);
    part[96..102].copy_from_slice(b"PACKED");
    put(&mut part, 96 + 32, 3);
    put(&mut part, 96 + 36, 24);
    put(&mut part, 96 + 44, 16);
    let position = element("POSITION", 0, 0);
    let input = signature(std::slice::from_ref(&position), true);
    let outputs = signature(&[element("TEXCOORD", 0, 0), element("SV_Position", 3, 1)], false);
    let bytes = crate::dxbc::build(&[(FourCC::PIECES, &part), (FourCC::ISG1, &input), (FourCC::OSG1, &outputs)]);
    let source = Container::parse(&bytes).unwrap();
    let p = crate::ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = crate::structure::structure(&p).unwrap();
    let io = crate::io::raise(&p, &native).unwrap();
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let mut vs = super::emit(&source, &native, &p, &st, &io, &res).expect("translate packed vertex fetch");
    super::verify_packed_vertex_signature(&source, &vs.dxil).unwrap();

    let packed = crate::pieces::packed_vertex_elements(&source).unwrap();
    let e = &packed[0];
    assert!(e.matches_ia(b"PACKED", [24, 3, 0, 16], true, 0));
    for words in [[25,3,0,16], [24,2,0,16], [24,3,1,16], [24,3,0,20]] {
        assert!(!e.matches_ia(b"PACKED", words, true, 0));
    }
    assert!(!e.matches_ia(b"OTHER", [24,3,0,16], true, 0));
    assert!(!e.matches_ia(b"PACKED", [24,3,0,16], false, 0));
    assert!(!e.matches_ia(b"PACKED", [24,3,0,16], true, 1));
    let mut wrong = element("PACKED", 0, 1);
    wrong.index = 3; // float signature instead of the required uint4
    let wrong_input = signature(&[position, wrong], true);
    let wrong_bytes = crate::dxbc::build(&[(FourCC::PIECES, &part), (FourCC::ISG1, &wrong_input), (FourCC::OSG1, &outputs)]);
    let wrong_source = Container::parse(&wrong_bytes).unwrap();
    assert!(super::emit(&wrong_source, &native, &p, &st, &io, &res).is_err());
    assert!(super::verify_packed_vertex_signature(&source, &wrong_bytes).is_err());

    // Point rasterization, flat float passthrough to RGBA32F: no interpolation
    // or normalized render target conversion between VS and readback.
    let mut s = super::shader::Shader::new(true);
    let mut varying = element("TEXCOORD", 0, 0);
    varying.interp = interp;
    varying.usage = 15;
    s.inputs.push(varying);
    let mut target = element("SV_Target", 16, 0);
    target.usage = 15;
    s.outputs.push(target);
    let zero = s.m.i32(0);
    let undef = s.m.undef(s.t.i32);
    for col in 0..4 {
        let col = s.m.i8(col);
        let v = s.op(s.entry, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &[zero, zero, col, undef]);
        s.op(s.entry, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[zero, zero, col, v]);
    }
    s.m.terminate(s.entry, Term::Ret);
    let mut ps = stub_ps();
    ps.dxil = s.finish();
    let validator_path = super::validator::Validator::default_path().expect("DXIL validator installed");
    let mut validator = super::validator::Validator::load(Some(&validator_path)).unwrap();
    validator.validate(&mut vs.dxil).unwrap();
    validator.validate(&mut ps.dxil).unwrap();

    (bytes, vs, ps)
}

#[cfg(test)]
#[test]
#[ignore = "explicit D3D12 packed IA differential; set VICTORY_SHADER_PACKED_FETCH=1"]
fn packed_vertex_ia_exhaustive() {
    let (bytes, vs, ps) = packed_vertex_fixture(1);
    let source = Container::parse(&bytes).unwrap();
    const SIDE: u32 = 64;
    let mut vertices = Vec::new();
    let mut expected = Vec::new();
    for i in 0..SIDE*SIDE {
        let n = i % 1024;
        let a = i / 1024;
        let g = (n * 3 + 17) & 1023;
        let b = (n * 5 + 29) & 1023;
        let x = (2 * (i % SIDE) + 1) as f32 / SIDE as f32 - 1.0;
        let y = 1.0 - (2 * (i / SIDE) + 1) as f32 / SIDE as f32;
        // Draw copies raw vertex bytes, including packed words whose bits
        // represent NaNs as f32. No floating arithmetic touches that word.
        vertices.extend([x, y, 0.5, 1.0, f32::from_bits(n | g << 10 | b << 20 | a << 30)]);
        expected.push([n as f32/1023.0, g as f32/1023.0, b as f32/1023.0, a as f32/3.0].map(f32::to_bits));
    }
    assert_ne!(std::env::var("VICTORY_WARP").as_deref(), Ok("1"), "hardware must not silently become WARP");
    for (backend, warp) in [("hardware", false), ("warp", true)] {
        let host = Host::new(warp).unwrap_or_else(|e| panic!("{backend}: {e}"));
        let (root, pso) = host.pipeline_piece_topology(&source, &vs, &ps, D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT, None).unwrap();
        let draw = Draw {
            roots: vec![(0, Root::Constants(vec![0; vs.user_data_dwords().max(1) as usize])),
                (1, Root::Constants(vec![0; ps.user_data_dwords().max(1) as usize]))],
            textures: &[], samplers: &[], vertices: &vertices, stride: 20,
            size: (SIDE, SIDE), mesh_groups: 0,
        };
        let out = host.draw_topology(&root, &pso, &draw, D3D_PRIMITIVE_TOPOLOGY_POINTLIST, SIDE*SIDE).unwrap();
        assert_eq!(out.len(), expected.len());
        for (i, (actual, want)) in out.iter().zip(&expected).enumerate() {
            assert_eq!(actual.map(f32::to_bits), *want, "{backend} vertex {i}");
        }
        eprintln!("{backend}: {} packed IA vertices, all {} channel bits exact", out.len(), 4*out.len());
    }
}

#[cfg(test)]
#[test]
#[ignore = "explicit hardware and WARP packed VS-output rectangles; set VICTORY_SHADER_PACKED_FETCH=1"]
fn packed_vertex_rectangles_direct_indexed_and_indirect() {
    let (bytes, vs, ps) = packed_vertex_fixture(2);
    let source = Container::parse(&bytes).unwrap();
    let mut gs = super::rect_list_gs_with(&vs.dxil, Some(&ps.dxil), true).unwrap();
    let path = super::validator::Validator::default_path().expect("DXIL validator installed");
    super::validator::Validator::load(Some(&path)).unwrap().validate(&mut gs).unwrap();
    let vertex = |(x, y): (f32, f32)| {
        let r = if y < 0.0 { 1023 } else { 0 };
        let g = if x > 0.0 { 1023 } else { 0 };
        let a = if y < 0.0 { 3 } else { 0 };
        [x, y, 0.5, 1.0, f32::from_bits(r | g << 10 | a << 30)]
    };
    assert_ne!(std::env::var("VICTORY_WARP").as_deref(), Ok("1"));
    for (backend, warp) in [("hardware", false), ("warp", true)] {
        let host = Host::new(warp).unwrap_or_else(|e| panic!("{backend}: {e}"));
        let (root, pso) = host.pipeline_piece_topology(&source, &vs, &ps,
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, Some(&gs)).unwrap();
        for corners in [
            [(-1.0, 1.0), (-1.0, -1.0), (1.0, 1.0)],
            [(-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)],
            [(-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)],
        ] {
            let mut vertices = vec![0.0; 5]; // skipped poison prefix
            vertices.extend(corners.map(vertex).concat());
            let draw = Draw {
                roots: vec![(0, Root::Constants(vec![0; vs.user_data_dwords().max(1) as usize])),
                    (1, Root::Constants(vec![0; ps.user_data_dwords().max(1) as usize]))],
                textures: &[], samplers: &[], vertices: &vertices, stride: 20,
                size: (8, 8), mesh_groups: 0,
            };
            let mut reference = None;
            for form in [RectCommand::Direct, RectCommand::Indexed, RectCommand::Indirect, RectCommand::IndirectIndexed] {
                let texels = host.draw_topology_form(&root, &pso, &draw,
                    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3, Some(form)).unwrap();
                assert_eq!(texels.len(), 64);
                for (i, actual) in texels.iter().enumerate() {
                    let x = ((i % 8) as f32 + 0.5) / 8.0;
                    let y = ((i / 8) as f32 + 0.5) / 8.0;
                    let want = [y, x, 0.0, y];
                    assert!(actual.iter().zip(want).all(|(a,b)| (a-b).abs() < 1e-4),
                        "{backend} {form:?} {corners:?} pixel {i}: {actual:?} != {want:?}");
                }
                let bits: Vec<_> = texels.iter().map(|p| p.map(f32::to_bits)).collect();
                if let Some(reference) = &reference {
                    assert_eq!(&bits, reference, "{backend} {form:?}: command changed the rendered attributes");
                } else {
                    reference = Some(bits);
                }
            }
        }
    }
}

#[cfg(test)]
fn transition(
    r: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// A view in the heap for [`Host::dispatch`].
#[cfg(test)]
pub enum View<'a> {
    /// An RGBA32F texture SRV (width, height, texels).
    Texture(u32, u32, &'a [[f32; 4]]),
    /// An RGBA32F 2D SRV with mips (width, height, mip count, texels level by level).
    Mipped(u32, u32, u16, &'a [[f32; 4]]),
    /// An RGBA32F cube SRV (face size, mip count, texels in D3D subresource order).
    Cube(u32, u16, &'a [[f32; 4]]),
    /// An RGBA32F 3D texture SRV (width, height, depth, texels x fastest).
    Texture3D(u32, u32, u32, &'a [[f32; 4]]),
    /// A raw buffer UAV of this many dwords, zeroed.
    RawUav(u32),
    /// An initialized raw (stride 1) or structured buffer UAV. Read back
    /// every supplied dword, including in-resource canaries.
    InitializedBufferUav { data: &'a [u32], stride: u32 },
    /// An RGBA32F texture UAV (width, height), zeroed.
    TextureUav(u32, u32),
    /// An R32_UINT texture UAV (width, height), zeroed (atomics).
    UintTextureUav(u32, u32),
    /// A typed RGBA16F buffer UAV of this many elements, zeroed.
    HalfUav(u32),
    /// A typed buffer UAV pre-filled with `data` (`format`, bytes per element).
    TypedUav {
        data: &'a [u32],
        format: DXGI_FORMAT,
        elem_bytes: u32,
    },
    /// A constant buffer of these dwords.
    Cbv(&'a [u32]),
    /// A buffer SRV over these dwords.
    Buffer { data: &'a [u32], stride: Stride },
}

/// How [`View::Buffer`] is viewed.
#[cfg(test)]
#[derive(Clone, Copy)]
pub enum Stride {
    Raw,
    /// RGBA32F elements.
    Typed,
    /// Structured, elements of this many bytes.
    Structured(u32),
    /// Typed, elements in this format of this many bytes.
    Format(DXGI_FORMAT, u32),
}

/// Bindings for [`Host::dispatch`]: root arguments, the view heap in order,
/// the sampler heap, and the group counts.
#[cfg(test)]
pub struct Dispatch<'a> {
    pub roots: Vec<(u32, Root)>,
    pub views: &'a [View<'a>],
    pub samplers: &'a [D3D12_SAMPLER_DESC],
    pub groups: [u32; 3],
}

#[cfg(test)]
impl Host {
    /// Runs a compute pipeline and returns each UAV's contents in heap
    /// order (texels as float bits, row by row).
    pub fn dispatch(
        &self,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        d: &Dispatch,
    ) -> Result<Vec<Vec<u32>>, String> {
        let dev = &self.device;
        // SAFETY: D3D12 calls with descriptions that outlive them; resources
        // stay alive until the fence says the GPU is done.
        unsafe {
            let queue: ID3D12CommandQueue = dev
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(err)?;
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(err)?;
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, pso)
                .map_err(err)?;
            let make = |heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state| {
                let mut r: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    desc,
                    state,
                    None,
                    &mut r,
                )
                .map_err(err)?;
                r.ok_or_else(|| "no resource".to_string())
            };
            let sample = DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            };
            let texture_as = |w: u32, h: u32, flags, format| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: sample,
                Flags: flags,
                ..Default::default()
            };
            let texture = |w, h, flags| texture_as(w, h, flags, DXGI_FORMAT_R32G32B32A32_FLOAT);
            let buffer = |size: u64, flags| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: sample,
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            // Texel words: 4 for RGBA32F, 1 for R32_UINT.
            let footprint_as =
                |r: &ID3D12Resource, w: u32, h: u32, words: u32| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: if words == 1 {
                                    DXGI_FORMAT_R32_UINT
                                } else {
                                    DXGI_FORMAT_R32G32B32A32_FLOAT
                                },
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: (w * 4 * words).next_multiple_of(256),
                            },
                        },
                    },
                };
            let footprint = |r: &ID3D12Resource, w: u32, h: u32| footprint_as(r, w, h, 4);
            let subresource = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let heap = |ty, n: usize| -> Result<ID3D12DescriptorHeap, String> {
                dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: ty,
                    NumDescriptors: n.max(1) as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(err)
            };
            // An upload buffer holding `data` (sized for a constant buffer).
            let upload = |data: &[u32]| -> Result<ID3D12Resource, String> {
                let size = (data.len() * 4).next_multiple_of(256);
                let b = make(
                    D3D12_HEAP_TYPE_UPLOAD,
                    &buffer(size as u64, D3D12_RESOURCE_FLAG_NONE),
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                )?;
                let mut p = std::ptr::null_mut();
                b.Map(0, None, Some(&mut p)).map_err(err)?;
                std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast::<u32>(), data.len());
                b.Unmap(0, None);
                Ok(b)
            };
            let views = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, d.views.len())?;
            let samplers = heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, d.samplers.len())?;
            let view_size = dev
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let sampler_size =
                dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize;
            let mut keep = Vec::new();
            // UAVs: (resource, dwords or texture size, readback buffer).
            let mut uavs = Vec::new();
            for (i, v) in d.views.iter().enumerate() {
                let mut at = views.GetCPUDescriptorHandleForHeapStart();
                at.ptr += i * view_size;
                match *v {
                    View::Texture3D(w, h, depth, texels) => {
                        let desc = D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                            DepthOrArraySize: depth as u16,
                            ..texture(w, h, D3D12_RESOURCE_FLAG_NONE)
                        };
                        let tex = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        let pitch = (w as usize * 16).next_multiple_of(256);
                        let upload = make(
                            D3D12_HEAP_TYPE_UPLOAD,
                            &buffer(
                                (pitch * (h * depth) as usize) as u64,
                                D3D12_RESOURCE_FLAG_NONE,
                            ),
                            D3D12_RESOURCE_STATE_GENERIC_READ,
                        )?;
                        let mut p = std::ptr::null_mut();
                        upload.Map(0, None, Some(&mut p)).map_err(err)?;
                        for (row, line) in texels.chunks(w as usize).enumerate() {
                            std::ptr::copy_nonoverlapping(
                                line.as_ptr().cast::<u8>(),
                                p.cast::<u8>().add(row * pitch),
                                line.len() * 16,
                            );
                        }
                        upload.Unmap(0, None);
                        let mut from = footprint(&upload, w, h);
                        from.Anonymous.PlacedFootprint.Footprint.Depth = depth;
                        list.CopyTextureRegion(&subresource(&tex), 0, 0, 0, &from, None);
                        keep.push(upload);
                        list.ResourceBarrier(&[transition(
                            &tex,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        )]);
                        dev.CreateShaderResourceView(&tex, None, at);
                        keep.push(tex);
                    }
                    View::Texture(..) | View::Mipped(..) | View::Cube(..) => {
                        let (w, h, mut texels, faces, mips) = match *v {
                            View::Texture(w, h, t) => (w, h, t, 1, 1),
                            View::Mipped(w, h, mips, t) => (w, h, t, 1, mips),
                            View::Cube(n, mips, t) => (n, n, t, 6, mips),
                            _ => unreachable!(),
                        };
                        let mut desc = texture(w, h, D3D12_RESOURCE_FLAG_NONE);
                        desc.DepthOrArraySize = faces as u16;
                        desc.MipLevels = mips;
                        let tex = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        for sub in 0..u32::from(mips) * faces {
                            let mip = sub % u32::from(mips);
                            let (w, h) = ((w >> mip).max(1), (h >> mip).max(1));
                            let pitch = (w as usize * 16).next_multiple_of(256);
                            let upload = make(
                                D3D12_HEAP_TYPE_UPLOAD,
                                &buffer((pitch * h as usize) as u64, D3D12_RESOURCE_FLAG_NONE),
                                D3D12_RESOURCE_STATE_GENERIC_READ,
                            )?;
                            let mut p = std::ptr::null_mut();
                            upload.Map(0, None, Some(&mut p)).map_err(err)?;
                            let (level, rest) = texels.split_at((w * h) as usize);
                            texels = rest;
                            for y in 0..h as usize {
                                let row = &level[y * w as usize..(y + 1) * w as usize];
                                std::ptr::copy_nonoverlapping(
                                    row.as_ptr().cast::<u8>(),
                                    p.cast::<u8>().add(y * pitch),
                                    row.len() * 16,
                                );
                            }
                            upload.Unmap(0, None);
                            let mut at_face = subresource(&tex);
                            at_face.Anonymous.SubresourceIndex = sub;
                            list.CopyTextureRegion(
                                &at_face,
                                0,
                                0,
                                0,
                                &footprint(&upload, w, h),
                                None,
                            );
                            keep.push(upload);
                        }
                        list.ResourceBarrier(&[transition(
                            &tex,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        )]);
                        let cube = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                            ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBE,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                TextureCube: D3D12_TEXCUBE_SRV {
                                    MipLevels: u32::from(mips),
                                    ..Default::default()
                                },
                            },
                        };
                        dev.CreateShaderResourceView(
                            &tex,
                            (faces == 6).then_some(&cube as *const _),
                            at,
                        );
                        keep.push(tex);
                    }
                    View::RawUav(_) | View::HalfUav(_) => {
                        // (dwords, format, elements, flags)
                        let (n, format, elements, flags) = match *v {
                            View::HalfUav(e) => (
                                2 * e,
                                DXGI_FORMAT_R16G16B16A16_FLOAT,
                                e,
                                D3D12_BUFFER_UAV_FLAG_NONE,
                            ),
                            View::RawUav(n) => {
                                (n, DXGI_FORMAT_R32_TYPELESS, n, D3D12_BUFFER_UAV_FLAG_RAW)
                            }
                            _ => unreachable!(),
                        };
                        let bytes = u64::from(n) * 4;
                        let b = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &buffer(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                            D3D12_RESOURCE_STATE_COMMON,
                        )?;
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    NumElements: elements,
                                    Flags: flags,
                                    ..Default::default()
                                },
                            },
                        };
                        dev.CreateUnorderedAccessView(&b, None, Some(&desc), at);
                        let rb = make(
                            D3D12_HEAP_TYPE_READBACK,
                            &buffer(bytes, D3D12_RESOURCE_FLAG_NONE),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        uavs.push((b, None, n, rb));
                    }
                    View::TypedUav {
                        data,
                        format,
                        elem_bytes,
                    } => {
                        let n = data.len() as u32;
                        let bytes = u64::from(n) * 4;
                        let elements = (bytes / u64::from(elem_bytes)) as u32;
                        let b = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &buffer(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        let up = upload(data)?;
                        list.CopyBufferRegion(&b, 0, &up, 0, bytes);
                        list.ResourceBarrier(&[transition(
                            &b,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )]);
                        keep.push(up);
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    NumElements: elements,
                                    Flags: D3D12_BUFFER_UAV_FLAG_NONE,
                                    ..Default::default()
                                },
                            },
                        };
                        dev.CreateUnorderedAccessView(&b, None, Some(&desc), at);
                        let rb = make(
                            D3D12_HEAP_TYPE_READBACK,
                            &buffer(bytes, D3D12_RESOURCE_FLAG_NONE),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        uavs.push((b, None, n, rb));
                    }
                    View::InitializedBufferUav { data, stride } => {
                        if data.is_empty() || (stride != 1 && (stride < 4 || stride % 4 != 0)) {
                            return Err("invalid initialized buffer UAV stride or size".into());
                        }
                        let n = u32::try_from(data.len()).map_err(|_| "too many UAV dwords")?;
                        let bytes = u64::from(n) * 4;
                        let element_bytes = if stride == 1 { 4 } else { stride };
                        if bytes % u64::from(element_bytes) != 0 {
                            return Err("initialized buffer UAV has partial element".into());
                        }
                        let b = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &buffer(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        let up = upload(data)?;
                        list.CopyBufferRegion(&b, 0, &up, 0, bytes);
                        list.ResourceBarrier(&[transition(&b, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                        keep.push(up);
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: if stride == 1 { DXGI_FORMAT_R32_TYPELESS } else { DXGI_FORMAT_UNKNOWN },
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    NumElements: (bytes / u64::from(element_bytes)) as u32,
                                    StructureByteStride: if stride == 1 { 0 } else { stride },
                                    Flags: if stride == 1 { D3D12_BUFFER_UAV_FLAG_RAW } else { D3D12_BUFFER_UAV_FLAG_NONE },
                                    ..Default::default()
                                },
                            },
                        };
                        dev.CreateUnorderedAccessView(&b, None, Some(&desc), at);
                        let rb = make(
                            D3D12_HEAP_TYPE_READBACK,
                            &buffer(bytes, D3D12_RESOURCE_FLAG_NONE),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        uavs.push((b, None, n, rb));
                    }
                    View::TextureUav(w, h) => {
                        let t = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &texture(w, h, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )?;
                        dev.CreateUnorderedAccessView(&t, None, None, at);
                        let pitch = (w * 16).next_multiple_of(256);
                        let rb = make(
                            D3D12_HEAP_TYPE_READBACK,
                            &buffer(u64::from(pitch * h), D3D12_RESOURCE_FLAG_NONE),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        uavs.push((t, Some((w, h)), 4, rb));
                    }
                    View::UintTextureUav(w, h) => {
                        let t = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &texture_as(
                                w,
                                h,
                                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                                DXGI_FORMAT_R32_UINT,
                            ),
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )?;
                        dev.CreateUnorderedAccessView(&t, None, None, at);
                        let pitch = (w * 4).next_multiple_of(256);
                        let rb = make(
                            D3D12_HEAP_TYPE_READBACK,
                            &buffer(u64::from(pitch * h), D3D12_RESOURCE_FLAG_NONE),
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        uavs.push((t, Some((w, h)), 1, rb));
                    }
                    View::Cbv(data) => {
                        let b = upload(data)?;
                        dev.CreateConstantBufferView(
                            Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC {
                                BufferLocation: b.GetGPUVirtualAddress(),
                                SizeInBytes: (data.len() * 4).next_multiple_of(256) as u32,
                            }),
                            at,
                        );
                        keep.push(b);
                    }
                    View::Buffer { data, stride } => {
                        let b = upload(data)?;
                        let (format, elements, stride, flags) = match stride {
                            Stride::Raw => (
                                DXGI_FORMAT_R32_TYPELESS,
                                data.len(),
                                0,
                                D3D12_BUFFER_SRV_FLAG_RAW,
                            ),
                            Stride::Typed => (
                                DXGI_FORMAT_R32G32B32A32_FLOAT,
                                data.len() / 4,
                                0,
                                D3D12_BUFFER_SRV_FLAG_NONE,
                            ),
                            Stride::Structured(s) => (
                                DXGI_FORMAT_UNKNOWN,
                                data.len() * 4 / s as usize,
                                s,
                                D3D12_BUFFER_SRV_FLAG_NONE,
                            ),
                            Stride::Format(f, bytes) => (
                                f,
                                data.len() * 4 / bytes as usize,
                                0,
                                D3D12_BUFFER_SRV_FLAG_NONE,
                            ),
                        };
                        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    FirstElement: 0,
                                    NumElements: elements as u32,
                                    StructureByteStride: stride,
                                    Flags: flags,
                                },
                            },
                        };
                        dev.CreateShaderResourceView(&b, Some(&desc), at);
                        keep.push(b);
                    }
                }
            }
            for (i, s) in d.samplers.iter().enumerate() {
                let mut at = samplers.GetCPUDescriptorHandleForHeapStart();
                at.ptr += i * sampler_size;
                dev.CreateSampler(s, at);
            }
            list.SetDescriptorHeaps(&[Some(views.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(root);
            for (param, arg) in &d.roots {
                match arg {
                    Root::Constants(data) => list.SetComputeRoot32BitConstants(
                        *param,
                        data.len() as u32,
                        data.as_ptr().cast(),
                        0,
                    ),
                    Root::Table { sampler, index } => {
                        let (h, size) = if *sampler {
                            (&samplers, sampler_size)
                        } else {
                            (&views, view_size)
                        };
                        let mut at = h.GetGPUDescriptorHandleForHeapStart();
                        at.ptr += (index * size) as u64;
                        list.SetComputeRootDescriptorTable(*param, at);
                    }
                    Root::View { srv, data } => {
                        let b = upload(data)?;
                        let va = b.GetGPUVirtualAddress();
                        if *srv {
                            list.SetComputeRootShaderResourceView(*param, va);
                        } else {
                            list.SetComputeRootConstantBufferView(*param, va);
                        }
                        keep.push(b);
                    }
                    Root::Uav(dwords) => {
                        let b = make(
                            D3D12_HEAP_TYPE_DEFAULT,
                            &buffer(
                                u64::from((*dwords).max(1)) * 4,
                                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                            ),
                            D3D12_RESOURCE_STATE_COMMON,
                        )?;
                        list.SetComputeRootUnorderedAccessView(*param, b.GetGPUVirtualAddress());
                        keep.push(b);
                    }
                }
            }
            let [x, y, z] = d.groups;
            list.Dispatch(x, y, z);
            for (r, size, n, rb) in &uavs {
                // (Buffers were promoted from the common state by the dispatch.)
                list.ResourceBarrier(&[transition(
                    r,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                match size {
                    Some((w, h)) => list.CopyTextureRegion(
                        &footprint_as(rb, *w, *h, *n),
                        0,
                        0,
                        0,
                        &subresource(r),
                        None,
                    ),
                    None => list.CopyBufferRegion(rb, 0, r, 0, u64::from(*n) * 4),
                }
            }
            list.Close().map_err(err)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
            queue.Signal(&fence, 1).map_err(err)?;
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = dev.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {}", err(e)));
                }
                std::thread::yield_now();
            }
            if fence.GetCompletedValue() == u64::MAX {
                return Err("device removed before dispatch readback".into());
            }
            let mut out = Vec::new();
            for (_, size, n, rb) in &uavs {
                let mut p = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut p)).map_err(err)?;
                let words = match size {
                    Some((w, h)) => {
                        let words = *n as usize;
                        let pitch = (*w as usize * 4 * words).next_multiple_of(256);
                        (0..*h as usize)
                            .flat_map(|y| {
                                std::slice::from_raw_parts(
                                    p.cast::<u8>().add(y * pitch).cast::<u32>(),
                                    *w as usize * words,
                                )
                                .to_vec()
                            })
                            .collect()
                    }
                    None => std::slice::from_raw_parts(p.cast::<u32>(), *n as usize).to_vec(),
                };
                rb.Unmap(0, None);
                out.push(words);
            }
            drop(keep);
            Ok(out)
        }
    }

    /// Runs `pso` once per constant block in `user_datas` against a single
    /// `out_dwords`-dword raw UAV (`View::RawUav(out_dwords)`), returning each
    /// run's output dwords concatenated in one command-list submission.
    pub fn dispatch_raw_uav_batch(
        &self,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        out_dwords: u32,
        user_datas: &[Vec<u32>],
    ) -> Result<Vec<u32>, String> {
        if user_datas.is_empty() || out_dwords == 0 {
            return Ok(Vec::new());
        }
        let uav_bytes = u64::from(out_dwords) * 4;
        let dev = &self.device;
        // SAFETY: D3D12 calls with descriptions that outlive them; resources
        // stay alive until the fence says the GPU is done.
        unsafe {
            let queue: ID3D12CommandQueue = dev
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(err)?;
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(err)?;
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, pso)
                .map_err(err)?;
            let buffer = |size: u64, flags| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let make = |heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state| {
                let mut r: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    desc,
                    state,
                    None,
                    &mut r,
                )
                .map_err(err)?;
                r.ok_or_else(|| "no resource".to_string())
            };
            let heap = |ty| -> Result<ID3D12DescriptorHeap, String> {
                dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: ty,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(err)
            };
            let views = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)?;
            let samplers = heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)?;
            let uav = make(
                D3D12_HEAP_TYPE_DEFAULT,
                &buffer(uav_bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )?;
            let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        NumElements: out_dwords,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            dev.CreateUnorderedAccessView(
                &uav,
                None,
                Some(&uav_desc),
                views.GetCPUDescriptorHandleForHeapStart(),
            );
            let rb = make(
                D3D12_HEAP_TYPE_READBACK,
                &buffer(user_datas.len() as u64 * uav_bytes, D3D12_RESOURCE_FLAG_NONE),
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            list.SetDescriptorHeaps(&[Some(views.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(root);
            for (i, ud) in user_datas.iter().enumerate() {
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &uav,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&rb, i as u64 * uav_bytes, &uav, 0, uav_bytes);
                list.ResourceBarrier(&[transition(
                    &uav,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(err)?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
            queue.Signal(&fence, 1).map_err(err)?;
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = dev.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {}", err(e)));
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut p)).map_err(err)?;
            let out =
                std::slice::from_raw_parts(p.cast::<u32>(), user_datas.len() * out_dwords as usize)
                    .to_vec();
            rb.Unmap(0, None);
            Ok(out)
        }
    }
}
