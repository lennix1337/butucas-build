//! The second PSO end to end with a made-up program pair on a real card: the game's program writes
//! one number, the set's another, under one root signature. With `VICTORY_AB_SHADERS` set (to
//! anything: the test takes its own folder in) it also goes through the draw path's bind in both arms
//! and through the card stamps of the lists:
//!
//!     VICTORY_AB_SHADERS=1 cargo test -p victory-gpu --features ab --lib the_set_arm -- --ignored --nocapture

use std::path::{Path, PathBuf};

use victory_shader::HwStage;
use victory_shader::emit::{HostShader, ROOT_CBV_SPACE, SLOT_FAULTS};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::super::{Shader, Translated, make, shader_of};
use super::*;

fn dxc() -> Option<PathBuf> {
    let dxc = match std::env::var_os("VICTORY_PC_DXC") {
        Some(p) => PathBuf::from(p),
        None => victory_shader::emit::validator::Validator::default_path()?.with_file_name("dxc.exe"),
    };
    dxc.exists().then_some(dxc)
}

/// A compute program that stores `value` in the first word of the root UAV.
fn compile(dxc: &Path, dir: &Path, value: u32) -> Vec<u8> {
    let (hlsl, out) = (dir.join(format!("{value}.hlsl")), dir.join(format!("{value}.dxil")));
    let source = format!(
        "RWByteAddressBuffer o : register(u{SLOT_FAULTS}, space{ROOT_CBV_SPACE});\n\
         [numthreads(1, 1, 1)] void main() {{ o.Store(0, {value}u); }}"
    );
    std::fs::write(&hlsl, source).unwrap();
    let status = std::process::Command::new(dxc)
        .args(["-nologo", "-T", "cs_6_6", "-E", "main", "-Fo"])
        .arg(&out)
        .arg(&hlsl)
        .status()
        .unwrap();
    assert!(status.success(), "dxc failed");
    std::fs::read(out).unwrap()
}

