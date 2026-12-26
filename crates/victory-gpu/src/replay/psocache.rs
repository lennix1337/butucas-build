//! The replay's host pipelines kept on disk, for every executable and every process (docs/replay.md).
//!
//! Why the replay keeps its own: the driver keeps its cache of compiled programs by the executable's path. Measured
//! 22/12/2026 on the RTX 4070 SUPER, forty compute programs: the same executable again 13 ms; the file's bytes changed
//! at the same path 8 ms; another name or another folder 1,640 to 1,980 ms, compiled anew. Every worktree's build is
//! such a path. A pipeline library holds the compiled code itself (some 25 KB for each of those) and loads in a process
//! of any path, also with the maker's caches gone, at 4 ms each. The frame's 1,425 pipelines: 226 s compiled at a new
//! path, 9 to 18 s from here; under a second at the path they were last loaded at (`scripts/lab/runner.py`).
//!
//! The files: `<root>/<card>-<driver>/<time>-<process>-<n>.lib`, a pipeline library, and `.names`, the names in it, 16
//! bytes each. A pair is written once, by the process that compiled what is in it, under a name of its own: any number
//! of processes read and write at once with no lock. The `.names` file comes last and is what publishes the pair; its
//! time is renewed when a process loads from the pair, and the pairs unused longest go first once all of them pass
//! [`CAP`].
//!
//! A pipeline's name is the digest of all its description holds (every subobject, the root signature's bytes, the
//! digest of each stage's DXIL) and, for a root signature with static samplers, of the places those samplers have in
//! the driver's table: the driver writes the places into the compiled code, and a pipeline loaded where they differ
//! samples with other filters (`pipeline::library::with_static_samplers`). The places follow the order in which this
//! process first made each sampler.
//!
//! `VICTORY_REPLAY_PSOCACHE=0`: none, every pipeline is left to the driver. `=<folder>`: kept there. Without it
//! `<lab>\psocache`, the lab being `VICTORY_LAB_DIR` or `D:\VIctory-data\lab` where that is there (as
//! `scripts/lab/frame.py` has it), else `%LOCALAPPDATA%\victory\psocache`. Never used under the debug layer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIDevice, IDXGIFactory4};
use windows::core::{HSTRING, Interface, PCWSTR, Result};

use super::wire::Part;
use crate::pipeline::library::{Mapped, same_name, write_atomically};

/// Bytes of pairs kept, all cards and drivers together. A recorded frame's 1,425 pipelines are 147 MB.
const CAP: u64 = 1 << 30;
/// A file with no partner (a process died between the two writes, or one could not be deleted while mapped) goes
/// once it is this old: younger, it may be a pair being written.
const ORPHAN: Duration = Duration::from_secs(3600);

type Name = [u8; 16];
/// A static sampler as the driver's table tells them apart: all but where it is bound.
type Sampler = [u32; 11];

/// The places `samplers` have in the order of first creation, `seen` holding that order.
fn places(seen: &mut Vec<Sampler>, samplers: &[Sampler]) -> Vec<u32> {
    samplers
        .iter()
        .map(|s| {
            seen.iter().position(|k| k == s).unwrap_or_else(|| {
                seen.push(*s);
                seen.len() - 1
            }) as u32
        })
        .collect()
}

/// What a root signature puts into a pipeline's name.
fn root_digest(blob: &[u8], places: &[u32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&(blob.len() as u64).to_le_bytes());
    h.update(blob);
    for p in places {
        h.update(&p.to_le_bytes());
    }
    *h.finalize().as_bytes()
}

