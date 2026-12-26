//! The card's side of the proof ([`super`]): a made-up scene as D3D12 acceleration structures, a view heap of the
//! game's size, and one dispatch of one program over fresh copies of the same buffers, timed by the card's clock.
//!
//! A buffer promotes itself from the common state to what a list uses it as and decays back when the list has run,
//! so the three lists of a run (fill, dispatch, read back) need no transitions for one. A texture rests in the state
//! the program uses it in, and the fill and the read back take it from there and put it back. The acceleration
//! structures and their builds need barriers.
//!
//! The view heap is one for all programs: every slot holds a null view but those the program bound last.

use std::mem::ManuallyDrop;

use victory_shader::emit::HostShader;
use victory_shader::emit::host::Host;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

/// Views of the heap as the layer makes it on the game's card; the last is the null view.
pub(super) const VIEWS: u32 = 1_000_000;
/// The largest sampler heap there is.
const SAMPLERS: u32 = 2048;

pub(super) struct Card {
    host: Host,
    device: ID3D12Device5,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList4,
    fence: ID3D12Fence,
    event: HANDLE,
    done: std::cell::Cell<u64>,
    frequency: u64,
    views: ID3D12DescriptorHeap,
    samplers: ID3D12DescriptorHeap,
    /// Slots of `views` that hold something else than the null view.
    bound: std::cell::RefCell<Vec<u32>>,
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: the event is this card's own and nothing waits on it: every run waited before it returned.
        unsafe { _ = CloseHandle(self.event) };
    }
}

fn say(e: windows::core::Error) -> String {
    format!("{e}")
}

impl Card {
    pub(super) fn new() -> Result<Self, String> {
        let host = Host::new(false)?;
        let device: ID3D12Device5 = host.device.cast().map_err(say)?;
        // SAFETY: D3D12 calls with descriptions that outlive them.
        unsafe {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS5,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
                .map_err(say)?;
            if options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
                return Err("the device has no inline ray tracing".into());
            }
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(say)?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(say)?;
            let list: ID3D12GraphicsCommandList4 = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .map_err(say)?;
            list.Close().map_err(say)?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(say)?;
            let event = CreateEventW(None, false, false, None).map_err(say)?;
            let frequency = queue.GetTimestampFrequency().map_err(say)?;
            let heap = |kind, count| -> Result<ID3D12DescriptorHeap, String> {
                device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(say)
            };
            let views = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, VIEWS)?;
            let samplers = heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLERS)?;
            // Table samplers: every slot holds one, so that whatever a table's address gives names a sampler.
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize;
            let start = samplers.GetCPUDescriptorHandleForHeapStart();
            for slot in 0..SAMPLERS as usize {
                let mode = [D3D12_TEXTURE_ADDRESS_MODE_WRAP, D3D12_TEXTURE_ADDRESS_MODE_CLAMP][slot / 2 % 2];
                device.CreateSampler(
                    &D3D12_SAMPLER_DESC {
                        Filter: [D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT][slot % 2],
                        AddressU: mode,
                        AddressV: mode,
                        AddressW: mode,
                        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    },
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot * step },
                );
            }
            let card = Card {
                host,
                device,
                queue,
                allocator,
                list,
                fence,
                event,
                done: 0.into(),
                frequency,
                views,
                samplers,
                bound: Default::default(),
            };
            for slot in 0..VIEWS {
                card.null(slot);
            }
            Ok(card)
        }
    }

    /// The CPU handle of view slot `slot`.
    fn at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: the start of the card's own view heap.
        unsafe {
            let step = self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = self.views.GetCPUDescriptorHandleForHeapStart();
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot as usize * step }
        }
    }

    /// The null view the programs' clamps end on, at `slot`.
    fn null(&self, slot: u32) {
        // SAFETY: a slot inside the heap, and a description that lives through the call.
        unsafe { self.device.CreateShaderResourceView(None, Some(&raw_srv(1)), self.at(slot)) };
    }

    /// Records `record` into a fresh list, runs it and waits for the card.
    fn run(&self, record: impl FnOnce(&ID3D12GraphicsCommandList4) -> Result<(), String>) -> Result<(), String> {
        // SAFETY: the card is idle between runs (each waits below), so the allocator may be reset.
        unsafe {
            self.allocator.Reset().map_err(say)?;
            self.list.Reset(&self.allocator, None).map_err(say)?;
            record(&self.list)?;
            self.list.Close().map_err(say)?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast().map_err(say)?)]);
            let next = self.done.get() + 1;
            self.done.set(next);
            self.queue.Signal(&self.fence, next).map_err(say)?;
            if self.fence.GetCompletedValue() < next {
                self.fence.SetEventOnCompletion(next, self.event).map_err(say)?;
                WaitForSingleObject(self.event, INFINITE);
            }
            self.device.GetDeviceRemovedReason().map_err(say)
        }
    }

    pub(super) fn buffer(
        &self,
        bytes: u64,
        heap: D3D12_HEAP_TYPE,
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes.max(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: the description and the out pointer live through the call.
        unsafe {
            self.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut r,
                )
                .map_err(say)?;
        }
        r.ok_or_else(|| "no resource".into())
    }

    /// An upload buffer of `bytes` bytes holding `words` from its start and zeros after them.
    pub(super) fn upload(&self, words: &[u32], bytes: u64) -> Result<ID3D12Resource, String> {
        let bytes = bytes.max(words.len() as u64 * 4).max(256);
        let r = self.buffer(bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        // SAFETY: the map covers the buffer's `bytes`, which hold the words.
        unsafe {
            let mut at = std::ptr::null_mut();
            r.Map(0, None, Some(&mut at)).map_err(say)?;
            std::ptr::write_bytes(at.cast::<u8>(), 0, bytes as usize);
            std::ptr::copy_nonoverlapping(words.as_ptr(), at.cast::<u32>(), words.len());
            r.Unmap(0, None);
        }
        Ok(r)
    }
}

