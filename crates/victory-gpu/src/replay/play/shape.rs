//! `VICTORY_REPLAY_X=meshcs` (claude/shape-long, claude/geo-place; replay only, arms and prices): the mesh programs
//! named by `VICTORY_REPLAY_MESHCS=<hash>,..` run their work in a compute pass in front of their run of draws. The
//! set of shaders given holds, for each, the two forms the translator makes with `VICTORY_MESH_COMPUTE`:
//! `<hash>.dxil` (the mesh program, which does the work itself where a group has no place) and `<hash>.cs.dxil`; their
//! root signatures carry two root UAVs more (space 1): `u<SLOT_MESH_OUT>` the outputs' buffer and `u<SLOT_MESH_ROW>`
//! the draw's row of places, at an address the processor knows from the number of the draw. Indirect executions stay
//! indirect: the dispatch reads the draw's own argument record.
//!
//! Words beside `meshcs`: none (a group takes its own place by an atomic addition), `mcdraw` (a small dispatch a
//! draw makes the draw's place first; it and `mcfall` want the forms of claude/geo-place's translator, which this one
//! does not make), `mcfall` (`mcdraw`, and that dispatch writes the arguments: the draw that does not fit runs the
//! program as it was, by a second indirect draw, the other one of the two with no groups),
//! `mcmerge` (runs with only argument clamps between them have their compute together: the clamps go in front, and where
//! each stood stay a wait for shader writes and the state it set),
//! `mccut` (the compute of a run stands in a list of its own, between the list up to it and a new one for its draws,
//! which gets the state of the first again, as the layer does it),
//! `mclayer` (a run ends where the layer's does: at anything but state and converted draws, `Rec::worked`; without it
//! a run ends at barriers and sets of heaps alone, which is not what the layer records. New heaps end it here too,
//! where the layer would not: the arm's block has one set of them),
//! `mchoist` (`mcmerge` for the batched clamp alone, the one the layer could move, and as the layer moves it with the
//! player's slots used again (`VICTORY_INDIRECT_BATCH_REUSE_SCRATCH`): not the eighth batch of the list from the one
//! opened last before the run, whose place the run reads; with `mcmerge` every clamp goes, those too, and they are
//! counted),
//! `mcpure` (with `mclayer`, the rule of claude/runs-whole: a draw that is not converted stays inside a run where
//! every stage of its pipeline is named in the file `VICTORY_REPLAY_MESHCS_PURE`, one code hash a line: the programs
//! that declare no operation that writes a resource; a converted draw of any other ends the run after itself),
//! `mctex` (with `mcpure`, the rule of claude/run-ends: the programs named in the file `VICTORY_REPLAY_MESHCS_TEX`,
//! which write textures by plain stores and no buffer, count as those do. The layer also wants no unordered texture
//! view in a converted program; the arm does not look),
//! `mcread` (with `mctex`, the rest of that rule: a converted draw of a program named in the file
//! `VICTORY_REPLAY_MESHCS_READS`, one that takes a texture, ends the run in front of itself where a draw that writes
//! a texture stands in it),
//! `mcreadall` (priced, not the layer's: the same draws end the run where any draw stands in it, as the same caution
//! for render targets and depth would).
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Player;
use super::super::wire::{self, Barrier, Blob, Cmd, Frame, Va, slot};

const NONE: u32 = u32::MAX;
/// Where a run's compute list begins and where the list of its draws does (`mccut`): pipelines of no frame.
const MARK_C: u32 = u32::MAX - 77;
const MARK_B: u32 = u32::MAX - 78;
/// A compute form's pipeline and root signature ids: the mesh one's with this bit.
const CS: u32 = 0x4000_0000;
/// The buffer the outputs go through: rows of places first, one a draw of a run, then the counter and the outputs.
const BUFFER: u32 = u32::MAX - 300;
/// The ids of the helper's two pipelines and root signatures (clearing the counter; making a draw's place).
const RESET: u32 = CS | 0x3fff_fff0;
const ALLOC: u32 = CS | 0x3fff_fff1;
/// The mesh pipeline as the program is, beside its thin form: this bit (`mcfall`).
const FULL: u32 = 0x2000_0000;
/// The records the draws of `mcfall` read: 32 bytes a row, the thin draw's (and its dispatch's) then the full one's.
const RECORDS: u32 = u32::MAX - 299;
const ROW: u64 = 8192;
const ROWS: u64 = 4096;
/// A block's counter is the first word of its own view of the outputs (`u31` at [`OUT`] and 16 bytes a block on), so a
/// list clears them all once, not once a block.
const COUNTERS: u32 = 256;
/// The row no group has a place in, for draws left as they were.
const NO_ROW: u64 = ROWS - 1;
const OUT: u64 = ROW * ROWS;
const SPACE: u32 = victory_shader::emit::ROOT_CBV_SPACE;
const REGISTER: u32 = victory_shader::emit::SLOT_MESH_OUT as u32;
const ROW_REGISTER: u32 = victory_shader::emit::SLOT_MESH_ROW as u32;

