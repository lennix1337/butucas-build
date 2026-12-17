//! BCPack: lossless packing of BC1-BC7 block streams, as the console's
//! DirectStorage hardware unpacks them. Decode only.
//!
//! A packed stream has no header. It is 12, 15 or 16 interleaved rANS *lanes*;
//! each lane is a run of fragments (header byte, length, payload) coded with
//! one of 128 static models, and a fixed schedule decides which lane takes
//! the next input byte. The lanes' symbols form one record per block: two
//! back references (to one of the last 256 blocks, or to a per-format
//! dictionary that stands in for blocks -1 to -255) and the residuals of the
//! endpoints and indices against them. The models, the index rank tables,
//! the BC7 control codes and the dictionaries are constants of the format,
//! kept in a file of the user's, `bcpack-tables.bin` in the title folder (`victory_core::title`), never in the
//! repository ([`Tables::builtin`]).

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BCPack: {}", self.0)
    }
}

impl std::error::Error for Error {}

/// This decoder's source: with its tables, what decides its output. The storage module's store of
/// decoded results is valid only for the decoder that filled it.
pub const SOURCE: &[u8] = include_bytes!("bcpack.rs");

const MODELS: usize = 128;
const BUCKETS: usize = 9;
const HISTORY: usize = 256;
const MAX_RETAINED_RECORDS: usize = 1 << 20;
const DICTIONARY: usize = 255;
/// rANS: decode while the state is above this, read while below.
const LOW: u32 = 1 << 24;
/// Input bytes per schedule round.
const ROUND_BYTES: usize = 8;

/// Bytes of the table file (see [`Tables::parse`]).
pub const TABLES_SIZE: usize = MODELS * BUCKETS * 2
    + 256
    + 64
    + 256
    + 64
    + 64
    + 512 * 2
    + DICTIONARY * (6 + 16 + 8 + 32 + 2 + 16 + 4 + 32 + 25 + 33 + 50 + 66)
    + BC2_TABLES;

/// The BC2 part, at the end of the table file: its rank table and its
/// dictionary. (Appended after the others when BC2 was added, so the offsets
/// of everything before it stayed where they were.)
const BC2_TABLES: usize = 256 + DICTIONARY * (6 + 16 + 16);

/// Endpoints and indices of BC1, BC3, BC4 and BC5: small unsigned values,
/// summed per element modulo the element's width.
#[derive(Clone, Copy, Default)]
struct Plain {
    ep: [u8; 8],
    ix: [u8; 32],
}

/// A BC2 block's values: colour endpoints R0 G0 B0 R1 G1 B1 (5/6/5 bits)
/// then the 16 explicit alpha nibbles, all of which come with the endpoint
/// reference; the 16 colour indices come with the index reference.
#[derive(Clone, Copy, Default)]
struct Bc2 {
    ep: [u8; 22],
    ix: [u8; 16],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ep {
    /// Endpoint 0 R G B, then endpoints 1-3, left-aligned and biased.
    e: [[u16; 3]; 4],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ix {
    mode: u8,
    ix: [i16; 16],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ep {
    ctrl: u16,
    /// Per subset: R0 R1 G0 G1 B0 B1 A0 A1, left-aligned.
    rows: [[u16; 8]; 3],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ix {
    bits: [u8; 2],
    ix: [[i16; 16]; 2],
}

/// The format's constant tables.
pub struct Tables {
    models: Box<[Model; MODELS]>,
    #[cfg(target_arch = "x86_64")]
    simd: std::sync::OnceLock<simd::DecodeTables>,
    rank1: [u8; 256],
    rank3a: [u8; 64],
    rank3c: [u8; 256],
    rank4: [u8; 64],
    rank5: [u8; 64],
    ctrl7: [u16; 512],
    rank2: [u8; 256],
    bc1: Vec<Plain>,
    bc2: Vec<Bc2>,
    bc3: Vec<Plain>,
    bc4: Vec<Plain>,
    bc5: Vec<Plain>,
    bc6: Vec<(Bc6Ep, Bc6Ix)>,
    bc7: Vec<(Bc7Ep, Bc7Ix)>,
}

/// One model's decoding tables, kept together so a lane step touches one
/// place (and a lane holds a reference to its model, no index).
#[derive(Clone, Copy)]
struct Model {
    /// The first slot of buckets 1 to 9 (65536 past the model's last, so a
    /// bucket always has a next start).
    starts: [u32; BUCKETS],
    /// The bucket of the first slot of each 256-slot window: the search for a
    /// slot's bucket starts there and seldom moves on.
    window: [u8; 256],
    bucket: [Entry; 16],
}

/// What decoding a symbol needs of its bucket. Bucket 0 holds symbol 0, which
/// owns slots 1 .. f[0] - 1 (slot 0 is never used): its entry has a zero
/// reciprocal (the quotient is always 0), its frequency is f[0] - 1 and `adj` 1.
/// Bucket b > 0 holds 2^(b-1) symbols of frequency f[b] from `start` on.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Entry {
    /// ceil(2^32 / freq): exact division for the offsets inside a bucket
    /// (offset and frequency are below 2^16).
    recip: u64,
    freq: u32,
    start: u16,
    /// The first symbol of the bucket.
    base: u8,
    adj: u8,
}
const _: () = assert!(size_of::<Entry>() == 16);

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (head, rest) = self.0.split_at(N);
        self.0 = rest;
        head.try_into().unwrap_or([0; N])
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.bytes())
    }
}

impl Tables {
    /// The tables from the title folder. Without that file there is nothing to decode with: the error says which
    /// file is missing, and it is logged once.
    pub fn builtin() -> Result<Tables, Error> {
        static FILE: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
        let bytes = FILE.get_or_init(|| {
            let found = victory_core::title::file("bcpack-tables.bin");
            if found.is_none() {
                eprintln!("bcpack-tables.bin is not in the title folder (VICTORY_TITLE_DIR, or title in the data folder): BCPack is off");
            }
            found
        });
        Tables::parse(bytes.as_deref().ok_or(Error("bcpack-tables.bin is not in the title folder"))?)
    }

