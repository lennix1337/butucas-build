//! `VICTORY_SHADER_REPLACE` (off by default, read once): programs of the title replaced by hand-written HLSL,
//! compiled, chosen by the shader's hash. After `shader_replace` of the CNF-Larp fork by recklessfish.
//!
//! `1` takes every group, otherwise a comma list of `water`, `compute`, `pixel` and `geometry` (vertex and mesh
//! programs). A folder of replacements holds
//! `<folder>/<group>/<hash>.<stage>.dxil` and its sidecar files. The HLSL is title-derived and stays outside the
//! repository, and so does what is compiled from it; `scripts/compile-replace-shaders.py` adapts it to our root
//! signature and compiles it. `victory replay <capture> --shaders <folder>/<group>` tries the same files on a
//! recorded frame.
//!
//! The executable holds them: built with `VICTORY_REPLACE_PACK_DIR` naming the folder (the absolute path of
//! `shaders-replace/out`), `build.rs` packs it into the program ([`pack`]); built without, the pack is empty and the
//! build warns. A developer's folder, `VICTORY_SHADER_REPLACE_DIR`, is read in place of the pack. No folder is
//! looked for otherwise. The log line says which set a run has: the pack's digest or the folder. An executable with
//! a pack holds compiled title-derived programs, adapted from GPL sources that are not distributed with it: it is for
//! the builder's own machine.
//!
//! Without the programs, host ray tracing needs the walks the translator reads (`VICTORY_RT_AUTO`, `crate::bvh::on`):
//! `rt_sites.toml` alone does not cover every walk, and a walk left as it is would read structures that nothing builds
//! once the host has taken the builds.
//! A pipeline's name in the library holds the bytes of its code, so another set does not serve old pipelines.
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
//! - the tables it reads by their user data dwords, and the entries of them (`.tables`, `tables_agree`), are the
//!   translation's;
//! - the translation's user data holds only the title's constants and tables, and covers the file's block.
//!
//! - the immediate samplers it declares (`.samplers` beside it, `samplers_agree`) are the translation's at the same
//!   registers: comparison or not, the console words or the kind of filter where the source says (a file of the `rt`
//!   group carries its own, `.interface`).
//!
//! Otherwise the translation stays, said once. A replaced program makes no store marks.
//!
//! With `VICTORY_ROOT_CBV=1` the translation reads constant buffers of tables through root views. A file of another
//! group than `rt` takes the title's whole user data (`title_user_data`: the translation leaves out the tables it no
//! longer reads). One with a `.rootviews` file beside it reads the promoted buffers through the same root views and
//! keeps the translation's ([`root_views`]; `VICTORY_REPLACE_ROOT_VIEWS=0` refuses such a file); one without reads
//! them through the view heap, so it has no promoted buffers and the caller makes its table plan again. Until 19/12
//! every file but the `rt` ones was refused there, and the `rt` ones ran with a plan that still left the promoted
//! slots out.
//!
//! The counter line is `shader replacements (VICTORY_SHADER_REPLACE)` ([`line`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use victory_shader::emit::sites::{self, RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS};
use victory_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_RT_MARKS, SLOT_STRIDES, StaticSampler, TABLE_CBV_SPACE, USER_DATA_SPACE,
    USER_MEMORY_BASE, USER_VIEW_ADDRESS, UserData,
};
use victory_shader::native::RootType;
use victory_shader::resource::TableRead;
use victory_shader::{Container, FourCC};

mod pack;
use pack::Files;

/// The programs the executable holds (`build.rs`, `VICTORY_REPLACE_PACK_DIR`); no bytes when it was built without.
const PACK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/replace_pack.bin"));
/// Which pack this executable holds, `none` without one. The log line carries it, so it lies in the executable's
/// bytes, where `scripts/capture/capture.sh` and `scripts/lab/lab.py` look for it before a run.
const PACK_MARK: &str = concat!("replacement pack ", env!("VICTORY_REPLACE_PACK"));

const GROUPS: [&str; 4] = ["water", "compute", "pixel", "geometry"];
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