const HELPER: &str = r#"
RWByteAddressBuffer out_ : register(u0);
RWByteAddressBuffer row : register(u1);
ByteAddressBuffer record : register(t0);
RWByteAddressBuffer records : register(u2);
cbuffer c : register(b0) { uint n; uint size; uint cap; uint at; };
#define ROOT "UAV(u0), UAV(u1), SRV(t0), RootConstants(num32BitConstants=4, b0), UAV(u2)"
[RootSignature(ROOT)] [numthreads(64, 1, 1)]
void reset(uint i : SV_DispatchThreadID) {
    if (i < 256) out_.Store(i * 16, 0);
    row.Store(i * 4, 0xffffffff);
}
[RootSignature(ROOT)] [numthreads(1, 1, 1)]
void alloc() {
    uint3 said = n != 0 ? uint3(n, 1, 1) : record.Load3(0);
    uint groups = said.x * said.y * said.z;
    uint old;
    out_.InterlockedAdd(0, groups * size, old);
    bool fits = said.y == 1 && said.z == 1 && groups < 65536 && old + groups * size <= cap;
    row.Store(0, fits ? old : 0xffffffff);
    // The thin draw and its dispatch run where the draw has a place, the draw as it was where not.
    records.Store3(at, fits ? said : uint3(0, 0, 0));
    records.Store3(at + 16, fits ? uint3(0, 0, 0) : said);
}
"#;


/// Bytes past the outputs for the groups with no place, and bytes of outputs, as the translator takes them.
fn sizes() -> (u32, u32) {
    (victory_shader::emit::MESH_GROUP_MOST, victory_shader::emit::mesh_compute_cap())
}
/// The root parameters of the extra UAVs (outputs, row) in the graphics form, by root signature id.
static PARAMS: Mutex<Option<HashMap<u32, (u32, u32)>>> = Mutex::new(None);
/// The compute form's root signature, by root signature id: where each graphics parameter went (`None`: one the mesh
/// program does not see, left out) and the extra UAVs' parameters.
static CPARAMS: Mutex<Option<HashMap<u32, (Vec<Option<u32>>, (u32, u32))>>> = Mutex::new(None);

/// What the arm did.
#[derive(Default)]
pub(super) struct Ring {
    pub(super) made: u32,
    pub(super) left_out: u32,
    pub(super) blocks: u32,
    pub(super) hoisted: u32,
    /// `mclayer`: what ended each run that had dispatches.
    pub(super) ended: std::collections::BTreeMap<String, u32>,
}

impl Ring {
    pub(super) fn is(res: u32) -> bool {
        res == BUFFER || res == RECORDS
    }
}

fn wanted() -> Option<&'static Vec<String>> {
    static W: OnceLock<Option<Vec<String>>> = OnceLock::new();
    W.get_or_init(|| {
        std::env::var("VICTORY_REPLAY_MESHCS").ok().map(|v| v.split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect())
    })
    .as_ref()
}

fn root_of(p: &wire::Pipeline) -> Option<u32> {
    p.parts.iter().find_map(|x| if let wire::Part::Root { root } = x { Some(*root) } else { None })
}

/// A root signature with two root UAVs more.
struct Augmented {
    blob: Vec<u8>,
    /// Where each parameter of the original went.
    kept: Vec<Option<u32>>,
    uav: (u32, u32),
}

/// The blob with two root UAVs more. Where `compute`, only what a mesh program sees is kept (a graphics signature may
/// bind one register twice, for two stages, and a compute one sees all of its parameters).
fn with_uav(blob: &[u8], compute: bool) -> Option<Augmented> {
    let seen = |v: D3D12_SHADER_VISIBILITY| !compute || v == D3D12_SHADER_VISIBILITY_ALL || v == D3D12_SHADER_VISIBILITY_MESH;
    // SAFETY: the deserializer reads the supplied blob and owns the description's arrays until dropped; the new
    // description points into them and into this function's vectors, which outlive the serialization.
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
        let all: &[D3D12_ROOT_PARAMETER1] = if n == 0 { &[] } else { std::slice::from_raw_parts(desc.pParameters, n) };
        let mut kept = Vec::with_capacity(n);
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::with_capacity(n + 1);
        for p in all {
            if !seen(p.ShaderVisibility) {
                kept.push(None);
                continue;
            }
            kept.push(Some(params.len() as u32));
            let mut p = *p;
            if compute {
                p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
            }
            params.push(p);
        }
        let uav = (params.len() as u32, params.len() as u32 + 1);
        for register in [REGISTER, ROW_REGISTER] {
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: register, RegisterSpace: SPACE, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
        }
        let m = desc.NumStaticSamplers as usize;
        let all: &[D3D12_STATIC_SAMPLER_DESC] = if m == 0 { &[] } else { std::slice::from_raw_parts(desc.pStaticSamplers, m) };
        let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = all
            .iter()
            .filter(|s| seen(s.ShaderVisibility))
            .map(|s| {
                let mut s = *s;
                if compute {
                    s.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
                }
                s
            })
            .collect();
        let new = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    NumStaticSamplers: samplers.len() as u32,
                    pStaticSamplers: samplers.as_ptr(),
                    Flags: desc.Flags,
                },
            },
        };
        let mut b: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        let mut why: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&new, &mut b, Some(&mut why)) {
            let why = why.map(|w| {
                String::from_utf8_lossy(std::slice::from_raw_parts(w.GetBufferPointer().cast::<u8>(), w.GetBufferSize())).into_owned()
            });
            tracing::warn!(?e, ?why, compute, "meshcs: root signature not serialized");
            return None;
        }
        let b = b?;
        let blob = std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()).to_vec();
        Some(Augmented { blob, kept, uav })
    }
}