/// One triangle geometry of a bottom level: its vertices (three a triangle) and whether the card may take a hit
/// without asking the program.
struct Geometry {
    vertices: Vec<[f32; 3]>,
    opaque: bool,
}

/// What a made-up scene holds, for the report.
pub(super) struct Scene {
    /// One top level for each of the four structure views, each made from its own seed.
    pub(super) views: Vec<ID3D12Resource>,
    /// A top level of no instances.
    pub(super) empty: ID3D12Resource,
    /// The bottom levels the top levels name, alive as long as they are.
    _bottoms: Vec<ID3D12Resource>,
    /// The positions' pool of those bottom levels ([`super::hostdata`]).
    pub(super) pool: ID3D12Resource,
    /// The instance array of every top level of `views`: they name the same bottom level at
    /// the same instance.
    pub(super) instances: ID3D12Resource,
}

impl Card {
    fn structure(
        &self,
        inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    ) -> Result<ID3D12Resource, String> {
        let mut size = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: the inputs and the geometry they name live through the call; so does `size`.
        unsafe { self.device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut size) };
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let built = self.buffer(
            size.ResultDataMaxSizeInBytes,
            D3D12_HEAP_TYPE_DEFAULT,
            uav,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let scratch =
            self.buffer(size.ScratchDataSizeInBytes, D3D12_HEAP_TYPE_DEFAULT, uav, D3D12_RESOURCE_STATE_COMMON)?;
        self.run(|list| {
            // SAFETY: the buffers are of the sizes the prebuild gave and stay alive until the run has waited.
            unsafe {
                list.BuildRaytracingAccelerationStructure(
                    &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: built.GetGPUVirtualAddress(),
                        Inputs: *inputs,
                        SourceAccelerationStructureData: 0,
                        ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                    },
                    None,
                );
            }
            Ok(())
        })?;
        Ok(built)
    }

    fn bottom(&self, geometries: &[Geometry]) -> Result<ID3D12Resource, String> {
        let uploads = geometries
            .iter()
            .map(|g| {
                let words: Vec<u32> = g.vertices.iter().flatten().map(|f| f.to_bits()).collect();
                self.upload(&words, 0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let descs: Vec<D3D12_RAYTRACING_GEOMETRY_DESC> = geometries
            .iter()
            .zip(&uploads)
            .map(|(g, buffer)| D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: if g.opaque {
                    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
                } else {
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NONE
                },
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: 0,
                        IndexFormat: DXGI_FORMAT_UNKNOWN,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: 0,
                        VertexCount: g.vertices.len() as u32,
                        IndexBuffer: 0,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            // SAFETY: the address of a live buffer.
                            StartAddress: unsafe { buffer.GetGPUVirtualAddress() },
                            StrideInBytes: 12,
                        },
                    },
                },
            })
            .collect();
        self.structure(&D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: descs.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: descs.as_ptr() },
        })
    }

    fn top(&self, instances: &[D3D12_RAYTRACING_INSTANCE_DESC]) -> Result<ID3D12Resource, String> {
        // SAFETY: the descriptions are plain numbers, 64 bytes each.
        let words = unsafe {
            std::slice::from_raw_parts(instances.as_ptr().cast::<u32>(), std::mem::size_of_val(instances) / 4)
        };
        let buffer = self.upload(words, 0)?;
        self.structure(&D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: instances.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                // SAFETY: the address of a live buffer.
                InstanceDescs: unsafe { buffer.GetGPUVirtualAddress() },
            },
        })
    }

    /// A buffer of the card holding `words`, which a root UAV may read.
    fn held(&self, words: &[u32]) -> Result<ID3D12Resource, String> {
        let upload = self.upload(words, 0)?;
        let buffer = self.buffer(
            (words.len() as u64 * 4).max(256),
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        self.run(|list| {
            // SAFETY: two live buffers of the same size.
            unsafe { list.CopyResource(&buffer, &upload) };
            Ok(())
        })?;
        Ok(buffer)
    }

    /// Makes view slots `first..first + count` show the scene's structures in turn (the empty
    /// one with `empty`), as the layer shows a title slot that holds a structure view.
    pub(super) fn show_structures(&self, scene: &Scene, empty: bool, first: u32, count: u32) {
        for k in 0..count {
            let structure = if empty { &scene.empty } else { &scene.views[k as usize % scene.views.len()] };
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                        Location: self.structure_address(structure),
                    },
                },
            };
            // SAFETY: a slot of the card's heap; a structure view names no resource.
            unsafe { self.device.CreateShaderResourceView(None, Some(&desc), self.at(first + k)) };
            self.bound.borrow_mut().push(first + k);
        }
    }

    /// A closed room with a soup of small triangles in it: rays from anywhere near the middle hit something, at
    /// every distance. Half of the soup's triangles ask the program (a candidate body), instances carry random
    /// ids, contributions, masks and flags.
    pub(super) fn scene(&self, seed: u64) -> Result<Scene, String> {
        let mut random = super::Random::new(seed);
        let cube: [[f32; 3]; 8] =
            std::array::from_fn(|i| std::array::from_fn(|a| if i >> a & 1 == 1 { 1.0 } else { -1.0 }));
        let faces = [[0, 1, 3, 2], [4, 6, 7, 5], [0, 4, 5, 1], [2, 3, 7, 6], [0, 2, 6, 4], [1, 5, 7, 3]];
        let room: Vec<[f32; 3]> =
            faces.iter().flat_map(|f| [f[0], f[1], f[2], f[0], f[2], f[3]].map(|v| cube[v])).collect();
        let mut soup = |triangles: usize| -> Vec<[f32; 3]> {
            (0..triangles)
                .flat_map(|_| {
                    let middle: [f32; 3] = std::array::from_fn(|_| random.between(-1.0, 1.0));
                    let corners: [[f32; 3]; 3] = std::array::from_fn(|_| {
                        std::array::from_fn(|a| middle[a] + random.between(-0.25, 0.25))
                    });
                    corners
                })
                .collect()
        };
        // (`VICTORY_RT_PROOF_SOLID`, to place a difference: every triangle opaque and no instance flag)
        let solid = std::env::var_os("VICTORY_RT_PROOF_SOLID").is_some();
        let geometries = [
            vec![Geometry { vertices: room, opaque: true }],
            vec![Geometry { vertices: soup(96), opaque: true }, Geometry { vertices: soup(96), opaque: solid }],
        ];
        let bottoms = geometries.iter().map(|g| self.bottom(g)).collect::<Result<Vec<_>, _>>()?;
        let (words, copies) =
            super::hostdata::pool(&geometries.each_ref().map(|g| g.iter().map(|g| &g.vertices[..]).collect()));
        let pool = self.held(&words)?;
        // SAFETY: the addresses of live buffers.
        let at: Vec<u64> = bottoms.iter().map(|b| unsafe { b.GetGPUVirtualAddress() }).collect();
        let mut views = Vec::new();
        for _ in 0..4 {
            let instance = |bottom: u64, scale: f32, offset: [f32; 3], id: u32, mask: u32, hit: u32, flags: u32| {
                D3D12_RAYTRACING_INSTANCE_DESC {
                    Transform: [scale, 0.0, 0.0, offset[0], 0.0, scale, 0.0, offset[1], 0.0, 0.0, scale, offset[2]],
                    _bitfield1: id & 0xff_ffff | mask << 24,
                    _bitfield2: hit & 0xff_ffff | flags << 24,
                    AccelerationStructure: bottom,
                }
            };
            // (small ids: a candidate body reads a record by the instance's id, and one past the buffers reads zero)
            let mut all = vec![instance(at[0], 24.0, [0.0; 3], random.next() as u32 % 64, 0xff, 0, 1)];
            for _ in 0..160 {
                let offset = std::array::from_fn(|_| random.between(-14.0, 14.0));
                let scale = random.between(0.8, 3.0);
                let mask = [0xff, 0xff, 0x40, 0x80, 0x95, 0x01][random.next() as usize % 6];
                // (none mostly; cull disable, front counter-clockwise, force opaque, force non-opaque)
                let flags = [0, 0, 0, 0, 1, 2, 4, 8][random.next() as usize % 8];
                let flags = if solid { 0 } else { flags };
                all.push(instance(at[1], scale, offset, random.next() as u32 % 64, mask, random.next() as u32 % 16, flags));
            }
            views.push(self.top(&all)?);
        }
        let empty = self.top(&[])?;
        // (instance 0 is the room, every other one the soup: the loop above)
        let array: Vec<u32> = (0..161).map(|i| copies[usize::from(i != 0)]).collect();
        let instances = self.held(&array)?;
        Ok(Scene { views, empty, _bottoms: bottoms, pool, instances })
    }
}