/// Where a program's files are.
enum From {
    /// A developer's folder: the container's path, its sidecars beside it.
    Folder(PathBuf),
    /// The executable's pack, decoded when the program is asked for.
    Packed(pack::Packed<'static>),
}

struct Replacement {
    /// Whether it is of the ray-tracing group.
    rt: bool,
    from: From,
}

impl Replacement {
    /// The program's files, read or decoded now; `None` when the pack's stream is damaged.
    fn files(&self) -> Option<Files> {
        match &self.from {
            From::Folder(dxil) => Some(Files::beside(dxil)),
            From::Packed(packed) => packed.files(),
        }
    }
}

type Programs = HashMap<(String, String), Replacement>;

fn add(programs: &mut Programs, name: &str, group: &str, from: From) {
    if let Some((hash, stage)) = name.split_once('.') {
        programs.insert((hash.to_owned(), stage.to_owned()), Replacement { rt: group == RT_GROUP, from });
    }
}

/// The programs of `groups` in the folder `dir`.
fn in_folder(dir: &Path, groups: &[&str]) -> Programs {
    let mut programs = Programs::new();
    for group in groups {
        let Ok(entries) = std::fs::read_dir(dir.join(group)) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".dxil")) else {
                continue;
            };
            add(&mut programs, name, group, From::Folder(path.clone()));
        }
    }
    programs
}

/// The programs of `groups` in `pack`; a later group wins, as in a folder.
fn in_pack(pack: &'static [u8], groups: &[&str]) -> Programs {
    let mut programs = Programs::new();
    let Some(all) = pack::index(pack) else {
        println!("shader replacements: the executable's pack cannot be read; nothing is replaced");
        return programs;
    };
    let mut all: Vec<_> = all.into_iter().map(Some).collect();
    for group in groups {
        for packed in all.iter_mut().filter_map(|p| p.take_if(|p| p.group == *group)) {
            add(&mut programs, packed.name, group, From::Packed(packed));
        }
    }
    programs
}

/// The developer's folder read in place of the pack, when one is named.
fn developer_folder() -> Option<PathBuf> {
    std::env::var_os("VICTORY_SHADER_REPLACE_DIR").filter(|d| !d.is_empty()).map(PathBuf::from)
}

/// The compute programs of the `rt` group this run can use, by hash, as far as their files say before the
/// title's shaders are seen: what [`accept`] also asks of the translation is refused there
/// (`crate::bvh::refused`). Reads them all; once, before the title starts.
pub(crate) fn rt_programs() -> Vec<u64> {
    let programs = match developer_folder() {
        Some(dir) => in_folder(&dir, &[RT_GROUP]),
        None => in_pack(PACK, &[RT_GROUP]),
    };
    // (those `VICTORY_RT_PACK` leaves out cover nothing)
    let pack = std::env::var("VICTORY_RT_PACK").unwrap_or_default();
    programs
        .iter()
        .filter(|((hash, _), _)| rt_taken(&pack, hash))
        .filter(|((_, stage), replacement)| stage == "compute" && replacement.files().is_some_and(loads))
        .filter_map(|((hash, _), _)| u64::from_str_radix(hash, 16).ok())
        .collect()
}

/// Whether a ray-tracing program's files are all there and ask for nothing this run does not have.
fn loads(mut files: Files) -> bool {
    let dwords = files.text("dwords").is_some_and(|t| t.trim().parse::<u32>().is_ok());
    let sidecars = files.text("userdata").is_some() && files.text("views").is_some();
    let Some(bound) = files.take("dxil").and_then(|bytes| bindings(&bytes)) else { return false };
    let marks = bound.iter().any(|b| b.kind == 7 && b.space == ROOT_CBV_SPACE && b.lower == u32::from(SLOT_RT_MARKS));
    dwords && sidecars && (!marks || crate::marks::loaded())
}

/// The id of this executable's pack and translator, for what a run keeps about them; none with a
/// developer's folder, whose files change under one executable.
pub(crate) fn pack_identity() -> Option<String> {
    // (the source hash in hex, then the build's two flags)
    let translator = victory_shader::emit::build_identity();
    let translator = String::from_utf8_lossy(&translator[..16.min(translator.len())]);
    developer_folder().is_none().then(|| format!("{}-{translator}", env!("VICTORY_REPLACE_PACK")))
}

