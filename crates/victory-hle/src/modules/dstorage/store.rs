//! The decoded-result store (`VICTORY_DSTORAGE_CACHE=1`, off without it, read when
//! [`open`] is called; ported from the fork CNF-Larp, NOTICE.md): the bytes a BCPack request
//! with a file source decoded to, kept across runs so that the same request again is a read
//! of the store and a copy, with no inflate and no BCPack decode.
//!
//! An entry is keyed by what decides its bytes: the file as the title
//! opened it (its path, size and modification time), the source offset and
//! size, the size between the zlib and BCPack stages (with zlib), the
//! options' decoding bits and the destination size. A request from a
//! memory source is never served, and a decode that failed is never
//! stored.
//!
//! Two files in `dstorage` of the cache: `data.bin`, records appended one
//! after another (magic, path length, key, path, decoded bytes), and
//! `index.bin`, one fixed record per entry (key, where its data record
//! starts, its lengths, the decoded bytes' CRC-32, the record's own CRC-32),
//! written after the data record. Both start with the store's identity: a
//! magic and the BLAKE3 of the store's format and the BCPack decoder's source
//! and tables; another identity empties both.
//! At the start the index is read in bounded chunks: a record whose CRC fails or that
//! points past the data is ignored, a torn record at the end and data no
//! record names (a run killed while writing) are cut off. A hit reads the
//! record and checks its magic, key, path and CRC before it is served; one
//! that fails is dropped from the index and decoded again.
//!
//! Entries are written by one thread from a queue of at most 256 MiB of
//! decoded bytes; a result that does not fit is not stored (counted). The
//! store stops taking entries at `VICTORY_DSTORAGE_CACHE_GB` of data
//! (32 by default), or sooner when storing more would leave its drive
//! with less than [`KEEP_FREE`] free ([`Room`]).

use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

/// `VICTORY_DSTORAGE_CACHE_CHECK=1` (off): a hit is decoded as well and the two compared.
pub(crate) fn check() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    *CHECK.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_CACHE_CHECK").is_some_and(|v| v == "1"))
}

const MAGIC: &[u8; 16] = b"vic dstorage\0\0\0\0";
/// The layout of the two files.
const FORMAT: u32 = 1;
/// Magic and identity.
const HEADER: u64 = 48;
const KEY: usize = 48;
/// Key, data offset, path length, decoded length, decoded CRC, own CRC.
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"VDSR");
/// Magic, path length, key.
const RECORD_HEAD: usize = 4 + 4 + KEY;
/// Decoded bytes waiting for the writer.
const QUEUE_BYTES: u64 = 256 << 20;
const DEFAULT_CAP_GB: u64 = 32;
/// What the store leaves free on its drive: the rest of the cache, the
/// logs and a page file on the same drive need room too, and a full drive
/// fails far from the store.
const KEEP_FREE: u64 = 10 << 30;
/// Bytes stored between two looks at the drive's free space.
const LOOK_EVERY: u64 = 256 << 20;
/// At most 64 KiB of index records are read at a time.
const INDEX_CHUNK_RECORDS: usize = (64 << 10) / INDEX_RECORD;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

/// Not opened yet, being read, serving, or failed to open (nothing served
/// or stored).
const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(OFF);
static FULL: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicU64 = AtomicU64::new(0);

// Counts since the last report (the last two are the store's size).
static HITS: AtomicU64 = AtomicU64::new(0);
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static MEMORY: AtomicU64 = AtomicU64::new(0);
static UNREADY: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_FILE: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static OVER_CAP: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);
static ENTRIES: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);

struct Store {
    data: PathBuf,
    cap: u64,
    /// By the hash of the key: where the entry's data record is.
    index: RwLock<HashMap<u64, Loc>>,
    queue: Mutex<VecDeque<Entry>>,
    writing: AtomicBool,
    wake: Condvar,
}

