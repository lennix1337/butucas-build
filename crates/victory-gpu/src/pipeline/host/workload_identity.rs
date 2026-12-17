//! Diagnostic identity of the exact effective D3D12 PSO description accepted
//! by creation/load, not a title shader name, cache key, or COM address.
//! No GPU calls, no changes to library naming or PSO sharing. Unsupported
//! descriptions have no identity; they are NOT assigned a weaker digest.
use std::ffi::CString;
use std::sync::{Arc, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;

/// Schema 1: stable across processes with the same serialized inputs. This
/// commits to description bytes, not the driver's internal compiled code or
/// dynamic binding state. A digest is not a literal byte equality test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) root: [u8; 32],
    pub(crate) pso: [u8; 32],
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WORKLOAD_PSO_IDENTITY").is_some_and(|v| v == "1"))
}

/// The exact interning key predates this diagnostic. A reused object's
/// original successful identity must match the current effective request;
/// absence/mismatch is unsupported, never silently replaced by the request.
pub(super) fn reconcile(actual: Option<Arc<Identity>>, expected: Option<Identity>) -> Option<Arc<Identity>> {
    if actual.as_deref() == expected.as_ref() { actual } else { None }
}

const MAX_ROOT: usize = 1 << 20;
const MAX_STAGE: usize = 16 << 20;
const MAX_INPUTS: usize = 32;
const MAX_SEMANTIC: usize = 4096;

// Every variable length byte sequence has a u64 little-endian length.
// Fixed scalar fields are u32 little endian (including enum/BOOL raw bits).
// Each route has an unambiguous fixed schema and explicit stage ordering.
struct Encoder(blake3::Hasher);

