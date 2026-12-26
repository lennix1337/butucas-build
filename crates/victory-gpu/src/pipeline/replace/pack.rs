//! The replacement programs as the executable holds them (`replace.rs`). The build script (`build.rs`) writes them
//! from the folder `VICTORY_REPLACE_PACK_DIR` names and the run reads them, so this file is compiled into both and
//! uses nothing but `std` and `zlib_rs`.
//!
//! Each program is a stream of its own: asking for one decodes that one and nothing else, and the executable's bytes
//! stay compressed. Built without a folder the pack is no bytes at all.
//!
//! Layout, numbers little endian: `VRP1`, u32 programs, then per program a u8 length and the group, a u8 length and
//! the name (`<hash>.<stage>`), u32 decoded length, u32 stream length and the zlib stream. A stream decodes to the
//! program's files, each a u8 place in [`EXTENSIONS`], a u32 length and the bytes.

// (the build script writes and the run reads: each compile uses half)
#![allow(dead_code)]

use std::path::Path;

/// The folders of replacements, under the folder of them all.
pub const GROUPS: [&str; 5] = ["water", "compute", "pixel", "geometry", "rt"];
/// The files of a program, `<hash>.<stage>.<extension>`; the first is the container, which makes it a program.
pub const EXTENSIONS: [&str; 8] =
    ["dxil", "dwords", "userdata", "views", "interface", "samplers", "tables", "rootviews"];
const MAGIC: &[u8; 4] = b"VRP1";
/// No program's files come near this; a length above it is a damaged pack.
const MAX_DECODED: usize = 64 << 20;

/// The files of one program that exist, by extension.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Files(pub Vec<(&'static str, Vec<u8>)>);

impl Files {
    /// The files beside the container `dxil`, and the container, as far as they can be read.
    pub fn beside(dxil: &Path) -> Files {
        Files(EXTENSIONS.iter().filter_map(|e| Some((*e, std::fs::read(dxil.with_extension(e)).ok()?))).collect())
    }

    pub fn get(&self, extension: &str) -> Option<&[u8]> {
        self.0.iter().find(|f| f.0 == extension).map(|f| f.1.as_slice())
    }

    /// The bytes of a file, moved out.
    pub fn take(&mut self, extension: &str) -> Option<Vec<u8>> {
        let at = self.0.iter().position(|f| f.0 == extension)?;
        Some(self.0.swap_remove(at).1)
    }

    /// A file that is text.
    pub fn text(&self, extension: &str) -> Option<&str> {
        std::str::from_utf8(self.get(extension)?).ok()
    }
}

/// A program of a folder, to be packed.
pub struct Source {
    pub group: &'static str,
    /// `<hash>.<stage>`.
    pub name: String,
    pub files: Files,
}

/// Every program of the folder `dir` (a folder per group, a `.dxil` per program), in the order of group and name.
pub fn read_folder(dir: &Path) -> std::io::Result<Vec<Source>> {
    let mut all = Vec::new();
    for group in GROUPS {
        let entries = match std::fs::read_dir(dir.join(group)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let mut names = Vec::new();
        for entry in entries {
            let file = entry?.file_name();
            if let Some(name) = file.to_str().and_then(|n| n.strip_suffix(".dxil")).filter(|n| n.contains('.')) {
                names.push(name.to_owned());
            }
        }
        names.sort();
        for name in names {
            let dxil = dir.join(group).join(format!("{name}.dxil"));
            let mut files = Files::default();
            for extension in EXTENSIONS {
                match std::fs::read(dxil.with_extension(extension)) {
                    Ok(bytes) => files.0.push((extension, bytes)),
                    // A sidecar a program does not have; the run says so if it needs it.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && extension != "dxil" => {}
                    Err(e) => return Err(e),
                }
            }
            all.push(Source { group, name, files });
        }
    }
    Ok(all)
}

/// A length as the layout holds it.
fn word(n: usize) -> [u8; 4] {
    u32::try_from(n).expect("a replacement program's length").to_le_bytes()
}

pub fn write(programs: &[Source]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(word(programs.len()));
    for p in programs {
        let mut decoded = Vec::new();
        for (extension, bytes) in &p.files.0 {
            let place = EXTENSIONS.iter().position(|e| e == extension).expect("a known extension");
            decoded.push(place as u8);
            decoded.extend(word(bytes.len()));
            decoded.extend(bytes);
        }
        let mut stream = vec![0; zlib_rs::compress_bound(decoded.len())];
        let (packed, code) = zlib_rs::compress_slice(&mut stream, &decoded, zlib_rs::DeflateConfig::new(9));
        assert_eq!(code, zlib_rs::ReturnCode::Ok, "compressing {}", p.name);
        for text in [p.group, p.name.as_str()] {
            out.push(u8::try_from(text.len()).expect("a replacement program's name"));
            out.extend(text.as_bytes());
        }
        out.extend(word(decoded.len()));
        out.extend(word(packed.len()));
        out.extend_from_slice(packed);
    }
    out
}

/// A program of a pack, still compressed.
pub struct Packed<'a> {
    pub group: &'a str,
    pub name: &'a str,
    decoded: usize,
    stream: &'a [u8],
}

