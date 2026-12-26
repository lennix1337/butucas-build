//! Title pipelines of the list bench (`crate::list::thin`'s `list_bench`): a host pipeline and the
//! stages' binding tables given as a translation would give them, with nothing translated.

use super::*;
use crate::pipeline::host::{HostPipeline, Stage};
use victory_shader::emit::{HostShader, UserData};
use victory_shader::{ResourceType, RootType, UsedResource};
use windows::Win32::Graphics::Direct3D12::{ID3D12PipelineState, ID3D12RootSignature};

/// What a stage binds. Root parameters are the host signature's.
pub(crate) struct Binds {
    pub(crate) stage: &'static str,
    /// Root parameter and dwords of the user data: dword 0 a table's offset (title slot
    /// `table_slot`), the rest constants of title slot `constants_slot`.
    pub(crate) user_data: (u32, u32),
    pub(crate) table_slot: u8,
    pub(crate) constants_slot: u8,
    /// Constant buffers of the table promoted to root views: (dwords into the table, parameter).
    pub(crate) table_cbvs: Vec<(u32, u32)>,
    /// The directory, the arena and the fault note's parameters; none: the stage reads no title
    /// memory by address.
    pub(crate) memory: Option<[u32; 3]>,
    pub(crate) stores: bool,
}

fn shader(binds: &Binds, hash: String) -> Arc<Shader> {
    let mut user_data = vec![UserData { index: 0, slot: binds.table_slot, root: RootType::Table, dword: 0 }];
    for i in 1..binds.user_data.1 {
        user_data.push(UserData { index: i, slot: binds.constants_slot, root: RootType::Constants, dword: i - 1 });
    }
    let used: Vec<UsedResource> = binds
        .table_cbvs
        .iter()
        .map(|&(at, _)| UsedResource {
            kind: ResourceType::Cbv,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 0,
            dwords: 4,
            user_data: 0,
            slot: binds.table_slot,
        })
        .collect();
    let promoted: Vec<(u8, u32)> = used.iter().map(|u| (u.slot, u.table_offset_dwords)).collect();
    let tables = crate::draw::TablePlan::new_with_root_cbvs(&used, &[], &[], &promoted);
    let host = HostShader {
        stage: match binds.stage {
            "compute" => victory_shader::HwStage::Cs,
            "pixel" => victory_shader::HwStage::Ps,
            _ => victory_shader::HwStage::Vs,
        },
        dxil: Vec::new(),
        user_data,
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: if binds.memory.is_some() {
            vec![victory_shader::emit::SLOT_MEMORY, victory_shader::emit::SLOT_ARENA]
        } else {
            Vec::new()
        },
        root_uavs: if binds.memory.is_some() { vec![victory_shader::emit::SLOT_FAULTS] } else { Vec::new() },
        table_cbvs: promoted.iter().map(|&(slot, at)| (slot, at, 0)).collect(),
        root_indexed_views: Vec::new(),
        table_reads: Vec::new(),
        writes_buffers: false,
        stores_textures: false,
        heap_structures: false,
        mesh_compute: None,
    };
    let translated = Translated {
        host,
        warm_code: false,
        threads: (binds.stage == "compute").then_some([1, 1, 1]),
        used,
        tables,
        stores: binds.stores,
        stores_by_address: false,
        marked: false,
        why: "",
        picks: Default::default(),
    };
    Arc::new(Shader {
        stage: binds.stage,
        hash,
        container: Vec::new().into(),
        ambient: None,
        identified: OnceLock::new(),
        program: None,
        stock: OnceLock::new(),
        translated: OnceLock::from(Some(translated)),
        builder: OnceLock::from(false),
        code: Mutex::new(None),
        reload: Mutex::new(()),
        worker_compiled: Default::default(),
    })
}

/// A title pipeline whose host pipeline is `pso` with signature `root`, made and ready.
pub(crate) fn pipeline(n: usize, stages: &[Binds], pso: ID3D12PipelineState, root: ID3D12RootSignature) -> This {
    let shaders: Vec<Arc<Shader>> =
        stages.iter().enumerate().map(|(i, b)| shader(b, format!("{n:08x}{i:08x}"))).collect();
    let built = shaders
        .iter()
        .zip(stages)
        .map(|(shader, b)| Stage {
            shader: shader.clone(),
            user_data: Some(b.user_data),
            root_cbvs: Vec::new(),
            root_srvs: b.memory.map_or_else(Vec::new, |[directory, arena, _]| {
                vec![(victory_shader::emit::SLOT_MEMORY, directory), (victory_shader::emit::SLOT_ARENA, arena)]
            }),
            root_uavs: b.memory.map_or_else(Vec::new, |[_, _, faults]| vec![(victory_shader::emit::SLOT_FAULTS, faults)]),
            table_cbvs: b.table_cbvs.iter().map(|&(at, param)| (b.table_slot, at, param, 0)).collect(),
            samplers: None,
            walks_listed: false,
            heap_structures: false,
            walks_unbuilt: false,
        })
        .collect();
    let compute = stages.iter().all(|b| b.stage == "compute");
    let host = HostPipeline {
        compute,
        mesh: false,
        mesh_compute: None,
        writes_buffers: true,
        stores_textures: false,
        pso,
        loaded: false,
        workload_identity: None,
        _pso_lease: None,
        root,
        stages: built,
        slots: 0,
        inputs: Vec::new(),
        packed_vertex: false,
        packed_proof: None,
        recovered_proof: 0,
        rect_inputs: Default::default(),
        recorded: Default::default(),
        rects: false,
        over: false,
        name: format!("list bench {n}").into(),
        state: String::new(),
        bake_shader: Default::default(),
        stamp: None,
    };
    let mut pending = make::Pending::new(shaders.clone(), None);
    pending.bench_made(host, !compute);
    let pending = Arc::new(pending);
    let title = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        shaders,
        bound: true.into(),
        host: pending,
        builder: false,
    });
    Box::into_raw(title).cast_const().cast()
}