impl Store {
    /// Stop admission under the same lock used by put, then return all queued
    /// decoded buffers, even when opening the store failed.
    fn stop_writing(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        self.writing.store(false, Relaxed);
        let pending = std::mem::take(&mut *queue);
        drop(queue);
        drop(pending);
    }

    fn enqueue(&self, entry: Entry) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if !self.writing.load(Relaxed) {
            return;
        }
        queue.push_back(entry);
        drop(queue);
        self.wake.notify_one();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        (RECORD_HEAD + self.path_len as usize + self.len as usize) as u64
    }
}

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Kept,
}

static STORE: OnceLock<Store> = OnceLock::new();

/// Keeps decoded results in `dir` (a folder of the cache) across runs. The
/// store is read on a thread of its own; until it is, nothing is served.
pub(crate) fn open(dir: PathBuf) {
    if std::env::var_os("VICTORY_DSTORAGE_CACHE").is_none_or(|v| v != "1") {
        return;
    }
    let cap = std::env::var("VICTORY_DSTORAGE_CACHE_GB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        << 30;
    let store = Store {
        data: dir.join("data.bin"),
        cap,
        index: RwLock::new(HashMap::new()),
        queue: Mutex::new(VecDeque::new()),
        writing: AtomicBool::new(true),
        wake: Condvar::new(),
    };
    if STORE.set(store).is_err() {
        return;
    }
    STATE.store(LOADING, Relaxed);
    println!("dstorage store: installed 1 hooks (decoded BCPack results kept and served; VICTORY_DSTORAGE_CACHE)");
    drop(std::thread::Builder::new().name("victory-dstorage-count".into()).spawn(counter));
    let started = std::thread::Builder::new()
        .name("victory-dstorage-store".into())
        .spawn(move || {
            let Some(store) = STORE.get() else { return };
            match load(store, &dir) {
                Ok(files) => {
                    STATE.store(READY, Relaxed);
                    write(store, files);
                }
                Err(error) => {
                    store.stop_writing();
                    STATE.store(FAILED, Relaxed);
                    println!("dstorage store: {} cannot be opened ({error}); nothing is stored or served", dir.display());
                }
            }
        });
    if started.is_err() {
        if let Some(store) = STORE.get() {
            store.stop_writing();
        }
        STATE.store(FAILED, Relaxed);
    }
}

/// The store's identity: its format and the decoder (its source and
/// tables), which fix an entry's bytes. A change to what a key means or
/// to the stages before the decoder (`super::unpacked_source`) raises
/// [`FORMAT`].
fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&FORMAT.to_le_bytes());
    let tables = victory_core::title::file("bcpack-tables.bin").unwrap_or_default();
    for part in [victory_formats::bcpack::SOURCE, &tables] {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    *hash.finalize().as_bytes()
}

/// The open data and index files and where each ends.
struct Files {
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
}

/// How far the data may grow and still leave [`KEEP_FREE`] on the drive,
/// as of the last look at its free space; looked at again once
/// [`LOOK_EVERY`] more is stored.
struct Room {
    /// Where the data may end.
    limit: u64,
    /// Where the data ends when the free space is looked at again.
    look_at: u64,
}

impl Room {
    /// Nothing looked at yet: the first entry looks.
    fn new() -> Self {
        Self { limit: 0, look_at: 0 }
    }

    /// Whether `len` more bytes after `end` leave the drive [`KEEP_FREE`],
    /// with `free` asked when it is time to look (zero when the drive
    /// cannot say, so no new data is admitted).
    fn allows(&mut self, end: u64, len: u64, free: impl FnOnce() -> u64) -> bool {
        let after = end.saturating_add(len);
        if after > self.look_at {
            self.limit = end.saturating_add(free().saturating_sub(KEEP_FREE));
            self.look_at = end.saturating_add(LOOK_EVERY);
        }
        after <= self.limit
    }
}