    /// Reads the table file: 128 x 9 u16 model frequencies (per bucket, the
    /// frequency of each of its symbols), the rank tables (BC1 256 B, BC3
    /// alpha 64 B and colour 256 B, BC4 64 B, BC5 64 B), 512 u16 BC7 control
    /// words, then 255 dictionary entries per format in format order: BC1
    /// 6 + 16 B, BC3 8 + 32 B, BC4 2 + 16 B, BC5 4 + 32 B, BC6H (u8 mode,
    /// 12 u16, u8 mode, 16 i16), BC7 (u16 control, 24 u16, 2 u8,
    /// 16 + 16 i16), then the BC2 part: its colour rank table (256 B) and 255
    /// dictionary entries of 6 colour endpoints, 16 alpha nibbles and 16
    /// colour indices (one byte each). Little-endian, no padding. Every model
    /// must tile 65536.
    pub fn parse(bytes: &[u8]) -> Result<Tables, Error> {
        if bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader(bytes);
        let mut freq = [[0u32; BUCKETS]; MODELS];
        let mut start = [[0u32; BUCKETS + 1]; MODELS];
        let mut recip = [[0u64; BUCKETS]; MODELS];
        for m in 0..MODELS {
            for f in &mut freq[m] {
                *f = u32::from(r.u16());
            }
            // Model 16 g + shape has g + 2 buckets; bucket b > 0 holds 2^(b-1) symbols.
            let used = m / 16 + 2;
            let mut at = 0u32;
            for b in 0..used {
                if freq[m][b] == 0 {
                    return Err(Error("a model has an empty bucket"));
                }
                start[m][b] = at;
                recip[m][b] = (1u64 << 32).div_ceil(u64::from(freq[m][b]));
                at += freq[m][b] << b.saturating_sub(1);
            }
            if at != 1 << 16 {
                return Err(Error("a model does not tile 65536"));
            }
            start[m][used..].fill(1 << 16);
        }
        let rank1 = r.bytes();
        let rank3a = r.bytes();
        let rank3c = r.bytes();
        let rank4 = r.bytes();
        let rank5 = r.bytes();
        let mut ctrl7 = [0u16; 512];
        for c in &mut ctrl7 {
            *c = r.u16();
        }
        let mut plain = |ep: usize, ix: usize| {
            (0..DICTIONARY)
                .map(|_| {
                    let mut p = Plain::default();
                    for v in &mut p.ep[..ep] {
                        *v = r.u8();
                    }
                    for v in &mut p.ix[..ix] {
                        *v = r.u8();
                    }
                    p
                })
                .collect::<Vec<_>>()
        };
        let bc1 = plain(6, 16);
        let bc3 = plain(8, 32);
        let bc4 = plain(2, 16);
        let bc5 = plain(4, 32);
        let bc6 = (0..DICTIONARY)
            .map(|_| {
                // The endpoint entry's mode byte plays no part in decoding.
                r.u8();
                let mut ep = Bc6Ep::default();
                for v in ep.e.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc6Ix {
                    mode: r.u8(),
                    ..Default::default()
                };
                for v in &mut ix.ix {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();
        let bc7 = (0..DICTIONARY)
            .map(|_| {
                let mut ep = Bc7Ep {
                    ctrl: r.u16(),
                    ..Default::default()
                };
                for v in ep.rows.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc7Ix {
                    bits: [r.u8(), r.u8()],
                    ..Default::default()
                };
                // Both index sets in full: 16 + 16 values, set 0 first. (The
                // first value sits right after the width bytes; reading it as a
                // spare field and the sets as 16 + 15 moved every index of the
                // entry by one place, which broke the first block of a stream
                // that refers to the dictionary, and every block that followed
                // it. Found against the console library's output on a BC7 stream
                // of modes 3 and 5.)
                for v in ix.ix.as_flattened_mut() {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();
        let rank2 = r.bytes();
        let bc2 = (0..DICTIONARY)
            .map(|_| Bc2 {
                ep: r.bytes(),
                ix: r.bytes(),
            })
            .collect();
        let models: Vec<Model> = (0..MODELS)
            .map(|m| {
                let mut model = Model {
                    starts: start[m][1..].try_into().unwrap_or([0; BUCKETS]),
                    window: std::array::from_fn(|w| {
                        let first = (w as u32) << 8;
                        start[m][1..].iter().filter(|&&s| s <= first).count() as u8
                    }),
                    bucket: [Entry::default(); 16],
                };
                for b in 0..m / 16 + 2 {
                    model.bucket[b] = if b == 0 {
                        Entry {
                            recip: 0,
                            freq: freq[m][0] - 1,
                            start: 0,
                            base: 0,
                            adj: 1,
                        }
                    } else {
                        Entry {
                            recip: recip[m][b],
                            freq: freq[m][b],
                            start: start[m][b] as u16,
                            base: 1u8 << (b - 1),
                            adj: 0,
                        }
                    };
                }
                model
            })
            .collect();
        let models: Box<[Model; MODELS]> = models.into_boxed_slice().try_into().map_err(|_| Error("model count"))?;
        Ok(Tables {
            models,
            #[cfg(target_arch = "x86_64")]
            simd: std::sync::OnceLock::new(),
            rank1,
            rank3a,
            rank3c,
            rank4,
            rank5,
            ctrl7,
            rank2,
            bc1,
            bc2,
            bc3,
            bc4,
            bc5,
            bc6,
            bc7,
        })
    }
}

/// Unpacks `src` (BC number `bc`, 1-7) into `dst`, whose length gives
/// the block count. The stream carries no size: bytes after the last one the
/// lanes need are ignored, a stream that runs out is an error.
pub fn decode(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables) -> Result<(), Error> {
    // VICTORY_BCPACK_FUSED_PLAIN=1: keep only the final BC blocks in the
    // scalar plain-format scratch, not the complete intermediate records.
    static FUSED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let fused = *FUSED.get_or_init(|| std::env::var_os("VICTORY_BCPACK_FUSED_PLAIN").is_some_and(|v| v == "1"));
    // Keep the old scalar-only meaning of FUSED_PLAIN until the AVX2
    // fusion has its own measurement and validation.
    static AVX_FUSED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let avx_fused = *AVX_FUSED.get_or_init(|| std::env::var_os("VICTORY_BCPACK_AVX2_FUSED_PLAIN").is_some_and(|v| v == "1"));
    let avx2 = avx2_requested();
    let bc7_fused = bc == 7 && fused_bc7_on();
    let done = decode_with_extended_policy(bc, src, dst, tables, DecodePolicy { fused, avx2, avx_fused, bc7_fused });
    if done.is_ok() && bc7_fused {
        use std::sync::atomic::Ordering::Relaxed;
        FUSED_BC7_CALLS.fetch_add(1, Relaxed);
        FUSED_BC7_BYTES.fetch_add(dst.len() as u64, Relaxed);
    }
    if done.is_ok() && avx2 && avx_fused && matches!(bc, 1 | 3 | 4 | 5) && fused_audit() {
        use std::sync::atomic::Ordering::Relaxed;
        FUSED_AVX2_CALLS.fetch_add(1, Relaxed);
        FUSED_AVX2_BYTES.fetch_add(dst.len() as u64, Relaxed);
    }
    done
}

// VICTORY_BCPACK_AUDIT=1: completed fused AVX2 decodes only. The reported
// scratch difference is logical, not resident/committed memory or time saved.
static FUSED_AVX2_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FUSED_AVX2_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn fused_audit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BCPACK_AUDIT").is_some_and(|v| v == "1"))
}

/// Completed calls, output bytes, logical intermediate scratch bytes avoided.
pub fn fused_avx2_receipt() -> Option<[u64; 3]> {
    use std::sync::atomic::Ordering::Relaxed;
    fused_audit().then(|| {
        let bytes = FUSED_AVX2_BYTES.load(Relaxed);
        [FUSED_AVX2_CALLS.load(Relaxed), bytes, bytes / 2]
    })
}

// The BC7 intermediate is 32 bytes per block, the final block 16 bytes.
static FUSED_BC7_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FUSED_BC7_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// VICTORY_BCPACK_FUSED_BC7=1 (off): keep final-size transactional
/// scratch for BC7 instead of a complete 32-byte record per block.
fn fused_bc7_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BCPACK_FUSED_BC7").is_some_and(|v| v == "1"))
}

/// Successful calls, output bytes, difference in logical scratch extents.
/// Not physical memory reclaimed, nor a measured reduction in CPU time.
pub fn fused_bc7_receipt() -> Option<[u64; 3]> {
    use std::sync::atomic::Ordering::Relaxed;
    fused_bc7_on().then(|| {
        let bytes = FUSED_BC7_BYTES.load(Relaxed);
        [FUSED_BC7_CALLS.load(Relaxed), bytes, bytes]
    })
}

#[cfg(test)]
fn decode_with(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables, fused: bool, avx2: bool) -> Result<(), Error> {
    decode_with_policy(bc, src, dst, tables, fused, avx2, false)
}

#[cfg(test)]
fn decode_with_policy(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables, fused: bool, avx2: bool, avx_fused: bool) -> Result<(), Error> {
    decode_with_extended_policy(bc, src, dst, tables, DecodePolicy { fused, avx2, avx_fused, bc7_fused: false })
}

#[derive(Clone, Copy)]
struct DecodePolicy {
    fused: bool,
    avx2: bool,
    avx_fused: bool,
    bc7_fused: bool,
}

fn decode_with_extended_policy(
    bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables,
    policy: DecodePolicy,
) -> Result<(), Error> {
    let DecodePolicy { fused, avx2, avx_fused, bc7_fused } = policy;
    let block = match bc {
        1 | 4 => 8,
        2 | 3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if dst.is_empty() || !dst.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let blocks = dst.len() / block;
    let (widths, per): (&[u8], usize) = match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
        2 => (&[3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 5, 4, 7, 7], 2),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
        _ => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
    };
    let stride = widths.len() * per;
    let total = blocks * stride;
    // Reuse a per-thread scratch buffer (capped at 1 MiB) so repeated streaming
    // decodes do not allocate and zero-page on every texture request.
    thread_local! {
        static RECORDS: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    // In the plain formats every complete record can immediately
    // become its final BC block, using the same 256-block history. Keep
    // the decoded blocks in the existing capped scratch until the entire
    // lane stream succeeds: a bad stream must not write the destination,
    // including title pages or a mip buffer with other requests pending.
    // A record is 1.5 times its BC block; this removes the full record
    // materialization and second record walk in exchange for one final
    // copy of the smaller decoded bytes.
    if ((fused && !avx2) || (avx_fused && avx2)) && matches!(bc, 1 | 3 | 4 | 5) {
        return RECORDS.with(|cell| {
            with_fused_records(&mut cell.borrow_mut(), total, dst.len(), |scratch| {
                decode_plain_fused(bc, tables, (widths, per), src, scratch, block, avx2)?;
                dst.copy_from_slice(scratch);
                Ok(())
            })
        });
    }
    if bc == 7 && bc7_fused {
        return RECORDS.with(|cell| {
            with_fused_records(&mut cell.borrow_mut(), total, dst.len(), |scratch| {
                decode_bc7_fused(tables, widths, per, src, dst, scratch, avx2)
            })
        });
    }
    RECORDS.with(|cell| with_records(&mut cell.borrow_mut(), total, |records| {
        lanes_decode(tables, widths, per, blocks, src, records, avx2)?;
        let records = records.chunks_exact(stride);
        let out = dst.chunks_exact_mut(block);
        let t = tables;
        match bc {
            1 => plain(records, out, &t.bc1, &BC1, |s| bc1_residual(t, s), bc1_pack),
            2 => bc2(records, out, t),
            3 => plain(records, out, &t.bc3, &BC3, |s| bc3_residual(t, s), bc3_pack),
            4 => plain(records, out, &t.bc4, &BC4, |s| bc4_residual(t, s), bc4_pack),
            5 => plain(records, out, &t.bc5, &BC5, |s| bc5_residual(t, s), bc5_pack),
            6 => bc6(records, out, &t.bc6),
            _ => bc7(records, out, t),
        }
    }))
}

/// The scratch cap applies to failures as well as successful decodes. Take
/// the allocation out of the TLS cache before calling either decoding stage;
/// an early error (or unwind) cannot leave an oversized allocation cached.
fn with_records<R>(cached: &mut Vec<u8>, total: usize, work: impl FnOnce(&mut [u8]) -> R) -> R {
    let mut records = std::mem::take(cached);
    if records.len() < total {
        records.resize(total, 0);
    }
    let result = work(&mut records[..total]);
    if records.capacity() <= MAX_RETAINED_RECORDS {
        *cached = records;
    }
    result
}

fn with_fused_records<R>(
    cached: &mut Vec<u8>,
    old_total: usize,
    decoded: usize,
    work: impl FnOnce(&mut [u8]) -> R,
) -> R {
    let result = with_records(cached, decoded, work);
    // Do not retain a request whose old record scratch exceeded the cap.
    if old_total > MAX_RETAINED_RECORDS {
        *cached = Vec::new();
    }
    result
}

#[cfg(test)]
#[test]
fn fused_scratch_retention_preserves_original_oversize_policy() {
    let mut cached = Vec::new();
    let address = with_fused_records(&mut cached, 24, 16, |s| s.as_ptr() as usize);
    assert_eq!(with_fused_records(&mut cached, 12, 8, |s| s.as_ptr() as usize), address);
    assert!(cached.capacity() <= MAX_RETAINED_RECORDS);
    // First whole BC1/4 record size beyond cap; decoded bytes still fit.
    let blocks = MAX_RETAINED_RECORDS / 12 + 1;
    for success in [true, false] {
        with_fused_records(&mut cached, 24, 16, |_| ());
        let result = with_fused_records(&mut cached, 12 * blocks, 8 * blocks, |_| {
            if success { Ok(()) } else { Err(Error("synthetic failure")) }
        });
        assert_eq!(result.is_ok(), success);
        assert_eq!(cached.capacity(), 0);
    }
    // A request larger than the cap even after fusion cannot remain cached.
    let blocks = MAX_RETAINED_RECORDS / 16 + 1;
    with_fused_records(&mut cached, 24 * blocks, 16 * blocks, |_| ());
    assert_eq!(cached.capacity(), 0);
}

#[cfg(test)]
#[test]
fn failed_large_record_decode_does_not_pin_worker_scratch() {
    let mut cached = Vec::new();
    let address = with_records(&mut cached, 128, |records| records.as_ptr() as usize);
    assert_eq!(with_records(&mut cached, 64, |records| records.as_ptr() as usize), address);
    let failed = with_records(&mut cached, MAX_RETAINED_RECORDS + 1, |_| Err::<(), _>(Error("synthetic failure")));
    assert_eq!(failed, Err(Error("synthetic failure")));
    assert_eq!(cached.capacity(), 0);
    with_records(&mut cached, 16, |records| assert_eq!(records, &[0; 16]));
    assert!(cached.capacity() <= MAX_RETAINED_RECORDS);
}

// Lanes.

#[derive(Clone, Copy)]
struct Lane<'t> {
    /// Symbol bits - 1 at the full alphabet.
    width: u8,
    /// 0 header, 1 length (low byte), 2 length high byte, 3 payload.
    phase: u8,
    long: bool,
    reset: bool,
    model: &'t Model,
    need: bool,
    latch: Option<u8>,
    out: Option<u8>,
    stalled: bool,
    x: u32,
    left: u32,
}

impl<'t> Lane<'t> {
    fn new(width: u8, model: &'t Model) -> Self {
        Lane {
            width,
            phase: 0,
            long: false,
            reset: false,
            model,
            need: true,
            latch: None,
            out: None,
            stalled: false,
            x: 0,
            left: 0,
        }
    }

    /// One step: take the latched byte (header, length or payload) and
    /// decode at most one symbol.
    #[inline(always)]
    fn step(&mut self, t: &'t Tables) {
        if self.phase != 3 {
            let Some(b) = self.latch.take() else {
                return;
            };
            self.need = true;
            match self.phase {
                0 => {
                    // The top two bits shrink the alphabet; width >= 3.
                    let group = self.width - (b >> 6);
                    // group <= 7, so the index is below 128 (the mask only tells the compiler).
                    self.model = &t.models[usize::from(group * 16 + (b & 15)) & (MODELS - 1)];
                    self.reset = b & 0x10 != 0;
                    self.long = b & 0x20 != 0;
                    self.left = 0;
                    self.phase = 1;
                }
                1 if self.long => {
                    self.left = b.into();
                    self.phase = 2;
                }
                1 => {
                    self.left = u32::from(b) + 1;
                    self.phase = 3;
                }
                _ => {
                    self.left = (u32::from(b) << 8 | self.left) + 257;
                    self.phase = 3;
                }
            }
            return;
        }
        let mut x = self.x;
        if x < LOW
            && let Some(b) = self.latch.take()
        {
            self.left = self.left.wrapping_sub(1);
            x = x << 8 | u32::from(b);
        }
        self.need = self.left != 0 && self.latch.is_none();
        if x > LOW {
            let m = self.model;
            let slot = x & 0xffff;
            // The bucket: the last whose start is at or below the slot; later
            // buckets that start inside the window are stepped over.
            let e = &m.bucket[bucket_of(m, slot) & 15];
            let offset = slot - u32::from(e.start);
            let q = ((u64::from(offset) * e.recip) >> 32) as u32;
            let rem = offset.wrapping_sub(u32::from(e.adj)).wrapping_sub(q.wrapping_mul(e.freq));
            self.x = (x >> 16).wrapping_mul(e.freq).wrapping_add(rem);
            self.out = Some(e.base.wrapping_add(q as u8));
        } else if self.left != 0 {
            // At exactly 2^24 the lane neither reads nor decodes again; only a
            // lane that has delivered its symbols may end up there.
            self.x = x;
        } else {
            // The fragment ends; a byte read in this step does not reach the carried state.
            self.phase = 0;
            self.need = self.latch.is_none();
            if self.reset {
                self.x = 0;
            }
        }
    }
}

/// The bucket holding `slot` (below 65536): the last whose start is at or
/// below it. The window table gives the bucket of the window's first slot;
/// later buckets that start inside the window are stepped over.
#[inline(always)]
fn bucket_of(m: &Model, slot: u32) -> usize {
    let mut b = usize::from(m.window[(slot >> 8) as usize]);
    while m.starts[b] <= slot {
        b += 1;
    }
    b
}

/// Decodes `per` symbols per block on every lane into `records` (one record
/// of `widths.len() * per` symbols per block), taking input from `fetch`
/// (given the lane that takes the byte) in the order of the schedule: each
/// round the lanes step in order and take at most 8 bytes between them.
// shortcut: one lane step at a time; if texture streaming needs more, run the
// schedule only to split the input per lane and decode the lanes apart.
// Measured offline on one core (x86-64-v3, 295 recorded streams, output MB/s,
// before -> after the model/bucket tables were merged into one record per
// model, the bucket search made free of the b == 0 branch, and the source read
// by index): BC1 102 -> 133, BC2 70 -> 85, BC3 107 -> 138, BC4 109 -> 135,
// BC5 114 -> 144, BC6 44 -> 53, BC7 50 -> 61. The lane stage is 75-85 % of a
// decode; zlib over the packed bytes (about 650 MB/s) is the rest of a request.
fn lanes(
    t: &Tables,
    widths: &[u8],
    per: usize,
    blocks: usize,
    fetch: impl FnMut(usize) -> Option<u8>,
    records: &mut [u8],
) -> Result<(), Error> {
    lanes_core::<false>(t, widths, per, blocks, fetch, records, |_, _| {})
}

/// With STREAM the same schedule writes into a single record, emitted
/// only when every lane has delivered every symbol for that block.
fn lanes_core<const STREAM: bool>(
    t: &Tables,
    widths: &[u8],
    per: usize,
    blocks: usize,
    mut fetch: impl FnMut(usize) -> Option<u8>,
    records: &mut [u8],
    mut emit: impl FnMut(usize, &[u8]),
) -> Result<(), Error> {
    let mut lanes = [Lane::new(0, &t.models[0]); 16];
    let lanes = &mut lanes[..widths.len()];
    for (lane, &width) in lanes.iter_mut().zip(widths) {
        lane.width = width;
    }
    let stride = widths.len() * per;
    let full = (1u32 << widths.len()) - 1;
    let (mut pos, mut done, mut idle) = (0, 0u32, 0);
    // Where symbol `pos` of lane 0 goes; lane j's is `per * j` further on.
    let mut at = 0;
    let total_pos = blocks * per;
    assert!(records.len() >= if STREAM { stride } else { blocks * stride });
    macro_rules! advance {
        () => {{
            pos += 1;
            if pos.is_multiple_of(per) {
                if STREAM {
                    emit(pos / per - 1, &records[..stride]);
                    at = 0;
                } else {
                    at += stride - per + 1;
                }
            } else {
                at += 1;
            }
            done = 0;
        }};
    }
    while pos < total_pos {
        // Steady-state fast path: all lanes in payload phase, unstalled,
        // no pending outputs (`done == 0`), and every lane has `left > 1` so
        // no fragment ends during `fast_rounds`.
        if done == 0 && lanes.iter().all(|l| l.phase == 3 && !l.stalled && l.left > 1 && l.out.is_none()) {
            let mut fast_rounds = lanes.iter().map(|l| l.left - 1).min().unwrap_or(0).min((total_pos - pos) as u32);
            while fast_rounds > 0 {
                fast_rounds -= 1;
                let mut taken = 0usize;
                let mut all_delivered = true;
                for (j, lane) in lanes.iter_mut().enumerate() {
                    let mut x = lane.x;
                    if x < LOW
                        && let Some(b) = lane.latch.take()
                    {
                        lane.left -= 1;
                        x = x << 8 | u32::from(b);
                    }
                    let need = lane.latch.is_none();
                    lane.need = need;
                    let before = taken;
                    let delivered = if x > LOW {
                        let m = lane.model;
                        let slot = x & 0xffff;
                        let e = &m.bucket[bucket_of(m, slot) & 15];
                        let offset = slot - u32::from(e.start);
                        let q = ((u64::from(offset) * e.recip) >> 32) as u32;
                        let rem = offset.wrapping_sub(u32::from(e.adj)).wrapping_sub(q.wrapping_mul(e.freq));
                        lane.x = (x >> 16).wrapping_mul(e.freq).wrapping_add(rem);
                        Some(e.base.wrapping_add(q as u8))
                    } else {
                        lane.x = x;
                        None
                    };
                    if need && taken < ROUND_BYTES
                        && let Some(b) = fetch(j)
                    {
                        lane.latch = Some(b);
                        taken += 1;
                    }
                    let stalled = need && before >= ROUND_BYTES;
                    lane.stalled = stalled;
                    if !stalled && let Some(sym) = delivered {
                        // SAFETY: at is either the position in the full
                        // records array, or pos % per in the single record;
                        // pos < blocks * per and the corresponding length
                        // was checked above.
                        unsafe { *records.get_unchecked_mut(at + j * per) = sym };
                        done |= 1 << j;
                    } else {
                        lane.out = delivered;
                        all_delivered = false;
                    }
                }
                if all_delivered {
                    advance!();
                    idle = 0;
                    continue;
                }
                if done == full {
                    advance!();
                    idle = 0;
                } else {
                    idle = if taken > 0 || done != 0 { 0 } else { idle + 1 };
                    if idle > 3 {
                        return Err(Error("the stream ends early or is corrupt"));
                    }
                }
                break;
            }
            continue;
        }
        let (mut taken, mut moved) = (0, false);
        for (j, lane) in lanes.iter_mut().enumerate() {
            let bit = 1 << j;
            let before = taken;
            if !lane.stalled {
                lane.step(t);
            }
            let waiting = lane.out.is_some() && done & bit != 0;
            if lane.need && !waiting && taken < ROUND_BYTES {
                // Past the end nothing arrives; in a valid stream only finished lanes ask there.
                if let Some(b) = fetch(j) {
                    lane.latch = Some(b);
                    taken += 1;
                }
            }
            lane.stalled = (lane.need && before >= ROUND_BYTES) || waiting;
            if !lane.stalled
                && let Some(sym) = lane.out.take()
            {
                records[at + j * per] = sym;
                done |= bit;
                moved = true;
            }
        }
        if done == full {
            advance!();
            moved = true;
        }
        // Nothing read and nothing delivered for a few rounds: no lane can go on.
        idle = if taken > 0 || moved { 0 } else { idle + 1 };
        if idle > 3 {
            return Err(Error("the stream ends early or is corrupt"));
        }
    }
    Ok(())
}

/// `VICTORY_BCPACK_AVX2=1`: opt into the vectorized lane schedule on AVX2 hosts.
/// The scalar decoder stays available, including for BC2's 15-lane layout.
fn avx2_requested() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("VICTORY_BCPACK_AVX2").is_some_and(|v| v == "1")
            && std::arch::is_x86_feature_detected!("avx2"))
    }
    #[cfg(not(target_arch = "x86_64"))]
    { false }
}

fn lanes_decode(
    t: &Tables,
    widths: &[u8],
    per: usize,
    blocks: usize,
    src: &[u8],
    records: &mut [u8],
    avx2: bool,
) -> Result<(), Error> {
    #[cfg(not(target_arch = "x86_64"))]
    let _ = avx2;
    #[cfg(target_arch = "x86_64")]
    {
        if avx2 && matches!((widths.len(), per), (12, 1 | 2) | (16, 2))
            && std::arch::is_x86_feature_detected!("avx2")
        {
            // SAFETY: the host supports AVX2 and the SIMD entry checks the row layout.
            return unsafe { simd::lanes_avx2(t, widths, per, blocks, src, records) };
        }
    }
    let mut cursor = 0usize;
    lanes(t, widths, per, blocks, |_| {
        let b = src.get(cursor).copied();
        cursor += usize::from(b.is_some());
        b
    }, records)
}

// AVX2 lane scheduler adapted from VODKA (skuza-oss, efcd2ae), GPL-3.0-or-later.
// Keep it here so SOURCE also fingerprints the SIMD decoder for the storage cache.
#[cfg(target_arch = "x86_64")]
mod simd {
    use std::arch::x86_64::*;

    use super::{Error, LOW, MODELS, Model, ROUND_BYTES, Tables};

    /// Derived solely from the validated scalar models; allocated on first SIMD use.
    pub(super) struct DecodeTables {
        start_m1_bias: Box<[[u16; 8]; MODELS]>,
        /// Interleaved `(start_freq | (recip << 32))` so each index hits one cache line.
        sf_rc: Box<[u64; MODELS * 16]>,
    }

    impl DecodeTables {
        fn new(models: &[Model; MODELS]) -> Self {
            let mut tables = Self {
                start_m1_bias: Box::new([[0; 8]; MODELS]),
                sf_rc: Box::new([0; MODELS * 16]),
            };
            for (m, model) in models.iter().enumerate() {
                for k in 0..8 {
                    tables.start_m1_bias[m][k] = ((model.starts[k] - 1) as u16) ^ 0x8000;
                }
                for b in 0..m / 16 + 2 {
                    let e = model.bucket[b];
                    let i = m * 16 + b;
                    let sf = (u32::from(e.start) + u32::from(e.adj)) | (e.freq << 16);
                    // A unit frequency has a reciprocal of 2^32; use the sentinel 1.
                    let rc = if b != 0 && e.freq == 1 { 1 } else { e.recip as u32 };
                    tables.sf_rc[i] = u64::from(sf) | (u64::from(rc) << 32);
                }
            }
            tables
        }
    }