/// The root signature `id` with the extra UAV, where a wanted mesh program uses it.
pub(super) fn augmented_root(frame: &Frame, targets: Option<&HashSet<u32>>, id: u32, bytes: &[u8], compute: bool) -> Option<Blob> {
    let targets = targets?;
    if !frame.pipelines.iter().any(|p| targets.contains(&p.id) && root_of(p) == Some(id)) {
        return None;
    }
    let a = with_uav(bytes, compute)?;
    if compute {
        CPARAMS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id, (a.kept, a.uav));
    } else {
        PARAMS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id, a.uav);
    }
    Some(Blob(a.blob))
}

impl Player {
    pub(super) fn lab_targets(&self) -> Option<HashSet<u32>> {
        let of = wanted()?;
        Some(
            self.frame
                .pipelines
                .iter()
                .filter(|p| {
                    p.parts.iter().any(|x| matches!(x, wire::Part::Code { kind: 25, .. })) && {
                        let name = self.pipeline_name(p.id);
                        of.iter().any(|h| name.contains(h.as_str()))
                    }
                })
                .map(|p| p.id)
                .collect(),
        )
    }

    /// The code hashes of the file the variable `name` names, one a line.
    fn lab_hashes(name: &str) -> String {
        std::env::var_os(name).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
    }

    /// The pipelines with `all` (or else any) of their stages named in `listed`.
    fn lab_named_in(&self, listed: &str, all: bool) -> HashSet<u32> {
        let listed: HashSet<&str> = listed.split_whitespace().collect();
        self.frame
            .pipelines
            .iter()
            .filter(|p| {
                let mut stages = p.parts.iter().filter_map(|x| match x {
                    wire::Part::Code { blob, .. } => Some(super::shader_hash(&self.frame, p, *blob).is_some_and(|h| listed.contains(h.as_str()))),
                    _ => None,
                });
                if all { stages.all(|n| n) } else { stages.any(|n| n) }
            })
            .map(|p| p.id)
            .collect()
    }

    /// The pipelines with any stage named in the variable's file.
    fn lab_pipelines_of(&self, name: &str) -> HashSet<u32> {
        self.lab_named_in(&Self::lab_hashes(name), false)
    }

    /// What `clampup` is about ([`super::clamp_up`]).
    pub(super) fn lab_clamps_known(&self) -> super::clamp_up::Known {
        let listed = Self::lab_hashes("VICTORY_REPLAY_MESHCS_PURE") + "\n" + &Self::lab_hashes("VICTORY_REPLAY_MESHCS_TEX");
        super::clamp_up::Known {
            clamps: self.pipelines_named(super::super::CLAMP),
            silent: self.lab_named_in(&listed, true),
            dispatches: self.frame.signatures.iter().filter(|s| s.args.len() == 1 && s.args[0][0] == 2).map(|s| s.id).collect(),
        }
    }

    /// The pipelines every stage of which writes no resource.
    fn lab_silent(&self) -> HashSet<u32> {
        self.lab_named_in(&Self::lab_hashes("VICTORY_REPLAY_MESHCS_PURE"), true)
    }

