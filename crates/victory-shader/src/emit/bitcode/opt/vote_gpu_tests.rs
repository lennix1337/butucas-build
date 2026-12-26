//! A constructed compute program whose literal-false wave vote changes DXIL.
//! The two public HOT settings run on the same required NVIDIA device.

use super::*;
use crate::RootType;
use crate::emit::{
    HostShader, HwStage, UserData,
    host::{Dispatch, Host, Root, View},
    validator::Validator,
};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::*};
use windows::core::Interface;

const THREADS: u32 = 64;
const WORDS: u32 = (THREADS + 2) * 4;
const ALTERNATIVE: u32 = 0x1234_5678;
const AFTER_JOIN: u32 = 0xc0de_0000;

struct Program {
    shader: Shader,
    head: usize,
    join: usize,
}

fn store(shader: &mut Shader, block: usize, out: V, at: V, value: V) {
    let unused = shader.m.undef(shader.t.i32);
    let mask = shader.m.i8(1);
    let align = shader.m.i32(4);
    shader.op(
        block,
        "rawBufferStore.i32",
        Attr::NoUnwind,
        shader.t.void,
        140,
        &[out, at, unused, value, unused, unused, unused, mask, align],
    );
}

fn program() -> Program {
    let mut shader = Shader::new(false);
    shader.threads = Some([32, 1, 1]);
    shader.wave_size = Some(32);
    shader.user_data = 1;
    shader.flags |= flags::WAVE_OPS;
    let (i32t, i1, void) = (shader.t.i32, shader.t.i1, shader.t.void);
    let entry = shader.entry;
    let (zero, one, four, seven) = (
        shader.m.i32(0),
        shader.m.i32(1),
        shader.m.i32(4),
        shader.m.i32(7),
    );
    // The input is a root constant, so the chosen path is uniform for every group.
    let user = shader.user_data_handle();
    let constants = shader.op(
        entry,
        "cbufferLoadLegacy.i32",
        Attr::ReadOnly,
        shader.t.cbuf_ret,
        59,
        &[user, zero],
    );
    let choice = shader.m.extract(entry, constants, 0);
    let chosen = shader.m.cmp(entry, pred::NE, choice, zero);
    let thread = shader.op(entry, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
    let record = shader.m.bin(entry, Bin::Add, thread, one);
    let at = shader.m.bin(entry, Bin::Shl, record, four);
    let out = shader.heap_handle_at(entry, zero, false, false, (11 | 0x1000, 0), true);
    let (head, other, join) = (
        shader.m.new_block(),
        shader.m.new_block(),
        shader.m.new_block(),
    );
    shader.m.terminate(entry, Term::CondBr(chosen, head, other));

    let count = shader.m.phi(head, i32t);
    let next = shader.m.bin(head, Bin::Add, count, one);
    shader.m.set_phi(count, vec![(zero, entry), (next, head)]);
    // Each thread owns a different dword. An extra body execution is observable
    // even if a later store overwrites its loop counter with the same value.
    let unused = shader.m.undef(i32t);
    shader.op(
        head,
        "atomicBinOp.i32",
        Attr::NoUnwind,
        i32t,
        78,
        &[out, zero, at, unused, unused, one],
    );
    let second = shader.m.bin(head, Bin::Add, at, four);
    store(&mut shader, head, out, second, next);
    let no = shader.m.bool(false);
    let vote = shader.op(head, "waveAnyTrue", Attr::NoUnwind, i1, 113, &[no]);
    let mode = shader.m.i32(8);
    shader.op(head, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
    shader.m.terminate(head, Term::CondBr(vote, head, join));

    let alternative = shader.m.i32(ALTERNATIVE);
    let second = shader.m.bin(other, Bin::Add, at, four);
    store(&mut shader, other, out, second, alternative);
    shader.m.terminate(other, Term::Br(join));

    let joined = shader.m.phi(join, i32t);
    shader.m.set_phi(joined, vec![(next, head), (seven, other)]);
    let (eight, twelve, marker) = (shader.m.i32(8), shader.m.i32(12), shader.m.i32(AFTER_JOIN));
    let third = shader.m.bin(join, Bin::Add, at, eight);
    store(&mut shader, join, out, third, joined);
    let fourth = shader.m.bin(join, Bin::Add, at, twelve);
    let marker = shader.m.bin(join, Bin::Add, marker, thread);
    store(&mut shader, join, out, fourth, marker);
    shader.m.terminate(join, Term::Ret);
    Program { shader, head, join }
}

fn call_count(m: &Module, name: &str) -> usize {
    m.blocks
        .iter()
        .flat_map(|b| &b.body)
        .filter(|&&i| {
            matches!(&m.insts[i as usize].op,
            Op::Call(f, _) if m.funcs[*f as usize].name == name)
        })
        .count()
}

fn structural_delta(hot: u32) {
    let Program {
        mut shader,
        head,
        join,
    } = program();
    shader
        .m
        .optimise(MODULE | if hot == VOTES_HOT { VOTES_PASS } else { 0 });
    if hot == 0 {
        assert!(matches!(shader.m.blocks[head].term,
            Some(Term::CondBr(_, yes, no)) if yes == head && no == join));
        assert_eq!(shader.m.blocks[head].phis.len(), 1);
        assert_eq!(call_count(&shader.m, "dx.op.waveAnyTrue"), 1);
    } else {
        assert!(matches!(shader.m.blocks[head].term, Some(Term::Br(to)) if to == join));
        assert!(shader.m.blocks[head].phis.is_empty());
        assert_eq!(call_count(&shader.m, "dx.op.waveAnyTrue"), 0);
    }
    assert_eq!(call_count(&shader.m, "dx.op.atomicBinOp.i32"), 1);
    assert_eq!(call_count(&shader.m, "dx.op.rawBufferStore.i32"), 4);
    assert_eq!(call_count(&shader.m, "dx.op.barrier"), 1);
}

fn compiled(hot: u32, validator: &mut Validator) -> HostShader {
    structural_delta(hot);
    let mut dxil = with_hot(hot, || program().shader.finish());
    validator
        .validate(&mut dxil)
        .expect("VOTES synthetic DXIL validation");
    eprintln!("VOTES GPU validated hot={hot} bytes={}", dxil.len());
    HostShader {
        heap_structures: false,
        stage: HwStage::Cs,
        dxil,
        user_data: vec![UserData {
            index: 0,
            slot: 0,
            root: RootType::Constants,
            dword: 0,
        }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        table_cbvs: Vec::new(),
        root_indexed_views: Vec::new(),
        table_reads: Vec::new(),
        writes_buffers: false,
        stores_textures: false,
        mesh_compute: None,
    }
}

fn debug_errors(info: &ID3D12InfoQueue) -> Vec<String> {
    let mut errors = Vec::new();
    // SAFETY: every message is read into a live, sufficiently large, u64-aligned
    // allocation; its description is copied before that allocation is dropped.
    unsafe {
        assert_eq!(
            info.GetNumMessagesDiscardedByMessageCountLimit(),
            0,
            "no discarded D3D12 messages"
        );
        for index in 0..info.GetNumStoredMessages() {
            let mut size = 0;
            info.GetMessage(index, None, &mut size)
                .expect("debug message size");
            let mut storage = vec![0u64; size.div_ceil(8)];
            let message = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
            info.GetMessage(index, Some(message), &mut size)
                .expect("debug message");
            let message = &*message;
            if message.Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                let description = if message.DescriptionByteLength > 1 {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        message.pDescription,
                        message.DescriptionByteLength - 1,
                    ))
                    .into_owned()
                } else {
                    String::new()
                };
                errors.push(format!(
                    "{} {:?}: {description}",
                    message.ID.0, message.Severity
                ));
            }
        }
    }
    errors
}