fn read_all_at(file: &std::fs::File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

/// Opens the two files (emptied if another identity made them) and reads
/// the index.
fn load(store: &Store, dir: &Path) -> std::io::Result<Files> {
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            // A second process does not write the same store.
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let (data, index) = (open("data.bin")?, open("index.bin")?);
    let mut header = [0u8; HEADER as usize];
    header[..16].copy_from_slice(MAGIC);
    header[16..].copy_from_slice(&identity());
    let ours = |file: &std::fs::File| {
        let mut found = [0u8; HEADER as usize];
        read_all_at(file, &mut found, 0).is_ok() && found == header
    };
    if !(ours(&data) && ours(&index)) {
        let had = data.metadata()?.len();
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, &header, 0)?;
        write_all_at(&index, &header, 0)?;
        tracing::info!(
            dir = %dir.display(),
            emptied_mb = had >> 20,
            "dstorage store: new (another decoder, format or none before)"
        );
        return Ok(Files {
            data,
            index,
            data_end: HEADER,
            index_end: HEADER,
        });
    }
    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let (map, data_end, bad) = read_index(&index, whole, data_len)?;
    let index_end = HEADER + (whole * INDEX_RECORD) as u64;
    if index_len > index_end {
        index.set_len(index_end)?;
    }
    if data_len > data_end {
        data.set_len(data_end)?;
    }
    ENTRIES.store(map.len() as u64, Relaxed);
    DATA_END.store(data_end, Relaxed);
    tracing::info!(
        dir = %dir.display(),
        entries = map.len(),
        mb = data_end >> 20,
        cap_gb = store.cap >> 30,
        bad_records = bad,
        torn_index_bytes = index_len - index_end,
        unindexed_data_bytes = data_len - data_end,
        "dstorage store: read"
    );
    *store.index.write().unwrap_or_else(|e| e.into_inner()) = map;
    Ok(Files {
        data,
        index,
        data_end,
        index_end,
    })
}

/// Read the index in order, retaining only the final map and a bounded buffer.
/// The store is already opt-in via VICTORY_DSTORAGE_CACHE.
fn read_index(index: &std::fs::File, whole: usize, data_len: u64) -> std::io::Result<(HashMap<u64, Loc>, u64, u64)> {
    let mut map = HashMap::new();
    let mut records = Vec::new();
    let buffer_len = whole.min(INDEX_CHUNK_RECORDS) * INDEX_RECORD;
    records.try_reserve_exact(buffer_len).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    records.resize(buffer_len, 0u8);
    let (mut data_end, mut bad) = (HEADER, 0u64);
    let mut at = HEADER;
    let mut left = whole;
    while left != 0 {
        let n = left.min(INDEX_CHUNK_RECORDS);
        let bytes = &mut records[..n * INDEX_RECORD];
        read_all_at(index, bytes, at)?;
        for record in bytes.as_chunks::<INDEX_RECORD>().0 {
            let word = |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            // A later record of a key (one stored again after a bad read) wins.
            // Reserve only for distinct valid hashes, not the on-disk record count.
            let hash = key.hash();
            if let Some(previous) = map.get_mut(&hash) {
                *previous = loc;
            } else {
                map.try_reserve(1).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
                map.insert(hash, loc);
            }
            data_end = data_end.max(loc.offset + loc.record_len());
        }
        at += bytes.len() as u64;
        left -= n;
    }
    Ok((map, data_end, bad))
}