    /// `mcpure`: the pipelines every stage of which is in the file of programs that write no resource (with `mctex`,
    /// or textures alone).
    fn lab_pure(&self) -> HashSet<u32> {
        let mut listed = Self::lab_hashes("VICTORY_REPLAY_MESHCS_PURE");
        if self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == "mctex")) {
            listed.push('\n');
            listed.push_str(&Self::lab_hashes("VICTORY_REPLAY_MESHCS_TEX"));
        }
        self.lab_named_in(&listed, true)
    }

    pub(super) fn lab_compute_roots(&mut self) -> Result<()> {
        let Some(targets) = self.lab_targets() else { return Ok(()) };
        for (id, blob) in &self.frame.roots {
            if self.roots.contains_key(&(id | CS)) {
                continue;
            }
            let Some(a) = augmented_root(&self.frame, Some(&targets), *id, &blob.0, true) else { continue };
            // SAFETY: a blob just serialized.
            let root: ID3D12RootSignature = unsafe { self.device.CreateRootSignature(0, &a.0) }.context("the compute form's root signature")?;
            self.roots.insert(id | CS, root);
        }
        Ok(())
    }

    pub(super) fn lab_compute_pipelines(&mut self, shaders: Option<&Path>) -> Result<()> {
        let (Some(targets), Some(dir)) = (self.lab_targets(), shaders) else { return Ok(()) };
        let mut made = 0u32;
        for p in &self.frame.pipelines {
            if !targets.contains(&p.id) {
                continue;
            }
            let Some(root) = root_of(p).and_then(|r| self.roots.get(&(r | CS))) else {
                tracing::warn!(pipeline = p.id, root = root_of(p), "meshcs: no compute root");
                continue;
            };
            let Some(hash) = p.parts.iter().find_map(|x| match x {
                wire::Part::Code { kind: 25, blob } => super::shader_hash(&self.frame, p, *blob),
                _ => None,
            }) else {
                continue;
            };
            let Ok(code) = std::fs::read(dir.join(format!("{hash}.cs.dxil"))) else {
                tracing::warn!(pipeline = p.id, hash, "meshcs: no compute form");
                continue;
            };
            // SAFETY: the description points at `code` and borrows the root signature without a count.
            let pso: ID3D12PipelineState = unsafe {
                self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .with_context(|| format!("the compute form of {hash}"))?;
            self.pipelines.insert(p.id | CS, pso);
            made += 1;
            // The pipeline as the program is (`VICTORY_REPLAY_MESHCS_FULL=<set>` for its code, else as recorded).
            let full = std::env::var_os("VICTORY_REPLAY_MESHCS_FULL").map(std::path::PathBuf::from);
            let file = std::fs::File::open(self.folder.join("shaders.bin"))?;
            let whole = super::super::pso::make(
                &self.device.cast()?,
                &p.parts,
                |id| self.roots.get(&id).cloned(),
                |i| {
                    let other = full.as_ref().zip(super::shader_hash(&self.frame, p, i)).and_then(|(d, h)| std::fs::read(d.join(format!("{h}.dxil"))).ok());
                    other.or_else(|| {
                        let c = self.frame.codes.get(i as usize)?;
                        let mut bytes = vec![0; c.len as usize];
                        super::read_at(&file, &mut bytes, c.at).ok()?;
                        Some(bytes)
                    })
                },
                None,
            );
            match whole {
                Ok(whole) => drop(self.pipelines.insert(p.id | FULL, whole)),
                Err(e) => tracing::warn!(pipeline = p.id, e, "meshcs: no full form"),
            }
        }
        if made > 0 && !self.extra.contains_key(&RECORDS) {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: ROWS * 32,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)? };
            self.extra.extend(r.map(|r| (RECORDS, r)));
        }
        if made > 0 && !self.extra.contains_key(&BUFFER) {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let (group, cap) = sizes();
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: OUT + 8192 + u64::from(cap) + u64::from(group),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)? };
            self.extra.extend(r.map(|r| (BUFFER, r)));
        }
        // (Each set of shaders has pipelines of its own: the helper's are in every one.)
        if made > 0 && !self.pipelines.contains_key(&ALLOC) {
            for (id, entry) in [(RESET, windows::core::s!("reset")), (ALLOC, windows::core::s!("alloc"))] {
                let code = helper(entry)?;
                // SAFETY: the root signature is inside the code just compiled, which the description points at.
                unsafe {
                    let root: ID3D12RootSignature = self.device.CreateRootSignature(0, &code)?;
                    let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })?;
                    self.roots.insert(id, root);
                    self.pipelines.insert(id, pso);
                }
            }
        }
        tracing::warn!(made, targets = targets.len(), "meshcs: compute forms");
        if made > 0 {
            self.note(format!("meshcs: {made} compute forms made"));
        }
        Ok(())
    }

    /// The list with each wanted mesh draw's work done by a compute dispatch at the start of its run of commands
    /// (after the barrier before it), with the barriers of the buffer around them.
    pub(super) fn lab_meshcs(&self, cmds: Vec<Cmd>, ring: &mut Ring, by_draw: bool, merge: bool, fall: bool, cut: bool) -> Vec<Cmd> {
        let word = |name: &str| self.words.as_deref().is_some_and(|x| x.split('+').any(|w| w == name));
        // The layer's own rule for where a run ends (`Rec::worked`), and its clamps moved in front.
        let (layer, hoist) = (word("mclayer"), word("mchoist"));
        let params = PARAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        let cparams = CPARAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        let kind_of = |signature: u32| {
            self.frame.signatures.iter().find(|s| s.id == signature).filter(|s| s.args.len() == 1).map(|s| s.args[0][0])
        };
        let Some(dispatch) = self.frame.signatures.iter().find(|s| s.args.len() == 1 && s.args[0][0] == 2).map(|s| s.id) else {
            return cmds;
        };
        let clamps = self.pipelines_named(super::CLAMP);
        let (group, cap) = sizes();
        let mesh = self.frame.signatures.iter().find(|s| s.args.len() == 1 && s.args[0][0] == 10).map_or(NONE, |s| s.id);
        let by_draw = by_draw || fall;
        let records = |before: i32, after: i32| Cmd::Barriers { all: vec![Barrier::Transition { flags: 0, res: RECORDS, sub: u32::MAX, before, after }] };
        let from_records = move |signature: u32, at: u64| Cmd::Indirect { signature, most: 1, args: RECORDS, at, count: wire::NONE, count_at: 0 };
        let barrier = || Cmd::Barriers { all: vec![Barrier::Uav { flags: 0, res: BUFFER }] };
        let at_buffer = |offset: u64| Va::At { res: BUFFER, offset };
        let view = |param: u32, va: Va| Cmd::RootView { graphics: false, kind: slot::UAV, param, va };

        /// The block of a run: the places (one dispatch a draw, where made so) and the draws' dispatches.
        #[derive(Default)]
        struct Block {
            places: Vec<Cmd>,
            /// The argument buffers the places are read from.
            read: Vec<u32>,
            work: Vec<Cmd>,
            draws: u64,
        }
        let mut block = Block::default();
        let pure = if word("mcpure") { self.lab_pure() } else { HashSet::new() };
        let keeps = word("mcpure");
        // `mcread`, `mcreadall`: the converted pipelines that take a texture, the pipelines that write nothing at all
        // (the rest of `pure` write textures), and whether such a writer stands in the open run.
        let (cut_writers, cut_all) = (word("mcread"), word("mcreadall"));
        let readers = if cut_writers || cut_all { self.lab_pipelines_of("VICTORY_REPLAY_MESHCS_READS") } else { HashSet::new() };
        let silent = if cut_writers { self.lab_silent() } else { HashSet::new() };
        let mut wrote = false;
        let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
        let (mut pipe, mut groot, mut croot) = (NONE, NONE, NONE);
        let (mut gstate, mut cstate): (Vec<Cmd>, Vec<Cmd>) = (Vec::new(), Vec::new());
        // Where the run of commands with no barrier began, and what the compute side and the pipeline were then.
        let (mut at, mut was) = (0usize, (NONE, NONE, Vec::<Cmd>::new()));
        let mut blocks = 0u32;
        let first_block = ring.blocks;
        let outputs_of = |block: u32| at_buffer(OUT + 16 * u64::from((first_block + block) % COUNTERS));
        let flush = |out: &mut Vec<Cmd>, block: &mut Block, at: usize, was: &(u32, u32, Vec<Cmd>), blocks: &mut u32| {
            if block.work.is_empty() {
                return;
            }
            let b = std::mem::take(block);
            // The wait for everything before covers the draws of the block before, which read what this one writes over.
            let mut all = vec![barrier_all()];
            if *blocks == 0 {
                all.extend([
                    Cmd::RootSignature { graphics: false, root: RESET },
                    Cmd::Pipeline { pso: RESET },
                    view(0, at_buffer(OUT)),
                    view(1, at_buffer(NO_ROW * ROW)),
                    Cmd::Dispatch { groups: [(ROW / 4 / 64) as u32, 1, 1] },
                    barrier(),
                ]);
            }
            if !b.places.is_empty() {
                if fall {
                    all.push(records(if *blocks == 0 { D3D12_RESOURCE_STATE_COMMON.0 } else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0 }, D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0));
                }
                all.extend([Cmd::RootSignature { graphics: false, root: ALLOC }, Cmd::Pipeline { pso: ALLOC }, view(0, outputs_of(*blocks))]);
                all.push(view(4, Va::At { res: RECORDS, offset: 0 }));
                let indirect = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0;
                let read = indirect | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0;
                let turn = |from: i32, to: i32| b.read.iter().map(move |&res| Barrier::Transition { flags: 0, res, sub: u32::MAX, before: from, after: to }).collect::<Vec<_>>();
                if !b.read.is_empty() {
                    all.push(Cmd::Barriers { all: turn(indirect, read) });
                }
                all.extend(b.places);
                all.push(barrier());
                if !b.read.is_empty() {
                    all.push(Cmd::Barriers { all: turn(read, indirect) });
                }
                if fall {
                    all.push(records(D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0));
                }
            }
            all.extend(b.work);
            all.push(barrier());
            if cut {
                all.insert(0, Cmd::Pipeline { pso: MARK_C });
                all.push(Cmd::Pipeline { pso: MARK_B });
            } else {
                if was.1 != NONE {
                    all.push(Cmd::RootSignature { graphics: false, root: was.1 });
                    all.extend(was.2.iter().cloned());
                }
                if was.0 != NONE {
                    all.push(Cmd::Pipeline { pso: was.0 });
                }
            }
            out.splice(at..at, all);
            *blocks += 1;
        };
        // An argument clamp and its barriers from `from` on: the end of it, where it is nothing but that.
        let clamp_at = |from: usize| -> Option<usize> {
            let moves = |c: &Cmd, b: i32, a: i32| matches!(c, Cmd::Barriers { all } if all.iter().any(|x| matches!(x, Barrier::Transition { before, after, .. } if *before == b && *after == a))
                && all.iter().all(|x| matches!(x, Barrier::Uav { .. }) || matches!(x, Barrier::Transition { before, after, .. } if *before == b && *after == a)));
            if !moves(&cmds[from], 512, 8) {
                return None;
            }
            let mut clamped = false;
            let mut i = from + 1;
            while i < cmds.len() {
                match &cmds[i] {
                    Cmd::Pipeline { pso } if clamps.contains(pso) => clamped = true,
                    Cmd::RootSignature { graphics: false, .. } | Cmd::RootView { graphics: false, .. } | Cmd::Constants { graphics: false, .. } => {}
                    Cmd::Dispatch { .. } if clamped => {}
                    c => return (clamped && moves(c, 8, 512)).then_some(i),
                }
                i += 1;
            }
            None
        };
        // The batched clamps of the list before each command (their pass has no root constants), the layer's cursor,
        // and what it was when the open run got its first draw. The layer's slots, used again: `BATCHES` of them.
        const BATCHES: u32 = 8;
        let batched: Vec<u32> = {
            let (mut n, mut clamping, mut own) = (0, false, false);
            cmds.iter()
                .map(|c| {
                    let before = n;
                    match c {
                        Cmd::Pipeline { pso } => (clamping, own) = (clamps.contains(pso), false),
                        Cmd::Constants { graphics: false, values, .. } if values.len() == 6 => own = true,
                        Cmd::Dispatch { .. } if clamping && !own => n += 1,
                        _ => {}
                    }
                    before
                })
                .collect()
        };
        let mut at_start = 0u32;
        let mut skip_to = 0usize;
        let mut heaps: Option<&Cmd> = None;
        for (i, c) in cmds.iter().enumerate() {
            if i < skip_to {
                continue;
            }
            let converted = matches!(c, Cmd::DispatchMesh { .. } | Cmd::Indirect { .. })
                && self.pipelines.contains_key(&(pipe | CS))
                && params.contains_key(&groot)
                && cparams.contains_key(&groot);
            if converted && !block.work.is_empty() && readers.contains(&pipe) && (cut_all || wrote) {
                *ring.ended.entry("a converted draw that takes a texture".to_owned()).or_default() += 1;
                flush(&mut out, &mut block, at, &was, &mut blocks);
                at = out.len();
                was = (pipe, croot, cstate.clone());
            }
            if converted && block.work.is_empty() {
                (at_start, wrote) = (batched[i], false);
            }
            // A clamp met in an open run goes in front of the run's block: any (`mcmerge`), or the batched one alone,
            // which has no root constants (`mchoist`; the clamp of one record writes a buffer the run may read).
            if (merge || hoist)
                && !block.work.is_empty()
                && let Some(end) = clamp_at(i)
                && (merge || !cmds[i..=end].iter().any(|c| matches!(c, Cmd::Constants { .. })))
                && {
                    // (A batched clamp whose place the run reads.)
                    let read = batched[end] > batched[i] && batched[i] - at_start.saturating_sub(1) >= BATCHES;
                    if read {
                        let what = if merge { "moved over a place the run reads" } else { "kept: the run reads its place" };
                        *ring.ended.entry(what.to_owned()).or_default() += 1;
                    }
                    merge || !read
                }
            {
                // It runs under the root signature it ran under. Where it stood stay the wait for shader writes and the
                // state it set, which later commands may count on.
                let segment = &cmds[i..=end];
                let own = segment.iter().any(|c| matches!(c, Cmd::RootSignature { graphics: false, .. }));
                let mut moved = Vec::with_capacity(segment.len() + 1);
                if !own && croot != NONE {
                    moved.push(Cmd::RootSignature { graphics: false, root: croot });
                }
                moved.extend(segment.iter().cloned());
                let n = moved.len();
                out.splice(at..at, moved);
                at += n;
                out.push(barrier_all());
                for c in segment {
                    match c {
                        Cmd::Pipeline { pso } => {
                            pipe = *pso;
                            out.push(c.clone());
                        }
                        Cmd::RootSignature { graphics: false, root } => {
                            if *root != croot {
                                croot = *root;
                                cstate.clear();
                            }
                            out.push(c.clone());
                        }
                        Cmd::RootView { graphics: false, .. } | Cmd::Constants { graphics: false, .. } => {
                            cstate.push(c.clone());
                            out.push(c.clone());
                        }
                        _ => {}
                    }
                }
                ring.hoisted += 1;
                skip_to = end + 1;
                continue;
            }
            if layer {
                // (What the layer records through `Deref`.)
                let works = c.works() || c.is_barrier() || matches!(c, Cmd::DepthBounds { .. } | Cmd::BeginQuery { .. } | Cmd::EndQuery { .. });
                // (A draw that is not converted and writes no resource stays.)
                let stays = keeps
                    && pure.contains(&pipe)
                    && match c {
                        Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. } => true,
                        Cmd::Indirect { signature, .. } => matches!(kind_of(*signature), Some(0 | 1 | 10)),
                        _ => false,
                    };
                wrote |= works && stays && !silent.contains(&pipe);
                if works && !converted && !stays {
                    if !block.work.is_empty() {
                        let what = if c.is_barrier() && clamp_at(i).is_some() {
                            let own = cmds[i..].iter().take(16).any(|c| matches!(c, Cmd::Constants { graphics: false, values, .. } if values.len() == 6));
                            format!("clamp{}", if own { " of one record's own" } else { "" })
                        } else {
                            let d = format!("{c:?}");
                            let name = d.split(|x: char| !x.is_alphanumeric()).next().unwrap_or_default().to_owned();
                            if keeps && matches!(c, Cmd::Indirect { .. } | Cmd::DispatchMesh { .. } | Cmd::Draw { .. } | Cmd::DrawIndexed { .. }) {
                                let kind = if let Cmd::Indirect { signature, .. } = c { kind_of(*signature) } else { None };
                                format!("{name} {kind:?} of a program that writes, {}", pure.contains(&pipe))
                            } else {
                                name
                            }
                        };
                        *ring.ended.entry(what).or_default() += 1;
                    }
                    flush(&mut out, &mut block, at, &was, &mut blocks);
                    out.push(c.clone());
                    at = out.len();
                    was = (pipe, croot, cstate.clone());
                    continue;
                }
            }
            match c {
                // (Heaps given again change nothing, and setting them is state to the layer.)
                Cmd::Heaps { .. } if layer && heaps == Some(c) => {}
                Cmd::Barriers { .. } | Cmd::EnhancedBarriers { .. } | Cmd::Heaps { .. } => {
                    if matches!(c, Cmd::Heaps { .. }) {
                        heaps = Some(c);
                        // (Under `mclayer` the barriers were seen above: only new heaps come here.)
                        if layer && !block.work.is_empty() {
                            *ring.ended.entry("new heaps".to_owned()).or_default() += 1;
                        }
                    }
                    flush(&mut out, &mut block, at, &was, &mut blocks);
                    out.push(c.clone());
                    at = out.len();
                    was = (pipe, croot, cstate.clone());
                    continue;
                }
                Cmd::Pipeline { pso } => pipe = *pso,
                // (The same signature set again keeps what was bound.)
                Cmd::RootSignature { graphics: true, root } if *root != groot => {
                    groot = *root;
                    gstate.clear();
                }
                Cmd::RootSignature { graphics: false, root } if *root != croot => {
                    croot = *root;
                    cstate.clear();
                }
                Cmd::Table { graphics, .. } | Cmd::Constants { graphics, .. } | Cmd::RootView { graphics, .. } => {
                    if *graphics { &mut gstate } else { &mut cstate }.push(c.clone());
                }
                Cmd::DispatchMesh { .. } | Cmd::Indirect { .. } if self.pipelines.contains_key(&(pipe | CS)) && params.contains_key(&groot) && cparams.contains_key(&groot) => {
                    let (kept, uav) = &cparams[&groot];
                    // The record the dispatch reads, or the groups the list itself says.
                    let what = match c {
                        Cmd::DispatchMesh { groups } if groups[1] == 1 && groups[2] == 1 && groups[0] != 0 => Some((None, groups[0])),
                        Cmd::Indirect { signature, most: 1, args, at, count, .. } if *count == wire::NONE && kind_of(*signature) == Some(10) => Some((Some((*args, *at)), 0)),
                        _ => None,
                    };
                    let (out_param, row_param) = params[&groot];
                    let mut row = NO_ROW;
                    if let Some((record, n)) = what
                        && block.draws < NO_ROW
                    {
                        row = block.draws;
                        block.draws += 1;
                        if by_draw {
                            block.places.push(view(1, at_buffer(row * ROW)));
                            if let Some((args, at)) = record {
                                if !block.read.contains(&args) {
                                    block.read.push(args);
                                }
                                block.places.push(Cmd::RootView { graphics: false, kind: slot::SRV, param: 2, va: Va::At { res: args, offset: at } });
                            }
                            block.places.push(Cmd::Constants { graphics: false, param: 3, offset: 0, values: vec![n, group, cap, (row * 32) as u32] });
                            block.places.push(Cmd::Dispatch { groups: [1, 1, 1] });
                        }
                        let w = &mut block.work;
                        w.push(Cmd::RootSignature { graphics: false, root: groot | CS });
                        w.extend(gstate.iter().filter_map(|s| {
                            let mut s = s.clone();
                            if let Cmd::Table { graphics, param, .. } | Cmd::Constants { graphics, param, .. } | Cmd::RootView { graphics, param, .. } = &mut s {
                                *graphics = false;
                                *param = (*kept.get(*param as usize)?)?;
                            }
                            Some(s)
                        }));
                        w.push(Cmd::Pipeline { pso: pipe | CS });
                        w.push(view(uav.0, outputs_of(blocks)));
                        w.push(view(uav.1, at_buffer(row * ROW)));
                        w.push(match record {
                            _ if fall => from_records(dispatch, row * 32),
                            Some((args, at)) => Cmd::Indirect { signature: dispatch, most: 1, args, at, count: wire::NONE, count_at: 0 },
                            None => Cmd::Dispatch { groups: [n, 1, 1] },
                        });
                        ring.made += 1;
                    } else {
                        ring.left_out += 1;
                    }
                    out.push(Cmd::RootView { graphics: true, kind: slot::UAV, param: out_param, va: outputs_of(blocks) });
                    out.push(Cmd::RootView { graphics: true, kind: slot::UAV, param: row_param, va: at_buffer(row * ROW) });
                    if fall {
                        // The thin draw, then the draw as it was: one of the two runs no groups.
                        let full = Cmd::Pipeline { pso: pipe | FULL };
                        if row == NO_ROW {
                            out.extend([full, c.clone()]);
                        } else {
                            out.extend([from_records(mesh, row * 32), full, from_records(mesh, row * 32 + 16)]);
                        }
                        out.push(Cmd::Pipeline { pso: pipe });
                        continue;
                    }
                }
                _ => {}
            }
            out.push(c.clone());
            wrote |= converted && !silent.contains(&pipe);
            // (Its own dispatch is in front of it; the next one must come behind what it writes.)
            if keeps && converted && !pure.contains(&pipe) {
                if !block.work.is_empty() {
                    *ring.ended.entry("a converted draw that writes".to_owned()).or_default() += 1;
                }
                flush(&mut out, &mut block, at, &was, &mut blocks);
                at = out.len();
                was = (pipe, croot, cstate.clone());
            }
        }
        flush(&mut out, &mut block, at, &was, &mut blocks);
        ring.blocks += blocks;
        out
    }
}