/// How one entry of a descriptor table is viewed.
#[derive(Clone, Copy, Debug)]
pub(super) enum ViewAs {
    Raw { uav: bool },
    Typed { uav: bool, format: DXGI_FORMAT },
    Constants,
    /// A texture of the dimension the image instructions give (0 1D, 1 2D, 2 3D, 5 2D array), of 16 bytes a
    /// texel.
    Texture { dim: u8, uav: bool, format: DXGI_FORMAT },
}

impl ViewAs {
    pub(super) fn writable(self) -> bool {
        matches!(
            self,
            ViewAs::Raw { uav: true } | ViewAs::Typed { uav: true, .. } | ViewAs::Texture { uav: true, .. }
        )
    }

    /// Width, height and depth (or slices) of a texture of this view.
    pub(super) fn size(self) -> [u32; 3] {
        match self {
            ViewAs::Texture { dim: 0, .. } => [64, 1, 1],
            ViewAs::Texture { dim: 2, .. } => [32, 32, 8],
            ViewAs::Texture { dim: 5, .. } => [64, 64, 4],
            _ => [64, 64, 1],
        }
    }
}

/// One resource of a program: its view-heap slot and what it starts a run holding.
pub(super) struct Buffer {
    pub(super) slot: u32,
    pub(super) view: ViewAs,
    pub(super) words: Vec<u32>,
}