    #[repr(C, align(64))]
    struct Align64<T>(T);

    /// Base symbol of each bucket: `[0, 1, 2, 4, 8, 16, 32, 64, 128, ...]`.
    const BASE_SYM_LUT: [u8; 16] = [0, 1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0];

    /// For each 8-bit mask `m`, `EXPAND_SHUF[m][i]` gives the contiguous source
    /// byte index `popcnt(m & ((1 << i) - 1))` when bit `i` is set, else `0x80`.
    const EXPAND_SHUF: [[u8; 8]; 256] = {
        let mut table = [[0x80u8; 8]; 256];
        let mut m = 0usize;
        while m < 256 {
            let mut idx = 0u8;
            let mut i = 0usize;
            while i < 8 {
                if (m >> i) & 1 != 0 {
                    table[m][i] = idx;
                    idx += 1;
                }
                i += 1;
            }
            m += 1;
        }
        table
    };

    /// For each 8-bit mask `m`, `EXPAND_BLEND[m][i]` is `0xFF` when bit `i` is
    /// set and `0x00` when clear (for `vblendvb` / byte masking).
    const EXPAND_BLEND: [[u8; 8]; 256] = {
        let mut table = [[0u8; 8]; 256];
        let mut m = 0usize;
        while m < 256 {
            let mut i = 0usize;
            while i < 8 {
                if (m >> i) & 1 != 0 {
                    table[m][i] = 0xff;
                }
                i += 1;
            }
            m += 1;
        }
        table
    };

    #[target_feature(enable = "bmi2")]
    #[inline]
    unsafe fn pdep_low_bits(want: u16, count: u32) -> u16 {
        // `count <= ROUND_BYTES (8)`, so `(1u32 << count) - 1` never overflows.
        _pdep_u32((1u32 << count) - 1, u32::from(want)) as u16
    }

    #[inline(always)]
    fn schedule_take(want: u16, src_rem: usize, has_bmi2: bool) -> (usize, u16, u16) {
        let total_wants = want.count_ones() as usize;
        if total_wants <= ROUND_BYTES && total_wants <= src_rem {
            return (total_wants, want, 0);
        }
        let can_take = total_wants.min(ROUND_BYTES).min(src_rem);
        let take = if has_bmi2 {
            // SAFETY: `has_bmi2` guarantees BMI2 support and `can_take <= 8`.
            unsafe { pdep_low_bits(want, can_take as u32) }
        } else {
            let mut take = 0u16;
            let mut rem = want;
            for _ in 0..can_take {
                let lowbit = rem & rem.wrapping_neg();
                take |= lowbit;
                rem ^= lowbit;
            }
            take
        };
        let overflow = if can_take == ROUND_BYTES && total_wants > ROUND_BYTES {
            want ^ take
        } else {
            0
        };
        (can_take, take, overflow)
    }

    #[inline(always)]
    fn read_u64_tail(src: &[u8], src_pos: usize) -> u64 {
        if src_pos + 8 <= src.len() {
            // SAFETY: checked `src_pos + 8 <= src.len()`.
            unsafe { src.as_ptr().add(src_pos).cast::<u64>().read_unaligned() }
        } else {
            let mut tmp = [0u8; 8];
            let rem = src.len() - src_pos;
            tmp[..rem].copy_from_slice(&src[src_pos..]);
            u64::from_le_bytes(tmp)
        }
    }

    #[inline(always)]
    unsafe fn flush_row(
        records: &mut [u8],
        n_lanes: usize,
        per: usize,
        stride: usize,
        pos: usize,
        row0: &mut __m128i,
        row_syms: __m128i,
    ) {
        if per == 1 {
            // 12 lanes, 1 symbol/block => 12 bytes exact at `pos * 12`.
            let base = pos * stride;
            debug_assert!(base + 12 <= records.len());
            // SAFETY: `pos < blocks`, `stride == 12`, `records.len() == blocks * 12`.
            unsafe {
                let dst = records.as_mut_ptr().add(base);
                _mm_storel_epi64(dst.cast(), row_syms);
                let hi = _mm_extract_epi32::<2>(row_syms) as u32;
                dst.add(8).cast::<u32>().write_unaligned(hi);
            }
        } else if pos & 1 == 0 {
            *row0 = row_syms;
        } else {
            let base = (pos >> 1) * stride;
            debug_assert!(base + stride <= records.len());
            // SAFETY: `pos >> 1 < blocks`, `stride == n_lanes * 2` (24 or 32).
            unsafe {
                let lo16 = _mm_unpacklo_epi8(*row0, row_syms);
                let hi16 = _mm_unpackhi_epi8(*row0, row_syms);
                let dst = records.as_mut_ptr().add(base);
                _mm_storeu_si128(dst.cast(), lo16);
                if n_lanes == 16 {
                    _mm_storeu_si128(dst.add(16).cast(), hi16);
                } else {
                    _mm_storel_epi64(dst.add(16).cast(), hi16);
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn avx2_mask_blend_u8(m: u16) -> __m128i {
        _mm_set_epi64x(
            u64::from_le_bytes(EXPAND_BLEND[(m >> 8) as usize]) as i64,
            u64::from_le_bytes(EXPAND_BLEND[(m & 0xff) as usize]) as i64,
        )
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn avx2_mask_u32_lo_hi(m: u16) -> (__m256i, __m256i) {
        // SAFETY: this function also requires AVX2.
        let b = unsafe { avx2_mask_blend_u8(m) };
        let lo = _mm256_cvtepi8_epi32(b);
        let hi = _mm256_cvtepi8_epi32(_mm_srli_si128::<8>(b));
        (lo, hi)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn avx2_decode_half(
        x_cur: __m256i,
        b32: __m256i,
        model_shl4: __m256i,
        sf_rc_ptr: *const i64,
        v_0xffff: __m256i,
        v_one: __m256i,
    ) -> (__m256i, __m256i) {
        let idx = _mm256_or_si256(model_shl4, b32);
        // SAFETY: model indices are below MODELS and buckets are below 16, including inactive lanes.
        let (g_lo, g_hi) = unsafe {
            (
                _mm256_i32gather_epi64::<8>(sf_rc_ptr, _mm256_castsi256_si128(idx)),
                _mm256_i32gather_epi64::<8>(sf_rc_ptr, _mm256_extracti128_si256::<1>(idx)),
            )
        };
        let s_lo = _mm256_shuffle_epi32::<0b11_01_10_00>(g_lo);
        let s_hi = _mm256_shuffle_epi32::<0b11_01_10_00>(g_hi);
        let sf = _mm256_permute4x64_epi64::<0xD8>(_mm256_unpacklo_epi64(s_lo, s_hi));
        let rc = _mm256_permute4x64_epi64::<0xD8>(_mm256_unpackhi_epi64(s_lo, s_hi));

        let slot = _mm256_and_si256(x_cur, v_0xffff);
        let eff_start = _mm256_and_si256(sf, v_0xffff);
        let eff_freq = _mm256_srli_epi32(sf, 16);
        let offset = _mm256_sub_epi32(slot, eff_start);

        let prod_even = _mm256_mul_epu32(offset, rc);
        let prod_odd = _mm256_mul_epu32(_mm256_srli_epi64(offset, 32), _mm256_srli_epi64(rc, 32));
        let q_even = _mm256_srli_epi64(prod_even, 32);
        let q_mul = _mm256_blend_epi32::<0xAA>(q_even, prod_odd);
        let unit_m = _mm256_cmpeq_epi32(rc, v_one);
        let q = _mm256_blendv_epi8(q_mul, offset, unit_m);

        // Algebraic identity mod 2^32:
        // `(x >> 16) * f + (offset - q * f) == ((x >> 16) - q) * f + offset`.
        let x_dec = _mm256_add_epi32(
            _mm256_mullo_epi32(_mm256_sub_epi32(_mm256_srli_epi32(x_cur, 16), q), eff_freq),
            offset,
        );
        (x_dec, q)
    }

    /// Four-lane variant for the upper half of 12-lane layouts (lanes 8..11):
    /// one 256-bit gather loads all 4 `(start_freq, recip)` pairs in one shot.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn avx2_decode_half_4(
        x_cur: __m256i,
        b32: __m256i,
        model_shl4: __m256i,
        sf_rc_ptr: *const i64,
        v_0xffff: __m128i,
        v_one: __m128i,
    ) -> (__m256i, __m256i) {
        let x4 = _mm256_castsi256_si128(x_cur);
        let idx = _mm_or_si128(_mm256_castsi256_si128(model_shl4), _mm256_castsi256_si128(b32));
        // SAFETY: model indices are below MODELS and buckets are below 16.
        let g = unsafe { _mm256_i32gather_epi64::<8>(sf_rc_ptr, idx) };
        let shuf = _mm256_shuffle_epi32::<0b11_01_10_00>(g);
        let lo128 = _mm256_castsi256_si128(shuf);
        let hi128 = _mm256_extracti128_si256::<1>(shuf);
        let sf = _mm_unpacklo_epi64(lo128, hi128);
        let rc = _mm_unpackhi_epi64(lo128, hi128);

        let slot = _mm_and_si128(x4, v_0xffff);
        let eff_start = _mm_and_si128(sf, v_0xffff);
        let eff_freq = _mm_srli_epi32(sf, 16);
        let offset = _mm_sub_epi32(slot, eff_start);

        let prod_even = _mm_mul_epu32(offset, rc);
        let prod_odd = _mm_mul_epu32(_mm_srli_epi64(offset, 32), _mm_srli_epi64(rc, 32));
        let q_even = _mm_srli_epi64(prod_even, 32);
        let q_mul = _mm_blend_epi32::<0x0A>(q_even, prod_odd);
        let unit_m = _mm_cmpeq_epi32(rc, v_one);
        let q = _mm_blendv_epi8(q_mul, offset, unit_m);

        let x_dec = _mm_add_epi32(
            _mm_mullo_epi32(_mm_sub_epi32(_mm_srli_epi32(x4, 16), q), eff_freq),
            offset,
        );
        (_mm256_zextsi128_si256(x_dec), _mm256_zextsi128_si256(q))
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn lanes_avx2(
        t: &Tables,
        widths: &[u8],
        per: usize,
        blocks: usize,
        src: &[u8],
        records: &mut [u8],
    ) -> Result<(), Error> {
        // SAFETY: same feature and checked layout in core.
        unsafe { lanes_avx2_core::<false>(t, widths, per, blocks, src, records, |_, _| {}) }
    }

    /// Same scheduler, but deliver each complete record synchronously.
    /// The receiver borrows a fixed scratch, never the whole record array.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn lanes_avx2_stream(
        t: &Tables, widths: &[u8], per: usize, blocks: usize, src: &[u8],
        emit: impl FnMut(usize, &[u8]),
    ) -> Result<(), Error> {
        let mut record = [0u8; 32];
        // SAFETY: core checks layout and the local record fits every accepted stride.
        unsafe { lanes_avx2_core::<true>(t, widths, per, blocks, src, &mut record, emit) }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn lanes_avx2_core<const STREAM: bool>(
        t: &Tables,
        widths: &[u8],
        per: usize,
        blocks: usize,
        src: &[u8],
        records: &mut [u8],
        mut emit: impl FnMut(usize, &[u8]),
    ) -> Result<(), Error> {
        let n_lanes = widths.len();
        assert!(matches!((n_lanes, per), (12, 1 | 2) | (16, 2)));
        assert!(widths.iter().all(|&w| (3..=7).contains(&w)));
        let stride = n_lanes * per;
        if STREAM {
            assert!(records.len() >= stride);
        } else {
            assert!(blocks <= records.len() / stride);
        }
        let tables = t.simd.get_or_init(|| DecodeTables::new(&t.models));
        let active_mask: u16 = if n_lanes == 16 { 0xffff } else { 0x0fff };

        let mut width_arr = [0u8; 16];
        width_arr[..n_lanes].copy_from_slice(widths);

        let mut phase = [0u8; 16];
        let mut lane_s = Align64([[0u16; 16]; 8]);

        let mut stalled: u16 = 0;
        let mut need: u16 = active_mask;
        let mut has_latch: u16 = 0;
        let mut out_valid: u16 = 0;
        let mut in_phase3: u16 = 0;
        let mut reset_mask: u16 = 0;
        let mut long_mask: u16 = 0;

        let mut x_lo = _mm256_setzero_si256();
        let mut x_hi = _mm256_setzero_si256();
        let mut left_lo = _mm256_setzero_si256();
        let mut left_hi = _mm256_setzero_si256();
        let mut model_lo = _mm256_setzero_si256();
        let mut model_hi = _mm256_setzero_si256();
        let mut latch_bytes = _mm_setzero_si128();
        let mut out_bytes = _mm_setzero_si128();
        let mut row_syms = _mm_setzero_si128();
        let mut row0 = _mm_setzero_si128();

        let v_zero = _mm256_setzero_si256();
        let v_one = _mm256_set1_epi32(1);
        let v_sign = _mm256_set1_epi32(0x8000_0000u32 as i32);
        let v_low_bias = _mm256_set1_epi32((LOW ^ 0x8000_0000) as i32);
        let v_0xffff = _mm256_set1_epi32(0xffff);
        let v_0xffff_128 = _mm256_castsi256_si128(v_0xffff);
        let v_one_128 = _mm256_castsi256_si128(v_one);
        let v_8000 = _mm256_set1_epi16(0x8000u16 as i16);
        let has_bmi2 = std::arch::is_x86_feature_detected!("bmi2");
        let is_12 = n_lanes == 12;
        // SAFETY: BASE_SYM_LUT contains exactly 16 readable bytes.
        let base_sym_lut = unsafe { _mm_loadu_si128(BASE_SYM_LUT.as_ptr().cast()) };

        let sf_rc_ptr: *const i64 = tables.sf_rc.as_ptr().cast();

        let total_pos = blocks * per;
        let mut pos = 0usize;
        let mut done: u16 = 0;
        let mut idle = 0u32;
        let mut src_pos = 0usize;

        while pos < total_pos {
            let step_mask = active_mask & !stalled;
            let p3_mask = step_mask & in_phase3;
            let non_p3 = step_mask & !in_phase3;

            // 1. Header / length transitions (rare).
            if non_p3 != 0 {
                let mut m = non_p3 & has_latch;
                if m != 0 {
                    let mut latch_arr = [0u8; 16];
                    let mut left_arr = [0u32; 16];
                    let mut model_arr = [0u32; 16];
                    // SAFETY: each local array has room for the full vector stores.
                    unsafe {
                        _mm_storeu_si128(latch_arr.as_mut_ptr().cast(), latch_bytes);
                        _mm256_storeu_si256(left_arr.as_mut_ptr().cast(), left_lo);
                        _mm256_storeu_si256(left_arr.as_mut_ptr().add(8).cast(), left_hi);
                        _mm256_storeu_si256(model_arr.as_mut_ptr().cast(), model_lo);
                        _mm256_storeu_si256(model_arr.as_mut_ptr().add(8).cast(), model_hi);
                    }
                    while m != 0 {
                        let j = m.trailing_zeros() as usize;
                        let bit = 1u16 << j;
                        m ^= bit;
                        let b = latch_arr[j];
                        has_latch &= !bit;
                        need |= bit;
                        match phase[j] {
                            0 => {
                                let group = width_arr[j] - (b >> 6);
                                let model = usize::from(group * 16 + (b & 15));
                                model_arr[j] = (model as u32) << 4;
                                let s = &tables.start_m1_bias[model];
                                for k in 0..8 {
                                    lane_s.0[k][j] = s[k];
                                }
                                if b & 0x10 != 0 {
                                    reset_mask |= bit;
                                } else {
                                    reset_mask &= !bit;
                                }
                                if b & 0x20 != 0 {
                                    long_mask |= bit;
                                } else {
                                    long_mask &= !bit;
                                }
                                left_arr[j] = 0;
                                phase[j] = 1;
                            }
                            1 if long_mask & bit != 0 => {
                                left_arr[j] = u32::from(b);
                                phase[j] = 2;
                            }
                            1 => {
                                left_arr[j] = u32::from(b) + 1;
                                phase[j] = 3;
                                in_phase3 |= bit;
                            }
                            _ => {
                                left_arr[j] = (u32::from(b) << 8 | left_arr[j]) + 257;
                                phase[j] = 3;
                                in_phase3 |= bit;
                            }
                        }
                    }
                    // SAFETY: each local array has 16 initialized u32 values.
                    unsafe {
                        left_lo = _mm256_loadu_si256(left_arr.as_ptr().cast());
                        left_hi = _mm256_loadu_si256(left_arr.as_ptr().add(8).cast());
                        model_lo = _mm256_loadu_si256(model_arr.as_ptr().cast());
                        model_hi = _mm256_loadu_si256(model_arr.as_ptr().add(8).cast());
                    }
                }
            }

            // 2. Hot rANS step across all active phase-3 lanes in parallel (2 x 8-wide AVX2).
            if p3_mask != 0 {
                // SAFETY: AVX2 is required by this function; each aligned row has 16 u16s,
                // and gathers use validated model/bucket indices into the immutable decode tables.
                unsafe {
                    let lt_lo = _mm256_cmpgt_epi32(v_low_bias, _mm256_xor_si256(x_lo, v_sign));
                    let lt_hi = _mm256_cmpgt_epi32(v_low_bias, _mm256_xor_si256(x_hi, v_sign));
                    let lt_low = (_mm256_movemask_ps(_mm256_castsi256_ps(lt_lo)) as u16)
                        | ((_mm256_movemask_ps(_mm256_castsi256_ps(lt_hi)) as u16) << 8);

                    let consume = p3_mask & lt_low & has_latch;
                    let (x_cur_lo, x_cur_hi) = if consume != 0 {
                        let (cm_lo, cm_hi) = avx2_mask_u32_lo_hi(consume);
                        left_lo = _mm256_add_epi32(left_lo, cm_lo); // cm is -1 where set
                        left_hi = _mm256_add_epi32(left_hi, cm_hi);
                        let l_lo = _mm256_cvtepu8_epi32(latch_bytes);
                        let l_hi = _mm256_cvtepu8_epi32(_mm_srli_si128::<8>(latch_bytes));
                        let sh_lo = _mm256_or_si256(_mm256_slli_epi32(x_lo, 8), l_lo);
                        let sh_hi = _mm256_or_si256(_mm256_slli_epi32(x_hi, 8), l_hi);
                        has_latch &= !consume;
                        (
                            _mm256_blendv_epi8(x_lo, sh_lo, cm_lo),
                            _mm256_blendv_epi8(x_hi, sh_hi, cm_hi),
                        )
                    } else {
                        (x_lo, x_hi)
                    };

                    let lz_lo = _mm256_cmpeq_epi32(left_lo, v_zero);
                    let lz_hi = _mm256_cmpeq_epi32(left_hi, v_zero);
                    let left_zero = (_mm256_movemask_ps(_mm256_castsi256_ps(lz_lo)) as u16)
                        | ((_mm256_movemask_ps(_mm256_castsi256_ps(lz_hi)) as u16) << 8);
                    let left_nz = !left_zero;

                    let gt_lo = _mm256_cmpgt_epi32(_mm256_xor_si256(x_cur_lo, v_sign), v_low_bias);
                    let gt_hi = _mm256_cmpgt_epi32(_mm256_xor_si256(x_cur_hi, v_sign), v_low_bias);
                    let gt_low = (_mm256_movemask_ps(_mm256_castsi256_ps(gt_lo)) as u16)
                        | ((_mm256_movemask_ps(_mm256_castsi256_ps(gt_hi)) as u16) << 8);

                    let decode_mask = p3_mask & gt_low;
                    let carry_mask = p3_mask & !gt_low & left_nz;
                    let end_frag = p3_mask & !gt_low & left_zero;

                    need = (need & !p3_mask) | (p3_mask & (left_nz | end_frag) & !has_latch);

                    if decode_mask != 0 {
                        // Pack all 16 slots into one __m256i (16 x u16) for single-pass bucket search.
                        let sl_lo = _mm256_and_si256(x_cur_lo, v_0xffff);
                        let sl_hi = _mm256_and_si256(x_cur_hi, v_0xffff);
                        let slot16 =
                            _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(sl_lo, sl_hi));
                        let slot_b = _mm256_xor_si256(slot16, v_8000);
                        let c0 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[0].as_ptr().cast()),
                        );
                        let c1 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[1].as_ptr().cast()),
                        );
                        let c2 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[2].as_ptr().cast()),
                        );
                        let c3 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[3].as_ptr().cast()),
                        );
                        let c4 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[4].as_ptr().cast()),
                        );
                        let c5 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[5].as_ptr().cast()),
                        );
                        let c6 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[6].as_ptr().cast()),
                        );
                        let c7 = _mm256_cmpgt_epi16(
                            slot_b,
                            _mm256_load_si256(lane_s.0[7].as_ptr().cast()),
                        );
                        let s01 = _mm256_add_epi16(c0, c1);
                        let s23 = _mm256_add_epi16(c2, c3);
                        let s45 = _mm256_add_epi16(c4, c5);
                        let s67 = _mm256_add_epi16(c6, c7);
                        let neg_b16 = _mm256_add_epi16(
                            _mm256_add_epi16(s01, s23),
                            _mm256_add_epi16(s45, s67),
                        );
                        let b16 = _mm256_sub_epi16(v_zero, neg_b16);

                        let b32_lo = _mm256_cvtepu16_epi32(_mm256_castsi256_si128(b16));
                        let b32_hi = _mm256_cvtepu16_epi32(_mm256_extracti128_si256::<1>(b16));

                        let (x_dec_lo, q_lo) = if decode_mask & 0xff != 0 {
                            avx2_decode_half(
                                x_cur_lo, b32_lo, model_lo, sf_rc_ptr, v_0xffff, v_one,
                            )
                        } else {
                            (x_cur_lo, v_zero)
                        };
                        let (x_dec_hi, q_hi) = if decode_mask & 0xff00 == 0 {
                            (x_cur_hi, v_zero)
                        } else if is_12 {
                            avx2_decode_half_4(
                                x_cur_hi, b32_hi, model_hi, sf_rc_ptr, v_0xffff_128, v_one_128,
                            )
                        } else {
                            avx2_decode_half(
                                x_cur_hi, b32_hi, model_hi, sf_rc_ptr, v_0xffff, v_one,
                            )
                        };

                        // Pack 16 q values (0..128) and 16 b values (0..8) to bytes.
                        let q16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(q_lo, q_hi));
                        let q_bytes = _mm_packus_epi16(
                            _mm256_castsi256_si128(q16),
                            _mm256_extracti128_si256::<1>(q16),
                        );
                        let b_bytes = _mm_packus_epi16(
                            _mm256_castsi256_si128(b16),
                            _mm256_extracti128_si256::<1>(b16),
                        );
                        let base_sym = _mm_shuffle_epi8(base_sym_lut, b_bytes);
                        let sym_bytes = _mm_add_epi8(base_sym, q_bytes);
                        if decode_mask == active_mask {
                            out_bytes = sym_bytes;
                            out_valid = active_mask;
                            x_lo = x_dec_lo;
                            x_hi = x_dec_hi;
                        } else {
                            let dec_b = avx2_mask_blend_u8(decode_mask);
                            out_bytes = _mm_blendv_epi8(out_bytes, sym_bytes, dec_b);
                            out_valid |= decode_mask;

                            if carry_mask != 0 {
                                let (cy_lo, cy_hi) = avx2_mask_u32_lo_hi(carry_mask);
                                x_lo = _mm256_blendv_epi8(x_lo, x_cur_lo, cy_lo);
                                x_hi = _mm256_blendv_epi8(x_hi, x_cur_hi, cy_hi);
                            }
                            let (dm_lo, dm_hi) = avx2_mask_u32_lo_hi(decode_mask);
                            x_lo = _mm256_blendv_epi8(x_lo, x_dec_lo, dm_lo);
                            x_hi = _mm256_blendv_epi8(x_hi, x_dec_hi, dm_hi);
                        }
                    } else if carry_mask != 0 {
                        let (cy_lo, cy_hi) = avx2_mask_u32_lo_hi(carry_mask);
                        x_lo = _mm256_blendv_epi8(x_lo, x_cur_lo, cy_lo);
                        x_hi = _mm256_blendv_epi8(x_hi, x_cur_hi, cy_hi);
                    }

                    if end_frag != 0 {
                        let zero_x = end_frag & reset_mask;
                        if zero_x != 0 {
                            let (zx_lo, zx_hi) = avx2_mask_u32_lo_hi(zero_x);
                            x_lo = _mm256_andnot_si256(zx_lo, x_lo);
                            x_hi = _mm256_andnot_si256(zx_hi, x_hi);
                        }
                        in_phase3 &= !end_frag;
                        let mut em = end_frag;
                        while em != 0 {
                            let j = em.trailing_zeros() as usize;
                            phase[j] = 0;
                            em &= em - 1;
                        }
                    }
                }
            }

            // 3. Round-robin byte schedule with branchless vpshufb scatter.
            let waiting = out_valid & done;
            let want = need & !waiting;
            let (can_take, take_mask, overflow) = schedule_take(want, src.len() - src_pos, has_bmi2);

            if can_take > 0 {
                let raw = read_u64_tail(src, src_pos);
                let lo_m = (take_mask & 0xff) as usize;
                let hi_m = (take_mask >> 8) as usize;
                let lo_cnt = (lo_m as u32).count_ones();
                let raw_hi = raw.checked_shr(lo_cnt * 8).unwrap_or(0);
                // SAFETY: AVX2 is required; all scatter operands are registers or bounded tables.
                unsafe {
                    let src_vec = _mm_set_epi64x(raw_hi as i64, raw as i64);
                    let shuf_lo = u64::from_le_bytes(EXPAND_SHUF[lo_m]);
                    let shuf_hi = u64::from_le_bytes(EXPAND_SHUF[hi_m]) | 0x0808_0808_0808_0808;
                    let shuf = _mm_set_epi64x(shuf_hi as i64, shuf_lo as i64);
                    let expanded = _mm_shuffle_epi8(src_vec, shuf);
                    let blend = avx2_mask_blend_u8(take_mask);
                    latch_bytes = _mm_blendv_epi8(latch_bytes, expanded, blend);
                }
                has_latch |= take_mask;
                src_pos += can_take;
            }

            stalled = waiting | overflow;

            // 4. Deliver decoded symbols into current row; flush when all lanes finish `pos`.
            let deliver = out_valid & !stalled;
            if deliver != 0 {
                // SAFETY: AVX2 is required by this function.
                unsafe {
                    let deliv_b = avx2_mask_blend_u8(deliver);
                    row_syms = _mm_blendv_epi8(row_syms, out_bytes, deliv_b);
                }
                out_valid &= !deliver;
                done |= deliver;
                if done == active_mask {
                    // Streaming retains only the current record; paired rows
                    // assemble in exactly the same order as the buffered path.
                    let row_pos = if STREAM { pos % per } else { pos };
                    // SAFETY: the checked layout fits the full array or the
                    // single-record scratch; pos < blocks * per.
                    unsafe {
                        flush_row(records, n_lanes, per, stride, row_pos, &mut row0, row_syms);
                    }
                    if STREAM && row_pos + 1 == per {
                        emit(pos / per, &records[..stride]);
                    }
                    pos += 1;
                    done = 0;
                }
                idle = 0;
            } else if can_take > 0 {
                idle = 0;
            } else {
                idle += 1;
                if idle > 3 {
                    return Err(Error("the stream ends early or is corrupt"));
                }
            }
        }
        Ok(())
    }
}