impl Encoder {
    fn new(route: &[u8], root: &[u8]) -> Option<Self> {
        if root.is_empty() || root.len() > MAX_ROOT { return None; }
        let mut h = Self(blake3::Hasher::new());
        h.part(b"VIctory effective host PSO identity v1");
        h.part(route);
        h.part(root);
        Some(h)
    }
    fn part(&mut self, bytes: &[u8]) {
        self.0.update(&(bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
    }
    fn word(&mut self, value: u32) { self.0.update(&value.to_le_bytes()); }
    fn finish(self, root: &[u8]) -> Identity {
        Identity { root: *blake3::hash(root).as_bytes(), pso: *self.0.finalize().as_bytes() }
    }
}

macro_rules! words {
    ($h:ident; $($v:expr),+ $(,)?) => { $( $h.word($v as u32); )+ };
}

// Check ownership without dereferencing a D3D12 pointer. The supplied slices
// are the existing DXIL Vec/Arc or generated GS bytes held by HostPipeline::new.
// An empty optional stage must be absent, not an ambiguous nonnull zero-length
// stage (the depth-bounds stream's GS subobject presence tests the pointer).
fn stage(h: &mut Encoder, d: D3D12_SHADER_BYTECODE, bytes: &[u8], required: bool) -> Option<()> {
    if bytes.len() > MAX_STAGE || d.BytecodeLength != bytes.len() { return None; }
    if bytes.is_empty() {
        if required || !d.pShaderBytecode.is_null() { return None; }
    } else if d.pShaderBytecode != bytes.as_ptr().cast() { return None; }
    h.part(bytes);
    Some(())
}

fn absent(d: D3D12_SHADER_BYTECODE) -> bool {
    d.BytecodeLength == 0 && d.pShaderBytecode.is_null()
}

fn default_cache(c: &D3D12_CACHED_PIPELINE_STATE) -> bool {
    c.CachedBlobSizeInBytes == 0 && c.pCachedBlob.is_null()
}

fn default_flags(node: u32, flags: D3D12_PIPELINE_STATE_FLAGS, cache: &D3D12_CACHED_PIPELINE_STATE) -> bool {
    node == 0 && flags == D3D12_PIPELINE_STATE_FLAG_NONE && default_cache(cache)
}

pub(super) fn compute(root: &[u8], d: &D3D12_COMPUTE_PIPELINE_STATE_DESC, cs: &[u8]) -> Option<Identity> {
    if !default_flags(d.NodeMask, d.Flags, &d.CachedPSO) { return None; }
    let mut h = Encoder::new(b"compute legacy", root)?;
    stage(&mut h, d.CS, cs, true)?;
    Some(h.finish(root))
}

fn graphics_supported(d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC) -> bool {
    // No tessellation or stream output in these production paths. The
    // stream builders also omit cache, flags and node mask. Refuse future
    // use of any such fields rather than accidentally omit them from v1.
    default_flags(d.NodeMask, d.Flags, &d.CachedPSO)
        && absent(d.HS) && absent(d.DS)
        && d.StreamOutput.NumEntries == 0 && d.StreamOutput.pSODeclaration.is_null()
        && d.StreamOutput.NumStrides == 0 && d.StreamOutput.pBufferStrides.is_null()
        && d.StreamOutput.RasterizedStream == 0
        && d.NumRenderTargets <= 8 && d.SampleDesc.Count != 0
}

fn face(h: &mut Encoder, f: &D3D12_DEPTH_STENCILOP_DESC) {
    words!(h; f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0);
}

fn state(h: &mut Encoder, d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, depth: Option<&D3D12_DEPTH_STENCIL_DESC1>) {
    // Actual effective blend (including integer RT correction) and all RT
    // slots, even inactive ones: conservative exact description equivalence.
    let b = &d.BlendState;
    words!(h; b.AlphaToCoverageEnable.0, b.IndependentBlendEnable.0);
    for t in &b.RenderTarget {
        words!(h; t.BlendEnable.0, t.LogicOpEnable.0, t.SrcBlend.0, t.DestBlend.0,
            t.BlendOp.0, t.SrcBlendAlpha.0, t.DestBlendAlpha.0, t.BlendOpAlpha.0,
            t.LogicOp.0, t.RenderTargetWriteMask);
    }
    let r = &d.RasterizerState;
    words!(h; d.SampleMask, r.FillMode.0, r.CullMode.0, r.FrontCounterClockwise.0,
        r.DepthBias, r.DepthBiasClamp.to_bits(), r.SlopeScaledDepthBias.to_bits(),
        r.DepthClipEnable.0, r.MultisampleEnable.0, r.AntialiasedLineEnable.0,
        r.ForcedSampleCount, r.ConservativeRaster.0);
    // Stream DEPTH_STENCIL1 is the actual active description, not d.DepthStencilState.
    if let Some(s) = depth {
        words!(h; s.DepthEnable.0, s.DepthWriteMask.0, s.DepthFunc.0, s.StencilEnable.0,
            s.StencilReadMask, s.StencilWriteMask);
        face(h, &s.FrontFace); face(h, &s.BackFace);
        words!(h; s.DepthBoundsTestEnable.0);
    } else {
        let s = &d.DepthStencilState;
        words!(h; s.DepthEnable.0, s.DepthWriteMask.0, s.DepthFunc.0, s.StencilEnable.0,
            s.StencilReadMask, s.StencilWriteMask);
        face(h, &s.FrontFace); face(h, &s.BackFace);
    }
    words!(h; d.PrimitiveTopologyType.0, d.NumRenderTargets);
    for f in d.RTVFormats { words!(h; f.0); }
    words!(h; d.DSVFormat.0, d.SampleDesc.Count, d.SampleDesc.Quality);
}

fn layout(h: &mut Encoder, d: &D3D12_INPUT_LAYOUT_DESC, inputs: &[D3D12_INPUT_ELEMENT_DESC], names: &[CString]) -> Option<()> {
    if inputs.len() != d.NumElements as usize || inputs.len() != names.len() || inputs.len() > MAX_INPUTS
        || (!inputs.is_empty() && d.pInputElementDescs != inputs.as_ptr()) { return None; }
    words!(h; d.NumElements);
    for (e, n) in inputs.iter().zip(names) {
        // Never dereference the name pointer. The actual input array (which
        // can be the remapped packed layout) must name our live owned strings.
        if e.SemanticName.0 != n.as_ptr().cast() || n.as_bytes().is_empty() || n.as_bytes().len() > MAX_SEMANTIC {
            return None;
        }
        h.part(n.as_bytes());
        words!(h; e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset,
            e.InputSlotClass.0, e.InstanceDataStepRate);
    }
    Some(())
}

/// The exact legacy graphics descriptor or the corresponding supported
/// DEPTH_STENCIL1 stream, using only fields that the actual builder emits.
/// Called in each make attempt, including the final no-GS fallback.
pub(super) fn graphics(root: &[u8], d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: Option<&D3D12_DEPTH_STENCIL_DESC1>, codes: [&[u8]; 3],
    inputs: &[D3D12_INPUT_ELEMENT_DESC], names: &[CString]) -> Option<Identity> {
    if !graphics_supported(d) { return None; }
    let route: &[u8] = if depth.is_some() { b"graphics depth1 stream" } else { b"graphics legacy" };
    let mut h = Encoder::new(route, root)?;
    // Fixed ordered stages, absence encoded as zero length.
    stage(&mut h, d.VS, codes[0], true)?;
    stage(&mut h, d.PS, codes[1], false)?;
    stage(&mut h, d.GS, codes[2], false)?;
    state(&mut h, d, depth);
    words!(h; d.IBStripCutValue.0);
    layout(&mut h, &d.InputLayout, inputs, names)?;
    Some(h.finish(root))
}

/// Both actual mesh stream forms share `mesh_state` with this serializer.
/// No graphics shader/input layout/strip-cut subobjects are emitted there.
pub(super) fn mesh(root: &[u8], d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: Option<&D3D12_DEPTH_STENCIL_DESC1>, stages: [(D3D12_SHADER_BYTECODE, &[u8]); 2]) -> Option<Identity> {
    if !graphics_supported(d) || !absent(d.VS) || !absent(d.PS) || !absent(d.GS)
        || d.InputLayout.NumElements != 0 || !d.InputLayout.pInputElementDescs.is_null()
        || d.IBStripCutValue != D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED
        || d.PrimitiveTopologyType != D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE { return None; }
    let route: &[u8] = if depth.is_some() { b"mesh depth1 stream" } else { b"mesh stream" };
    let mut h = Encoder::new(route, root)?;
    stage(&mut h, stages[0].0, stages[0].1, true)?;
    stage(&mut h, stages[1].0, stages[1].1, false)?;
    state(&mut h, d, depth);
    Some(h.finish(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::PCSTR;

    // Pure serializer tests: byte strings stand in for already-owned code;
    // these tests intentionally do NOT ask a device to compile invalid code.
    fn code(b: &[u8]) -> D3D12_SHADER_BYTECODE {
        if b.is_empty() { D3D12_SHADER_BYTECODE::default() }
        else { D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() } }
    }
    fn graphics_desc(vs: &[u8], ps: &[u8], gs: &[u8]) -> D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        let mut d = super::super::mesh_state(&super::super::GraphicsState::default());
        d.VS = code(vs); d.PS = code(ps); d.GS = code(gs);
        d
    }

    #[test]
    fn workload_identity_compute_root_and_stage_are_exact() {
        let a = vec![1, 2, 3]; let b = a.clone();
        let da = D3D12_COMPUTE_PIPELINE_STATE_DESC { CS: code(&a), ..Default::default() };
        let db = D3D12_COMPUTE_PIPELINE_STATE_DESC { CS: code(&b), ..Default::default() };
        let x = compute(b"root", &da, &a).unwrap();
        assert_eq!(x, compute(b"root", &db, &b).unwrap());
        assert_eq!(x.root, *blake3::hash(b"root").as_bytes());
        assert_ne!(x, compute(b"root2", &da, &a).unwrap());
        assert!(compute(b"root", &da, &b).is_none(), "different ownership is refused, not read");
        assert!(compute(b"", &da, &a).is_none());
        let mut d = db; d.NodeMask = 1;
        assert!(compute(b"root", &d, &b).is_none());
    }

    #[test]
    fn workload_identity_graphics_actual_layout_and_fallback() {
        let (vs, ps, gs) = (&b"vs"[..], &b"ps"[..], &b"generated gs"[..]);
        let names = [CString::new("NORMAL").unwrap()];
        let mut ia = [D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[0].as_ptr().cast()),
            Format: DXGI_FORMAT_R10G10B10A2_UNORM, InputSlot: 2, ..Default::default() }];
        let mut d = graphics_desc(vs, ps, gs);
        d.InputLayout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: ia.as_ptr(), NumElements: 1 };
        let a = graphics(b"root", &d, None, [vs, ps, gs], &ia, &names).unwrap();
        ia[0].Format = DXGI_FORMAT_R10G10B10A2_UINT;
        let b = graphics(b"root", &d, None, [vs, ps, gs], &ia, &names).unwrap();
        assert_ne!(a, b);
        d.GS = Default::default();
        assert!(graphics(b"root", &d, None, [vs, ps, gs], &ia, &names).is_none());
        let c = graphics(b"root", &d, None, [vs, ps, &[]], &ia, &names).unwrap();
        assert_ne!(b, c, "successful fallback has no GS");
        let other = ia;
        assert!(graphics(b"root", &d, None, [vs, ps, &[]], &other, &names).is_none());
        d.InputLayout.NumElements = 2;
        assert!(graphics(b"root", &d, None, [vs, ps, &[]], &ia, &names).is_none());
    }

    #[test]
    fn workload_identity_effective_state_bits_and_depth_route() {
        let vs = &b"vs"[..];
        let mut d = graphics_desc(vs, &[], &[]);
        let key = |d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, depth: Option<&D3D12_DEPTH_STENCIL_DESC1>| graphics(b"root", d, depth, [vs, &[], &[]], &[], &[]).unwrap();
        let a = key(&d, None);
        d.RasterizerState.DepthBiasClamp = -0.0;
        assert_ne!(a, key(&d, None));
        d.RasterizerState.DepthBiasClamp = f32::from_bits(0x7fc00001);
        let nan = key(&d, None);
        d.RasterizerState.DepthBiasClamp = f32::from_bits(0x7fc00002);
        assert_ne!(nan, key(&d, None));
        let before = key(&d, None);
        d.BlendState.RenderTarget[0].BlendEnable = true.into();
        assert_ne!(before, key(&d, None));
        let mut depth = super::super::GraphicsState::default().depth1();
        let x = key(&d, Some(&depth));
        assert_ne!(x, key(&d, None));
        d.DepthStencilState.DepthEnable = false.into(); // inactive on stream route
        assert_eq!(x, key(&d, Some(&depth)));
        depth.DepthBoundsTestEnable = (!depth.DepthBoundsTestEnable.as_bool()).into();
        assert_ne!(x, key(&d, Some(&depth)));
        d.StreamOutput.NumEntries = 1;
        assert!(graphics(b"root", &d, None, [vs, &[], &[]], &[], &[]).is_none());
    }

    #[test]
    fn workload_identity_mesh_uses_shared_effective_state_and_route() {
        let mut g = super::super::GraphicsState::default();
        let ms = &b"ms"[..]; let ps = &b"ps"[..];
        let stages = [(code(ms), ms), (code(ps), ps)];
        let d = super::super::mesh_state(&g);
        let a = mesh(b"root", &d, None, stages).unwrap();
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE;
        assert_eq!(a, mesh(b"root", &super::super::mesh_state(&g), None, stages).unwrap());
        g.sample_mask ^= 1;
        assert_ne!(a, mesh(b"root", &super::super::mesh_state(&g), None, stages).unwrap());
        assert_ne!(a, mesh(b"root", &d, Some(&g.depth1()), stages).unwrap());
        assert_ne!(a, graphics(b"root", &graphics_desc(ms, ps, &[]), None, [ms, ps, &[]], &[], &[]).unwrap());
        let mut bad = d; bad.InputLayout.NumElements = 1;
        assert!(mesh(b"root", &bad, None, stages).is_none());
    }

    #[test]
    fn workload_identity_stage_framing_and_owned_semantics() {
        let (a, bc, ab, c) = (&b"a"[..], &b"bc"[..], &b"ab"[..], &b"c"[..]);
        let mut d = graphics_desc(a, bc, &[]);
        let first = graphics(b"root", &d, None, [a, bc, &[]], &[], &[]).unwrap();
        let split = graphics_desc(ab, c, &[]);
        assert_ne!(first, graphics(b"root", &split, None, [ab, c, &[]], &[], &[]).unwrap());
        let swapped = graphics_desc(bc, a, &[]);
        assert_ne!(first, graphics(b"root", &swapped, None, [bc, a, &[]], &[], &[]).unwrap());

        let n = [CString::new("POSITION").unwrap()];
        let m = n.clone();
        let ia = [D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(n[0].as_ptr().cast()),
            Format: DXGI_FORMAT_R32G32B32_FLOAT, ..Default::default() }];
        let mut ib = ia;
        ib[0].SemanticName = PCSTR(m[0].as_ptr().cast());
        d.InputLayout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: ia.as_ptr(), NumElements: 1 };
        let one = graphics(b"root", &d, None, [a, bc, &[]], &ia, &n).unwrap();
        d.InputLayout.pInputElementDescs = ib.as_ptr();
        assert_eq!(one, graphics(b"root", &d, None, [a, bc, &[]], &ib, &m).unwrap());
        assert!(graphics(b"root", &d, None, [a, bc, &[]], &ib, &n).is_none());
        ib[0].AlignedByteOffset = 4;
        assert_ne!(one, graphics(b"root", &d, None, [a, bc, &[]], &ib, &m).unwrap());
        d.HS = code(a);
        assert!(graphics(b"root", &d, None, [a, bc, &[]], &ib, &m).is_none());
    }

    #[test]
    fn workload_identity_reuse_preserves_actual_or_refuses() {
        let a = Identity { root: [1; 32], pso: [2; 32] };
        let b = Identity { root: [1; 32], pso: [3; 32] };
        let actual = Arc::new(a);
        let returned = reconcile(Some(actual.clone()), Some(a)).unwrap();
        assert!(Arc::ptr_eq(&actual, &returned));
        assert!(reconcile(Some(actual.clone()), Some(b)).is_none());
        assert!(reconcile(None, Some(a)).is_none());
        assert!(reconcile(Some(actual), None).is_none());
    }
}