/// The usable programs by (hash, stage), listed once; `None` when the switch is off or nothing is there.
fn programs() -> Option<&'static Programs> {
    static PROGRAMS: OnceLock<Option<Programs>> = OnceLock::new();
    PROGRAMS
        .get_or_init(|| {
            let asked = std::env::var("VICTORY_SHADER_REPLACE").unwrap_or_default();
            let asked = asked.trim();
            let asked = if asked == "0" { "" } else { asked };
            let rt = sites::enabled();
            if asked.is_empty() && !rt {
                return None;
            }
            let groups: Vec<&str> = GROUPS
                .into_iter()
                .filter(|g| asked == "1" || asked.split(',').any(|a| a.trim() == *g))
                .chain(rt.then_some(RT_GROUP))
                .collect();
            let (programs, from) = match developer_folder() {
                Some(dir) => (in_folder(&dir, &groups), dir.display().to_string()),
                None if PACK.is_empty() => {
                    // (`holds no replacement programs` is what the capture scripts look for in a log)
                    println!(
                        "shader replacements: this executable holds no replacement programs ({PACK_MARK}, built \
                         without VICTORY_REPLACE_PACK_DIR); the programs asked for are translated instead"
                    );
                    return None;
                }
                None => (in_pack(PACK, &groups), format!("the executable ({PACK_MARK})")),
            };
            // `VICTORY_RT_PACK`: which of the `rt` group is taken. Unset or `1`: all of it, as
            // before; `0`: none; a comma list of hashes: those programs stay ours, translated
            // from their console code (`VICTORY_RT_AUTO`, the sites table).
            let pack = std::env::var("VICTORY_RT_PACK").unwrap_or_default();
            let mut programs = programs;
            programs.retain(|key, replacement| !replacement.rt || rt_taken(&pack, &key.0));
            println!(
                "shader replacements (VICTORY_SHADER_REPLACE={asked}, ray tracing {rt}): installed {} programs from {from}",
                programs.len()
            );
            (!programs.is_empty()).then_some(programs)
        })
        .as_ref()
}

/// Whether `VICTORY_RT_PACK` as `set` takes the ray-tracing replacement of `hash`.
fn rt_taken(set: &str, hash: &str) -> bool {
    match set.trim() {
        "" | "1" => true,
        "0" => false,
        ours => !ours.split(',').any(|h| h.trim().trim_start_matches("0x").eq_ignore_ascii_case(hash)),
    }
}

