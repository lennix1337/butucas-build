//! `VICTORY_SHADER_REPLACE` (off by default, read once): programs of the title replaced by hand-written HLSL,
//! compiled, chosen by the shader's hash. After `shader_replace` of the CNF-Larp fork by recklessfish.
//!
//! `1` takes every group, otherwise a comma list of `water`, `compute` and `pixel`. The containers lie in
//! `<folder>/<group>/<hash>.<stage>.dxil`; the folder is `VICTORY_SHADER_REPLACE_DIR`, else
//! `shaders-replace/out` beside the title folder (`victory_core::title`). The HLSL is title-derived and stays
//! outside the repository; `scripts/compile-replace-shaders.py` adapts it to our root signature and compiles it.
//! `victory replay <capture> --shaders <folder>/<group>` tries the same files on a recorded frame.
//!
//! With `VICTORY_RT_HOST=1` (and the host ray tracing on) the group `rt` is taken too, whatever
//! `VICTORY_SHADER_REPLACE` says: replacements that trace the host structures with ray queries (fork
//! `.views` files). Their interface is the translation's with the user data as the fork lays it out
//! (`.userdata`), the structure views of `.views` (and with `positions` the instance arrays and the pool,
//! `crate::rt`) and the samplers of `.interface` where there is one ([`rt_interface`]).
//!
//! Only the code is replaced: the program is translated as ever and its [`HostShader`] makes the root signature,
//! fills the user data and binds the views. So a file is taken only if
//! - the view heap is the one the sources are written for (null slot 999,999, no raw twins, tables not through
//!   the index buffer, no raw constant buffers): their literals say so;
//! - every register it binds (`PSV0`) is one the translation declares;
//! - the translation's user data holds only the title's constants and tables, and covers the file's block.
//!
//! - the immediate samplers it declares (`.samplers` beside it, `samplers_agree`) are the translation's at the same
//!   registers: comparison or not, the console words or the kind of filter where the source says (a file of the `rt`
//!   group carries its own, `.interface`).
//!
//! Otherwise the translation stays, said once. A replaced program makes no store marks.
//!
//! With `VICTORY_ROOT_CBV=1` the translation reads constant buffers of tables through root views; the sources
//! read them through the view heap. So the file's program takes the title's whole user data
//! (`title_user_data`: the translation leaves out the tables it no longer reads), has no promoted buffers, and
//! the caller makes its table plan again. Until 19/12 every file but the `rt` ones was refused there, and the
//! `rt` ones ran with a plan that still left the promoted slots out.
//!
//! The counter line is `shader replacements (VICTORY_SHADER_REPLACE)` ([`line`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use victory_shader::emit::sites::{self, RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS};
use victory_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_RT_MARKS, SLOT_STRIDES, StaticSampler, USER_DATA_SPACE, USER_MEMORY_BASE,
    USER_VIEW_ADDRESS, UserData,
};
use victory_shader::native::RootType;
use victory_shader::{Container, FourCC};

const GROUPS: [&str; 3] = ["water", "compute", "pixel"];
/// The group of the ray-tracing replacements, taken with the host ray tracing alone.
const RT_GROUP: &str = "rt";
/// The null view slot the sources clamp to.
const NULL_SLOT: u32 = 999_999;

static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// The accepted programs that pick structures from the view heap (a `.views` file's `heap` line).
static HEAP: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The accepted code, by shader hash.
static CODE: Mutex<Option<HashMap<String, Arc<Vec<u8>>>>> = Mutex::new(None);