// Blocks.

/// The record's endpoint and index references.
fn references(s: &[u8], paired: bool) -> (usize, usize) {
    let (d, ix) = if paired {
        (interleave(s[0], s[1]), interleave(s[2], s[3]))
    } else {
        (s[0], s[1])
    };
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

/// Two 4-bit symbols, the first on the even bits.
fn interleave(a: u8, b: u8) -> u8 {
    /// A nibble's bits moved to the even bit places.
    const SPREAD: [u8; 16] = {
        let mut t = [0u8; 16];
        let mut v = 0;
        while v < 16 {
            let mut k = 0;
            while k < 4 {
                t[v] |= ((v >> k & 1) << (2 * k)) as u8;
                k += 1;
            }
            v += 1;
        }
        t
    };
    SPREAD[usize::from(a & 15)] | SPREAD[usize::from(b & 15)] << 1
}

/// Block `i`'s reference `r`: 0 none, else `r` blocks back, before the first
/// block into the dictionary.
fn pick<'a, T>(i: usize, r: usize, history: &'a [T], dictionary: &'a [T], zero: &'a T) -> &'a T {
    match r {
        0 => zero,
        r if r <= i => &history[(i - r) % HISTORY],
        r => &dictionary[r - i - 1],
    }
}

/// Zigzag residual (0, -1, 1, -2, ...) modulo 2^bits.
fn zz(v: u8, bits: u32) -> u8 {
    let mask = ((1u32 << bits) - 1) as u8;
    ((v >> 1) ^ if v & 1 != 0 { mask } else { 0 }) & mask
}

/// Element bit-masks of the plain formats' endpoints and indices.
struct Widths {
    ep_mask: [u8; 8],
    ix_mask: [u8; 32],
    paired: bool,
}

const fn widths(ep: [u8; 8], ix3: usize, ix2: usize, paired: bool) -> Widths {
    let mut ep_mask = [0u8; 8];
    let mut k = 0;
    while k < 8 {
        ep_mask[k] = ((1u16 << ep[k]) - 1) as u8;
        k += 1;
    }
    let mut ix_mask = [0u8; 32];
    k = 0;
    while k < ix3 + ix2 {
        ix_mask[k] = if k < ix3 { 7 } else { 3 };
        k += 1;
    }
    Widths { ep_mask, ix_mask, paired }
}

const BC1: Widths = widths([5, 6, 5, 5, 6, 5, 0, 0], 0, 16, false);
const BC3: Widths = widths([5, 6, 5, 5, 6, 5, 8, 8], 16, 16, true);
const BC4: Widths = widths([8, 8, 0, 0, 0, 0, 0, 0], 16, 0, false);
const BC5: Widths = widths([8, 8, 8, 8, 0, 0, 0, 0], 32, 0, true);

fn plain<'a>(
    records: impl ExactSizeIterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    dictionary: &[Plain],
    w: &Widths,
    residual: impl Fn(&[u8]) -> Plain,
    pack: fn(&Plain, &mut [u8]),
) -> Result<(), Error> {
    thread_local! {
        static HIST: std::cell::RefCell<Box<[Plain; HISTORY]>> =
            std::cell::RefCell::new(Box::new([Plain::default(); HISTORY]));
    }
    HIST.with(|cell| {
        let mut history = cell.borrow_mut();
        let mut decoder = PlainDecoder::new(&mut history[..], dictionary, w, residual, pack);
        for (i, (s, block)) in records.zip(out).enumerate() {
            decoder.block(i, s, block);
        }
        Ok(())
    })
}

struct PlainDecoder<'a, F> {
    history: &'a mut [Plain],
    zero: Plain,
    dictionary: &'a [Plain],
    w: &'a Widths,
    residual: F,
    pack: fn(&Plain, &mut [u8]),
}

impl<'a, F: Fn(&[u8]) -> Plain> PlainDecoder<'a, F> {
    fn new(history: &'a mut [Plain], dictionary: &'a [Plain], w: &'a Widths, residual: F, pack: fn(&Plain, &mut [u8])) -> Self {
        Self {
            history,
            zero: Plain::default(),
            dictionary, w, residual, pack,
        }
    }

    fn block(&mut self, i: usize, s: &[u8], block: &mut [u8]) {
        let (ep_ref, ix_ref) = references(s, self.w.paired);
        let ep_ref = &pick(i, ep_ref, self.history, self.dictionary, &self.zero).ep;
        let ix_ref = &pick(i, ix_ref, self.history, self.dictionary, &self.zero).ix;
        let mut v = (self.residual)(s);
        for ((v, &r), &mask) in v.ep.iter_mut().zip(ep_ref).zip(&self.w.ep_mask) {
            *v = v.wrapping_add(r) & mask;
        }
        add_mask_32(&mut v.ix, ix_ref, &self.w.ix_mask);
        self.history[i % HISTORY] = v;
        (self.pack)(&v, block);
    }
}