/// Whether there is a replacement for shader `hash`, of any stage.
pub(crate) fn covers(hash: &str) -> bool {
    programs().is_some_and(|p| p.keys().any(|key| key.0 == hash))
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

/// What the ray-tracing replacement of `files` binds, put on the translation `host`:
/// - `.userdata`: the user data as the code reads it, one dword a line, `<dword> <root parameter> <kind>
///   <table dword>` with kind `constants`, `table`, `memory`, `address-low`, `address-high` or `structure<k>`.
///   A dword it does not name reads 0;
/// - `.views`: `<k> <root parameter> <dword> [positions]`, the structure view bound at `t<SLOT_RTAS + k>`
///   (and its instance array at `u<SLOT_INSTANCES + k>`, with the pool and the counters), and a line
///   `heap` for a program that picks structures from the view heap;
/// - `.interface`, where there is one: its `sampler <n> <w0> <w1> <w2> <w3>` lines (hex), the immediate samplers.
///
/// Returns whether it has the `heap` line.
fn rt_interface(host: &mut HostShader, files: &Files, bound: &[Binding], dwords: u32) -> Result<bool, String> {
    let lines = |extension: &str| -> Option<Vec<Vec<String>>> {
        let text = files.text(extension)?;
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

/// Whether the tables a file reads by their user data dwords are there in the translation: a `.tables` line is
/// `<root parameter> <dword> <entry> ..`, written by the compile script for a source whose views the fork bound
/// natively. The container binds nothing by those, so a dword that held something else would be read as a table's
/// place, and an entry the translation's code does not read may hold no descriptor. The reason, or none.
fn tables_agree(host: &HostShader, files: &Files) -> Option<String> {
    for line in files.text("tables")?.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(w) = line.split_whitespace().map(str::parse).collect::<Result<Vec<u32>, _>>() else {
            return Some(format!("a .tables line '{line}'"));
        };
        let [root, dword, ref entries @ ..] = w[..] else { return Some(format!("a .tables line '{line}'")) };
        let there = |u: &UserData| u.index == dword && u32::from(u.slot) == root && matches!(u.root, RootType::Table);
        if !host.user_data.iter().any(there) {
            return Some(format!("it reads the table of root parameter {root} at user data dword {dword}, which is not there"));
        }
        let read = |&e: &u32| {
            let holds = |r: &TableRead| u32::from(r.table_slot) == root && e >= r.first && e - r.first < r.count;
            // (an entry read through a root view: eight dwords of the table each)
            let viewed = |v: &(u8, u32, u32)| u32::from(v.0) == root && v.1 / 8 == e;
            host.table_reads.iter().any(holds) || host.table_cbvs.iter().any(viewed)
        };
        if let Some(e) = entries.iter().find(|e| !read(e)) {
            return Some(format!("it reads entry {e} of the table of root parameter {root}, which the translation does not"));
        }
    }
    None
}

/// Whether the immediate samplers a file declares are the ones the translation has at the same registers, from the
/// `.samplers` file the compile script writes beside the container (not for the `rt` group, whose `.interface` gives
/// the samplers and replaces the translation's). A line is `<n> compare|plain [words <w0> <w1> <w2> <w3>]
/// [point|linear|trilinear]`: the register, whether the file samples it with a comparison, and, where its source says
/// so, the console words (hex) or what kind of filter it is. The files bind by register and `declared` only counts
/// them, so a translation that numbers its samplers in another order (or compares at another one) would sample
/// the wrong filter, address mode or a non-comparison sampler as a comparison one. A file that binds a sampler
/// register with no such line is refused. The reason, or none.
fn samplers_agree(host: &HostShader, files: &Files, bound: &[Binding]) -> Option<String> {
    let text = files.text("samplers");
    let samplers = bound.iter().any(|b| b.kind == 1);
    let Some(text) = text else {
        return samplers.then(|| "it binds samplers and has no .samplers file beside it".to_owned());
    };
    let listed = |r: u32| text.lines().any(|l| l.split_whitespace().next().and_then(|n| n.parse().ok()) == Some(r));
    let mut bound = bound.iter().filter(|b| b.kind == 1).flat_map(|b| b.lower..=b.upper);
    if let Some(r) = bound.find(|&r| !listed(r)) {
        return Some(format!("sampler s{r}: no line of the .samplers file says what it is"));
    }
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

/// Gives `host` the root views the file reads its table constants through, or none. A `.rootviews` line is
/// `<root parameter> <dword of the table> <user data dword of the table>`, written by the compile script from the
/// translation's `.iface`, in the order of the container's registers `t0..` in [`TABLE_CBV_SPACE`]. They must be the
/// translation's promoted buffers, all of them: the table plan stays the translation's. The order is the file's, which
/// the root signature made from `host` follows (a recording's is the translation's of then, `victory replay`). The
/// furthest byte read (`end`) stays the translation's: the file is a lift of the same console program.
fn root_views(host: &mut HostShader, files: &Files) -> Result<(), String> {
    static ON: OnceLock<bool> = OnceLock::new();
    let Some(text) = files.text("rootviews") else {
        host.table_cbvs.clear();
        return Ok(());
    };
    if !*ON.get_or_init(|| std::env::var("VICTORY_REPLACE_ROOT_VIEWS").ok().is_none_or(|v| v.trim() != "0")) {
        return Err("it reads root views and VICTORY_REPLACE_ROOT_VIEWS is 0".into());
    }
    let mut promoted = std::mem::take(&mut host.table_cbvs);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let w: Vec<u32> = line.split_whitespace().filter_map(|w| w.parse().ok()).collect();
        let [slot, offset, dword] = w[..] else { return Err(format!("a .rootviews line '{line}'")) };
        let there = |u: &UserData| u.index == dword && u32::from(u.slot) == slot && matches!(u.root, RootType::Table);
        if !host.user_data.iter().any(there) {
            return Err(format!("the table of root parameter {slot} is not at user data dword {dword}"));
        }
        let Some(at) = promoted.iter().position(|v| u32::from(v.0) == slot && v.1 == offset) else {
            return Err(format!("the translation has no root view of dword {offset} of the table of root parameter {slot}"));
        };
        host.table_cbvs.push(promoted.remove(at));
    }
    if !promoted.is_empty() {
        return Err(format!("the translation has {} root views more than the file declares", promoted.len()));
    }
    // (the caps the translator promotes by, over the user data the file's program takes, which may be larger)
    let views = host.root_cbvs.len() + host.root_srvs.len() + host.root_uavs.len() + host.table_cbvs.len();
    let words = host.user_data_dwords() as usize + 2 * views + usize::from(!host.samplers.is_empty());
    let cap = if host.stage == victory_shader::HwStage::Cs { 60 } else { 28 };
    if words > cap {
        return Err(format!("its root signature would take {words} dwords, {cap} is the most"));
    }
    Ok(())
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
            4 => root(&host.root_srvs) || (b.space == TABLE_CBV_SPACE && (r as usize) < host.table_cbvs.len()),
            7 => root(&host.root_uavs),
            _ => false,
        }
    })
}