/// The folder's usable files by (hash, stage), read once; `None` when the switch is off or nothing is there.
fn files() -> Option<&'static HashMap<(String, String), PathBuf>> {
    static FILES: OnceLock<Option<HashMap<(String, String), PathBuf>>> = OnceLock::new();
    FILES
        .get_or_init(|| {
            let asked = std::env::var("VICTORY_SHADER_REPLACE").unwrap_or_default();
            let asked = asked.trim();
            let asked = if asked == "0" { "" } else { asked };
            let rt = sites::enabled();
            if asked.is_empty() && !rt {
                return None;
            }
            let dir = std::env::var_os("VICTORY_SHADER_REPLACE_DIR")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .or_else(|| Some(victory_core::title::folder()?.parent()?.join("shaders-replace").join("out")))?;
            let mut files = HashMap::new();
            let groups = GROUPS.into_iter().filter(|g| asked == "1" || asked.split(',').any(|a| a.trim() == *g));
            for group in groups.chain(rt.then_some(RT_GROUP)) {
                let Ok(entries) = std::fs::read_dir(dir.join(group)) else { continue };
                for path in entries.flatten().map(|e| e.path()) {
                    let Some(name) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".dxil")) else {
                        continue;
                    };
                    if let Some((hash, stage)) = name.split_once('.') {
                        files.insert((hash.to_owned(), stage.to_owned()), path.clone());
                    }
                }
            }
            println!(
                "shader replacements (VICTORY_SHADER_REPLACE={asked}, ray tracing {rt}): installed {} files from {}",
                files.len(),
                dir.display()
            );
            (!files.is_empty()).then_some(files)
        })
        .as_ref()
}

/// A resource a container binds by register (`PSV0`): its type (1 sampler, 2 CBV, 4 raw SRV, 7 raw UAV, others
/// typed or structured), space and register range.
struct Binding {
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
}

/// `PSV0`: the runtime info's size and the info, the resource count, the record size, the records.
fn bindings(bytes: &[u8]) -> Option<Vec<Binding>> {
    let c = Container::parse(bytes).ok()?;
    if c.part(FourCC::RTS0).is_some() {
        return None;
    }
    let psv = c.part(FourCC::PSV0)?.data;
    let word = |at: usize| Some(u32::from_le_bytes(psv.get(at..at + 4)?.try_into().ok()?));
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    (0..count.min(4096))
        .map(|i| {
            let at = 12 + info + i * stride;
            Some(Binding { kind: word(at)?, space: word(at + 4)?, lower: word(at + 8)?, upper: word(at + 12)? })
        })
        .collect()
}