/// The writer: appends each queued entry not already stored, data record
/// first, then its index record, then makes it visible.
fn write(store: &Store, mut files: Files) {
    let mut room = Room::new();
    let dir = store.data.parent().map(Path::to_path_buf).unwrap_or_default();
    loop {
        let entry = {
            let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match queue.pop_front() {
                    Some(entry) => break entry,
                    None => queue = store.wake.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let hash = entry.key.hash();
        if store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&hash) {
            DUPLICATES.fetch_add(1, Relaxed);
            continue;
        }
        let bytes = &entry.bytes.0;
        let loc = Loc {
            offset: files.data_end,
            path_len: entry.path.len() as u32,
            len: bytes.len() as u32,
            crc: zlib_rs::crc32::crc32(0, bytes),
        };
        if files.data_end + loc.record_len() > store.cap {
            if !FULL.swap(true, Relaxed) {
                tracing::debug!(
                    cap_gb = store.cap >> 30,
                    "dstorage store: full (VICTORY_DSTORAGE_CACHE_GB); nothing more is stored"
                );
            }
            OVER_CAP.fetch_add(1, Relaxed);
            continue;
        }
        if !room.allows(files.data_end, loc.record_len(), || crate::modules::storage::disk_free(&dir)) {
            if !FULL.swap(true, Relaxed) {
                tracing::warn!(
                    dir = %dir.display(),
                    gb = files.data_end >> 30,
                    keep_free_gb = KEEP_FREE >> 30,
                    "dstorage store: its drive is nearly full; nothing more is stored"
                );
            }
            OVER_CAP.fetch_add(1, Relaxed);
            continue;
        }
        let mut head = Vec::with_capacity(RECORD_HEAD + entry.path.len());
        head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        head.extend_from_slice(&loc.path_len.to_le_bytes());
        head.extend_from_slice(&entry.key.0);
        head.extend_from_slice(entry.path.as_bytes());
        let mut record = Vec::with_capacity(INDEX_RECORD);
        record.extend_from_slice(&entry.key.0);
        record.extend_from_slice(&loc.offset.to_le_bytes());
        for word in [loc.path_len, loc.len, loc.crc] {
            record.extend_from_slice(&word.to_le_bytes());
        }
        record.extend_from_slice(&zlib_rs::crc32::crc32(0, &record).to_le_bytes());
        let written = write_all_at(&files.data, &head, loc.offset)
            .and_then(|()| write_all_at(&files.data, bytes, loc.offset + head.len() as u64))
            .and_then(|()| write_all_at(&files.index, &record, files.index_end));
        if let Err(error) = written {
            store.stop_writing();
            tracing::warn!(%error, "dstorage store: a write failed; nothing more is stored in this run");
            // READY readers still use these files. Keep our exclusive writer
            // handles open: the queue is empty and closed to admission, so
            // the next iteration parks without allowing another process to
            // replace or truncate the files behind those readers.
            continue;
        }
        files.data_end += loc.record_len();
        files.index_end += INDEX_RECORD as u64;
        let entries = {
            let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
            index.insert(hash, loc);
            index.len()
        };
        STORED.fetch_add(1, Relaxed);
        STORED_BYTES.fetch_add(u64::from(loc.len), Relaxed);
        ENTRIES.store(entries as u64, Relaxed);
        DATA_END.store(files.data_end, Relaxed);
    }
}

/// A file the title opened, as the store tells it apart: its path as the
/// title gave it (lower case), its size and its modification time.
pub(crate) struct FileId {
    path: Box<str>,
    path_hash: u64,
    size: u64,
    time: u64,
}

impl FileId {
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    pub(crate) fn of(path: &str, file: &std::fs::File) -> Option<FileId> {
        let meta = file.metadata().ok()?;
        let path: Box<str> = path.to_lowercase().into();
        Some(FileId {
            path_hash: fnv(path.as_bytes()),
            path,
            size: meta.file_size(),
            time: meta.last_write_time(),
        })
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What decides a request's decoded bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Key {
    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }

    fn hash(&self) -> u64 {
        fnv(&self.0)
    }
}

/// A request the store could serve or keep.
pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

/// The store's interest in a request: a BCPack request (with or without
/// zlib) from a file the store can tell apart, while the store is open.
/// zlib alone is not stored: its inflate is a small part of the requests'
/// time, and a hit would read more bytes than the source it saves.
pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    if request.options & BCPACK == 0 {
        return None;
    }
    match STATE.load(Relaxed) {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        MEMORY.fetch_add(1, Relaxed);
        return None;
    }
    let Some(file) = file else {
        UNKNOWN_FILE.fetch_add(1, Relaxed);
        return None;
    };
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

/// A stored result read back: the data record, the decoded bytes at its end.
pub(crate) struct Stored {
    record: Vec<u8>,
    start: usize,
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.record[self.start..]
    }
}