/// Why `bytes`, the container of `files`, cannot stand for the translation `host`.
fn unfit(host: &HostShader, files: &Files, bytes: &[u8], dwords: u32, rt: bool) -> Option<String> {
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
    if rt { None } else { tables_agree(host, files).or_else(|| samplers_agree(host, files, &bound)) }
}

/// Takes the replacement of shader `hash`, translated as `host`, if there is one that fits it.
/// Whether it did; `host` is then what the replacement binds, and the table plan is to be made again.
/// `console` gives the console programs of the container. On the thread that translates, once per shader.
pub(crate) fn accept(
    hash: &str,
    stage: &str,
    host: &mut HostShader,
    console: impl FnOnce() -> Option<Vec<victory_shader::NativeProgram>>,
) -> bool {
    let Some(replacement) = programs().and_then(|p| p.get(&(hash.to_owned(), stage.to_owned()))) else { return false };
    let rt = replacement.rt;
    let read = replacement.files();
    // The user data block the file declares, in dwords: the compile script writes it beside the container.
    let dwords = read.as_ref().and_then(|f| f.text("dwords")?.trim().parse().ok());
    let mut with = host.clone();
    let promoted = !rt && victory_shader::emit::root_cbv();
    if promoted {
        use victory_shader::HwStage;
        let main = |p: &victory_shader::NativeProgram| {
            matches!(p.stage, HwStage::Vs | HwStage::Gs | HwStage::Ps | HwStage::Ms | HwStage::Cs)
        };
        if let Some(program) = console().and_then(|all| all.into_iter().find(main)) {
            with.user_data = victory_shader::emit::title_user_data(&program);
        }
    }
    let mut heap = false;
    let mut code = None;
    // A file reads the title's root SRVs at their addresses: without the translation's words for them
    // (`VICTORY_GEOMETRY_VIEW`) the host binds a view at each address, as with the switch off.
    let srvs = &with.root_srvs;
    let bias = RootType::Other(victory_shader::emit::USER_VIEW_BIAS);
    with.user_data.retain(|u| !(u.root == bias && srvs.contains(&u.slot)));
    let why = match (read, dwords) {
        (None, _) => Some("unreadable: the executable's pack is damaged".into()),
        (_, None) => Some("no .dwords file beside it".into()),
        (Some(mut files), Some(dwords)) => match files.take("dxil") {
            None => Some("unreadable: its container".into()),
            Some(bytes) => {
                let why = match rt
                    .then(|| rt_interface(&mut with, &files, &bindings(&bytes).unwrap_or_default(), dwords))
                    .transpose()
                {
                    Err(why) => Some(why),
                    Ok(picks) => {
                        heap = picks == Some(true);
                        let views = if promoted { root_views(&mut with, &files) } else { Ok(()) };
                        views.err().or_else(|| unfit(&with, &files, &bytes, dwords, rt))
                    }
                };
                code = Some(bytes);
                why
            }
        },
    };
    if let Some(why) = why {
        REFUSED.fetch_add(1, Relaxed);
        println!("shader replacement of {stage} {hash} refused: {why}; the translation is used");
        if rt {
            crate::bvh::refused(hash, &why);
        }
        return false;
    }
    let Some(bytes) = code else { return false };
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

/// Whether there is a replacement for shader `hash` of `stage`, accepted or not yet looked at.
pub(super) fn installed(hash: &str, stage: &str) -> bool {
    programs().is_some_and(|f| f.contains_key(&(hash.to_owned(), stage.to_owned())))
}

/// Whether the replacement in use for shader `hash` picks structures from the view heap.
pub(crate) fn heap_structures(hash: &str) -> bool {
    HEAP.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|h| h == hash)
}