/// What the ray-tracing replacement at `path` binds, put on the translation `host`:
/// - `.userdata`: the user data as the code reads it, one dword a line, `<dword> <root parameter> <kind>
///   <table dword>` with kind `constants`, `table`, `memory`, `address-low`, `address-high` or `structure<k>`.
///   A dword it does not name reads 0;
/// - `.views`: `<k> <root parameter> <dword> [positions]`, the structure view bound at `t<SLOT_RTAS + k>`
///   (and its instance array at `u<SLOT_INSTANCES + k>`, with the pool and the counters), and a line
///   `heap` for a program that picks structures from the view heap;
/// - `.interface`, where there is one: its `sampler <n> <w0> <w1> <w2> <w3>` lines (hex), the immediate samplers.
///
/// Returns whether it has the `heap` line.
fn rt_interface(host: &mut HostShader, path: &std::path::Path, bound: &[Binding], dwords: u32) -> Result<bool, String> {
    let lines = |extension: &str| -> Option<Vec<Vec<String>>> {
        let text = std::fs::read_to_string(path.with_extension(extension)).ok()?;
        Some(
            text.lines()
                .map(|l| l.split('#').next().unwrap_or_default().split_whitespace().map(str::to_owned).collect())
                .filter(|w: &Vec<String>| !w.is_empty())
                .collect(),
        )
    };
    let number = |w: &str| w.parse::<u32>().map_err(|_| format!("'{w}' is not a number"));
    let byte = |w: &str| w.parse::<u8>().map_err(|_| format!("'{w}' is not a root parameter"));
    let mut user = Vec::new();
    for w in lines("userdata").ok_or("no .userdata file beside it")? {
        let [index, slot, kind, dword] = w.as_slice() else { return Err("a .userdata line is not four words".into()) };
        let root = match kind.as_str() {
            "constants" => RootType::Constants,
            "table" => RootType::Table,
            "memory" => RootType::Other(USER_MEMORY_BASE),
            "address-low" => RootType::Other(USER_VIEW_ADDRESS),
            "address-high" => RootType::Other(USER_VIEW_ADDRESS + 1),
            kind => match kind.strip_prefix("structure").and_then(|k| k.parse::<u32>().ok()) {
                Some(k) if k < u32::from(RTAS_VIEWS) => RootType::Other(USER_RTAS + k),
                _ => return Err(format!("unknown user data kind '{kind}'")),
            },
        };
        user.push(UserData { index: number(index)?, slot: byte(slot)?, root, dword: number(dword)? });
    }
    let mut heap = false;
    let add = |slots: &mut Vec<u8>, slot: u8| {
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    };
    for w in lines("views").ok_or("no .views file beside it")? {
        let (words, positions) = match w.as_slice() {
            [one] if one == "heap" => {
                heap = true;
                continue;
            }
            [k, slot, dword] => ([k, slot, dword], false),
            [k, slot, dword, p] if p == "positions" => ([k, slot, dword], true),
            _ => return Err("a .views line is not `<k> <root parameter> <dword> [positions]`".into()),
        };
        let (k, slot, dword) = (byte(words[0])?, byte(words[1])?, number(words[2])?);
        if k >= RTAS_VIEWS {
            return Err(format!("structure view {k}: there are {RTAS_VIEWS}"));
        }
        let root = RootType::Other(USER_RTAS + u32::from(k));
        match user.iter().find(|u| u.root == root) {
            Some(u) if (u.slot, u.dword) != (slot, dword) => {
                return Err(format!("structure view {k} is declared at two places"));
            }
            Some(_) => {}
            None => {
                let index = user.iter().map(|u| u.index + 1).max().unwrap_or(0);
                user.push(UserData { index, slot, root, dword });
            }
        }
        add(&mut host.root_srvs, SLOT_RTAS + k);
        if positions {
            for slot in [crate::rt::SLOT_INSTANCES + k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                add(&mut host.root_uavs, slot);
            }
        }
    }
    // (the table of strides, which also has the heap's buffer views made ready for the dispatch)
    if bound.iter().any(|b| b.kind == 4 && b.space == ROOT_CBV_SPACE && b.lower == u32::from(SLOT_STRIDES)) {
        add(&mut host.root_srvs, SLOT_STRIDES);
    }
    // Host-RT store marks: root UAV u251 bound to `marks::address()`, reading per-slot
    // `(origin + 1, skew)` words from `SLOT_STRIDES` at `VIEW_ADDRESSES`.
    if bound.iter().any(|b| b.kind == 7 && b.space == ROOT_CBV_SPACE && b.lower == u32::from(SLOT_RT_MARKS)) {
        if !crate::marks::loaded() {
            return Err("it writes store marks (u251), which requires VICTORY_STORE_MARKS=1".into());
        }
        add(&mut host.root_uavs, SLOT_RT_MARKS);
    }
    // The root constants cover the block the code declares: a dword nothing names reads 0.
    if dwords > 0 && !user.iter().any(|u| u.index >= dwords - 1) {
        user.push(UserData { index: dwords - 1, slot: 0, root: RootType::Other(USER_RTAS), dword: 0 });
    }
    // RT replacements are precompiled without root or promoted table CBVs;
    // clear both so TablePlan keeps their CBVs in the descriptor heap while
    // non-RT shaders keep `VICTORY_ROOT_CBV=1`.
    host.root_cbvs.clear();
    host.table_cbvs.clear();
    host.user_data = user;
    let mut samplers = Vec::new();
    for w in lines("interface").unwrap_or_default() {
        if w[0] != "sampler" {
            continue;
        }
        let Some([_, n, words @ ..]) = w.get(..6) else { return Err("a sampler line is too short".into()) };
        if number(n)? as usize != samplers.len() {
            return Err("the samplers are not in order".into());
        }
        let mut s = [0u32; 4];
        for (out, word) in s.iter_mut().zip(words) {
            *out = u32::from_str_radix(word, 16).map_err(|_| format!("'{word}' is not a sampler word"))?;
        }
        samplers.push(s);
    }
    if !samplers.is_empty() {
        host.static_samplers = samplers.iter().map(|&w| StaticSampler::from_words(w)).collect();
        host.samplers = samplers;
    }
    Ok(heap)
}