/// Why a stored result was not served: this thread has no handle on the
/// data file, or the record did not check (dropped from the index).
enum Unread {
    NoReader,
    Bad,
}

/// Decoded bytes held for the writer; their room in its queue is given
/// back when they are dropped.
pub(crate) struct Kept(Vec<u8>);

impl Drop for Kept {
    fn drop(&mut self) {
        PENDING.fetch_sub(self.0.len() as u64, Relaxed);
    }
}

impl Wanted<'_> {
    /// The stored result, checked, if there is one.
    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Relaxed) != READY {
            UNREADY.fetch_add(1, Relaxed);
            return None;
        }
        let store = STORE.get()?;
        let hash = self.key.hash();
        let Some(loc) = store.index.read().unwrap_or_else(|e| e.into_inner()).get(&hash).copied() else {
            MISSES.fetch_add(1, Relaxed);
            return None;
        };
        match self.read(store, loc) {
            Ok(stored) => {
                HITS.fetch_add(1, Relaxed);
                HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                Some(stored)
            }
            Err(Unread::NoReader) => {
                UNREADY.fetch_add(1, Relaxed);
                None
            }
            Err(Unread::Bad) => {
                BAD.fetch_add(1, Relaxed);
                let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&hash) == Some(&loc) {
                    index.remove(&hash);
                }
                None
            }
        }
    }

    /// Reads and checks the record at `loc`, through this thread's own
    /// handle on the data file.
    fn read(&self, store: &Store, loc: Loc) -> Result<Stored, Unread> {
        thread_local! {
            static READER: std::cell::RefCell<Option<std::fs::File>> = const { std::cell::RefCell::new(None) };
        }
        let mut record = vec![0u8; loc.record_len() as usize];
        let read = READER.with(|reader| {
            let mut reader = reader.borrow_mut();
            if reader.is_none() {
                // An opening can fail transiently. Do not cache that failure
                // for the lifetime of a DirectStorage worker thread.
                *reader = OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .open(&store.data)
                    .ok();
            }
            reader.as_ref().map(|f| read_all_at(f, &mut record, loc.offset).is_ok())
        });
        let Some(read) = read else {
            return Err(Unread::NoReader);
        };
        let start = RECORD_HEAD + loc.path_len as usize;
        let ok = read
            && record[..4] == RECORD_MAGIC.to_le_bytes()
            && record[4..8] == loc.path_len.to_le_bytes()
            && record[8..RECORD_HEAD] == self.key.0
            && record[RECORD_HEAD..start] == *self.file.path.as_bytes()
            && zlib_rs::crc32::crc32(0, &record[start..]) == loc.crc;
        if ok { Ok(Stored { record, start }) } else { Err(Unread::Bad) }
    }

    /// A copy of `bytes` for the writer, if its queue has room for them.
    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !STORE.get()?.writing.load(Relaxed) || STATE.load(Relaxed) == FAILED {
            return None;
        }
        if FULL.load(Relaxed) {
            OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        let n = bytes.len() as u64;
        if PENDING.fetch_add(n, Relaxed) + n > QUEUE_BYTES {
            PENDING.fetch_sub(n, Relaxed);
            DROPPED.fetch_add(1, Relaxed);
            return None;
        }
        Some(Kept(bytes.to_vec()))
    }

    /// Hands a request's decoded bytes (its decode and destination done) to
    /// the writer.
    pub(crate) fn put(self, bytes: Kept) {
        let Some(store) = STORE.get() else { return };
        let entry = Entry {
            key: self.key,
            path: self.file.path.clone(),
            bytes,
        };
        store.enqueue(entry);
    }

    /// The check's result: the stored bytes against a decode of the same
    /// request (`None`: the decode failed). The first mismatches are said.
    pub(crate) fn checked(&self, request: &Request, stored: &[u8], decoded: Option<&[u8]>) {
        CHECKED.fetch_add(1, Relaxed);
        if decoded == Some(stored) {
            return;
        }
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            let first = decoded.map(|d| d.iter().zip(stored).position(|(a, b)| a != b));
            tracing::warn!(
                mismatches = n,
                path = &*self.file.path,
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                options = format_args!("{:#x}", request.options),
                stored = stored.len(),
                decoded = ?decoded.map(<[u8]>::len),
                first_difference = ?first,
                "dstorage store: a stored result differs from its decode"
            );
        }
    }
}