fn split<'a>(at: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = at.split_at_checked(n)?;
    *at = tail;
    Some(head)
}

fn length(at: &mut &[u8]) -> Option<usize> {
    Some(u32::from_le_bytes(split(at, 4)?.try_into().ok()?) as usize)
}

/// The programs of `pack`; `None` when it is not one. No bytes are no programs.
pub fn index(pack: &[u8]) -> Option<Vec<Packed<'_>>> {
    if pack.is_empty() {
        return Some(Vec::new());
    }
    let mut at = pack;
    if split(&mut at, 4)? != MAGIC {
        return None;
    }
    let count = length(&mut at)?;
    let mut all = Vec::new();
    for _ in 0..count {
        let n = usize::from(split(&mut at, 1)?[0]);
        let group = std::str::from_utf8(split(&mut at, n)?).ok()?;
        let n = usize::from(split(&mut at, 1)?[0]);
        let name = std::str::from_utf8(split(&mut at, n)?).ok()?;
        let decoded = length(&mut at)?;
        let n = length(&mut at)?;
        all.push(Packed { group, name, decoded, stream: split(&mut at, n)? });
    }
    at.is_empty().then_some(all)
}

impl Packed<'_> {
    /// The program's files, decoded now; `None` when the stream is damaged.
    pub fn files(&self) -> Option<Files> {
        if self.decoded > MAX_DECODED {
            return None;
        }
        let mut buffer = vec![0; self.decoded];
        let (out, code) = zlib_rs::decompress_slice(&mut buffer, self.stream, zlib_rs::InflateConfig::default());
        if code != zlib_rs::ReturnCode::Ok || out.len() != self.decoded {
            return None;
        }
        let mut at: &[u8] = &buffer;
        let mut files = Files::default();
        while !at.is_empty() {
            let extension = *EXTENSIONS.get(usize::from(split(&mut at, 1)?[0]))?;
            let n = length(&mut at)?;
            files.0.push((extension, split(&mut at, n)?.to_vec()));
        }
        Some(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made-up bytes, never a program of the title's.
    fn made_up(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8 ^ seed).collect()
    }

    #[test]
    fn a_folder_comes_back_from_its_pack() {
        let dir = tempfile::tempdir().unwrap();
        for (group, name) in [("rt", "bbbb.compute"), ("rt", "aaaa.compute"), ("water", "cccc.pixel")] {
            let at = dir.path().join(group);
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(at.join(format!("{name}.dxil")), made_up(70_000, name.as_bytes()[0])).unwrap();
            std::fs::write(at.join(format!("{name}.dwords")), b"3\n").unwrap();
        }
        std::fs::write(dir.path().join("rt/aaaa.compute.views"), b"").unwrap();
        // neither a program's file nor a program
        std::fs::write(dir.path().join("rt/notes.txt"), b"no").unwrap();
        std::fs::write(dir.path().join("rt/dddd.compute.dwords"), b"1").unwrap();
        let folder = read_folder(dir.path()).unwrap();
        let pack = write(&folder);
        let back = index(&pack).unwrap();
        let names: Vec<_> = back.iter().map(|p| (p.group, p.name)).collect();
        assert_eq!(names, [("water", "cccc.pixel"), ("rt", "aaaa.compute"), ("rt", "bbbb.compute")]);
        for (packed, source) in back.iter().zip(&folder) {
            assert_eq!(packed.files().unwrap(), source.files);
            assert_eq!(packed.files().unwrap(), Files::beside(&dir.path().join(source.group).join(format!("{}.dxil", source.name))));
        }
        let aaaa = back[1].files().unwrap();
        assert_eq!((aaaa.get("views"), aaaa.text("dwords"), aaaa.get("userdata")), (Some(&b""[..]), Some("3\n"), None));
        assert!(pack.len() < 10_000, "not compressed: {}", pack.len());
    }

    #[test]
    fn no_bytes_are_no_programs_and_damage_is_told() {
        assert!(index(&[]).unwrap().is_empty());
        assert!(index(b"nonsense").is_none());
        let one = Source { group: "rt", name: "aaaa.compute".into(), files: Files(vec![("dxil", made_up(100, 1))]) };
        let mut pack = write(&[one]);
        assert!(index(&pack[..pack.len() - 1]).is_none(), "a short pack");
        let last = pack.len() - 1;
        pack[last] ^= 0xff;
        assert!(index(&pack).unwrap()[0].files().is_none(), "a damaged stream");
    }
}