/// Whether the immediate samplers a file declares are the ones the translation has at the same registers, from the
/// `.samplers` file the compile script writes beside the container (not for the `rt` group, whose `.interface` gives
/// the samplers and replaces the translation's). A line is `<n> compare|plain [words <w0> <w1> <w2> <w3>]
/// [point|linear|trilinear]`: the register, whether the file samples it with a comparison, and, where its source says
/// so, the console words (hex) or what kind of filter it is. The files bind by register and `declared` only counts
/// them, so a translation that numbers its samplers in another order (or compares at another one) would sample
/// the wrong filter, address mode or a non-comparison sampler as a comparison one. A file that binds a sampler
/// register with no such line is refused. The reason, or none.
fn samplers_agree(host: &HostShader, path: &std::path::Path, bound: &[Binding]) -> Option<String> {
    let text = std::fs::read_to_string(path.with_extension("samplers")).ok();
    let samplers = bound.iter().any(|b| b.kind == 1);
    let Some(text) = text else {
        return samplers.then(|| "it binds samplers and has no .samplers file beside it".to_owned());
    };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let w: Vec<&str> = line.split_whitespace().collect();
        let Some(n) = w.first().and_then(|n| n.parse::<usize>().ok()) else { return Some(format!("a .samplers line '{line}'")) };
        let Some(own) = host.static_samplers.get(n) else {
            return Some(format!("sampler s{n}: the translation has {}", host.static_samplers.len()));
        };
        let compare = w.get(1) == Some(&"compare");
        if (own.filter & 0x80 != 0) != compare {
            return Some(format!(
                "sampler s{n}: the file samples it {} comparison, the translation's is {}",
                if compare { "with a" } else { "without a" },
                if compare { "a plain one" } else { "a comparison one" }
            ));
        }
        if let Some(at) = w.iter().position(|x| *x == "words") {
            let words: Vec<u32> = w[at + 1..].iter().take(4).filter_map(|x| u32::from_str_radix(x, 16).ok()).collect();
            let Ok(words) = <[u32; 4]>::try_from(words) else { return Some(format!("a .samplers line '{line}'")) };
            let mut want = StaticSampler::from_words(words);
            if compare {
                want.filter |= 0x80;
            }
            if want != *own {
                return Some(format!("sampler s{n}: the file's console words are not the translation's sampler there"));
            }
        }
        let f = own.filter;
        let wrong = (w.contains(&"point") && f & 0x14 != 0)
            || (w.contains(&"linear") && f & 0x14 != 0x14)
            || (w.contains(&"trilinear") && f & 0x15 != 0x15);
        if wrong {
            return Some(format!("sampler s{n}: the filter is not the kind the file says ({line})"));
        }
    }
    None
}

fn declared(host: &HostShader, b: &Binding) -> bool {
    if b.upper < b.lower || b.upper - b.lower >= 256 {
        return false;
    }
    (b.lower..=b.upper).all(|r| {
        let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(r).is_ok_and(|r| slots.contains(&r));
        match b.kind {
            1 => b.space == SAMPLER_SPACE && (r as usize) < host.static_samplers.len(),
            2 => (b.space == USER_DATA_SPACE && r == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs),
            4 => root(&host.root_srvs),
            7 => root(&host.root_uavs),
            _ => false,
        }
    })
}

/// Why `bytes` cannot stand for the translation `host`.
fn unfit(host: &HostShader, path: &std::path::Path, bytes: &[u8], dwords: u32, rt: bool) -> Option<String> {
    let (null, raw) = (victory_shader::emit::view_heap_limit(), victory_shader::emit::raw_views());
    if null != NULL_SLOT
        || raw != 0
        || victory_shader::emit::index_tables() != 0
        || victory_shader::emit::constants_raw()
    {
        return Some(format!("the view heap is not the one the sources are written for (null slot {null}, raw twins at {raw})"));
    }
    // (a ray-tracing replacement's own user data names its host words)
    let host_word = host.user_data.iter().find(|u| !matches!(u.root, RootType::Table | RootType::Constants));
    if let Some(u) = host_word.filter(|_| !rt) {
        return Some(format!("the translation's user data dword {} is the host's ({:?})", u.index, u.root));
    }
    if dwords > host.user_data_dwords() {
        return Some(format!("it reads {dwords} user data dwords, the translation declares {}", host.user_data_dwords()));
    }
    let Some(bound) = bindings(bytes) else { return Some("its bindings cannot be read".into()) };
    if let Some(b) = bound.iter().find(|b| !declared(host, b)) {
        return Some(format!("it binds type {} register {} space {}, which the translation does not declare", b.kind, b.lower, b.space));
    }
    if rt { None } else { samplers_agree(host, path, &bound) }
}