/// The state a list has been given: what a new list is told before it goes on where that one stopped (`mccut`).
#[derive(Default)]
struct State {
    heaps: Option<Cmd>,
    roots: [Option<Cmd>; 2],
    params: [Vec<Cmd>; 2],
    /// Pipeline, topology, viewports, scissors, blend factor, stencil, depth bounds, index buffer, targets.
    last: [Option<Cmd>; 9],
    vertex: Vec<Cmd>,
}

impl State {
    fn note(&mut self, c: &Cmd) {
        let at = match c {
            Cmd::Heaps { .. } => return self.heaps = Some(c.clone()),
            Cmd::RootSignature { graphics, root } => {
                let s = usize::from(*graphics);
                if !matches!(&self.roots[s], Some(Cmd::RootSignature { root: r, .. }) if r == root) {
                    self.params[s].clear();
                }
                return self.roots[s] = Some(c.clone());
            }
            Cmd::Table { graphics, param, .. } | Cmd::RootView { graphics, param, .. } => {
                let p = &mut self.params[usize::from(*graphics)];
                p.retain(|x| !matches!(x, Cmd::Table { param: q, .. } | Cmd::RootView { param: q, .. } if q == param));
                return p.push(c.clone());
            }
            Cmd::Constants { graphics, param, offset, values } => {
                let p = &mut self.params[usize::from(*graphics)];
                p.retain(|x| !matches!(x, Cmd::Constants { param: q, offset: o, values: v, .. } if q == param && o >= offset && o + v.len() as u32 <= offset + values.len() as u32));
                return p.push(c.clone());
            }
            Cmd::VertexBuffers { .. } => return self.vertex.push(c.clone()),
            Cmd::Pipeline { .. } => 0,
            Cmd::Topology { .. } => 1,
            Cmd::Viewports { .. } => 2,
            Cmd::Scissors { .. } => 3,
            Cmd::BlendFactor { .. } => 4,
            Cmd::StencilRef { .. } => 5,
            Cmd::DepthBounds { .. } => 6,
            Cmd::IndexBuffer { .. } => 7,
            Cmd::Targets { .. } => 8,
            _ => return,
        };
        self.last[at] = Some(c.clone());
    }