#[test]
#[ignore = "requires NVIDIA SM6.6, DXIL validator and D3D12 debug layer; run alone by exact name"]
fn votes_false_edge_preserves_uav_on_nvidia() {
    let _one = crate::emit::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    assert!(
        !std::env::var("VICTORY_WARP").is_ok_and(|v| v == "1"),
        "the hardware gate must not select WARP"
    );
    assert_eq!(
        crate::emit::shader_opt() & MODULE,
        MODULE,
        "the hardware gate requires the normal module cleanup"
    );
    let mut validator = Validator::load(Validator::default_path().as_deref())
        .expect("DXIL validation is required, not optional");
    let off = compiled(0, &mut validator);
    let on = compiled(VOTES_HOT, &mut validator);
    assert_ne!(
        off.dxil, on.dxil,
        "the GPU pair must contain an actual compiler delta"
    );
    assert!(
        on.dxil.len() < off.dxil.len(),
        "the false backedge must shrink this program"
    );
    eprintln!(
        "VOTES GPU delta hot0_bytes={} hot64_bytes={} backedge=1->0",
        off.dxil.len(),
        on.dxil.len()
    );

    // SAFETY: enable the debug layer before creating the device. Adapter queries
    // below use valid COM interfaces and output structures owned by this scope.
    unsafe {
        let mut debug: Option<ID3D12Debug> = None;
        D3D12GetDebugInterface(&mut debug).expect("D3D12 debug layer is required");
        debug.expect("D3D12 debug interface").EnableDebugLayer();
    }
    let host = Host::new(false).expect("a hardware SM6.6 device is required");
    let info: ID3D12InfoQueue = host.device.cast().expect("D3D12 message collector");
    // SAFETY: the factory owns the returned adapter; its description is copied.
    unsafe {
        let factory: IDXGIFactory4 =
            CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("DXGI");
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(host.device.GetAdapterLuid())
            .expect("selected adapter");
        let desc = adapter.GetDesc1().expect("adapter description");
        assert_eq!(desc.Flags & 2, 0, "software is not a hardware control");
        assert_eq!(
            desc.VendorId, 0x10de,
            "this dedicated gate requires the NVIDIA adapter"
        );
        eprintln!(
            "VOTES GPU hardware {:04x}:{:04x}",
            desc.VendorId, desc.DeviceId
        );
    }

    let mut observed = Vec::new();
    for (hot, shader) in [(0, off), (VOTES_HOT, on)] {
        let (root, pso) = host
            .compute_pipeline(&shader)
            .expect("VOTES compute pipeline");
        for choice in [0, 1] {
            let result = host.dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(vec![choice, 0, 0, 0]))],
                    views: &[View::RawUav(WORDS)],
                    samplers: &[],
                    groups: [2, 1, 1],
                },
            );
            let errors = debug_errors(&info);
            assert!(errors.is_empty(), "D3D12 errors/warnings: {errors:#?}");
            let output = result.expect("VOTES dispatch and readback");
            let mut expected = vec![0; WORDS as usize];
            for thread in 0..THREADS {
                let at = (thread as usize + 1) * 4;
                expected[at..at + 4].copy_from_slice(&if choice == 1 {
                    [1, 1, 1, AFTER_JOIN + thread]
                } else {
                    [0, ALTERNATIVE, 7, AFTER_JOIN + thread]
                });
            }
            assert_eq!(output.len(), 1);
            assert_eq!(output[0], expected, "HOT{hot}, choice={choice}");
            eprintln!(
                "VOTES GPU executed hot={hot} choice={choice} threads={THREADS} words={WORDS} debug=clean"
            );
            observed.push(output);
        }
    }
    assert_eq!(observed[0], observed[2], "alternative predecessor changed");
    assert_eq!(
        observed[1], observed[3],
        "once-only loop body or join changed"
    );
}