/// Takes the replacement of shader `hash`, translated as `host`, if the folder has one that fits it.
/// Whether it did; `host` is then what the replacement binds, and the table plan is to be made again.
/// `programs` gives the console programs of the container. On the thread that translates, once per shader.
pub(crate) fn accept(
    hash: &str,
    stage: &str,
    host: &mut HostShader,
    programs: impl FnOnce() -> Option<Vec<victory_shader::NativeProgram>>,
) -> bool {
    let Some(path) = files().and_then(|f| f.get(&(hash.to_owned(), stage.to_owned()))) else { return false };
    let rt = path.parent().and_then(|p| p.file_name()).is_some_and(|g| g == RT_GROUP);
    // The user data block the file declares, in dwords: the compile script writes it beside the container.
    let dwords = std::fs::read_to_string(path.with_extension("dwords")).ok().and_then(|t| t.trim().parse().ok());
    let read = std::fs::read(path);
    let mut with = host.clone();
    if !rt && victory_shader::emit::root_cbv() {
        use victory_shader::HwStage;
        let main = |p: &victory_shader::NativeProgram| {
            matches!(p.stage, HwStage::Vs | HwStage::Gs | HwStage::Ps | HwStage::Ms | HwStage::Cs)
        };
        if let Some(program) = programs().and_then(|all| all.into_iter().find(main)) {
            with.user_data = victory_shader::emit::title_user_data(&program);
            with.table_cbvs.clear();
        }
    }
    let mut heap = false;
    let why = match (&read, dwords) {
        (Err(e), _) => Some(format!("unreadable: {e}")),
        (_, None) => Some("no .dwords file beside it".into()),
        (Ok(bytes), Some(dwords)) => match rt
            .then(|| rt_interface(&mut with, path, &bindings(bytes).unwrap_or_default(), dwords))
            .transpose()
        {
            Err(why) => Some(why),
            Ok(picks) => {
                heap = picks == Some(true);
                unfit(&with, path, bytes, dwords, rt)
            }
        },
    };
    if let Some(why) = why {
        REFUSED.fetch_add(1, Relaxed);
        println!("shader replacement of {stage} {hash} refused: {why}; the translation is used");
        return false;
    }
    let Ok(bytes) = read else { return false };
    *host = with;
    if heap {
        HEAP.lock().unwrap_or_else(|e| e.into_inner()).push(hash.to_owned());
    }
    let n = REPLACED.fetch_add(1, Relaxed) + 1;
    tracing::info!(hash, stage, bytes = bytes.len(), count = n, "shader replaced");
    CODE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(hash.to_owned(), Arc::new(bytes));
    true
}

/// Whether the folder has a replacement for shader `hash` of `stage`, accepted or not yet looked at.
pub(super) fn installed(hash: &str, stage: &str) -> bool {
    files().is_some_and(|f| f.contains_key(&(hash.to_owned(), stage.to_owned())))
}

/// Whether the replacement in use for shader `hash` picks structures from the view heap.
pub(crate) fn heap_structures(hash: &str) -> bool {
    HEAP.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|h| h == hash)
}

/// The accepted code of shader `hash`.
pub(crate) fn code(hash: &str) -> Option<Arc<Vec<u8>>> {
    files()?;
    CODE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(hash).cloned()
}

/// The periodic line; none with the switch off.
pub(crate) fn line() -> Option<String> {
    files()?;
    Some(format!(
        "shader replacements (VICTORY_SHADER_REPLACE): {} programs replaced, {} refused since the start",
        REPLACED.load(Relaxed),
        REFUSED.load(Relaxed)
    ))
}