    fn replay(&self) -> Vec<Cmd> {
        let mut out: Vec<Cmd> = self.heaps.iter().cloned().collect();
        for s in 0..2 {
            out.extend(self.roots[s].iter().cloned());
            out.extend(self.params[s].iter().cloned());
        }
        out.extend(self.last.iter().flatten().cloned());
        out.extend(self.vertex.iter().cloned());
        out
    }
}

/// The lists `mccut` makes of one: up to a run's compute, the compute alone, the draws and what follows. They go in
/// this order in one submission, as recorded.
pub(super) fn lab_cut(cmds: Vec<Cmd>) -> Vec<Vec<Cmd>> {
    let mut state = State::default();
    let mut out = vec![Vec::new()];
    let mut compute = false;
    for c in cmds {
        match c {
            Cmd::Pipeline { pso: MARK_C } => {
                compute = true;
                out.push(state.heaps.iter().cloned().collect());
            }
            Cmd::Pipeline { pso: MARK_B } => {
                compute = false;
                out.push(state.replay());
            }
            c => {
                if !compute {
                    state.note(&c);
                }
                out.last_mut().expect("one").push(c);
            }
        }
    }
    out
}

/// The wait for every shader write that the draws kept when a clamp between them went in front.
fn barrier_all() -> Cmd {
    Cmd::Barriers { all: vec![Barrier::Uav { flags: 0, res: wire::NONE }] }
}

/// One entry of [`HELPER`], compiled.
fn helper(entry: windows::core::PCSTR) -> Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::{Fxc::D3DCompile, ID3DBlob};
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(HELPER.as_ptr().cast(), HELPER.len(), windows::core::s!("meshcs"), None, None, entry, windows::core::s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors))
    };
    if let (Err(_), Some(e)) = (&compiled, &errors) {
        // SAFETY: the blob's own bytes.
        let text = unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) };
        tracing::warn!("meshcs: helper: {}", String::from_utf8_lossy(text));
    }
    compiled.context("meshcs: the helper")?;
    let code = code.context("meshcs: no helper code")?;
    // SAFETY: the blob's own bytes.
    Ok(unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()) }.to_vec())
}