/// A pipeline's name: all of its description. `root` gives a root signature's [`root_digest`], `code` the digest
/// of the DXIL a stage is made with. `None`: one of the two is not known, and the pipeline is not kept.
pub(super) fn name(parts: &[Part], root: impl Fn(u32) -> Option<[u8; 32]>, code: impl Fn(u32) -> Option<[u8; 32]>) -> Option<Name> {
    fn bytes(h: &mut blake3::Hasher, b: &[u8]) {
        h.update(&(b.len() as u64).to_le_bytes());
        h.update(b);
    }
    let mut h = blake3::Hasher::new();
    h.update(b"victory replay pipeline 1");
    for part in parts {
        match part {
            Part::Root { root: 0 } => {
                h.update(&[0]);
            }
            Part::Root { root: id } => {
                h.update(&[1]);
                h.update(&root(*id)?);
            }
            Part::Code { kind, blob } => {
                h.update(&[2]);
                h.update(&kind.to_le_bytes());
                h.update(&code(*blob)?);
            }
            Part::Plain { kind, data } => {
                h.update(&[3]);
                h.update(&kind.to_le_bytes());
                bytes(&mut h, &data.0);
            }
            Part::Layout { elements } => {
                h.update(&[4]);
                h.update(&(elements.len() as u64).to_le_bytes());
                for (semantic, rest) in elements {
                    bytes(&mut h, semantic.as_bytes());
                    for w in rest {
                        h.update(&w.to_le_bytes());
                    }
                }
            }
        }
    }
    let mut out = [0; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    Some(out)
}

/// The static samplers a serialized root signature declares.
fn static_samplers(blob: &[u8]) -> Option<Vec<Sampler>> {
    // SAFETY: the deserializer reads the blob and owns the description it returns until it is dropped, after the
    // samplers are copied out. No device is made.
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
        let desc = d.GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_2).ok()?;
        let desc = &desc.as_ref()?.Anonymous.Desc_1_2;
        let n = desc.NumStaticSamplers as usize;
        let all = if n == 0 { &[] } else { std::slice::from_raw_parts(desc.pStaticSamplers, n) };
        Some(
            all.iter()
                .map(|s| {
                    [
                        s.Filter.0 as u32, s.AddressU.0 as u32, s.AddressV.0 as u32, s.AddressW.0 as u32,
                        s.MipLODBias.to_bits(), s.MaxAnisotropy, s.ComparisonFunc.0 as u32, s.BorderColor.0 as u32,
                        s.MinLOD.to_bits(), s.MaxLOD.to_bits(), s.Flags.0 as u32,
                    ]
                })
                .collect(),
        )
    }
}

/// The folder of one card and driver under the root.
fn card(device: &ID3D12Device) -> Option<String> {
    // SAFETY: plain queries on a live device and a factory of our own.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()?;
        let d = adapter.GetDesc1().ok()?;
        let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok()?;
        Some(format!("{:04x}-{:04x}-{:08x}-{:02x}-{driver:016x}", d.VendorId, d.DeviceId, d.SubSysId, d.Revision))
    }
}

fn root_folder() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("VICTORY_REPLAY_PSOCACHE") {
        return (v != "0" && !v.is_empty()).then(|| PathBuf::from(v));
    }
    let lab = std::env::var_os("VICTORY_LAB_DIR").map(PathBuf::from).or_else(|| {
        let usual = PathBuf::from(r"D:\VIctory-data\lab");
        usual.is_dir().then_some(usual)
    });
    lab.map(|l| l.join("psocache"))
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("victory").join("psocache")))
}

/// A library and the bytes it was made from, which it points into.
struct Library {
    library: ID3D12PipelineLibrary1,
    _bytes: Option<Mapped>,
}

/// One pair on disk (or one this process made), opened at its first hit.
struct File {
    path: PathBuf,
    opened: OnceLock<Option<Library>>,
}

/// What this process has compiled and not yet written.
type New = Mutex<Vec<(Name, ID3D12PipelineState)>>;

pub(super) struct PsoCache {
    root: PathBuf,
    dir: PathBuf,
    device: ID3D12Device1,
    files: Vec<File>,
    /// Which of `files` holds a name.
    held: HashMap<Name, usize>,
    new: New,
    /// [`root_digest`] by the capture's root signature number.
    roots: HashMap<u32, [u8; 32]>,
    samplers: Vec<Sampler>,
    pub(super) loaded: AtomicUsize,
    pub(super) made: AtomicUsize,
    /// Set when a file would not open: said once.
    refused: AtomicBool,
}