/// The store's counter line, once a minute while it is asked for anything.
fn counter() {
    let mut said = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let (hits, misses, stored) = (HITS.load(Relaxed), MISSES.load(Relaxed), STORED.load(Relaxed));
        if hits + misses + stored == said {
            continue;
        }
        said = hits + misses + stored;
        println!(
            "dstorage store: since the start {hits} requests served ({} MB), {misses} not found, {stored} stored ({} MB); \
             {} entries, {} MB in the store; bad entries {}, queue full {}, over the cap {}, store not read yet {}, \
             already stored {}, memory source {}, file not known {}; checked {}, different {}",
            HIT_BYTES.load(Relaxed) >> 20,
            STORED_BYTES.load(Relaxed) >> 20,
            ENTRIES.load(Relaxed),
            DATA_END.load(Relaxed) >> 20,
            BAD.load(Relaxed),
            DROPPED.load(Relaxed),
            OVER_CAP.load(Relaxed),
            UNREADY.load(Relaxed),
            DUPLICATES.load(Relaxed),
            MEMORY.load(Relaxed),
            UNKNOWN_FILE.load(Relaxed),
            CHECKED.load(Relaxed),
            DIFFERENT.load(Relaxed),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn the_store_leaves_its_drive_keep_free() {
        // 12 GB free with 3 GB stored: 2 GB more may go, the rest stays free.
        let mut room = Room::new();
        assert!(room.allows(3 * GB, GB, || 12 * GB));
        assert!(room.allows(3 * GB + (64 << 20), 128 << 20, || unreachable!("looked again too soon")));
        let mut room = Room::new();
        assert!(!room.allows(3 * GB, 2 * GB + 1, || 12 * GB));
        // Already short of KEEP_FREE: nothing more.
        let mut room = Room::new();
        assert!(!room.allows(0, 1, || KEEP_FREE - 1));
    }

    #[test]
    fn free_space_is_looked_at_again_after_look_every() {
        let mut room = Room::new();
        let mut looks = 0;
        let mut free = |gb: u64| {
            looks += 1;
            gb * GB
        };
        assert!(room.allows(0, 1 << 20, || free(100)));
        // Within LOOK_EVERY of the last look: the limit then still holds.
        assert!(room.allows(LOOK_EVERY - (1 << 20), 1 << 20, || free(0)));
        // Past it: the drive has filled up from elsewhere since.
        assert!(!room.allows(LOOK_EVERY, 1 << 20, || free(KEEP_FREE / GB)));
        assert_eq!(looks, 2);
    }

    #[test]
    fn a_drive_that_cannot_say_leaves_the_cap_alone_to_rule() {
        let mut room = Room::new();
        assert!(room.allows(5 * GB, 1, || u64::MAX));
    }

    #[test]
    fn chunked_index_keeps_later_records_and_rejects_bad_records() {
        let path = std::env::temp_dir().join(format!("victory-dstorage-index-{}-{}.bin", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        let first = Key([7; KEY]);
        let other = Key([9; KEY]);
        let record = |key: Key, offset: u64, corrupt: bool| {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&key.0);
            bytes.extend_from_slice(&offset.to_le_bytes());
            for word in [4u32, 16, 0] {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            let crc = zlib_rs::crc32::crc32(0, &bytes) ^ u32::from(corrupt);
            bytes.extend_from_slice(&crc.to_le_bytes());
            bytes
        };
        let mut bytes = vec![0; HEADER as usize];
        let duplicate = record(first, 2048, false);
        for _ in 0..32 * INDEX_CHUNK_RECORDS {
            bytes.extend_from_slice(&duplicate);
        }
        bytes.extend_from_slice(&record(first, 1024, false));
        bytes.extend_from_slice(&record(first, 3072, true));
        bytes.extend_from_slice(&record(other, 3072, true));
        bytes.extend_from_slice(&record(other, 4096, false)); // beyond data file
        bytes.extend_from_slice(&[0; 7]); // torn tail
        write_all_at(&file, &bytes, 0).unwrap();
        let whole = (bytes.len() - HEADER as usize) / INDEX_RECORD;
        let (map, end, bad) = read_index(&file, whole, 4096).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map[&first.hash()].offset, 1024);
        let single = HashMap::from([(first.hash(), map[&first.hash()])]);
        assert_eq!(map.capacity(), single.capacity());
        assert_eq!(end, 2048 + map[&first.hash()].record_len());
        assert_eq!(bad, 3);
        // Neither an incomplete read nor an excessive declared count returns a partial map.
        for count in [whole + 1, usize::MAX] {
            assert_eq!(
                read_index(&file, count, 4096).err().unwrap().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
        }
        assert_eq!(file.metadata().unwrap().len(), bytes.len() as u64);
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn stopped_writer_discards_queued_and_late_decodes() {
        let store = Store {
            data: PathBuf::new(),
            cap: 1024,
            index: RwLock::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            writing: AtomicBool::new(true),
            wake: Condvar::new(),
        };
        let entry = || {
            let bytes = vec![1; 16];
            PENDING.fetch_add(bytes.len() as u64, Relaxed);
            Entry { key: Key([0; KEY]), path: "test".into(), bytes: Kept(bytes) }
        };
        store.enqueue(entry());
        assert_eq!(store.queue.lock().unwrap().len(), 1);
        let late = entry(); // retained by a decoder before stop
        store.stop_writing();
        store.enqueue(late);
        assert!(store.queue.lock().unwrap().is_empty());
        assert!(!store.writing.load(Relaxed));
    }

    #[test]
    fn failed_reader_open_is_retried_on_the_same_worker() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("victory-dstorage-reader-{}-{unique}.bin", std::process::id()));
        let worker_path = path.clone();
        std::thread::spawn(move || {
            let store = Store {
                data: worker_path.clone(),
                cap: 1024,
                index: RwLock::new(HashMap::new()),
                queue: Mutex::new(VecDeque::new()),
                writing: AtomicBool::new(true),
                wake: Condvar::new(),
            };
            let file = FileId { path: "test".into(), path_hash: 0, size: 0, time: 0 };
            let wanted = Wanted { key: Key([7; KEY]), file: &file };
            let payload = [11u8, 22, 33, 44];
            let loc = Loc { offset: 0, path_len: 4, len: payload.len() as u32, crc: zlib_rs::crc32::crc32(0, &payload) };
            assert!(matches!(wanted.read(&store, loc), Err(Unread::NoReader)));

            let mut record = Vec::new();
            record.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
            record.extend_from_slice(&loc.path_len.to_le_bytes());
            record.extend_from_slice(&wanted.key.0);
            record.extend_from_slice(file.path.as_bytes());
            record.extend_from_slice(&payload);
            std::fs::write(&worker_path, record).unwrap();
            assert_eq!(wanted.read(&store, loc).ok().expect("retry reads stored bytes").bytes(), payload);
        })
        .join()
        .unwrap();
        // Windows keeps the cached File open until the worker exits.
        std::fs::remove_file(path).unwrap();
    }
}