/// A root view, by what it is in the root signature.
pub(super) enum RootView {
    Structure(u64),
    /// A root SRV at an address: a table's constants promoted to the root.
    Address(u64),
    Srv(ID3D12Resource),
    /// A root UAV each run starts zeroed.
    Uav(ID3D12Resource),
    /// A root UAV that keeps what it holds.
    Held(ID3D12Resource),
}

/// One resource as made: where its words are uploaded from, what the program sees, where it is read back.
struct Made {
    upload: ID3D12Resource,
    live: ID3D12Resource,
    back: ID3D12Resource,
    view: ViewAs,
    words: usize,
    /// Whether `live` lags `upload`: a resource no shader writes is copied only then.
    stale: std::cell::Cell<bool>,
}

/// The resources of one program, ready to run it over.
pub(super) struct Bound {
    made: Vec<Made>,
}

fn raw_srv(elements: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV { NumElements: elements, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() },
        },
    }
}

/// Bytes of one row of a texture of width `width` in a buffer.
fn pitch(width: u32) -> u32 {
    (16 * width).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT)
}

/// The subresources of a texture of `view` as they lie in a buffer, and the buffer's bytes.
fn footprints(view: ViewAs) -> (Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>, u64) {
    let [width, height, depth] = view.size();
    let ViewAs::Texture { dim, format, .. } = view else { return (Vec::new(), 0) };
    let (slices, deep) = if dim == 5 { (depth, 1) } else { (1, depth) };
    let row = pitch(width);
    let each = u64::from(row * height * deep).next_multiple_of(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT.into());
    let all = (0..slices)
        .map(|i| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: u64::from(i) * each,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: format,
                Width: width,
                Height: height,
                Depth: deep,
                RowPitch: row,
            },
        })
        .collect();
    (all, u64::from(slices) * each)
}