#[inline(always)]
fn add_mask_32(dst: &mut [u8; 32], r: &[u8; 32], mask: &[u8; 32]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 detected; all three arrays are 32 bytes.
        unsafe { add_mask_32_avx2(dst, r, mask) };
        return;
    }
    for ((v, &r), &m) in dst.iter_mut().zip(r).zip(mask) {
        *v = v.wrapping_add(r) & m;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn add_mask_32_avx2(dst: &mut [u8; 32], r: &[u8; 32], mask: &[u8; 32]) {
    use std::arch::x86_64::*;
    // SAFETY: fixed 32-byte arrays; unaligned loads/stores are valid for any alignment.
    unsafe {
        let a = _mm256_loadu_si256(dst.as_ptr().cast());
        let b = _mm256_loadu_si256(r.as_ptr().cast());
        let m = _mm256_loadu_si256(mask.as_ptr().cast());
        _mm256_storeu_si256(dst.as_mut_ptr().cast(), _mm256_and_si256(_mm256_add_epi8(a, b), m));
    }
}

fn stream_plain(
    t: &Tables,
    (widths, per): (&[u8], usize),
    src: &[u8],
    out: &mut [u8],
    block: usize,
    avx2: bool,
    mut decoder: PlainDecoder<'_, impl Fn(&[u8]) -> Plain>,
) -> Result<(), Error> {
    #[cfg(target_arch = "x86_64")]
    if avx2 && std::arch::is_x86_feature_detected!("avx2") {
        let blocks = out.len() / block;
        // SAFETY: AVX2 detected; every plain-format lane layout is supported.
        // The output here is private transactional scratch, not title bytes.
        return unsafe {
            simd::lanes_avx2_stream(t, widths, per, blocks, src, |i, record| {
                decoder.block(i, record, &mut out[i * block..(i + 1) * block]);
            })
        };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = avx2;
    let mut cursor = 0usize;
    let mut row = [0u8; 32];
    let blocks = out.len() / block;
    lanes_core::<true>(
        t, widths, per, blocks,
        |_| {
            let b = src.get(cursor).copied();
            cursor += usize::from(b.is_some());
            b
        },
        &mut row[..widths.len() * per],
        |i, record| decoder.block(i, record, &mut out[i * block..(i + 1) * block]),
    )
}

fn decode_plain_fused(
    bc: u8,
    t: &Tables,
    layout: (&[u8], usize),
    src: &[u8],
    out: &mut [u8],
    block: usize,
    avx2: bool,
) -> Result<(), Error> {
    thread_local! {
        static HIST: std::cell::RefCell<Box<[Plain; HISTORY]>> =
            std::cell::RefCell::new(Box::new([Plain::default(); HISTORY]));
    }
    HIST.with(|cell| {
        let mut history = cell.borrow_mut();
        match bc {
            1 => stream_plain(t, layout, src, out, block, avx2, PlainDecoder::new(&mut history[..], &t.bc1, &BC1, |s| bc1_residual(t, s), bc1_pack)),
            3 => stream_plain(t, layout, src, out, block, avx2, PlainDecoder::new(&mut history[..], &t.bc3, &BC3, |s| bc3_residual(t, s), bc3_pack)),
            4 => stream_plain(t, layout, src, out, block, avx2, PlainDecoder::new(&mut history[..], &t.bc4, &BC4, |s| bc4_residual(t, s), bc4_pack)),
            5 => stream_plain(t, layout, src, out, block, avx2, PlainDecoder::new(&mut history[..], &t.bc5, &BC5, |s| bc5_residual(t, s), bc5_pack)),
            _ => unreachable!("only plain BC formats"),
        }
    })
}

/// BC2: 15 lanes, two symbols each a block. The record is the two references
/// (lanes 0-1, as in BC3), the 16 alpha residuals in pixel order (lanes 2-9,
/// 4 bits), the colour endpoints with each channel's two together (lanes
/// 10-12) and the colour index quads (lanes 13-14). Alpha travels with the
/// endpoint reference, not the index one. Worked out from the console
/// library's own decoder and checked against its output on the oracle's 30
/// BC2 chunks (all equal byte for byte).
fn bc2<'a>(
    records: impl ExactSizeIterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    t: &Tables,
) -> Result<(), Error> {
    let mut history = vec![Bc2::default(); records.len().min(HISTORY)];
    let zero = Bc2::default();
    for (i, (s, block)) in records.zip(out).enumerate() {
        let (ep_ref, ix_ref) = references(s, true);
        let ep_ref = &pick(i, ep_ref, &history, &t.bc2, &zero).ep;
        let ix_ref = &pick(i, ix_ref, &history, &t.bc2, &zero).ix;
        let mut v = Bc2::default();
        let colour = [(20, 5), (22, 6), (24, 5), (21, 5), (23, 6), (25, 5)];
        for (k, (at, bits)) in colour.into_iter().enumerate() {
            v.ep[k] = zz(s[at], bits).wrapping_add(ep_ref[k]) & ((1u8 << bits) - 1);
        }
        for k in 0..16 {
            v.ep[6 + k] = zz(s[4 + k], 4).wrapping_add(ep_ref[6 + k]) & 15;
        }
        quads(&t.rank2, &s[26..30], &mut v.ix);
        for (v, r) in v.ix.iter_mut().zip(ix_ref) {
            *v = v.wrapping_add(*r) & 3;
        }
        history[i % HISTORY] = v;
        bc2_pack(&v, block);
    }
    Ok(())
}

/// 2-bit index residuals: one symbol per 2x2 quad.
fn quads(rank: &[u8; 256], s: &[u8], ix: &mut [u8]) {
    for (q, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym)];
        let base = (q >> 1) * 8 + (q & 1) * 2;
        for (k, p) in [0, 1, 4, 5].into_iter().enumerate() {
            ix[base + p] = v >> (2 * k) & 3;
        }
    }
}

/// 3-bit index residuals: one symbol per two pixels in raster order.
fn pairs(rank: &[u8; 64], s: &[u8], ix: &mut [u8]) {
    for (k, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym & 63)];
        ix[2 * k] = v & 7;
        ix[2 * k + 1] = v >> 4 & 7;
    }
}

fn bc1_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    for (k, bits) in [5, 6, 5, 5, 6, 5].into_iter().enumerate() {
        v.ep[k] = zz(s[2 + k], bits);
    }
    quads(&t.rank1, &s[8..12], &mut v.ix);
    v
}

fn bc3_residual(t: &Tables, s: &[u8]) -> Plain {
    // Colour lanes carry each channel's two endpoints together.
    let mut v = Plain {
        ep: [
            zz(s[14], 5),
            zz(s[16], 6),
            zz(s[18], 5),
            zz(s[15], 5),
            zz(s[17], 6),
            zz(s[19], 5),
            zz(s[4], 8),
            zz(s[5], 8),
        ],
        ..Default::default()
    };
    pairs(&t.rank3a, &s[6..14], &mut v.ix[..16]);
    quads(&t.rank3c, &s[20..24], &mut v.ix[16..]);
    v
}

fn bc4_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    v.ep[..2].copy_from_slice(&[zz(s[2], 8), zz(s[3], 8)]);
    pairs(&t.rank4, &s[4..12], &mut v.ix[..16]);
    v
}

fn bc5_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    for k in 0..4 {
        v.ep[k] = zz(s[4 + k], 8);
    }
    pairs(&t.rank5, &s[8..24], &mut v.ix);
    v
}

/// Indices along the endpoint line -> BC1 and BC4 codes.
const BC1_CODE: [u32; 4] = [0, 2, 3, 1];
const BC4_CODE: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

fn bc1_color(ep: &[u8], ix: &[u8], out: &mut [u8]) {
    let c0 = u16::from(ep[0]) << 11 | u16::from(ep[1]) << 5 | u16::from(ep[2]);
    let c1 = u16::from(ep[3]) << 11 | u16::from(ep[4]) << 5 | u16::from(ep[5]);
    let bits = (0..16).fold(0, |acc, p| {
        acc | BC1_CODE[usize::from(ix[p] & 3)] << (2 * p)
    });
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&bits.to_le_bytes());
}

/// BC4 half: endpoints are kept 128 below their stored value.
fn bc4_alpha(e0: u8, e1: u8, ix: &[u8], out: &mut [u8]) {
    let bits = (0..16).fold(0u64, |acc, p| {
        acc | BC4_CODE[usize::from(ix[p] & 7)] << (16 + 3 * p)
    });
    let v = u64::from(e0 ^ 0x80) | u64::from(e1 ^ 0x80) << 8 | bits;
    out[..8].copy_from_slice(&v.to_le_bytes());
}

fn bc1_pack(v: &Plain, out: &mut [u8]) {
    bc1_color(&v.ep, &v.ix, out);
}

/// Explicit alpha, pixel `k` in bits 4k..4k+4, kept 8 below its stored
/// value like the BC4 endpoints; then the BC1 colour block.
fn bc2_pack(v: &Bc2, out: &mut [u8]) {
    let alpha = (0..16).fold(0u64, |acc, k| acc | u64::from(v.ep[6 + k] ^ 8) << (4 * k));
    out[..8].copy_from_slice(&alpha.to_le_bytes());
    bc1_color(&v.ep[..6], &v.ix, &mut out[8..]);
}

fn bc3_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[6], v.ep[7], &v.ix[..16], &mut out[..8]);
    bc1_color(&v.ep, &v.ix[16..], &mut out[8..]);
}

fn bc4_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[0], v.ep[1], &v.ix, out);
}

fn bc5_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[0], v.ep[1], &v.ix[..16], &mut out[..8]);
    bc4_alpha(v.ep[2], v.ep[3], &v.ix[16..], &mut out[8..]);
}

/// A byte's even and odd bits as two zigzag-coded 4-bit residuals.
fn nibbles(b: u8, odd_first: bool) -> [i16; 2] {
    /// Per byte: the zigzag residuals of its even bits and of its odd bits.
    const PAIRS: [[i16; 2]; 256] = {
        const fn half(v: u8) -> u8 {
            let mut acc = 0u8;
            let mut k = 0;
            while k < 4 {
                acc |= (v >> (2 * k) & 1) << k;
                k += 1;
            }
            acc
        }
        const fn z(u: u8) -> i16 {
            (u >> 1) as i16 ^ -((u & 1) as i16)
        }
        let mut t = [[0i16; 2]; 256];
        let mut b = 0;
        while b < 256 {
            t[b] = [z(half(b as u8)), z(half(b as u8 >> 1))];
            b += 1;
        }
        t
    };
    let [even, odd] = PAIRS[usize::from(b)];
    if odd_first { [odd, even] } else { [even, odd] }
}

/// Index residual plus reference, both left-aligned to 16 bits at their own
/// widths, back to `bits` bits (signed).
fn add_index(cur: i16, bits: u8, refv: i16, ref_bits: u8) -> i16 {
    let up = |v: i16, b: u8| {
        if b == 0 || b > 16 {
            0
        } else {
            (v as u16) << (16 - b)
        }
    };
    let sum = up(cur, bits).wrapping_add(up(refv, ref_bits)) as i16;
    if bits == 0 { 0 } else { sum >> (16 - bits) }
}

/// Little-endian bit writer for one 128-bit block.
#[derive(Default)]
struct Bits {
    v: u128,
    at: u32,
}

impl Bits {
    fn put(&mut self, value: u64, n: u32) {
        if n > 0 && self.at < 128 {
            self.v |= (u128::from(value) & ((1u128 << n) - 1)) << self.at;
        }
        self.at += n;
    }
}

// BC7.

/// Public BC7 anchor indices: second subset of two; second and third of three.
const ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

/// Endpoint bits of R G B A per mode (public), before p-bits and rotation.
const BC7_BITS: [[u8; 4]; 8] = [
    [4, 4, 4, 0],
    [6, 6, 6, 0],
    [5, 5, 5, 0],
    [7, 7, 7, 0],
    [5, 5, 5, 6],
    [7, 7, 7, 8],
    [7, 7, 7, 7],
    [5, 5, 5, 5],
];
/// Index bits of the primary and secondary sets per mode.
const BC7_INDEX: [[u8; 2]; 8] = [
    [3, 0],
    [3, 0],
    [2, 0],
    [2, 0],
    [3, 2],
    [2, 2],
    [4, 0],
    [2, 0],
];

fn pbits(mode: u16) -> bool {
    matches!(mode, 0 | 1 | 3 | 6 | 7)
}

/// Channel rotation bits; only BC7 modes 4 and 5 have a rotation field.
fn rotation(ctrl: u16) -> usize {
    if matches!(ctrl & 7, 4 | 5) {
        usize::from(ctrl >> 3 & 3)
    } else {
        0
    }
}

/// Channel precisions: the p-bit is red's lowest bit; rotation swaps alpha
/// with the rotated channel.
fn bc7_precision(ctrl: u16) -> [u8; 4] {
    let (mode, rot) = (ctrl & 7, rotation(ctrl));
    let mut p = BC7_BITS[usize::from(mode)];
    if rot != 0 {
        p.swap(3, rot - 1);
    } else if pbits(mode) {
        p[0] += 1;
    }
    p
}

#[inline(always)]
fn bc7_block(
    i: usize,
    s: &[u8],
    block: &mut [u8],
    t: &Tables,
    history: &mut [(Bc7Ep, Bc7Ix)],
    zero: &(Bc7Ep, Bc7Ix),
) -> Result<(), Error> {
    let (ep_ref, ix_ref) = references(s, true);
    let ctrl = t.ctrl7[usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31)];
    if ctrl == 0 {
        return Err(Error("unused BC7 control code"));
    }
    let mode = usize::from(ctrl & 7);
    let subsets = usize::from((ctrl & 0xff) >> 6);
    let prec = bc7_precision(ctrl);
    let three = subsets == 3;
    let or0 = |v: u8| if three { 0 } else { v };
    let if3 = |v: u8| if three { v } else { 0 };
    let stored = [
        [s[4], s[5], s[6], s[7], s[8], s[9], or0(s[10]), or0(s[11])],
        [
            s[12],
            s[13],
            s[14],
            s[15],
            s[16],
            s[17],
            or0(s[18]),
            or0(s[19]),
        ],
        [
            s[20],
            s[21],
            if3(s[10]),
            if3(s[11]),
            if3(s[18]),
            if3(s[19]),
            0,
            0,
        ],
    ];
    let r = &pick(i, ep_ref, history, &t.bc7, zero).0;
    let mut ep = Bc7Ep {
        ctrl,
        ..Default::default()
    };
    // Rows the reference lacks build on its first row.
    let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));
    let columns = if prec[3] > 0 { 8 } else { 6 };
    for c in 0..columns {
        let p = prec[c / 2];
        if p == 0 {
            continue;
        }
        let mask = 0xffffu16 << (16 - p);
        for (row, st) in stored.iter().enumerate().take(subsets) {
            let v = st[c];
            let residual =
                (u16::from(v >> 1) ^ (v & 1).wrapping_neg() as i8 as u16) << (16 - p);
            let base = r.rows[if row < common { row } else { 0 }][c] & mask;
            ep.rows[row][c] = base.wrapping_add(residual);
        }
    }
    let bits = BC7_INDEX[mode];
    let rx = &pick(i, ix_ref, history, &t.bc7, zero).1;
    let mut ix = Bc7Ix {
        bits,
        ..Default::default()
    };
    for (set, offsets) in [[22, 24, 26, 28], [12, 14, 16, 20]].into_iter().enumerate() {
        if bits[set] == 0 {
            continue;
        }
        for (k, o) in offsets.into_iter().enumerate() {
            for (b, &byte) in s[o..o + 2].iter().enumerate() {
                let pair = nibbles(byte, k < 3);
                for (h, &v) in pair.iter().enumerate() {
                    let p = 4 * k + 2 * b + h;
                    ix.ix[set][p] = add_index(v, bits[set], rx.ix[set][p], rx.bits[set]);
                }
            }
        }
    }
    history[i % HISTORY] = (ep, ix);
    bc7_pack(&ep, &ix, prec, block);
    Ok(())
}

thread_local! {
    static BC7_HIST: std::cell::RefCell<Box<[(Bc7Ep, Bc7Ix); HISTORY]>> =
        std::cell::RefCell::new(Box::new([(Bc7Ep::default(), Bc7Ix::default()); HISTORY]));
}

fn bc7<'a>(
    records: impl ExactSizeIterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    t: &Tables,
) -> Result<(), Error> {
    BC7_HIST.with(|cell| {
        let mut history = cell.borrow_mut();
        let zero = (Bc7Ep::default(), Bc7Ix::default());
        for (i, (s, block)) in records.zip(out).enumerate() {
            bc7_block(i, s, block, t, &mut history[..], &zero)?;
        }
        Ok(())
    })
}

/// Decode each complete lane record into the final-sized private scratch.
/// The buffered decoder first checks *all* lanes, then runs bc7_block until
/// its first error. Preserve exactly that publication and error precedence:
/// - a lane error wins and publishes nothing (even after a block error);
/// - successful lanes publish only the prefix preceding the first block
///   error, since bc7_block refuses an unused control before writing bytes;
/// - a successful decode publishes every block.
///
/// Only the private scratch and history can be changed during lane decode.
fn decode_bc7_fused(
    t: &Tables, widths: &[u8], per: usize, src: &[u8], dst: &mut [u8],
    scratch: &mut [u8], avx2: bool,
) -> Result<(), Error> {
    debug_assert_eq!((widths.len(), per), (16, 2));
    debug_assert_eq!(dst.len(), scratch.len());
    let blocks = dst.len() / 16;
    BC7_HIST.with(|cell| {
        let mut history = cell.borrow_mut();
        let zero = (Bc7Ep::default(), Bc7Ix::default());
        let mut first_error = None;
        let mut valid = 0;
        let mut emit = |i: usize, record: &[u8]| {
            // Still consume the complete lane schedule after a block
            // error; history and output stop at the first failed block.
            if first_error.is_none() {
                match bc7_block(i, record, &mut scratch[i*16..(i+1)*16], t, &mut history[..], &zero) {
                    Ok(()) => valid = (i+1)*16,
                    Err(e) => first_error = Some(e),
                }
            }
        };
        #[cfg(target_arch = "x86_64")]
        let lanes_result = if avx2 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 checked; BC7 is a supported 16-lane layout.
            unsafe { simd::lanes_avx2_stream(t, widths, per, blocks, src, &mut emit) }
        } else {
            bc7_scalar_stream(t, widths, per, blocks, src, &mut emit)
        };
        #[cfg(not(target_arch = "x86_64"))]
        let lanes_result = {
            let _ = avx2;
            bc7_scalar_stream(t, widths, per, blocks, src, &mut emit)
        };
        lanes_result?;
        dst[..valid].copy_from_slice(&scratch[..valid]);
        first_error.map_or(Ok(()), Err)
    })
}