impl PsoCache {
    /// `None`: switched off, or there is no place to keep anything.
    pub(super) fn open(device: &ID3D12Device) -> Option<PsoCache> {
        let root = root_folder()?;
        let dir = root.join(card(device)?);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(error = %e, folder = %dir.display(), id = "E-GPU-REPLAY-PSOCACHE-FOLDER", "no pipeline cache");
            return None;
        }
        let device: ID3D12Device1 = device.cast().ok()?;
        let mut cache = PsoCache {
            root,
            dir,
            new: New::default(),
            device,
            files: Vec::new(),
            held: HashMap::new(),
            roots: HashMap::new(),
            samplers: Vec::new(),
            loaded: AtomicUsize::new(0),
            made: AtomicUsize::new(0),
            refused: AtomicBool::new(false),
        };
        cache.refresh();
        Some(cache)
    }

    /// Takes in the pairs written since, by any process: a resident replay lives on while another compiles for it
    /// (`--warm`).
    pub(super) fn refresh(&mut self) {
        let known: std::collections::HashSet<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let library = path.with_extension("lib");
            if path.extension().is_none_or(|x| x != "names") || known.contains(&library) {
                continue;
            }
            let Ok(names) = std::fs::read(&path) else { continue };
            self.add(library, names.as_chunks::<16>().0);
        }
    }

    /// A pair on disk, opened at its first hit.
    fn add(&mut self, library: PathBuf, names: &[Name]) {
        for name in names {
            self.held.insert(*name, self.files.len());
        }
        self.files.push(File { path: library, opened: OnceLock::new() });
    }

    /// Takes note of a root signature, in the order they are made.
    pub(super) fn root(&mut self, id: u32, blob: &[u8]) {
        if let Some(samplers) = static_samplers(blob) {
            let places = places(&mut self.samplers, &samplers);
            self.roots.insert(id, root_digest(blob, &places));
        }
    }

    pub(super) fn name(&self, parts: &[Part], code: impl Fn(u32) -> Option<[u8; 32]>) -> Option<Name> {
        name(parts, |id| self.roots.get(&id).copied(), code)
    }

    fn file<'a>(&self, file: &'a File) -> Option<&'a Library> {
        let library = |f: &File| {
            let bytes = Mapped::open_immutable(&f.path)?;
            // SAFETY: the bytes live beside the library.
            let library = unsafe { self.device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(bytes.bytes()) };
            let library = match library.and_then(|l| l.cast::<ID3D12PipelineLibrary1>()) {
                Ok(library) => library,
                Err(e) => {
                    if !self.refused.swap(true, Ordering::Relaxed) {
                        tracing::warn!(error = %e, file = %f.path.display(), id = "E-GPU-REPLAY-PSOCACHE-REFUSED", "a kept pipeline library was refused");
                    }
                    return None;
                }
            };
            // Used: the last to go.
            if let Ok(names) = std::fs::File::options().write(true).open(f.path.with_extension("names")) {
                let _ = names.set_modified(SystemTime::now());
            }
            Some(Library { library, _bytes: Some(bytes) })
        };
        file.opened.get_or_init(|| library(file)).as_ref()
    }

    /// The pipeline `desc` describes: loaded if it is kept, else made by `create` and kept.
    pub(super) fn pipeline(
        &self,
        name: Name,
        desc: &D3D12_PIPELINE_STATE_STREAM_DESC,
        create: impl FnOnce() -> Result<ID3D12PipelineState>,
    ) -> Result<ID3D12PipelineState> {
        let text = text(&name);
        let wide = HSTRING::from(text.as_str());
        if let Some(found) = self.held.get(&name).and_then(|&at| self.file(&self.files[at])) {
            // (Two loads of one name are the one thing a library does not take at once.)
            let _one = same_name(&text);
            // SAFETY: a description of live data, as for its creation. One that is not the stored one is refused.
            let loaded: Result<ID3D12PipelineState> = unsafe { found.library.LoadPipeline(PCWSTR(wide.as_ptr()), desc) };
            if let Ok(pso) = loaded {
                self.loaded.fetch_add(1, Ordering::Relaxed);
                return Ok(pso);
            }
        }
        let pso = create()?;
        self.made.fetch_add(1, Ordering::Relaxed);
        self.new.lock().unwrap_or_else(|e| e.into_inner()).push((name, pso.clone()));
        Ok(pso)
    }

    /// Writes what was compiled since the last call, and makes room. No pipeline is being made meanwhile. Called once
    /// the driver has compiled them again, better: the library takes the code a pipeline has when it is stored.
    ///
    /// The library stored into is not kept: it holds its pipelines, which a resident replay must be able to let go.
    pub(super) fn flush(&mut self) {
        let new = std::mem::take(&mut *self.new.lock().unwrap_or_else(|e| e.into_inner()));
        if new.is_empty() {
            return;
        }
        // SAFETY: a library of no bytes.
        let library: Result<ID3D12PipelineLibrary1> = unsafe { self.device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(&[]) }.and_then(|l| l.cast());
        let Ok(library) = library else { return };
        let mut names = Vec::new();
        for (name, pso) in &new {
            let wide = HSTRING::from(text(name));
            // SAFETY: a live pipeline; a name stored before is refused, which leaves the library as it was.
            if unsafe { library.StorePipeline(PCWSTR(wide.as_ptr()), pso) }.is_ok() {
                names.push(*name);
            }
        }
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
        let path = self.dir.join(format!("{at}-{}-{}.lib", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
        // SAFETY: the buffer is of the size the library asks for, and nothing stores into it now.
        let bytes = unsafe {
            let mut bytes = vec![0u8; library.GetSerializedSize()];
            library.Serialize(&mut bytes).map(|()| bytes)
        };
        let written = bytes.map_err(std::io::Error::other).and_then(|bytes| {
            write_atomically(&path, &bytes, false)?;
            write_atomically(&path.with_extension("names"), names.as_flattened(), false)
        });
        if let Err(e) = written {
            tracing::warn!(error = %e, id = "E-GPU-REPLAY-PSOCACHE-WRITE", "compiled pipelines were not kept");
            return;
        }
        self.add(path, &names);
        let ours: Vec<&Path> = self.files.iter().filter(|f| f.opened.get().is_some()).map(|f| f.path.as_path()).chain(self.files.last().map(|f| f.path.as_path())).collect();
        trim(&self.root, CAP, &ours);
    }
}

/// A name as the libraries take it.
fn text(name: &Name) -> String {
    name.iter().map(|b| format!("{b:02x}")).collect()
}

/// Which pairs go: those unused longest, until the rest fit in `cap`. A pair this process uses stays.
/// `pairs`: age, bytes, in use.
fn evicted(pairs: &[(Duration, u64, bool)], cap: u64) -> Vec<usize> {
    let mut held: u64 = pairs.iter().map(|p| p.1).sum();
    let mut oldest: Vec<usize> = (0..pairs.len()).filter(|&i| !pairs[i].2).collect();
    oldest.sort_by_key(|&i| std::cmp::Reverse(pairs[i].0));
    oldest
        .into_iter()
        .take_while(|&i| {
            let over = held > cap;
            held -= pairs[i].1;
            over
        })
        .collect()
}

/// Keeps the pairs under `root` within `cap`, and takes away what has lost its partner.
fn trim(root: &Path, cap: u64, ours: &[&Path]) {
    let age = |m: &std::fs::Metadata| m.modified().ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
    let (mut pairs, mut paths) = (Vec::new(), Vec::new());
    for dir in std::fs::read_dir(root).into_iter().flatten().flatten() {
        for entry in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(about) = entry.metadata() else { continue };
            let extension = path.extension().and_then(|x| x.to_str()).unwrap_or_default();
            match extension {
                "lib" if !path.with_extension("names").exists() => {
                    if age(&about) > ORPHAN {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                "names" => {
                    let lib = path.with_extension("lib");
                    match std::fs::metadata(&lib) {
                        Ok(l) => {
                            pairs.push((age(&about), about.len() + l.len(), ours.contains(&lib.as_path())));
                            paths.push(path);
                        }
                        Err(_) if age(&about) > ORPHAN => drop(std::fs::remove_file(&path)),
                        Err(_) => {}
                    }
                }
                x if x.starts_with("tmp-") && age(&about) > ORPHAN => drop(std::fs::remove_file(&path)),
                _ => {}
            }
        }
    }
    for i in evicted(&pairs, cap) {
        // (The names first: nobody takes up a pair that is going. A library another process has mapped stays
        // until a later trim finds it alone.)
        if std::fs::remove_file(&paths[i]).is_ok() {
            let _ = std::fs::remove_file(paths[i].with_extension("lib"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::Blob;
    use super::*;

    #[test]
    fn the_name_holds_all_the_description_does() {
        let parts = |plain: u8, kind: i32| {
            vec![
                Part::Root { root: 3 },
                Part::Code { kind, blob: 0 },
                Part::Plain { kind: 9, data: Blob(vec![plain]) },
                Part::Layout { elements: vec![("A".into(), [0; 6])] },
            ]
        };
        let of = |p: &[Part], root: u8, code: u8| name(p, |_| Some([root; 32]), |_| Some([code; 32])).unwrap();
        let base = of(&parts(1, 6), 1, 1);
        assert_eq!(base, of(&parts(1, 6), 1, 1));
        // The numbers a capture gives root signatures and shaders are not part of it: their contents are.
        let mut renumbered = parts(1, 6);
        renumbered[0] = Part::Root { root: 8 };
        renumbered[1] = Part::Code { kind: 6, blob: 5 };
        assert_eq!(base, of(&renumbered, 1, 1));
        for other in [of(&parts(2, 6), 1, 1), of(&parts(1, 1), 1, 1), of(&parts(1, 6), 2, 1), of(&parts(1, 6), 1, 2), of(&parts(1, 6)[..3], 1, 1)] {
            assert_ne!(base, other);
        }
        assert!(name(&parts(1, 6), |_| None, |_| Some([0; 32])).is_none());
        assert!(name(&parts(1, 6), |_| Some([0; 32]), |_| None).is_none());
    }

    #[test]
    fn static_samplers_are_named_by_their_places() {
        let (a, b, c) = ([1; 11], [2; 11], [3; 11]);
        let mut seen = Vec::new();
        assert_eq!(places(&mut seen, &[a, b]), [0, 1]);
        assert_eq!(places(&mut seen, &[b, c, a]), [1, 2, 0]);
        // Another order of creation: the same root signature has another digest.
        let mut other = Vec::new();
        places(&mut other, &[c]);
        assert_eq!(places(&mut other, &[a, b]), [1, 2]);
        assert_ne!(root_digest(b"root", &[0, 1]), root_digest(b"root", &[1, 2]));
        assert_eq!(root_digest(b"root", &[0, 1]), root_digest(b"root", &[0, 1]));
    }

    #[test]
    fn the_pairs_unused_longest_go_first() {
        let day = |d: u64| Duration::from_secs(d * 86_400);
        let pairs = [(day(1), 40, false), (day(9), 40, false), (day(5), 40, false), (day(30), 40, true)];
        assert!(evicted(&pairs, 160).is_empty());
        assert_eq!(evicted(&pairs, 120), [1]);
        assert_eq!(evicted(&pairs, 80), [1, 2]);
        // The pair in use stays however old, and however small the cap.
        assert_eq!(evicted(&pairs, 0), [1, 2, 0]);
    }
}