/// The words of a texture's rows, in the order they lie in the buffer of [`footprints`]: (first word of the
/// buffer, first word of the texture's words).
fn rows(view: ViewAs) -> impl Iterator<Item = (usize, usize)> {
    let [width, height, depth] = view.size();
    let (places, _) = footprints(view);
    let row = pitch(width) as usize / 4;
    let per = if places.is_empty() { 0 } else { height * depth / places.len() as u32 };
    let offsets: Vec<usize> = places.iter().map(|p| p.Offset as usize / 4).collect();
    (0..offsets.len()).flat_map(move |s| {
        let offset = offsets[s];
        (0..per as usize).map(move |y| (offset + y * row, (s * per as usize + y) * width as usize * 4))
    })
}

fn transition(
    list: &ID3D12GraphicsCommandList4,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    // SAFETY: the barrier borrows the resource without a reference of its own, and the list copies it at once.
    unsafe {
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(resource),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }]);
    }
}

fn resting(view: ViewAs) -> D3D12_RESOURCE_STATES {
    if view.writable() {
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    } else {
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    }
}

/// Records the copy of a texture to or from the buffer laid out as [`footprints`].
fn copy_texture(list: &ID3D12GraphicsCommandList4, made: &Made, to_texture: bool) {
    let buffer = if to_texture { &made.upload } else { &made.back };
    for (i, place) in footprints(made.view).0.into_iter().enumerate() {
        // SAFETY: the locations borrow live resources without references of their own, and the footprints lie
        // inside the buffer, which was made of their size.
        unsafe {
            let texture = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&made.live),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
            };
            let placed = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: place },
            };
            if to_texture {
                list.CopyTextureRegion(&texture, 0, 0, 0, &placed, None);
            } else {
                list.CopyTextureRegion(&placed, 0, 0, 0, &texture, None);
            }
        }
    }
}