fn bc7_scalar_stream(
    t: &Tables, widths: &[u8], per: usize, blocks: usize, src: &[u8],
    emit: impl FnMut(usize, &[u8]),
) -> Result<(), Error> {
    let mut cursor = 0;
    let mut record = [0u8; 32];
    lanes_core::<true>(t, widths, per, blocks, |_| {
        let b = src.get(cursor).copied();
        cursor += usize::from(b.is_some());
        b
    }, &mut record, emit)
}

fn bc7_pack(ep: &Bc7Ep, ix: &Bc7Ix, prec: [u8; 4], out: &mut [u8]) {
    let ctrl = ep.ctrl;
    let mode = ctrl & 7;
    let subsets = usize::from((ctrl & 0xff) >> 6);
    let part = usize::from(ctrl >> 8 & 63);
    let rot = rotation(ctrl);
    let mut w = Bits::default();
    w.put(1 << mode, u32::from(mode) + 1);
    match mode {
        0 => w.put(part as u64, 4),
        1 | 2 | 3 | 7 => w.put(part as u64, 6),
        4 => {
            w.put(rot as u64, 2);
            w.put(u64::from(ctrl >> 5 & 1), 1);
        }
        5 => w.put(rot as u64, 2),
        _ => {}
    }
    let ends = 2 * subsets;
    let field = |row: usize, col: usize, p: u8| u64::from(ep.rows[row][col] >> (16 - p));
    let mut order = [0, 1, 2, 3];
    if rot != 0 {
        order.swap(3, rot - 1);
    }
    for ch in order {
        let p = prec[ch];
        if p == 0 {
            continue;
        }
        let drop = u32::from(ch == 0 && pbits(mode));
        for e in 0..ends {
            w.put(field(e / 2, 2 * ch + e % 2, p) >> drop, u32::from(p) - drop);
        }
    }
    match mode {
        1 => (0..subsets).for_each(|row| w.put(field(row, 0, prec[0]) & 1, 1)),
        m if pbits(m) => (0..ends).for_each(|e| w.put(field(e / 2, e % 2, prec[0]) & 1, 1)),
        _ => {}
    }
    let anchor_mask: u16 = match subsets {
        2 => 1 | (1 << ANCHOR2[part]),
        3 => 1 | (1 << ANCHOR3A[part]) | (1 << ANCHOR3B[part]),
        _ => 1,
    };
    let mut indices = |set: usize| {
        let bits = ix.bits[set];
        for (p, &v) in ix.ix[set].iter().enumerate() {
            let n = u32::from(bits) - u32::from((anchor_mask >> p) & 1);
            w.put(u64::from(v as u16), n);
        }
    };
    match mode {
        4 => {
            indices(1);
            indices(0);
        }
        5 => {
            indices(0);
            indices(1);
        }
        _ => indices(0),
    }
    out.copy_from_slice(&w.v.to_le_bytes());
}

// BC6H.

/// Bits of endpoint 0, then of the other endpoints' R, G, B, per mode 1-14.
const BC6_BITS: [[u8; 4]; 15] = [
    [0; 4],
    [10, 5, 5, 5],
    [7, 6, 6, 6],
    [11, 5, 4, 4],
    [11, 4, 5, 4],
    [11, 4, 4, 5],
    [9, 5, 5, 5],
    [8, 6, 5, 5],
    [8, 5, 6, 5],
    [8, 5, 5, 6],
    [6, 6, 6, 6],
    [10, 10, 10, 10],
    [11, 9, 9, 9],
    [12, 8, 8, 8],
    [16, 4, 4, 4],
];
/// Mode code and its width, modes 1-14.
const BC6_CODE: [(u64, u32); 15] = [
    (0, 0),
    (0, 2),
    (1, 2),
    (2, 5),
    (6, 5),
    (10, 5),
    (14, 5),
    (18, 5),
    (22, 5),
    (26, 5),
    (30, 5),
    (3, 5),
    (7, 5),
    (11, 5),
    (15, 5),
];

/// A run of the public BC6H layout: `len` bits of channel `ch` (0-2; 3 is
/// the partition) of endpoint `ep`, from bit `first` up.
#[derive(Clone, Copy)]
struct Run {
    ch: u8,
    ep: u8,
    first: u8,
    len: u8,
}

const fn r(ch: u8, ep: u8, first: u8, len: u8) -> Run {
    Run { ch, ep, first, len }
}

const R: u8 = 0;
const G: u8 = 1;
const B: u8 = 2;
const D: Run = r(3, 0, 0, 5);

/// The header after the mode bits, per mode 1-14. Modes 13 and 14 write the
/// high base bits in ascending order (what the console's packer does).
#[rustfmt::skip]
const BC6_LAYOUT: [&[Run]; 15] = [
    &[],
    &[
        r(G, 2, 4, 1), r(B, 2, 4, 1), r(B, 3, 4, 1), r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(G, 2, 5, 1), r(G, 3, 4, 1), r(G, 3, 5, 1), r(R, 0, 0, 7), r(B, 3, 0, 1), r(B, 3, 1, 1),
        r(B, 2, 4, 1), r(G, 0, 0, 7), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 7),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 5), r(R, 0, 10, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(G, 3, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 5), r(G, 0, 10, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 0, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(G, 2, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(B, 2, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5),
        r(B, 0, 10, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 1, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(B, 3, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 9), r(B, 2, 4, 1), r(G, 0, 0, 9), r(G, 2, 4, 1), r(B, 0, 0, 9), r(B, 3, 4, 1),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(G, 3, 4, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 3, 2, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 3, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 5),
        r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 6),
        r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 0, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(G, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(G, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 6), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 6), r(G, 3, 4, 1), r(B, 3, 0, 1), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 6),
        r(G, 2, 5, 1), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 6), r(G, 3, 5, 1),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 10), r(G, 1, 0, 10), r(B, 1, 0, 10)],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 9), r(R, 0, 10, 1), r(G, 1, 0, 9),
        r(G, 0, 10, 1), r(B, 1, 0, 9), r(B, 0, 10, 1),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 8), r(R, 0, 10, 2), r(G, 1, 0, 8),
        r(G, 0, 10, 2), r(B, 1, 0, 8), r(B, 0, 10, 2),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 6), r(G, 1, 0, 4),
        r(G, 0, 10, 6), r(B, 1, 0, 4), r(B, 0, 10, 6),
    ],
];

fn bc6_index_bits(mode: u8) -> u8 {
    match mode {
        1..=10 => 3,
        11..=14 => 4,
        _ => 0,
    }
}