/// What the translator would say of such a program.
fn interface_of(code: &[u8]) -> HostShader {
    HostShader {
        stage: HwStage::Cs,
        dxil: code.to_vec(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: vec![SLOT_FAULTS],
        heap_structures: false,
        table_cbvs: Vec::new(),
        root_indexed_views: Vec::new(),
        table_reads: Vec::new(),
        writes_buffers: false,
        stores_textures: false,
        mesh_compute: None,
    }
}

/// A title's program, translated as `code` with no title container behind it.
fn made_up(name: &str, code: Vec<u8>) -> Arc<Shader> {
    let shader = shader_of("compute", std::borrow::Cow::Owned(format!("a made-up program: {name}").into_bytes()));
    let translated = Translated {
        host: interface_of(&[]),
        warm_code: false,
        threads: Some([1, 1, 1]),
        used: Vec::new(),
        tables: crate::draw::TablePlan::new_with_root_cbvs(&[], &[], &[], &[]),
        stores: true,
        stores_by_address: false,
        marked: false,
        why: "",
        picks: Default::default(),
    };
    assert!(shader.translated.set(Some(translated)).is_ok());
    shader.keep_code(code, false);
    shader
}

fn write_set(folder: &Path, hash: &str, code: &[u8], interface: &HostShader) {
    std::fs::write(folder.join(format!("{hash}.dxil")), code).unwrap();
    std::fs::write(folder.join(format!("{hash}.iface")), shader_set::interface(interface)).unwrap();
}

/// `translation.txt` as `--retranslate` leaves it, listing these programs.
fn describe(folder: &Path, settings: &str, programs: &[(&str, &[u8])]) {
    let programs: Vec<_> = programs.iter().map(|(hash, code)| (hash.to_string(), shader_set::digest(code))).collect();
    std::fs::write(folder.join(shader_set::SETTINGS_FILE), shader_set::manifest(settings, &programs)).unwrap();
}

/// A dispatch of whatever `bind` sets up, its root UAV a buffer of ours; the word it stored.
fn run(host: &crate::host::Host, bind: impl FnOnce(&crate::host::HostList)) -> u32 {
    let buffer = |heap, flags, state| {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: plain buffer creation on our device.
        unsafe {
            host.device
                .CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                .unwrap();
        }
        out.unwrap()
    };
    let written = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    let back = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    let list = host.new_list().unwrap();
    bind(&list);
    // SAFETY: an open list with a root signature whose parameter 0 is the UAV, a PSO, live buffers.
    unsafe {
        list.list.SetComputeRootUnorderedAccessView(0, written.GetGPUVirtualAddress());
        list.list.Dispatch(1, 1, 1);
        list.list.ResourceBarrier(&[crate::host::transition(&written, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyBufferRegion(&back, 0, &written, 0, 256);
    }
    list.close();
    host.execute(&[&list]);
    list.report_list_time();
    let mut at = std::ptr::null_mut();
    // SAFETY: `execute` waited for the card; the buffer holds 256 bytes.
    unsafe {
        back.Map(0, None, Some(&mut at)).unwrap();
        let word = at.cast::<u32>().read_unaligned();
        back.Unmap(0, None);
        word
    }
}

/// The title's own path: a compute pipeline made through the device method, bound by the draw
/// state, in the game's arm and in the set's; the card's time of each.
fn draw_path(host: &crate::host::Host, changed: &Arc<Shader>, generation: u32) {
    let container = b"a made-up program: changed";
    let desc = super::super::ComputeHead {
        root: std::ptr::null_mut(),
        stage: super::super::Bytecode { code: container.as_ptr(), size: container.len() },
    };
    let mut title = std::ptr::null();
    let ok = super::super::create_compute(std::ptr::null(), &desc, &super::super::PIPELINE_IIDS[0], &mut title);
    assert_eq!(ok, crate::object::S_OK);
    let pending = &super::super::pipeline(title).host;
    assert!(Arc::ptr_eq(&pending.parts().0[0], changed), "the title's pipeline has the made-up program");
    assert!(make::now(pending));
    assert!(pick_in(pending, generation, true).is_none());
    make_one();

    let bit = crate::ab::bit(SWITCH).expect("the folder's variable alone names the switch");
    for (set_arm, stored) in [(false, 4369), (true, 8738), (false, 4369)] {
        crate::ab::here(1 << bit, u32::from(set_arm) << bit);
        count_from();
        let word = run(host, |list| {
            let p = super::super::host_pipeline(title).expect("made");
            let mut state = crate::draw::State::default();
            state.set_pipeline(title);
            assert!(state.bind(list, &p, true));
        });
        let [direct, compute] = crate::host::card_time::phase_busy_ms().expect("the list is stamped");
        assert_eq!(word, stored);
        assert!(direct > 0.0 && direct < 1000.0 && compute == 0.0, "{direct} {compute}");
    }
    crate::ab::here(0, 0);
}

#[test]
#[ignore = "wants a real card and dxc.exe"]
fn the_set_arm_runs_the_sets_code_under_the_games_root_signature() {
    let Some(host) = crate::host::host() else { return };
    let Some(dxc) = dxc() else {
        eprintln!("no PC dxc.exe; skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (game_code, set_code) = (compile(&dxc, dir.path(), 4369), compile(&dxc, dir.path(), 8738));
    let folder = dir.path().join("set");
    std::fs::create_dir(&folder).unwrap();

    let changed = made_up("changed", game_code.clone());
    let same = made_up("same", game_code.clone());
    let other_interface = made_up("other interface", game_code.clone());
    write_set(&folder, &changed.hash, &set_code, &interface_of(&set_code));
    write_set(&folder, &same.hash, &game_code, &interface_of(&game_code));
    let mut moved = interface_of(&set_code);
    moved.root_uavs = vec![SLOT_FAULTS - 1];
    write_set(&folder, &other_interface.hash, &set_code, &moved);
    let written = [(&*changed.hash, &set_code[..]), (&*same.hash, &game_code[..]), (&*other_interface.hash, &set_code[..])];
    describe(&folder, &shader_set::settings(), &written);

    let pending = |shader: &Arc<Shader>| {
        let p = Arc::new(Pending::new(vec![shader.clone()], None));
        assert!(make::now(&p), "the game's pipeline is made");
        p
    };
    let (a, b, c) = (pending(&changed), pending(&same), pending(&other_interface));

    let now = listing(&folder);
    assert!(whole(&now));
    take(&folder, &now);
    let set = current().expect("the set is taken in");

    // Asked at the first bind of either arm, made by a maker thread, bound in the set's arm alone.
    for p in [&a, &b, &c] {
        assert!(pick_in(p, set.generation, true).is_none());
    }
    assert_eq!(queue().waiting.len(), 3);
    for _ in 0..3 {
        make_one();
    }
    assert!(pick_in(&a, set.generation, false).is_none(), "the game's arm keeps the game's PSO");
    let swapped = pick_in(&a, set.generation, true).expect("a second PSO");
    assert!(pick_in(&b, set.generation, true).is_none(), "the same code needs no second PSO");
    assert!(pick_in(&c, set.generation, true).is_none(), "another interface is refused");
    assert_eq!((set.made.load(Relaxed), set.failed.load(Relaxed)), (1, 0));
    assert_eq!(set.count(|p| matches!(p, Program::Refused(_))), 1);

    let made = a.made_now().unwrap();
    let with = |pso: &ID3D12PipelineState| {
        run(host, |list| {
            // SAFETY: an open list, a live root signature and PSO.
            unsafe {
                list.list.SetComputeRootSignature(&made.root);
                list.list.SetPipelineState(pso);
            }
        })
    };
    assert_eq!(with(&made.pso), 4369);
    assert_eq!(with(&swapped), 8738);
    if on() {
        draw_path(host, &changed, set.generation);
    } else {
        eprintln!("VICTORY_AB_SHADERS unset: the draw path and the card stamps are not run");
    }
    // The override is the maker's alone: the program's own code is still the game's.
    assert_eq!(*changed.dxil().unwrap(), game_code);

    // A counted pair gives a result that says which set and which code it is of.
    std::thread::sleep(Duration::from_millis(2100));
    assert!(ready());
    let result = || std::fs::read_to_string(folder.join(shader_set::RESULT_FILE)).unwrap();
    phase(0, false, &[10.0; 20], 100.0);
    phase(1, true, &[9.0; 20], 100.0);
    let said = result();
    let digest = shader_set::digest(&set_code);
    for part in ["set 1 of", "1 programs taken, 1 as the game's own, 1 refused", "1 pairs", &digest[..16], "root_uavs"] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }

    // A set that goes takes its second PSOs and its result with it.
    for name in [&changed.hash, &same.hash, &other_interface.hash] {
        std::fs::remove_file(folder.join(format!("{name}.dxil"))).unwrap();
    }
    std::fs::remove_file(folder.join(shader_set::SETTINGS_FILE)).unwrap();
    take(&folder, &listing(&folder));
    assert_eq!(GENERATION.load(Acquire), 0);
    assert!(current().is_none());
    assert!(lock(&a.ab.pso).is_none(), "the second PSO is released");
    assert!(result().contains("no set"), "{}", result());
    phase(2, false, &[10.0; 20], 100.0);
    assert!(result().contains("no set"), "a phase of the set that went writes nothing");
}

#[test]
fn only_what_translation_txt_lists_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    let settings = "host.max_wave=32\nsource=a\n";
    let (new, old) = ("0123456789abcdef", "fedcba9876543210");
    for (hash, code) in [(new, &b"the idea"[..]), (old, b"an earlier idea")] {
        write_set(folder, hash, code, &interface_of(code));
    }
    let why = |game: &str| read_set(folder, &listing(folder), game).err().expect("refused");
    assert!(why(settings).contains("translation.txt"));

    describe(folder, settings, &[(new, b"the idea")]);
    let (programs, notes) = read_set(folder, &listing(folder), settings).ok().unwrap();
    assert_eq!(programs.keys().collect::<Vec<_>>(), [new], "an earlier translation's program is not of the set");
    assert!(notes.iter().any(|n| n.starts_with("1 .dxil files")), "{notes:?}");
    let (_, notes) = read_set(folder, &listing(folder), "host.max_wave=32\nsource=b\nVICTORY_A=1\n").ok().unwrap();
    assert!(notes[0].contains("VICTORY_A: the game 1, the set unset") && notes[1].contains("other sources"), "{notes:?}");
    assert!(why("host.max_wave=64\n").contains("another host"));

    // (`pass.py rtr -w` over the folder: other code, the same `translation.txt`)
    std::fs::write(folder.join(format!("{new}.dxil")), b"another idea").unwrap();
    assert!(why(settings).contains("writes no translation.txt"));

    std::fs::write(folder.join(shader_set::SETTINGS_FILE), settings).unwrap();
    assert!(why(settings).contains("lists no program"));
}

#[test]
fn a_change_drops_the_set_at_once_and_a_folder_at_rest_is_taken() {
    let listing = |names: &[(&str, u64)]| names.iter().map(|&(n, len)| (n.to_owned(), (len, None))).collect::<Listing>();
    let (code, txt) = ("0123456789abcdef.dxil", shader_set::SETTINGS_FILE);
    let start = Instant::now();
    let mut watch = Watch::default();
    let mut look = |seconds: u64, names: &[(&str, u64)]| watch.look(listing(names), start + Duration::from_secs(seconds));

    // A whole set already there is taken at the second look, and left while nothing changes.
    assert_eq!(look(0, &[(code, 1), (txt, 1)]), Step::Wait);
    assert_eq!(look(1, &[(code, 1), (txt, 1)]), Step::Take);
    assert_eq!(look(2, &[(code, 1), (txt, 1)]), Step::Wait);
    // A translation begins: dropped at the first look, taken once it is whole and at rest.
    assert_eq!(look(3, &[(code, 2)]), Step::Drop);
    assert_eq!(look(4, &[(code, 3)]), Step::Wait);
    assert_eq!(look(5, &[(code, 3), (txt, 2)]), Step::Wait);
    assert_eq!(look(6, &[(code, 3), (txt, 2)]), Step::Take);
    // Code written over it by a tool with no `translation.txt` of its own is still a change.
    assert_eq!(look(7, &[(code, 4), (txt, 2)]), Step::Drop);
    assert_eq!(look(8, &[(code, 4), (txt, 2)]), Step::Take);
    // Changed and back to what was taken before: taken again, not left dropped.
    assert_eq!(look(9, &[(code, 4), (txt, 3)]), Step::Drop);
    assert_eq!(look(10, &[(code, 4), (txt, 2)]), Step::Wait);
    assert_eq!(look(11, &[(code, 4), (txt, 2)]), Step::Take);
    // Code and no `translation.txt`: said once, after a while.
    assert_eq!(look(12, &[(code, 5)]), Step::Drop);
    assert_eq!(look(13, &[(code, 5)]), Step::Wait);
    assert_eq!(look(17, &[(code, 5)]), Step::Unlisted);
    assert_eq!(look(18, &[(code, 5)]), Step::Wait);
    // An emptied folder is taken as no set.
    assert_eq!(look(19, &[]), Step::Wait);
    assert_eq!(look(20, &[]), Step::Take);
}

#[test]
fn a_set_being_written_is_not_whole() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    assert!(whole(&listing(folder)), "an empty folder is a whole set of none");
    std::fs::write(folder.join("0123456789abcdef.dxil"), b"code").unwrap();
    std::fs::write(folder.join("0123456789abcdef.iface"), b"iface").unwrap();
    std::fs::write(folder.join("ab-result.txt"), b"not of the set").unwrap();
    std::fs::write(folder.join("notes.dxil"), b"not a program").unwrap();
    assert!(!whole(&listing(folder)));
    std::fs::write(folder.join(shader_set::SETTINGS_FILE), b"host.max_wave=32\n").unwrap();
    let now = listing(folder);
    assert!(whole(&now));
    assert!(!now.contains_key("ab-result.txt"), "the result written into the folder does not take the set in again");
}
