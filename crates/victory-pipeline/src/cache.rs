use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};

use crate::Converter;

// Both current shader.dxil entry encodings contain mandatory header words.
// Other converters have no nonempty-output contract (e.g. an empty input
// can legitimately convert to an empty output). Do not change their cache.
fn requires_nonempty(id: &str) -> bool {
    id == "shader.dxil"
}

fn usable_file(path: &Path, nonempty: bool) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (!nonempty || m.len() != 0))
}

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        Self::from_parts(converter.id(), converter.version(), &[input])
    }

    /// Hash the same byte stream as a contiguous input without allocating it.
    /// Part boundaries are deliberately not included in the persisted key.
    pub fn from_parts(id: &str, version: u32, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(id.as_bytes());
        h.update(&[0]);
        h.update(&version.to_le_bytes());
        for part in parts {
            h.update(part);
        }
        CacheKey(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        victory_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Cache { root })
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Whether the output for `input` is cached.
    pub fn holds(&self, converter: &dyn Converter, input: &[u8]) -> bool {
        usable_file(&self.path_for(&CacheKey::new(converter, input)), requires_nonempty(converter.id()))
    }

    /// Returns the cached output for `input`, converting it first if needed, and where it is kept.
    /// A new output is the converter's own: reading its file back waited for the system's virus
    /// scanner, a quarter of the time shaders took to translate.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<(Vec<u8>, PathBuf)> {
        let key = CacheKey::new(converter, input);
        self.get_or_insert_with(&key, converter.id(), converter.version(), || converter.convert(input))
    }

    /// Read an entry by its exact content key, or generate its output on a
    /// miss. The caller must derive `key` from all of the conversion inputs
    /// and supply the corresponding deterministic conversion. Publication
    /// stays synchronous and atomic, as with `get_or_convert`.
    pub fn get_or_insert_with(
        &self,
        key: &CacheKey,
        id: &str,
        version: u32,
        convert: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<(Vec<u8>, PathBuf)> {
        let path = self.path_for(key);
        let nonempty = requires_nonempty(id);
        if let Ok(kept) = std::fs::read(&path)
            && (!nonempty || !kept.is_empty())
        {
            tracing::trace!(converter = id, key = %key.to_hex(), "cache hit");
            return Ok((kept, path));
        }
        let output = convert().with_context(|| format!("converter {id} v{version}"))?;
        anyhow::ensure!(!nonempty || !output.is_empty(), "converter {id} v{version} produced an empty cache entry");
        let dir = path.parent().expect("hashed path has a parent");
        std::fs::create_dir_all(dir)?;
        // Write-then-rename so readers never see partial output. Replace a
        // torn empty shader entry atomically; do not unlink it first, as
        // another process may already have repaired this exact key.
        let (tmp, mut file) = tempfile_in(dir)?;
        let written = file.write_all(&output).and_then(|()| {
            if nonempty { file.sync_all() } else { Ok(()) }
        });
        drop(file);
        if let Err(err) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            // another writer can publish the same deterministic key and hold
            // it open without delete sharing. our complete output is already
            // available; do not reread the locked file or fail the conversion.
            if !usable_file(&path, nonempty) {
                return Err(err.into());
            }
        }
        Ok((output, path))
    }
}

fn tempfile_in(dir: &Path) -> io::Result<(PathBuf, File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    create_tempfile_in(dir, &COUNTER)
}