fn bc6<'a>(
    records: impl ExactSizeIterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    dictionary: &[(Bc6Ep, Bc6Ix)],
) -> Result<(), Error> {
    let mut history = vec![(Bc6Ep::default(), Bc6Ix::default()); records.len().min(HISTORY)];
    let zero = (
        Bc6Ep::default(),
        Bc6Ix {
            mode: 11,
            ..Default::default()
        },
    );
    let z = |v: u16| (v >> 1) ^ (v & 1).wrapping_neg();
    let wide = |a: u8, b: u8| {
        (0..8).fold(0u16, |acc, k| {
            acc | u16::from(a >> k & 1) << (2 * k) | u16::from(b >> k & 1) << (2 * k + 1)
        })
    };
    for (i, (s, block)) in records.zip(out).enumerate() {
        let (ep_ref, ix_ref) = references(s, true);
        let mode = s[30].wrapping_add(1);
        if !(1..=14).contains(&mode) {
            return Err(Error("BC6H mode out of range"));
        }
        let two = mode < 11;
        let shift = BC6_BITS[usize::from(mode)].map(|b| 16 - u32::from(b));
        let e0 = [wide(s[4], s[5]), wide(s[6], s[7]), wide(s[8], s[9])].map(z);
        let e1 = [wide(s[10], s[11]), wide(s[12], s[13]), wide(s[14], s[15])].map(z);
        let (e2, e3) = if two {
            (
                [s[16], s[18], s[20]].map(|v| z(v.into())),
                [s[17], s[19], s[21]].map(|v| z(v.into())),
            )
        } else {
            (e0, e1)
        };
        let r = &pick(i, ep_ref, &history, dictionary, &zero).0;
        let mut ep = Bc6Ep::default();
        // Endpoint 0 at the base precision, the others per channel; the
        // reference is cut by the mask after the sum.
        let mask = |sh: u32| 0xffffu16 << sh;
        for ((e, &r), res) in ep.e[0].iter_mut().zip(&r.e[0]).zip(e0) {
            *e = r.wrapping_add(res << shift[0]) & mask(shift[0]);
        }
        for (k, res) in [e1, e2, e3]
            .iter()
            .enumerate()
            .take(if two { 3 } else { 1 })
        {
            for c in 0..3 {
                ep.e[k + 1][c] =
                    r.e[k + 1][c].wrapping_add(res[c] << shift[1 + c]) & mask(shift[1 + c]);
            }
        }
        if !two {
            for c in 0..3 {
                ep.e[2][c] = (ep.e[0][c] >> shift[0]) << shift[1];
            }
            ep.e[3] = ep.e[1];
        }
        let rx = &pick(i, ix_ref, &history, dictionary, &zero).1;
        let bits = bc6_index_bits(mode);
        let mut ix = Bc6Ix {
            mode,
            ..Default::default()
        };
        for k in 0..8 {
            for (h, v) in nibbles(s[22 + k], k < 6).into_iter().enumerate() {
                let p = 2 * k + h;
                ix.ix[p] = add_index(v, bits, rx.ix[p], bc6_index_bits(rx.mode));
            }
        }
        history[i % HISTORY] = (ep, ix);
        // Fields: the working value has its top bit flipped.
        let field = |k: usize, c: usize| {
            let sh = if k == 0 { shift[0] } else { shift[1 + c] };
            u64::from((ep.e[k][c] ^ 0x8000) >> sh)
        };
        let mut w = Bits::default();
        let (code, n) = BC6_CODE[usize::from(mode)];
        w.put(code, n);
        let part = s[31] & 31;
        for run in BC6_LAYOUT[usize::from(mode)] {
            if run.ch == 3 {
                w.put(part.into(), 5);
            } else {
                w.put(
                    field(run.ep.into(), run.ch.into()) >> run.first,
                    run.len.into(),
                );
            }
        }
        let anchor = if two { ANCHOR2[usize::from(part)] } else { 0 };
        for (p, &v) in ix.ix.iter().enumerate() {
            let short = p == 0 || p == usize::from(anchor);
            let v = (v as u16).wrapping_add(1 << (bits - 1));
            w.put(v.into(), u32::from(bits) - u32::from(short));
        }
        block.copy_from_slice(&w.v.to_le_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user's tables, or nothing (the test then skips) when the title folder has none.
    fn shipped() -> Option<Tables> {
        let t = Tables::builtin().ok();
        if t.is_none() {
            eprintln!("skipped: no bcpack-tables.bin in the title folder");
        }
        t
    }

    #[test]
    fn the_shipped_tables_parse() {
        if let Some(t) = shipped() {
            assert_eq!(t.models.len(), MODELS);
        }
    }

    /// Tables we made: uniform models, identity ranks, a BC7 code per mode,
    /// empty dictionaries.
    fn tables() -> Vec<u8> {
        let mut t = Vec::new();
        for m in 0..MODELS {
            let g = m / 16;
            for b in 0..BUCKETS {
                let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                t.extend_from_slice(&f.to_le_bytes());
            }
        }
        t.extend((0..=255u8).map(|v| v & 0x77)); // rank1 (unused by the tests beyond 2-bit fields)
        t.extend(0..64u8); // rank3a
        t.extend(0..=255u8); // rank3c
        t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4)); // rank4: low 3 bits, next 3 bits
        t.extend(0..64u8); // rank5
        for code in 0..512u16 {
            // Code c: mode 6 (one subset), the only one the tests use.
            let ctrl: u16 = if code == 0 { 0x46 } else { 0 };
            t.extend_from_slice(&ctrl.to_le_bytes());
        }
        t.resize(TABLES_SIZE, 0);
        t
    }

    /// A lane's symbols as one fragment: uniform model, rANS from 2^24, no
    /// reset, so the lane keeps 2^24 when it ends.
    fn fragment(width: u8, symbols: &[u8]) -> Vec<u8> {
        let f = 1u32 << (15 - width);
        let mut x = LOW;
        let mut bytes = Vec::new();
        for &s in symbols.iter().rev() {
            let (freq, start) = if s == 0 {
                (f - 1, 1)
            } else {
                (f, u32::from(s) * f)
            };
            while x >= (freq << 16) {
                bytes.push(x as u8);
                x >>= 8;
            }
            x = ((x / freq) << 16) + x % freq + start;
        }
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.reverse();
        let mut out = vec![0];
        if bytes.len() > 256 {
            out[0] |= 0x20;
            let n = bytes.len() - 257;
            out.extend_from_slice(&[n as u8, (n >> 8) as u8]);
        } else {
            out.push((bytes.len() - 1) as u8);
        }
        out.extend(bytes);
        out
    }

    /// Interleaves per-lane fragments the way the decoder takes bytes. A lane
    /// that has finished still asks: a filler fragment (two payload bytes)
    /// brings its state to 2^24 with a byte latched, which parks it for good.
    fn stream(t: &Tables, widths: &[u8], per: usize, records: &[Vec<u8>]) -> Vec<u8> {
        let stride = widths.len() * per;
        let mut queues: Vec<std::collections::VecDeque<u8>> = (0..widths.len())
            .map(|j| {
                let syms: Vec<u8> = records
                    .iter()
                    .flat_map(|r| r[j * per..j * per + per].to_vec())
                    .collect();
                let mut bytes = fragment(widths[j], &syms);
                bytes.extend([0, 1, 0, 0]);
                bytes.into()
            })
            .collect();
        let mut out = Vec::new();
        let mut check = vec![0; records.len() * stride];
        let fetch = |j: usize| {
            let b = queues[j]
                .pop_front()
                .expect("a parked lane asked for input");
            out.push(b);
            Some(b)
        };
        lanes(t, widths, per, records.len(), fetch, &mut check).unwrap();
        assert_eq!(check, records.concat());
        out
    }

    const BC4_LANES: [u8; 12] = [7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];

    fn zigzag(v: i32) -> u8 {
        if v >= 0 {
            (2 * v) as u8
        } else {
            (-2 * v - 1) as u8
        }
    }

    #[test]
    fn bc4_blocks_with_and_without_references() {
        let t = Tables::parse(&tables()).unwrap();
        // Block 0: endpoints 10, -3 (+128 stored), indices p -> p & 7.
        let mut b0 = vec![0, 0, zigzag(10), zigzag(-3)];
        b0.extend((0..8).map(|k| ((2 * k) & 7) | ((2 * k + 1) & 7) << 3));
        // Block 1 refers to block 0 for both: residual endpoints +1, +1; indices +1.
        let mut b1 = vec![0, 1, zigzag(1), zigzag(1)];
        b1.extend((0..8).map(|_| 1 | 1 << 3));
        let src = stream(&t, &BC4_LANES, 1, &[b0, b1]);
        let mut dst = [0u8; 16];
        decode(4, &src, &mut dst, &t).unwrap();
        let block = |e0: u8, e1: u8, ix: &dyn Fn(usize) -> usize| {
            let bits = (0..16).fold(0u64, |a, p| a | BC4_CODE[ix(p)] << (16 + 3 * p));
            (u64::from(e0) | u64::from(e1) << 8 | bits).to_le_bytes()
        };
        assert_eq!(dst[..8], block(138, 125, &|p| p & 7));
        assert_eq!(dst[8..], block(139, 126, &|p| (p + 1) & 7));
    }

    #[test]
    fn lanes_take_bytes_in_schedule_order_and_long_fragments() {
        let t = Tables::parse(&tables()).unwrap();
        // Many blocks: long fragments (over 256 payload bytes) on the wide lanes.
        let records: Vec<Vec<u8>> = (0..400u32)
            .map(|i| {
                let mut r = vec![0, 0, (i * 7) as u8, (i * 13) as u8];
                r.extend((0..8).map(|k| ((i + k) * 5 % 64) as u8));
                r
            })
            .collect();
        let src = stream(&t, &BC4_LANES, 1, &records);
        let mut got = vec![0u8; records.len() * 12];
        let mut next = src.iter().copied();
        lanes(&t, &BC4_LANES, 1, records.len(), |_| next.next(), &mut got).unwrap();
        assert_eq!(got, records.concat());
    }

    #[test]
    fn bc7_mode6_block() {
        let t = Tables::parse(&tables()).unwrap();
        // Control code 0 -> mode 6; endpoints R 8 bits (p-bit low), G B A 7 bits.
        let mut s = vec![0u8; 32];
        s[4] = zigzag(0x55); // R0 = 0x55: field 0x2a, p-bit 1
        s[5] = zigzag(-1); // R1 = 0xff (8 bits)
        s[6] = zigzag(3);
        s[10] = zigzag(0x7f >> 1);
        let src = stream(
            &t,
            &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4],
            2,
            &[s],
        );
        let mut dst = [0u8; 16];
        decode(7, &src, &mut dst, &t).unwrap();
        let mut w = Bits::default();
        w.put(1 << 6, 7);
        for (v, n) in [
            (0x2a, 7),
            (0x7f, 7),
            (3, 7),
            (0, 7),
            (0, 7),
            (0, 7),
            (0x3f, 7),
            (0, 7),
        ] {
            w.put(v, n);
        }
        w.put(1, 1);
        w.put(1, 1);
        assert_eq!(dst, w.v.to_le_bytes());
    }

    const BC2_LANES: [u8; 15] = [3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 5, 4, 7, 7];

    /// BC2 through hand-built tables (identity colour ranks): a block from
    /// residuals alone, then one that refers back to it with zero residuals
    /// and must come out the same.
    #[test]
    fn bc2_block_and_a_back_reference() {
        let mut raw = tables();
        let at = TABLES_SIZE - BC2_TABLES;
        for (k, v) in raw[at..at + 256].iter_mut().enumerate() {
            *v = k as u8;
        }
        let t = Tables::parse(&raw).unwrap();
        let mut first = vec![0u8; 30];
        // Alpha of pixel k is k: a 4-bit residual, wrapped to -16..15.
        for k in 0..16i32 {
            first[4 + k as usize] = zigzag(if k < 8 { k } else { k - 16 });
        }
        // R0 R1, G0 G1, B0 B1 in lanes 10, 11, 12.
        for (at, v) in [(20, 3), (21, 1), (22, 5), (23, 2), (24, 7), (25, 4)] {
            first[at] = zigzag(v);
        }
        first[26..30].copy_from_slice(&[0x1b, 0xe4, 0x00, 0xff]);
        let mut second = vec![0u8; 30];
        second[2] = 1; // index reference 1, endpoint reference 1 + 0
        let src = stream(&t, &BC2_LANES, 2, &[first, second]);
        let mut dst = [0u8; 32];
        decode(2, &src, &mut dst, &t).unwrap();

        let alpha = (0..16u64).fold(0, |acc, k| acc | (k ^ 8) << (4 * k));
        let c0: u16 = 3 << 11 | 5 << 5 | 7;
        let c1: u16 = 1 << 11 | 2 << 5 | 4;
        let mut ix = [0u8; 16];
        for (q, sym) in [0x1bu8, 0xe4, 0x00, 0xff].into_iter().enumerate() {
            let base = (q >> 1) * 8 + (q & 1) * 2;
            for (k, p) in [0, 1, 4, 5].into_iter().enumerate() {
                ix[base + p] = sym >> (2 * k) & 3;
            }
        }
        let bits = (0..16).fold(0u32, |acc, p| acc | BC1_CODE[usize::from(ix[p])] << (2 * p));
        let mut want = [0u8; 16];
        want[..8].copy_from_slice(&alpha.to_le_bytes());
        want[8..10].copy_from_slice(&c0.to_le_bytes());
        want[10..12].copy_from_slice(&c1.to_le_bytes());
        want[12..].copy_from_slice(&bits.to_le_bytes());
        assert_eq!(dst[..16], want);
        assert_eq!(dst[16..], want);
    }

    #[test]
    fn bc7_rotation_applies_only_to_modes_4_and_5() {
        const BC7_WIDTHS: [u8; 16] = [3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4];
        const CTRL7_OFFSET: usize = MODELS * BUCKETS * 2 + 256 + 64 + 256 + 64 + 64;
        let tables_for = |ctrl: u16| {
            let mut raw = tables();
            raw[CTRL7_OFFSET..CTRL7_OFFSET + 2].copy_from_slice(&ctrl.to_le_bytes());
            let t = Tables::parse(&raw).unwrap();
            assert_eq!(t.ctrl7[0], ctrl);
            t
        };

        let mut record = vec![0u8; 32];
        for (i, &val) in [11, 23, 5, 19, 13, 29, 7, 17, 3, 25, 9, 21, 15, 31, 1, 12]
            .iter()
            .enumerate()
        {
            record[4 + i] = zigzag(val);
        }
        record[20] = zigzag(6);
        record[21] = zigzag(14);

        // Modes without a BC7 rotation field must ignore ctrl bits 4:3 instead of
        // panicking on shift overflow (modes 0/1/3 with rot=1) or corrupting channels.
        for (mode, subsets) in [(0u16, 3u16), (1, 2), (2, 3), (3, 2), (6, 1), (7, 2)] {
            let base_ctrl = (subsets << 6) | mode;
            let base_tables = tables_for(base_ctrl);
            let base_src = stream(&base_tables, &BC7_WIDTHS, 2, std::slice::from_ref(&record));
            let mut want = [0u8; 16];
            decode(7, &base_src, &mut want, &base_tables).unwrap();

            for rot in 1..=3u16 {
                let ctrl = base_ctrl | (rot << 3);
                let t = tables_for(ctrl);
                let src = stream(&t, &BC7_WIDTHS, 2, std::slice::from_ref(&record));
                let mut got = [0u8; 16];
                decode(7, &src, &mut got, &t).unwrap();
                assert_eq!(got, want, "mode {mode} rot {rot}");
                assert_eq!(
                    bc7_precision(ctrl),
                    bc7_precision(base_ctrl),
                    "mode {mode} rot {rot}"
                );
            }
        }

        // Modes 4 and 5 do have a 2-bit rotation field: rotation swaps alpha with channel rot-1.
        for (mode, base_bits) in [(4u16, [5u8, 5, 5, 6]), (5u16, [7u8, 7, 7, 8])] {
            for rot in 1..=3usize {
                let ctrl = (1 << 6) | ((rot as u16) << 3) | mode;
                let mut expected_prec = base_bits;
                expected_prec.swap(3, rot - 1);
                assert_eq!(bc7_precision(ctrl), expected_prec, "mode {mode} rot {rot}");
            }

            // Decode mode 4/5 with rot=1 (swap R and A) and check the packed BC7 block.
            let ctrl = (1 << 6) | (1 << 3) | mode;
            let t = tables_for(ctrl);
            let mut s = vec![0u8; 32];
            s[4] = zigzag(0x21); // stored R0 (holds alpha precision after rot=1)
            s[5] = zigzag(0x12); // stored R1
            s[6] = zigzag(0x05); // stored G0
            s[7] = zigzag(0x06); // stored G1
            s[8] = zigzag(0x09); // stored B0
            s[9] = zigzag(0x0a); // stored B1
            s[10] = zigzag(0x0d); // stored A0 (holds color precision after rot=1)
            s[11] = zigzag(0x0e); // stored A1
            let src = stream(&t, &BC7_WIDTHS, 2, &[s]);
            let mut dst = [0u8; 16];
            decode(7, &src, &mut dst, &t).unwrap();

            let color_bits = u32::from(base_bits[0]);
            let alpha_bits = u32::from(base_bits[3]);
            let mut w = Bits::default();
            w.put(1 << mode, u32::from(mode) + 1);
            w.put(1, 2); // rotation = 1
            if mode == 4 {
                w.put(0, 1); // indexSelectionBit = 0
            }
            // Endpoint order after rot=1 swaps indices 3 and 0: [3 (R), 1 (G), 2 (B), 0 (A)].
            for (v, n) in [
                (0x0d, color_bits),
                (0x0e, color_bits),
                (0x05, color_bits),
                (0x06, color_bits),
                (0x09, color_bits),
                (0x0a, color_bits),
                (0x21, alpha_bits),
                (0x12, alpha_bits),
            ] {
                w.put(v, n);
            }
            assert_eq!(dst, w.v.to_le_bytes(), "mode {mode} rot 1");
        }
    }

    #[test]
    fn malformed_input_is_an_error() {
        let t = Tables::parse(&tables()).unwrap();
        let records: Vec<Vec<u8>> = (0..64u8)
            .map(|i| vec![0, 0, i, i, 1, 2, 3, 4, 5, 6, 7, 8])
            .collect();
        let src = stream(&t, &BC4_LANES, 1, &records);
        let mut dst = vec![0u8; 64 * 8];
        decode(4, &src, &mut dst, &t).unwrap();
        // Truncated.
        assert!(decode(4, &src[..src.len() / 2], &mut dst, &t).is_err());
        // Headers promising more payload than the stream holds. (Other corrupt
        // headers decode to garbage: the format has no redundancy.)
        let headers = [[0x30; 8], [0xff; 8]].concat();
        assert!(decode(4, &headers, &mut dst[..8], &t).is_err());
        assert!(decode(4, &[], &mut dst, &t).is_err());
        // Destination not a whole number of blocks, empty, more blocks than coded.
        assert!(decode(4, &src, &mut dst[..12], &t).is_err());
        assert!(decode(4, &src, &mut [], &t).is_err());
        assert!(decode(4, &src, &mut vec![0u8; 65 * 8], &t).is_err());
        // Unsupported formats, bad tables.
        assert!(decode(0, &src, &mut dst, &t).is_err());
        assert!(decode(8, &src, &mut dst, &t).is_err());
        assert!(Tables::parse(&[0; 16]).is_err());
        let mut no_tiling = tables();
        no_tiling[0] = 1;
        assert!(Tables::parse(&no_tiling).is_err());
    }

    #[test]
    fn noise_never_panics() {
        let t = Tables::parse(&tables()).unwrap();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for round in 0..300 {
            let len = round * 7 % 900;
            let src: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for bc in 1..=7 {
                let mut dst = vec![0u8; 16 * (1 + round % 40)];
                let _ = decode(bc, &src, &mut dst, &t);
            }
        }
    }

    /// The window table finds the bucket a scan of the starts finds, for
    /// every slot of every model, in the shipped tables and in ours (whose
    /// buckets are wide) and in tables whose buckets are one slot wide.
    #[test]
    fn bucket_lookup_matches_a_scan_of_the_starts() {
        let mut narrow = tables();
        for m in 0..MODELS {
            // Buckets 1.. of one slot each where they fit; bucket 0 takes the rest.
            let used = m / 16 + 2;
            let rest = (1u32 << 16) - (1..used).map(|b| 1u32 << (b - 1)).sum::<u32>();
            for b in 0..used {
                let f = if b == 0 { rest } else { 1 };
                narrow[(m * BUCKETS + b) * 2..][..2].copy_from_slice(&(f as u16).to_le_bytes());
            }
        }
        for t in shipped().into_iter().chain([Tables::parse(&tables()).unwrap(), Tables::parse(&narrow).unwrap()]) {
            for model in 0..MODELS as u8 {
                let m = &t.models[usize::from(model)];
                for slot in 0..1u32 << 16 {
                    let scan = m.starts.iter().filter(|&&s| s <= slot).count();
                    assert_eq!(
                        bucket_of(m, slot),
                        scan,
                        "model {model} slot {slot}"
                    );
                }
            }
        }
    }

    /// One rANS decode as first written: scan for the bucket, divide for the
    /// symbol, rebuild its frequency and start from the symbol.
    fn reference_decode(t: &Tables, model: u8, x: u32) -> (u8, u32) {
        let m = &t.models[usize::from(model)];
        let freq: [u32; BUCKETS] = std::array::from_fn(|b| m.bucket[b].freq + u32::from(b == 0));
        let start: [u32; BUCKETS + 1] = std::array::from_fn(|b| if b == 0 { 0 } else { m.starts[b - 1] });
        let slot = x & 0xffff;
        let b = start[1..BUCKETS].iter().filter(|&&s| s <= slot).count();
        let sym = match b {
            0 => 0,
            1 => 1,
            _ => (1u32 << (b - 1)) + (slot - start[b]) / freq[b],
        } as u8;
        let (f, c) = if sym == 0 {
            (freq[0] - 1, 1)
        } else {
            let k = (8 - sym.leading_zeros()) as usize;
            let f = freq[k];
            (
                f,
                ((u32::from(sym) - (1 << (k - 1))) * f + start[k]) & 0xffff,
            )
        };
        (
            sym,
            (x >> 16).wrapping_mul(f).wrapping_sub(c).wrapping_add(slot),
        )
    }

    /// A payload step decodes the symbol and state the first version did, for
    /// every model and slot of the shipped tables and ours, at assorted states.
    #[test]
    fn payload_step_matches_the_reference_decode() {
        for t in shipped().into_iter().chain([Tables::parse(&tables()).unwrap()]) {
            for model in 0..MODELS as u8 {
                for high in [0x100u32, 0x1234, 0xffff] {
                    for slot in 0..1u32 << 16 {
                        let x = high << 16 | slot;
                        if x <= LOW {
                            continue;
                        }
                        let mut lane = Lane::new(0, &t.models[usize::from(model)]);
                        lane.need = false;
                        lane.phase = 3;
                        lane.x = x;
                        lane.left = 1;
                        lane.step(&t);
                        let (sym, next) = reference_decode(&t, model, x);
                        assert_eq!(
                            (lane.out, lane.x),
                            (Some(sym), next),
                            "model {model} x {x:#x}"
                        );
                    }
                }
            }
        }
    }

    /// Pseudo-random records that fit each lane's alphabet; BC7 keeps control
    /// code 0 (mode 6), the only one the synthetic tables define.
    fn random_records(widths: &[u8], per: usize, blocks: usize, bc7: bool) -> Vec<Vec<u8>> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        (0..blocks)
            .map(|_| {
                let mut r: Vec<u8> = (0..widths.len() * per)
                    .map(|k| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let alphabet = 1u32 << (widths[k / per] + 1);
                        (seed as u32 % alphabet) as u8
                    })
                    .collect();
                if bc7 {
                    r[30] = 0;
                    r[31] = 0;
                }
                r
            })
            .collect()
    }

    /// The fast paths decode exactly what one lane step at a time does, on
    /// every format's lane layout, with short and long fragments.
    #[test]
    fn every_layout_round_trips_through_the_lanes() {
        let t = Tables::parse(&tables()).unwrap();
        let layouts: [(&[u8], usize); 6] = [
            (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
            (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
            (&BC4_LANES, 1),
            (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
            (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
            (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
        ];
        for (widths, per) in layouts {
            for blocks in [1, 2, 17, 300, 1000] {
                let records = random_records(widths, per, blocks, false);
                let src = stream(&t, widths, per, &records);
                let mut got = vec![0u8; records.concat().len()];
                let mut next = src.iter().copied();
                lanes(&t, widths, per, blocks, |_| next.next(), &mut got).unwrap();
                assert_eq!(got, records.concat(), "{widths:?} x{per}, {blocks} blocks");
            }
        }
    }

    #[test]
    fn fused_plain_matches_buffered_decode_and_failure_publication() {
        let t = Tables::parse(&tables()).unwrap();
        let layouts: [(u8, &[u8], usize, usize); 4] = [
            (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
            (3, &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, 16),
            (4, &BC4_LANES, 1, 8),
            (5, &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, 16),
        ];
        for (bc, widths, per, block) in layouts {
            for blocks in [1, 2, 17, 255, 256, 257, 1000] {
                let records = random_records(widths, per, blocks, false);
                let src = stream(&t, widths, per, &records);
                let compare = |input: &[u8]| {
                    let mut legacy = vec![0xa5; blocks * block + 16];
                    let mut fused = legacy.clone();
                    let len = blocks * block;
                    let expected = decode_with(bc, input, &mut legacy[..len], &t, false, false);
                    let actual = decode_with(bc, input, &mut fused[..len], &t, true, false);
                    assert_eq!(actual, expected, "BC{bc}, {blocks} blocks, {} bytes", input.len());
                    assert_eq!(legacy, fused);
                    if expected.is_err() {
                        assert!(fused.iter().all(|&b| b == 0xa5), "failed stream published bytes");
                    }
                    assert_eq!(&fused[len..], &[0xa5; 16]);
                };
                compare(&src);
                for len in [0, 1, src.len() / 4, src.len() / 2, src.len() - 1] {
                    compare(&src[..len]);
                }
                let mut trailing = src;
                trailing.extend([0xff; 16]);
                compare(&trailing);
            }
        }
    }

    #[test]
    fn bc7_fused_matches_buffered_valid_prefix_and_lane_error_precedence() {
        let t = Tables::parse(&tables()).unwrap();
        let widths = &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4];
        assert_ne!(t.ctrl7[0], 0);
        assert_eq!(t.ctrl7[1], 0);
        for avx2 in [false, true] {
            for blocks in [1, 2, 17, 255, 256, 257, 1000] {
                let records = random_records(widths, 2, blocks, true);
                let valid = stream(&t, widths, 2, &records);
                let compare = |input: &[u8]| {
                    let len = blocks*16;
                    let mut expected = vec![0xa5; len + 16];
                    let mut actual = expected.clone();
                    let old = decode_with(7, input, &mut expected[..len], &t, false, avx2);
                    let new = decode_with_extended_policy(7, input, &mut actual[..len], &t,
                        DecodePolicy { fused: false, avx2, avx_fused: false, bc7_fused: true });
                    assert_eq!(new, old, "blocks={blocks} avx2={avx2} bytes={}", input.len());
                    assert_eq!(actual, expected);
                    assert_eq!(&actual[len..], &[0xa5; 16]);
                    (new, actual)
                };
                assert_eq!(compare(&valid).0, Ok(()));
                for len in [0, 1, valid.len()/2, valid.len()-1] {
                    let _comparison = compare(&valid[..len]);
                }
                let mut trailing = valid.clone();
                trailing.extend_from_slice(&[0xff; 16]);
                assert_eq!(compare(&trailing).0, Ok(()));
                for fail_at in [0, blocks/2, blocks-1] {
                    let mut bad = records.clone();
                    bad[fail_at][30] = 1; // unused control (otherwise valid lane stream)
                    let input = stream(&t, widths, 2, &bad);
                    let (result, actual) = compare(&input);
                    assert_eq!(result, Err(Error("unused BC7 control code")));
                    assert!(actual[fail_at*16..].iter().all(|&b| b == 0xa5));
                    // For a lane error, even the preceding valid blocks
                    // must not be copied. Verify the malformed/truncated
                    // stream differentially, including the exact error.
                    for n in [0, 1, input.len()/2, input.len()-1] {
                        let (result, actual) = compare(&input[..n]);
                        if result.is_err() && result != Err(Error("unused BC7 control code")) {
                            assert!(actual.iter().all(|&b| b == 0xa5));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fused_bc7_keeps_mixed_modes_rotations_and_history_bit_exact() {
        let mut t = Tables::parse(&tables()).unwrap();
        let widths = &BC7_WIDTHS_ALL;
        let subsets = [3u16, 2, 3, 2, 1, 1, 1, 2];
        for (mode, subsets) in subsets.into_iter().enumerate() {
            t.ctrl7[mode] = mode as u16 | subsets << 6;
        }
        for rot in 1..=3u16 {
            t.ctrl7[6 + 2 * rot as usize] = 4 | 1 << 6 | rot << 3 | 1 << 5;
            t.ctrl7[7 + 2 * rot as usize] = 5 | 1 << 6 | rot << 3;
        }
        let blocks = 769;
        let mut records = random_records(widths, 2, blocks, true);
        for (i, r) in records.iter_mut().enumerate() {
            r[30] = (i % 14) as u8;
        }
        let src = stream(&t, widths, 2, &records);
        for avx2 in [false, true] {
            let mut expected = vec![0xa5; blocks * 16];
            let mut actual = expected.clone();
            decode_with(7, &src, &mut expected, &t, false, avx2).unwrap();
            decode_with_extended_policy(7, &src, &mut actual, &t,
                DecodePolicy { fused: false, avx2, avx_fused: false, bc7_fused: true }).unwrap();
            assert_eq!(expected, actual);
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_fused_plain_matches_buffered_decode_and_failure_publication() {
        if !std::arch::is_x86_feature_detected!("avx2") { return; }
        let t = Tables::parse(&tables()).unwrap();
        let layouts: [(u8, &[u8], usize, usize); 4] = [
            (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
            (3, &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, 16),
            (4, &BC4_LANES, 1, 8),
            (5, &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, 16),
        ];
        for (bc, widths, per, block) in layouts {
            for blocks in [1, 2, 17, 255, 256, 257, 1000] {
                let records = random_records(widths, per, blocks, false);
                let src = stream(&t, widths, per, &records);
                let compare = |input: &[u8]| {
                    let mut legacy = vec![0xa5; blocks * block + 16];
                    let mut fused = legacy.clone();
                    let len = blocks * block;
                    let expected = decode_with(bc, input, &mut legacy[..len], &t, false, true);
                    let actual = decode_with_policy(bc, input, &mut fused[..len], &t, false, true, true);
                    assert_eq!(actual, expected, "BC{bc}, {blocks} blocks, {} bytes", input.len());
                    assert_eq!(legacy, fused);
                    if expected.is_err() {
                        assert!(fused.iter().all(|&b| b == 0xa5), "failed stream published bytes");
                    }
                    assert_eq!(&fused[len..], &[0xa5; 16]);
                };
                compare(&src);
                for len in [0, 1, src.len() / 4, src.len() / 2, src.len() - 1] {
                    compare(&src[..len]);
                }
                let mut trailing = src;
                trailing.extend([0xff; 16]);
                compare(&trailing);
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn fused_switch_does_not_replace_avx2_or_unsupported_layouts() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let t = Tables::parse(&tables()).unwrap();
        let layouts: [(u8, &[u8], usize, usize); 7] = [
            (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
            (2, &[3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 5, 4, 7, 7], 2, 16),
            (3, &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, 16),
            (4, &BC4_LANES, 1, 8),
            (5, &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, 16),
            (6, &[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2, 16),
            (7, &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, 16),
        ];
        for (bc, widths, per, block) in layouts {
            let blocks = 257;
            let mut records = random_records(widths, per, blocks, bc == 7);
            if bc == 6 {
                for row in &mut records {
                    row[30] = 10; // mode 11
                    row[31] = 0;
                }
            }
            let src = stream(&t, widths, per, &records);
            for input in [&src[..], &src[..src.len()/2], &src[..0]] {
                let mut legacy = vec![0xa5; blocks * block];
                let mut both = legacy.clone();
                let expected = decode_with(bc, input, &mut legacy, &t, false, true);
                let actual = decode_with(bc, input, &mut both, &t, true, true);
                assert_eq!(expected, actual, "BC{bc}");
                assert_eq!(legacy, both, "BC{bc}");
                if !matches!(bc, 1 | 3 | 4 | 5) {
                    let mut scalar = vec![0xa5; blocks * block];
                    let mut fused = scalar.clone();
                    let expected = decode_with(bc, input, &mut scalar, &t, false, false);
                    let actual = decode_with(bc, input, &mut fused, &t, true, false);
                    assert_eq!(expected, actual, "BC{bc} scalar fallback");
                    assert_eq!(scalar, fused, "BC{bc} scalar fallback");
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_lane_schedule_matches_scalar_on_valid_and_malformed_streams() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let t = Tables::parse(&tables()).unwrap();
        // Include unit-frequency buckets (reciprocal 2^32) and wide bucket
        // zero. These are synthetic models, not the title's tables.
        let mut narrow = tables();
        for m in 0..MODELS {
            let used = m / 16 + 2;
            let rest = (1u32 << 16) - (1..used).map(|b| 1u32 << (b - 1)).sum::<u32>();
            for b in 0..used {
                let f = if b == 0 { rest } else { 1 };
                narrow[(m * BUCKETS + b) * 2..][..2].copy_from_slice(&(f as u16).to_le_bytes());
            }
        }
        let narrow = Tables::parse(&narrow).unwrap();
        let layouts: [(&[u8], usize); 6] = [
            (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
            (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
            (&BC4_LANES, 1),
            (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
            (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
            (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
        ];
        let compare = |t: &Tables, widths: &[u8], per, blocks, src: &[u8]| {
            let len = widths.len() * per * blocks;
            let mut scalar = vec![0xa5; len + 16];
            let mut vector = scalar.clone();
            let mut next = src.iter().copied();
            let expected = lanes(t, widths, per, blocks, |_| next.next(), &mut scalar[..len]);
            // SAFETY: AVX2 was checked above and these are supported layouts.
            let actual = unsafe { simd::lanes_avx2(t, widths, per, blocks, src, &mut vector[..len]) };
            assert_eq!(actual, expected, "{widths:?} x{per}, {blocks} blocks, {} input bytes", src.len());
            // The caller never publishes partially decoded records on error.
            if expected.is_ok() {
                assert_eq!(&vector[..len], &scalar[..len]);
            }
            assert_eq!(&vector[len..], &[0xa5; 16]);
        };
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for (widths, per) in layouts {
            for blocks in [1, 2, 17, 300, 1000] {
                let records = random_records(widths, per, blocks, false);
                let src = stream(&t, widths, per, &records);
                compare(&t, widths, per, blocks, &src);
                let step = (src.len() / 32).max(1);
                for len in (0..src.len()).step_by(step) {
                    compare(&t, widths, per, blocks, &src[..len]);
                }
                compare(&t, widths, per, blocks, &src[..src.len() - 1]);
                let mut trailing = src.clone();
                trailing.extend([0xff; 16]);
                compare(&t, widths, per, blocks, &trailing);
                let mut corrupt = src;
                for _ in 0..16 {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let at = seed as usize % corrupt.len();
                    corrupt[at] ^= (seed >> 24) as u8;
                    compare(&t, widths, per, blocks, &corrupt);
                }
            }
            for round in 0..200 {
                let noise: Vec<u8> = (0..(round * 7 % 900)).map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                }).collect();
                for model in [&t, &narrow] {
                    compare(model, widths, per, 1 + round % 40, &noise);
                }
            }
        }
    }

    /// Decode throughput on synthetic streams (no game data):
    /// `cargo test --release -p victory-formats bcpack_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn bcpack_throughput() {
        let t = Tables::parse(&tables()).unwrap();
        let cases: [(u8, &[u8], usize, usize); 3] = [
            (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
            (4, &BC4_LANES, 1, 8),
            (7, &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, 16),
        ];
        for (bc, widths, per, block) in cases {
            // One fragment per lane holds at most 65792 bytes.
            let blocks = 1 << 14;
            let records = random_records(widths, per, blocks, bc == 7);
            let src = stream(&t, widths, per, &records);
            let mut dst = vec![0u8; blocks * block];
            decode(bc, &src, &mut dst, &t).unwrap();
            let runs = 40;
            let started = std::time::Instant::now();
            for _ in 0..runs {
                decode(bc, std::hint::black_box(&src), &mut dst, &t).unwrap();
            }
            let secs = started.elapsed().as_secs_f64() / f64::from(runs);
            println!(
                "BC{bc}: {blocks} blocks, {:.1} MB out/s, {:.1} ns/block",
                (blocks * block) as f64 / secs / 1e6,
                secs * 1e9 / blocks as f64
            );
        }
    }

    /// Compares with reference outputs made outside the repository:
    /// `VICTORY_BCPACK_TABLES` (the table file) and `VICTORY_BCPACK_CASES`, a
    /// directory of `<name>.bc<n>` packed chunks with `<name>.out` beside them.
    #[test]
    #[ignore = "needs the format tables and reference chunks"]
    fn reference_chunks() {
        let tables = std::env::var_os("VICTORY_BCPACK_TABLES").expect("VICTORY_BCPACK_TABLES");
        let cases = std::env::var_os("VICTORY_BCPACK_CASES").expect("VICTORY_BCPACK_CASES");
        let t = Tables::parse(&std::fs::read(tables).unwrap()).unwrap();
        let mut n = 0;
        for entry in std::fs::read_dir(cases).unwrap() {
            let path = entry.unwrap().path();
            let Some(bc) = path
                .extension()
                .and_then(|e| e.to_str()?.strip_prefix("bc")?.parse().ok())
            else {
                continue;
            };
            let want = std::fs::read(path.with_extension("out")).unwrap();
            let mut got = vec![0u8; want.len()];
            decode(bc, &std::fs::read(&path).unwrap(), &mut got, &t).unwrap();
            assert!(got == want, "{}", path.display());
            n += 1;
        }
        assert!(n > 0);
    }

    /// A dictionary entry stands in for a block the decoder made: a set with
    /// 0 index bits is never read (the shipped entries leave a stray value in
    /// its first place), and pixel 0 of a used set is the anchor (top bit
    /// clear).
    #[test]
    fn bc7_dictionary_indices_line_up() {
        let Some(t) = shipped() else { return };
        for (k, (_, ix)) in t.bc7.iter().enumerate() {
            let anchor = 0..1 << (ix.bits[0] - 1);
            let second = ix.bits[1] == 0 || (0..1 << (ix.bits[1] - 1)).contains(&ix.ix[1][0]);
            let ok = second && anchor.contains(&ix.ix[0][0]);
            assert!(ok, "entry {k}: {:?}", ix.ix);
        }
    }

    /// Tables of ours whose first BC7 dictionary entry holds the given index
    /// widths and values (set 0 then set 1, 16 each), and whose control code 0
    /// means `ctrl`.
    fn tables_with_entry(ctrl: u16, bits: [u8; 2], values: &[i16; 32]) -> Vec<u8> {
        let mut t = tables();
        let ctrl_at = TABLES_SIZE - BC2_TABLES - DICTIONARY * (22 + 40 + 18 + 36 + 58 + 116) - 1024;
        t[ctrl_at..ctrl_at + 2].copy_from_slice(&ctrl.to_le_bytes());
        let entry = TABLES_SIZE - BC2_TABLES - DICTIONARY * 116;
        t[entry + 50..entry + 52].copy_from_slice(&bits);
        for (k, v) in values.iter().enumerate() {
            t[entry + 52 + 2 * k..entry + 54 + 2 * k].copy_from_slice(&v.to_le_bytes());
        }
        t
    }

    /// A record that refers to dictionary entry 0 for endpoints and indices,
    /// with no residual: the block is the entry's indices at the new width.
    fn dictionary_record() -> Vec<u8> {
        let mut s = vec![0u8; 32];
        s[2] = 1;
        s
    }

    const BC7_WIDTHS_ALL: [u8; 16] = [3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4];

    /// The dictionary entry's 32 values are set 0 then set 1, in place. The
    /// table used to be read as one spare value and 16 + 15, so every index
    /// of a block that refers to the dictionary came from the neighbouring
    /// pixel. A mode 3 block (two subsets, 2-bit indices) takes a 4-bit entry
    /// down to its width, and the anchors of the partition keep one bit less.
    #[test]
    fn bc7_mode3_from_a_wider_dictionary_entry() {
        let part = 13u16; // anchor of the second subset: pixel 15
        let mut values = [0i16; 32];
        for (p, v) in values[..16].iter_mut().enumerate() {
            *v = p as i16 - 8;
        }
        let t = Tables::parse(&tables_with_entry(3 | 2 << 6 | part << 8, [4, 0], &values)).unwrap();
        assert_eq!(t.bc7[0].1.ix[0], values[..16]);
        let src = stream(&t, &BC7_WIDTHS_ALL, 2, &[dictionary_record()]);
        let mut dst = [0u8; 16];
        decode(7, &src, &mut dst, &t).unwrap();
        let mut w = Bits::default();
        w.put(1 << 3, 4);
        w.put(u64::from(part), 6);
        w.put(0, 4 * 3 * 7 + 4); // endpoints and p-bits, all zero
        for p in 0..16 {
            let n = if p == 0 || p == 15 { 1 } else { 2 };
            w.put((values[p] >> 2) as u64, n); // 4 bits down to 2, floor
        }
        assert_eq!(dst, w.v.to_le_bytes());
    }

    /// Mode 5 keeps two 2-bit sets, colour then alpha; the entry's second
    /// set is the alpha one, and both lose one bit at pixel 0.
    #[test]
    fn bc7_mode5_from_a_wider_dictionary_entry() {
        let mut values = [0i16; 32];
        for p in 0..16 {
            values[p] = p as i16 - 8;
            values[16 + p] = 7 - p as i16;
        }
        let t = Tables::parse(&tables_with_entry(5 | 1 << 6, [4, 4], &values)).unwrap();
        let src = stream(&t, &BC7_WIDTHS_ALL, 2, &[dictionary_record()]);
        let mut dst = [0u8; 16];
        decode(7, &src, &mut dst, &t).unwrap();
        let mut w = Bits::default();
        w.put(1 << 5, 6);
        w.put(0, 2 + 3 * 2 * 7 + 2 * 8); // rotation, colour and alpha endpoints
        for set in 0..2 {
            for p in 0..16 {
                let n = if p == 0 { 1 } else { 2 };
                w.put((values[16 * set + p] >> 2) as u64, n);
            }
        }
        assert_eq!(dst, w.v.to_le_bytes());
    }

}