/// The accepted code of shader `hash`.
pub(crate) fn code(hash: &str) -> Option<Arc<Vec<u8>>> {
    programs()?;
    CODE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(hash).cloned()
}

/// The periodic line; none with the switch off.
pub(crate) fn line() -> Option<String> {
    programs()?;
    Some(format!(
        "shader replacements (VICTORY_SHADER_REPLACE): {} programs replaced, {} refused since the start",
        REPLACED.load(Relaxed),
        REFUSED.load(Relaxed)
    ))
}

/// The proof of a walking program's translation against its replacement, on the card (run by hand).
#[cfg(all(test, windows))]
mod proof;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_pack_is_as_no_folder() {
        let groups = ["water", "compute", "pixel", RT_GROUP];
        let dir = tempfile::tempdir().unwrap();
        assert!(in_pack(&[], &groups).is_empty());
        assert!(in_folder(&dir.path().join("not-there"), &groups).is_empty());
    }

    #[test]
    fn a_packed_program_is_listed_by_hash_and_stage_of_the_groups_asked() {
        let source = |group, name: &str| pack::Source {
            group,
            name: name.into(),
            files: Files(vec![("dxil", group.as_bytes().to_vec()), ("dwords", b"1".to_vec())]),
        };
        let pack = Vec::leak(pack::write(&[source("water", "aaaa.compute"), source("rt", "bbbb.compute")]));
        let programs = in_pack(pack, &[RT_GROUP]);
        assert_eq!(programs.len(), 1);
        let one = &programs[&("bbbb".to_owned(), "compute".to_owned())];
        assert!(one.rt);
        assert_eq!(one.files().unwrap().get("dxil"), Some(&b"rt"[..]));
        assert_eq!(in_pack(pack, &["water", RT_GROUP]).len(), 2);
    }

    /// The executable's pack against the folder it was made from: `VICTORY_REPLACE_PACK_DIR=<folder>` at the build
    /// and at the run of `cargo test -p victory-gpu -- --ignored the_pack_holds_the_folder`.
    #[test]
    #[ignore = "needs the folder of replacements (VICTORY_REPLACE_PACK_DIR)"]
    fn the_pack_holds_the_folder_byte_for_byte() {
        let Some(dir) = std::env::var_os("VICTORY_REPLACE_PACK_DIR").map(PathBuf::from) else {
            println!("skipped: VICTORY_REPLACE_PACK_DIR is not set");
            return;
        };
        let packed = pack::index(PACK).expect("the pack reads");
        let mut held = std::collections::BTreeMap::new();
        for program in &packed {
            for (extension, bytes) in program.files().expect("a program decodes").0 {
                assert!(held.insert(format!("{}/{}.{extension}", program.group, program.name), bytes).is_none());
            }
        }
        // the folder listed on its own, not by the packer's reader
        let mut there = 0;
        for group in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
            for file in std::fs::read_dir(group.path()).unwrap().map(Result::unwrap) {
                let key = format!("{}/{}", group.file_name().to_string_lossy(), file.file_name().to_string_lossy());
                let bytes = std::fs::read(file.path()).unwrap();
                assert!(held.get(&key) == Some(&bytes), "{key} is not in the pack as it is in the folder");
                there += 1;
            }
        }
        assert_eq!(there, held.len(), "the pack holds files the folder does not");
        println!("{} programs, {there} files, pack {} bytes", packed.len(), PACK.len());
    }

    #[test]
    fn the_rt_pack_switch_takes_all_none_or_all_but_a_list() {
        assert!(rt_taken("", "aaaa") && rt_taken("1", "aaaa"));
        assert!(!rt_taken("0", "aaaa"));
        assert!(!rt_taken("bbbb, 0xAAAA", "aaaa"));
        assert!(rt_taken("bbbb", "aaaa"));
    }
}