fn create_tempfile_in(dir: &Path, counter: &AtomicU64) -> io::Result<(PathBuf, File)> {
    // An interrupted writer can leave a file behind, and process IDs are
    // reused. Keep it intact and try a new name rather than failing a miss.
    for _ in 0..128 {
        let n = counter.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".tmp-{}-{n}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique cache staging file after 128 attempts",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Upper {
        version: u32,
        runs: AtomicUsize,
    }

    impl Converter for Upper {
        fn id(&self) -> &'static str {
            "test.upper"
        }
        fn version(&self) -> u32 {
            self.version
        }
        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            self.runs.fetch_add(1, Ordering::Relaxed);
            Ok(input.to_ascii_uppercase())
        }
    }

    #[test]
    fn split_key_matches_contiguous_and_reuses_existing_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path()).unwrap();
        let conv = Upper { version: 17, runs: AtomicUsize::new(0) };
        let input = vec![0x62; 131_073];
        let mut legacy = blake3::Hasher::new();
        legacy.update(conv.id().as_bytes());
        legacy.update(&[0]);
        legacy.update(&conv.version().to_le_bytes());
        legacy.update(&input);
        let old = CacheKey(legacy.finalize());
        assert_eq!(CacheKey::new(&conv, &input), old);
        for split in [0, 1, 31, 32, 1023, 1024, 1025, 65536, input.len()] {
            let key = CacheKey::from_parts(conv.id(), conv.version(), &[&input[..split], &[], &input[split..]]);
            assert_eq!(key, old);
        }
        let expected = cache.get_or_convert(&conv, &input).unwrap();
        assert_eq!(cache.get_or_insert_with(&old, conv.id(), conv.version(), || panic!("old entry must be a hit")).unwrap(), expected);
        assert_ne!(old, CacheKey::from_parts(conv.id(), 18, &[&input]));
        assert_ne!(old, CacheKey::from_parts(conv.id(), 17, &[&input[..input.len()-1]]));
    }

    #[test]
    fn converts_once_then_hits() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = Upper {
            version: 1,
            runs: AtomicUsize::new(0),
        };
        let a = cache.get_or_convert(&conv, b"abc").unwrap();
        let b = cache.get_or_convert(&conv, b"abc").unwrap();
        assert_eq!(a, b);
        assert_eq!(std::fs::read(&a.1).unwrap(), b"ABC");
        assert_eq!(conv.runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn empty_shader_entry_is_repaired_and_then_hits() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path()).unwrap();
        let key = CacheKey::from_parts("shader.dxil", 1, &[b"synthetic"]);
        let path = cache.path_for(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, []).unwrap();
        let repaired = cache.get_or_insert_with(&key, "shader.dxil", 1, || Ok(b"VSH2 synthetic".to_vec())).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), repaired.0);
        assert_eq!(repaired.1, path);
        assert_eq!(cache.get_or_insert_with(&key, "shader.dxil", 1, || panic!("repaired entry must hit")).unwrap(), repaired);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn empty_shader_output_is_not_published() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path()).unwrap();
        let key = CacheKey::from_parts("shader.dxil", 2, &[b"synthetic"]);
        let path = cache.path_for(&key);
        assert!(cache.get_or_insert_with(&key, "shader.dxil", 2, || Ok(Vec::new())).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn generic_empty_output_remains_a_valid_cache_hit() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path()).unwrap();
        let conv = Upper { version: 1, runs: AtomicUsize::new(0) };
        let result = cache.get_or_convert(&conv, b"").unwrap();
        assert!(result.0.is_empty());
        assert!(cache.holds(&conv, b""));
        assert_eq!(cache.get_or_convert(&conv, b"").unwrap(), result);
        assert_eq!(conv.runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn failed_publication_removes_the_staging_file() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let conv = Upper {
            version: 1,
            runs: AtomicUsize::new(0),
        };
        let path = cache.path_for(&CacheKey::new(&conv, b"abc"));
        std::fs::create_dir_all(&path).unwrap();

        assert!(cache.get_or_convert(&conv, b"abc").is_err());
        assert!(path.is_dir());
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn concurrent_locked_publication_returns_our_complete_output() {
        use std::os::windows::fs::OpenOptionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open(tmp.path().join("cache")).unwrap();
        let key = CacheKey::from_parts("test.race", 1, &[b"abc"]);
        let path = cache.path_for(&key);
        let mut holder = None;
        let result = cache.get_or_insert_with(&key, "test.race", 1, || {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, b"ABC")?;
            holder = Some(std::fs::OpenOptions::new().read(true).share_mode(0).open(&path)?);
            Ok(b"ABC".to_vec())
        }).unwrap();
        drop(holder);
        assert_eq!(result, (b"ABC".to_vec(), path.clone()));
        assert_eq!(std::fs::read(&path).unwrap(), b"ABC");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn locked_shader_publication_requires_nonempty_winner() {
        use std::os::windows::fs::OpenOptionsExt;

        for winner in [&b""[..], &b"VSH2 synthetic"[..]] {
            let tmp = tempfile::tempdir().unwrap();
            let cache = Cache::open(tmp.path()).unwrap();
            let key = CacheKey::from_parts("shader.dxil", 1, &[b"synthetic"]);
            let path = cache.path_for(&key);
            let mut holder = None;
            let result = cache.get_or_insert_with(&key, "shader.dxil", 1, || {
                std::fs::create_dir_all(path.parent().unwrap())?;
                std::fs::write(&path, winner)?;
                holder = Some(std::fs::OpenOptions::new().read(true).share_mode(0).open(&path)?);
                Ok(b"VSH2 synthetic".to_vec())
            });
            drop(holder);
            if winner.is_empty() {
                assert!(result.is_err(), "a locked empty file must not be a successful publication");
            } else {
                assert_eq!(result.unwrap(), (winner.to_vec(), path.clone()));
            }
            assert_eq!(std::fs::read(&path).unwrap(), winner);
            assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        }
    }

    #[test]
    fn staging_retries_collisions_without_changing_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let counter = AtomicU64::new(0);
        for n in 0..2 {
            std::fs::write(
                dir.path().join(format!(".tmp-{}-{n}", std::process::id())),
                b"stale",
            )
            .unwrap();
        }

        let (path, mut file) = create_tempfile_in(dir.path(), &counter).unwrap();
        file.write_all(b"fresh").unwrap();
        drop(file);
        assert_eq!(
            path.file_name().unwrap(),
            format!(".tmp-{}-2", std::process::id()).as_str()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"fresh");
        for n in 0..2 {
            assert_eq!(
                std::fs::read(dir.path().join(format!(".tmp-{}-{n}", std::process::id()))).unwrap(),
                b"stale"
            );
        }
        assert_eq!(counter.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn staging_collision_retries_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let counter = AtomicU64::new(0);
        for n in 0..128 {
            std::fs::write(
                dir.path().join(format!(".tmp-{}-{n}", std::process::id())),
                b"stale",
            )
            .unwrap();
        }

        let error = create_tempfile_in(dir.path(), &counter).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(counter.load(Ordering::Relaxed), 128);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 128);
    }

    #[test]
    fn staging_does_not_retry_other_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let counter = AtomicU64::new(0);
        let missing = dir.path().join("missing");

        let error = create_tempfile_in(&missing, &counter).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        assert!(!missing.exists());
    }

    #[test]
    fn version_bump_invalidates() {
        let v1 = Upper {
            version: 1,
            runs: AtomicUsize::new(0),
        };
        let v2 = Upper {
            version: 2,
            runs: AtomicUsize::new(0),
        };
        assert_ne!(CacheKey::new(&v1, b"x"), CacheKey::new(&v2, b"x"));
    }

    #[test]
    fn refuses_cache_inside_repo() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        assert!(Cache::open(inside).is_err());
    }
}