impl Card {
    fn texture(&self, view: ViewAs) -> Result<ID3D12Resource, String> {
        let [width, height, depth] = view.size();
        let ViewAs::Texture { dim, uav, format } = view else { return Err("not a texture".into()) };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: match dim {
                0 => D3D12_RESOURCE_DIMENSION_TEXTURE1D,
                2 => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                _ => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            },
            Width: width.into(),
            Height: height,
            DepthOrArraySize: depth as u16,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: the description and the out pointer live through the call.
        unsafe {
            self.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    resting(view),
                    None,
                    &mut r,
                )
                .map_err(say)?;
        }
        r.ok_or_else(|| "no texture".into())
    }

    /// Writes `words` into the upload buffer of a resource.
    fn fill(&self, made_upload: &ID3D12Resource, view: ViewAs, words: &[u32]) -> Result<(), String> {
        // SAFETY: the map covers the buffer, which was made to hold the words as `view` lays them out.
        unsafe {
            let mut at = std::ptr::null_mut();
            made_upload.Map(0, None, Some(&mut at)).map_err(say)?;
            let at = at.cast::<u32>();
            if let ViewAs::Texture { .. } = view {
                let row = view.size()[0] as usize * 4;
                for (to, from) in rows(view) {
                    std::ptr::copy_nonoverlapping(words[from..from + row].as_ptr(), at.add(to), row);
                }
            } else {
                std::ptr::copy_nonoverlapping(words.as_ptr(), at, words.len());
            }
            made_upload.Unmap(0, None);
        }
        Ok(())
    }

    pub(super) fn bind(&self, buffers: &[Buffer]) -> Result<Bound, String> {
        for slot in self.bound.borrow_mut().drain(..) {
            self.null(slot);
        }
        let mut made = Vec::new();
        for b in buffers {
            let uav = b.view.writable();
            let (bytes, live) = if let ViewAs::Texture { .. } = b.view {
                (footprints(b.view).1, self.texture(b.view)?)
            } else {
                let bytes = b.words.len() as u64 * 4;
                let flags =
                    if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
                (bytes, self.buffer(bytes, D3D12_HEAP_TYPE_DEFAULT, flags, D3D12_RESOURCE_STATE_COMMON)?)
            };
            let upload = self.upload(&[], bytes)?;
            self.fill(&upload, b.view, &b.words)?;
            let back = self.buffer(
                bytes,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let dwords = b.words.len() as u32;
            let at = self.at(b.slot);
            self.bound.borrow_mut().push(b.slot);
            // SAFETY: D3D12 calls with descriptions that live through them, on live resources.
            unsafe {
                match b.view {
                    ViewAs::Constants => self.device.CreateConstantBufferView(
                        Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC {
                            BufferLocation: live.GetGPUVirtualAddress(),
                            SizeInBytes: (bytes.min(65536) as u32).next_multiple_of(256),
                        }),
                        at,
                    ),
                    ViewAs::Raw { uav: false } => {
                        self.device.CreateShaderResourceView(&live, Some(&raw_srv(dwords)), at);
                    }
                    ViewAs::Raw { uav: true } => self.device.CreateUnorderedAccessView(
                        &live,
                        None,
                        Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: DXGI_FORMAT_R32_TYPELESS,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    NumElements: dwords,
                                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                    ..Default::default()
                                },
                            },
                        }),
                        at,
                    ),
                    ViewAs::Typed { uav, format } => {
                        let elements = dwords
                            / match format {
                                DXGI_FORMAT_R32G32B32A32_FLOAT | DXGI_FORMAT_R32G32B32A32_UINT => 4,
                                DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_UINT => 2,
                                _ => 1,
                            };
                        if uav {
                            self.device.CreateUnorderedAccessView(
                                &live,
                                None,
                                Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                    Format: format,
                                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                        Buffer: D3D12_BUFFER_UAV { NumElements: elements, ..Default::default() },
                                    },
                                }),
                                at,
                            );
                        } else {
                            self.device.CreateShaderResourceView(
                                &live,
                                Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                                    Format: format,
                                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                        Buffer: D3D12_BUFFER_SRV { NumElements: elements, ..Default::default() },
                                    },
                                }),
                                at,
                            );
                        }
                    }
                    ViewAs::Texture { dim, uav: false, format } => {
                        let slices = b.view.size()[2];
                        let (dimension, anonymous) = match dim {
                            0 => (
                                D3D12_SRV_DIMENSION_TEXTURE1D,
                                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Texture1D: D3D12_TEX1D_SRV { MipLevels: 1, ..Default::default() },
                                },
                            ),
                            2 => (
                                D3D12_SRV_DIMENSION_TEXTURE3D,
                                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Texture3D: D3D12_TEX3D_SRV { MipLevels: 1, ..Default::default() },
                                },
                            ),
                            5 => (
                                D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                                        MipLevels: 1,
                                        ArraySize: slices,
                                        ..Default::default()
                                    },
                                },
                            ),
                            _ => (
                                D3D12_SRV_DIMENSION_TEXTURE2D,
                                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                                },
                            ),
                        };
                        self.device.CreateShaderResourceView(
                            &live,
                            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                                Format: format,
                                ViewDimension: dimension,
                                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                Anonymous: anonymous,
                            }),
                            at,
                        );
                    }
                    ViewAs::Texture { dim, uav: true, format } => {
                        let slices = b.view.size()[2];
                        let (dimension, anonymous) = match dim {
                            0 => (
                                D3D12_UAV_DIMENSION_TEXTURE1D,
                                D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_UAV { MipSlice: 0 } },
                            ),
                            2 => (
                                D3D12_UAV_DIMENSION_TEXTURE3D,
                                D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: slices },
                                },
                            ),
                            5 => (
                                D3D12_UAV_DIMENSION_TEXTURE2DARRAY,
                                D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Texture2DArray: D3D12_TEX2D_ARRAY_UAV { ArraySize: slices, ..Default::default() },
                                },
                            ),
                            _ => (
                                D3D12_UAV_DIMENSION_TEXTURE2D,
                                D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
                            ),
                        };
                        self.device.CreateUnorderedAccessView(
                            &live,
                            None,
                            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                Format: format,
                                ViewDimension: dimension,
                                Anonymous: anonymous,
                            }),
                            at,
                        );
                    }
                }
            }
            made.push(Made { upload, live, back, view: b.view, words: b.words.len(), stale: true.into() });
        }
        Ok(Bound { made })
    }

    /// Gives entry `n` of [`Card::bind`]'s list other words to start a run with.
    pub(super) fn refill(&self, bound: &Bound, n: usize, words: &[u32]) -> Result<(), String> {
        bound.made[n].stale.set(true);
        self.fill(&bound.made[n].upload, bound.made[n].view, words)
    }

    /// The GPU address of the buffer behind entry `n` of [`Card::bind`]'s list.
    pub(super) fn address(&self, bound: &Bound, n: usize) -> u64 {
        // SAFETY: the address of a live buffer.
        unsafe { bound.made[n].live.GetGPUVirtualAddress() }
    }

    pub(super) fn pipeline(&self, shader: &HostShader) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        self.host.compute_pipeline(shader)
    }

    /// Fills every buffer anew, dispatches, and reads back the unordered ones. `roots` are in the order of the root
    /// signature after the user data (root parameter 0); the dispatch is recorded `repeat` times (for the clock:
    /// what a repeated program leaves behind is not a result). Returns one dispatch's time in milliseconds and, per
    /// buffer of [`Card::bind`]'s list, what it holds after (`None` for one no shader can write).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch(
        &self,
        root: &ID3D12RootSignature,
        pipeline: &ID3D12PipelineState,
        bound: &Bound,
        constants: &[u32],
        roots: &[RootView],
        groups: [u32; 3],
        repeat: u32,
    ) -> Result<(f64, Vec<Option<Vec<u32>>>), String> {
        // SAFETY: every resource named stays alive in `bound` and `roots` until each run has waited for the card;
        // the query heap and its readback live in this call.
        unsafe {
            let mut queries: Option<ID3D12QueryHeap> = None;
            self.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 },
                    &mut queries,
                )
                .map_err(say)?;
            let queries = queries.ok_or("no query heap")?;
            let times = self.buffer(
                256,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            // (a root UAV of the layer's own starts each run zeroed; the zeros live until the run has waited)
            let zeros = roots
                .iter()
                .filter_map(|view| match view {
                    RootView::Uav(r) => Some(self.upload(&[], r.GetDesc().Width).map(|z| (r, z))),
                    _ => None,
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.run(|list| {
                for made in &bound.made {
                    if !made.stale.replace(made.view.writable()) {
                        continue;
                    }
                    if let ViewAs::Texture { .. } = made.view {
                        transition(list, &made.live, resting(made.view), D3D12_RESOURCE_STATE_COPY_DEST);
                        copy_texture(list, made, true);
                        transition(list, &made.live, D3D12_RESOURCE_STATE_COPY_DEST, resting(made.view));
                    } else {
                        list.CopyResource(&made.live, &made.upload);
                    }
                }
                for (r, z) in &zeros {
                    list.CopyResource(*r, z);
                }
                Ok(())
            })?;
            self.run(|list| {
                list.SetDescriptorHeaps(&[Some(self.views.clone()), Some(self.samplers.clone())]);
                list.SetComputeRootSignature(root);
                list.SetPipelineState(pipeline);
                list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
                for (n, view) in roots.iter().enumerate() {
                    let n = n as u32 + 1;
                    match view {
                        RootView::Structure(at) | RootView::Address(at) => {
                            list.SetComputeRootShaderResourceView(n, *at);
                        }
                        RootView::Srv(r) => list.SetComputeRootShaderResourceView(n, r.GetGPUVirtualAddress()),
                        RootView::Uav(r) | RootView::Held(r) => {
                            list.SetComputeRootUnorderedAccessView(n, r.GetGPUVirtualAddress());
                        }
                    }
                }
                list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..repeat {
                    list.Dispatch(groups[0], groups[1], groups[2]);
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: ManuallyDrop::new(None) }),
                        },
                    }]);
                }
                list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                list.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
                Ok(())
            })?;
            self.run(|list| {
                for made in bound.made.iter().filter(|m| m.view.writable()) {
                    if let ViewAs::Texture { .. } = made.view {
                        transition(list, &made.live, resting(made.view), D3D12_RESOURCE_STATE_COPY_SOURCE);
                        copy_texture(list, made, false);
                        transition(list, &made.live, D3D12_RESOURCE_STATE_COPY_SOURCE, resting(made.view));
                    } else {
                        list.CopyResource(&made.back, &made.live);
                    }
                }
                Ok(())
            })?;
            let read = |r: &ID3D12Resource, words: usize| -> Result<Vec<u32>, String> {
                let mut at = std::ptr::null_mut();
                r.Map(0, None, Some(&mut at)).map_err(say)?;
                let out = std::slice::from_raw_parts(at.cast::<u32>(), words).to_vec();
                r.Unmap(0, None);
                Ok(out)
            };
            let stamps = read(&times, 4)?;
            let stamp = |i: usize| u64::from(stamps[2 * i]) | u64::from(stamps[2 * i + 1]) << 32;
            let ms = stamp(1).saturating_sub(stamp(0)) as f64 * 1000.0 / self.frequency as f64 / f64::from(repeat.max(1));
            let after = bound
                .made
                .iter()
                .map(|made| {
                    if !made.view.writable() {
                        return Ok(None);
                    }
                    if let ViewAs::Texture { .. } = made.view {
                        let all = read(&made.back, footprints(made.view).1 as usize / 4)?;
                        let row = made.view.size()[0] as usize * 4;
                        let mut words = vec![0; made.words];
                        for (from, to) in rows(made.view) {
                            words[to..to + row].copy_from_slice(&all[from..from + row]);
                        }
                        Ok(Some(words))
                    } else {
                        read(&made.back, made.words).map(Some)
                    }
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok((ms, after))
        }
    }

    /// The structure's GPU address.
    pub(super) fn structure_address(&self, structure: &ID3D12Resource) -> u64 {
        // SAFETY: the address of a live buffer.
        unsafe { structure.GetGPUVirtualAddress() }
    }
}
