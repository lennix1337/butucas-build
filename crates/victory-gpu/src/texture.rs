//! Texture contents the title writes itself (decision 0007, "Texture
//! memory"): streamed pages, layout-library copies, movie frames, glyph
//! atlases. Such a texture lives in console memory in its tiled layout;
//! before a submission samples its host copy, the memory is detiled into a
//! staging buffer when its content changed, and the staging buffer is
//! copied into the host texture.
//!
//! "Changed" means a page of the memory was written since the last detiling
//! ([`crate::watch`]), in write-watched memory; in physical-page views,
//! which cannot be watched, a content hash of the whole memory at every
//! submission that samples it.
//!
//! shortcut: a change detiles the whole texture, not the pages written.
//! Only textures read through descriptor tables are brought up to date
//! (directly indexed views are not known per draw); plane 0 is uploaded
//! (every mip and array slice), depth and stencil planes are not.

pub(crate) mod ahead;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{HostList, host};
use crate::object::This;
use crate::texture_tables::{
    HostWrittenAt, HostWrittenEntry, StagingBuckets, TRACKED_HOST_WRITTEN, TRACKED_STAGING,
    TRACKED_THROUGH,
};

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// One subresource to detile into upload memory: the title's level and
/// array slice, and where its rows go (the footprint's offset is from
/// `data`) with their count. Ported from the fork CNF-Larp by recklessfish,
/// for the card-only mip levels (`crate::mips`).
#[derive(Clone, Copy)]
pub(crate) struct Part {
    pub(crate) mip: u32,
    pub(crate) slice: u32,
    pub(crate) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub(crate) rows: u32,
}

/// Detiles the subresources `parts` of a texture laid out as `layout` from
/// `tiled` (its memory from the start, at least as far as the levels named
/// reach) into upload memory at `data`. False if one could not be detiled
/// (said once).
pub(crate) fn detile_into(layout: &victory_formats::texture::Layout, tiled: &[u8], data: *mut u8, parts: impl IntoIterator<Item = Part>) -> bool {
    for p in parts {
        let f = p.footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let len = pitch * p.rows as usize * f.Depth as usize;
        // SAFETY: the caller's upload memory holds every part's footprint.
        let linear = unsafe { std::slice::from_raw_parts_mut(data.add(p.footprint.Offset as usize), len) };
        if let Err(e) = layout.detile(tiled, p.mip, p.slice, linear, pitch, pitch * p.rows as usize) {
            once!(?e, mip = p.mip, slice = p.slice, desc = ?layout.desc, id = "E-GPU-TEXTURE-MIP-LEVELS-DETILED", "mip levels not detiled");
            return false;
        }
    }
    true
}

/// Mapped D3D12 upload memory backing a [`Staging`] entry while it is being
/// detiled or copied to the card. Dropped once the texture is uploaded and
/// clean (`VICTORY_STAGING_DROP_UPLOAD=1`) so static world textures do not pin
/// upload-pool blocks in PC RAM.
struct UploadMem {
    /// A buffer of its own, or the block `_piece` is part of.
    buffer: ID3D12Resource,
    /// Where in `buffer` it begins (the footprints count from there).
    base: u64,
    /// Back in the pool when this upload memory is dropped.
    _piece: Option<crate::pool::StagingPiece>,
    data: *mut u8,
    /// Bytes accounted only with `VICTORY_TEXTURE_RAM_AUDIT=1`.
    counted_bytes: Option<u64>,
}

// SAFETY: `data` points into `buffer`'s persistent mapping and is only written
// under `Staging::last` (or before `Staging` is shared).
unsafe impl Send for UploadMem {}

impl UploadMem {
    fn new(buffer: ID3D12Resource, base: u64, piece: Option<crate::pool::StagingPiece>, data: *mut u8, bytes: u64) -> Self {
        let counted_bytes = upload_mem_audit().then_some(bytes);
        if let Some(bytes) = counted_bytes {
            upload_mem_add(&UPLOAD_MEM_LIVE, bytes);
        }
        Self { buffer, base, _piece: piece, data, counted_bytes }
    }
}

impl Drop for UploadMem {
    fn drop(&mut self) {
        if let Some(bytes) = self.counted_bytes {
            upload_mem_sub(&UPLOAD_MEM_LIVE, bytes);
        }
    }
}

/// `VICTORY_STAGING_DROP_UPLOAD=1` (off by default, read once): release the
/// D3D12 upload buffer of already-uploaded, clean, non-on-demand textures
/// during [`let_go_idle`] while keeping the lightweight `Staging` metadata
/// (`uploaded`, `last.hash`, write-watch state) in `STAGING`. If title memory
/// later changes, `ensure_upload` allocates a fresh transient upload buffer
/// before detiling.
fn staging_drop_upload() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGING_DROP_UPLOAD").is_some_and(|v| v == "1"))
}

/// `VICTORY_TEXTURE_RETIRE_UNLOCKED=0` disables this path (on by default, read once):
/// detach the same idle staging/host copies under their registry locks,
/// but let their owners go after the registry is unlocked. The copies
/// remain owned until then, and host copies still use normal retirement.
pub(crate) fn retire_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_RETIRE_UNLOCKED").is_none_or(|v| v != "0"))
}

/// A texture's upload state: the staging buffer laid out as the host
/// texture's subresources, and what was last detiled.
pub(crate) struct Staging {
    /// `VICTORY_VIDEO_PLANES`: the statement number of the movie plane a submitted list's upload put in the host copy.
    plane_held: Arc<std::sync::atomic::AtomicU64>,
    /// Its bytes.
    #[cfg(feature = "diagnostics")]
    size: u64,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    /// The host texture's format.
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    layout: victory_formats::texture::Layout,
    /// The title's console-only format when the host texture is in its
    /// wider stand-in (`crate::resource::console_stand_in`): its texels
    /// are widened after detiling. 0 for every other texture.
    widen: u32,
    /// Mips per array slice, of the title's texture.
    mips: u32,
    /// The first of them that is read and uploaded
    /// (`crate::resource::held_only`), the one the host copy begins at, and
    /// the bytes of title memory read.
    first: u32,
    level0: u32,
    read: usize,
    /// Which host copy it uploads into, and what that is told to hold.
    serial: u64,
    holds: Arc<crate::resource::Holds>,
    /// Made by the pass over textures picked by index, for one upload
    /// ([`once`]): read when the list is submitted, and never looked at again.
    once: std::sync::atomic::AtomicBool,
    /// The staging buffer's bytes (counted in `STAGED` while it lives).
    bytes: u64,
    memory: *const u8,
    last: Mutex<Last>,
    /// Whether the staging buffer was detiled since a submitted list last
    /// uploaded it, and whether one has uploaded it at all: a list records
    /// the upload only then. (Every list that sampled a title texture
    /// uploaded all of it again, changed or not: 5,411 subresource copies
    /// of 1,120 textures in one frame of run 18.)
    dirty: std::sync::atomic::AtomicBool,
    uploaded: std::sync::atomic::AtomicBool,
    /// When this texture last finished an upload (`crate::host::moment`).
    uploaded_at: std::sync::atomic::AtomicU64,
    /// When a list last recorded a use of it (`crate::host::moment`).
    used: std::sync::atomic::AtomicU64,
    /// How many bytes of the texture's memory were mapped when a list last
    /// recorded an upload of it ([`fill_unlocked`]; 0: not asked).
    expected: std::sync::atomic::AtomicU64,
    /// Levels on demand (`crate::tiles`): the texture's host copy was made
    /// without memory of its own when the staging buffer was made.
    on_demand: bool,
    /// For such a texture: the levels that were the title's at the last
    /// detiling (a bit a level; the staging buffer holds zeros for the
    /// others), and what that was judged by ([`Staging::judgement`]).
    detiled: std::sync::atomic::AtomicU32,
    judged: [std::sync::atomic::AtomicU64; 2],
    /// For such a texture: when an upload last left a held level without
    /// tiles (`crate::host::moment`, never 0; 0: none did). The upload is
    /// recorded again about a second later if the card has room by then
    /// ([`upload`]).
    waiting: std::sync::atomic::AtomicU64,
    /// Recorded for a one-shot decoration bake (`BAKING`): submission-time
    /// refresh must wait for title memory to stop remapping
    /// (`title_memory_reading`) instead of taking `no_wait()` /
    /// `refresh_unlocked()` or the 30-frame partial-read throttle.
    exact: std::sync::atomic::AtomicBool,
    /// With `VICTORY_STAGING_NO_ZERO=1` ([`crate::pool::no_zero`]): the
    /// piece was used before and was handed out as it was, and nothing has
    /// written all of it since. The detiling clears it when it has written
    /// every subresource; a copy recorded from the buffer while it is still
    /// set zero-fills the buffer first ([`Staging::zero_if_unwritten`]).
    unzeroed: std::sync::atomic::AtomicBool,
}

/// Since the last pass line, with [`crate::pool::no_zero`]: staging pieces
/// handed out without their zero-fill, those zero-filled where a copy from
/// them was recorded (nothing had detiled them whole), and those
/// zero-filled when made because the detiling would not write all a copy
/// reads ([`detile_covers`]).
pub(crate) static STAGING_ZEROS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The line of [`STAGING_ZEROS`], with the pass's 5-second lines.
pub(crate) fn staging_zeros_line() {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::pool::no_zero() {
        return;
    }
    let [left, at_record, at_making] = [0, 1, 2].map(|i| STAGING_ZEROS[i].swap(0, Relaxed));
    if left + at_record + at_making > 0 {
        tracing::info!(
            "staging pieces used before, in the last 5 seconds (VICTORY_STAGING_NO_ZERO=1): {left} handed out without \
             their zero-fill, {at_record} of them zero-filled where a copy was recorded (nothing had detiled them whole), \
             {at_making} zero-filled when made (the detiling would not write all a copy reads)"
        );
    }
}

/// Whether detiling writes every byte the copies of a staging buffer read:
/// for each subresource, the title's level (its elements: `Some((row
/// bytes, rows, depth))` of `Mip::width * element_bytes`, `Mip::height`,
/// `Mip::depth`; `None`: the layout has no such level) against the host's
/// footprint (the unpadded bytes of a row, its rows and its depth, as
/// `GetCopyableFootprints` gives them). The detiling writes the title's
/// size of a level; a host copy whose level is larger (a top level rounded
/// up to whole blocks) reads past it.
fn detile_covers(parts: impl IntoIterator<Item = (Option<(u64, u32, u32)>, (u64, u32, u32))>) -> bool {
    parts.into_iter().all(|(level, (row_bytes, rows, depth))| {
        level.is_some_and(|(written, high, deep)| written >= row_bytes && high >= rows && deep >= depth)
    })
}

/// What a texture's staging buffer holds: the hash of the memory detiled
/// (memory not watched), or the write-watch asking it was detiled after.
#[derive(Default)]
struct Last {
    hash: Option<Digest>,
    asked: u64,
    /// The frame a partly mapped texture was last read in.
    partial: Option<u64>,
    /// Until this frame a guarded texture is hashed at every check: its
    /// first checks, and after the hash found a change the guard had not
    /// seen ([`hot_textures`]). 0: not checked under the guard yet.
    hot_until: u64,
    /// The frame a guarded texture was last read and digested whole in, as
    /// the guard's check read it before the read ([`look_once`]). Noted
    /// only where all of it was read: not for a partly mapped texture, a
    /// first filling from the pages there, or a kernel read that failed.
    looked: Option<u64>,
    /// A refresh has run for this buffer, read or not. The read-ahead
    /// threads ([`Staging::refresh_soon`]) leave a buffer that was tried:
    /// the submission came first, and its copy may be in flight.
    tried: bool,
    /// Upload memory for detiling and GPU copy; `None` once released by
    /// `VICTORY_STAGING_DROP_UPLOAD=1` on a clean uploaded texture.
    upload: Option<UploadMem>,
}

/// Frames a guarded texture is hashed at every check from its first check,
/// and after the hash found a change the guard did not see.
const HOT_FRAMES: u64 = 64;

/// Whether a guarded texture whose memory the hash found changed although
/// the guard saw no write is hashed at every check for a while
/// ([`HOT_FRAMES`]), not every eighth frame. A title that writes such a
/// texture through another view of its pages (the guard sees none of it)
/// every frame, a video's frames in a ring of three, showed each one up
/// to eight frames late and in turns: the boot logo video and the loading
/// animation flickered between old and new pictures (fx-flicker run 1441:
/// the presented picture cycled through three, a new one every eight
/// frames). A texture also starts hot, for the ones written that way from
/// the start (the six-star screen of the first seconds, which the hash
/// never caught changing). `VICTORY_TEXTURE_HOT=0`: every eighth frame
/// only, as before.
fn hot_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_HOT").is_none_or(|v| v != "0"))
}

// SAFETY: the staging mapping is written only at submission, under
// `last`'s lock, and by the zero-fill where a copy from it is recorded
// (`Staging::zero_if_unwritten`), also under `last`'s lock; the title
// memory is only read.
unsafe impl Send for Staging {}
// SAFETY: as above.
unsafe impl Sync for Staging {}

/// Read by every list thread for each texture view of each draw, written when
/// a staging buffer is made or let go: sharded into 16 independent buckets by
/// resource pointer so a single texture's insert, lookup, or drop locks only
/// its own bucket rather than stalling all readers globally.
static STAGING: LazyLock<StagingBuckets<Arc<Staging>>> = LazyLock::new(StagingBuckets::new);

/// The buffer a texture the host writes is copied through into the texture
/// of a view the title placed in its memory in another format
/// ([`alias`]): every level of every layer as each of the two formats lays
/// it out for a copy (the same bytes: the texels are as wide), the written
/// texture's layout first.
pub(crate) struct Through {
    buffer: ID3D12Resource,
    written: D3D12_RESOURCE_DESC,
    read: D3D12_RESOURCE_DESC,
    parts: Vec<(
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    )>,
}

impl Through {
    /// Whether it was made for the two textures as they are now
    /// ([`through_fits`]).
    fn fits(&self, written: &D3D12_RESOURCE_DESC, read: &D3D12_RESOURCE_DESC) -> bool {
        through_fits(&self.written, &self.read, written, read)
    }
}

/// Levels times layers of a texture of `d` (a volume's slices are one part).
fn alias_parts(d: &D3D12_RESOURCE_DESC) -> u32 {
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(d.DepthOrArraySize)
    };
    u32::from(d.MipLevels) * layers
}

/// A receipt, not an admission rule: match the synthetic probe's host
/// description, and distinguish larger shapes from the exact 64x64 trial.
/// No descriptor, producer-incarnation or simultaneous-use proof is inferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum CastShape {
    OtherPair,
    OtherDimension,
    OtherMips,
    OtherLayers,
    OtherSamples,
    OtherLayout,
    OtherFlags,
    OtherExtent,
    Probe64,
}

const CAST_SHAPES: [&str; 9] = [
    "other_pair", "dimension", "mips", "layers", "samples", "layout",
    "flags", "other_extent", "probe_64x64",
];

fn cast_shape(from: &D3D12_RESOURCE_DESC, to: &D3D12_RESOURCE_DESC) -> CastShape {
    use windows::Win32::Graphics::Dxgi::Common::*;
    if from.Format != DXGI_FORMAT_R32_UINT || to.Format != DXGI_FORMAT_R9G9B9E5_SHAREDEXP {
        CastShape::OtherPair
    } else if from.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || to.Dimension != from.Dimension {
        CastShape::OtherDimension
    } else if from.MipLevels != 1 || to.MipLevels != 1 {
        CastShape::OtherMips
    } else if from.DepthOrArraySize != 1 || to.DepthOrArraySize != 1 {
        CastShape::OtherLayers
    } else if from.SampleDesc.Count != 1 || to.SampleDesc.Count != 1
        || from.SampleDesc.Quality != 0 || to.SampleDesc.Quality != 0
    {
        CastShape::OtherSamples
    } else if from.Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN || to.Layout != from.Layout {
        CastShape::OtherLayout
    } else if from.Flags != D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        || to.Flags != D3D12_RESOURCE_FLAG_NONE
    {
        CastShape::OtherFlags
    } else if (from.Width, from.Height, to.Width, to.Height) != (64, 64, 64, 64) {
        CastShape::OtherExtent
    } else {
        CastShape::Probe64
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum AliasRecord {
    Prelude,
    Immediate,
    RestoreWritable,
}

const ALIAS_RECORDS: [&str; 3] = ["prelude", "immediate", "restore_writable"];

#[derive(Clone, Copy, Default)]
struct CastCount {
    records: u64,
    parts: u64,
    /// Logical unpadded texel bytes in ONE leg (only the RGB9E5 pair).
    bytes: u64,
}

static CAST_CENSUS: Mutex<[[CastCount; ALIAS_RECORDS.len()]; CAST_SHAPES.len()]> =
    Mutex::new([[CastCount { records: 0, parts: 0, bytes: 0 }; ALIAS_RECORDS.len()]; CAST_SHAPES.len()]);

/// Off on the ordinary path; no resource queries, allocations, additional
/// transitions or changes to descriptor publication. Intended for a separate
/// census capture, not a timing comparison (the receipt uses a small lock).
fn cast_census_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_ALIAS_CAST_CENSUS").is_some_and(|v| v == "1");
        crate::flight::read("VICTORY_ALIAS_CAST_CENSUS", if on { "on" } else { "off" });
        on
    })
}

fn note_cast_copy(through: &Through, origin: AliasRecord) {
    if !cast_census_on() {
        return;
    }
    let shape = cast_shape(&through.written, &through.read);
    // Footprints of these two uncompressed formats are 4 bytes per texel.
    // No assumptions about actual memory traffic, padding or compression.
    let bytes = if shape == CastShape::OtherPair {
        0
    } else {
        through.parts.iter().map(|(p, _)| {
            let f = p.Footprint;
            u64::from(f.Width) * u64::from(f.Height) * u64::from(f.Depth) * 4
        }).sum()
    };
    let mut all = CAST_CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let c = &mut all[shape as usize][origin as usize];
    c.records += 1;
    c.parts += through.parts.len() as u64;
    c.bytes += bytes;
}

/// Counts recording calls, not execution, in one coherent window. The
/// restore_writable bucket is a conservative hazard signal, NOT proof of
/// simultaneous read/write. Other buckets are NOT proof of its absence.
pub(crate) fn alias_cast_census_line(frames: f64) -> Option<String> {
    use std::fmt::Write as _;
    if !cast_census_on() {
        return None;
    }
    let counts = std::mem::take(&mut *CAST_CENSUS.lock().unwrap_or_else(|e| e.into_inner()));
    let mut line = format!("alias cast census VICTORY_ALIAS_CAST_CENSUS frames={frames:.0}; buckets=records/parts/one_leg_texel_bytes");
    for (shape, by_origin) in CAST_SHAPES.iter().zip(counts) {
        for (origin, c) in ALIAS_RECORDS.iter().zip(by_origin) {
            if c.records != 0 {
                let _ = write!(line, " {shape}.{origin}={}/{}/{}", c.records, c.parts, c.bytes);
            }
        }
    }
    Some(line)
}

/// One part of a [`Through`]: its layout in the written texture's format,
/// then in the read one's.
type AliasPart = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_PLACED_SUBRESOURCE_FOOTPRINT);

/// The copy footprints are valid only for the exact descriptions used to make
/// them. The newest writer of the same title memory can have the same format
/// and mip count but different dimensions, depth or layout.
fn through_fits(
    cached_written: &D3D12_RESOURCE_DESC,
    cached_read: &D3D12_RESOURCE_DESC,
    written: &D3D12_RESOURCE_DESC,
    read: &D3D12_RESOURCE_DESC,
) -> bool {
    cached_written == written && cached_read == read
}

#[cfg(test)]
mod alias_layout_tests {
    use super::through_fits;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn texture(format: DXGI_FORMAT, levels: u16) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    #[test]
    fn alias_layouts_are_made_again_for_other_textures() {
        let written = texture(DXGI_FORMAT_R32_UINT, 3);
        let read = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 3);
        assert!(through_fits(&written, &read, &written, &read));
        let changes = [
            D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R16G16_FLOAT, ..written },
            D3D12_RESOURCE_DESC { MipLevels: 2, ..written },
            D3D12_RESOURCE_DESC { Width: 512, ..written },
            D3D12_RESOURCE_DESC { Height: 128, ..written },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..written },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..written },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..written },
            D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..written },
        ];
        for changed in changes {
            assert!(!through_fits(&written, &read, &changed, &read));
        }
        let changed_read = D3D12_RESOURCE_DESC { Width: 128, ..read };
        assert!(!through_fits(&written, &read, &written, &changed_read));
        let held = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 1);
        assert!(!through_fits(&written, &read, &written, &held));
    }

    #[test]
    fn cast_census_matches_only_the_probe_description() {
        use super::{CastShape, cast_shape};
        let from = D3D12_RESOURCE_DESC {
            Width: 64, Height: 64, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..texture(DXGI_FORMAT_R32_UINT, 1)
        };
        let to = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
            Flags: D3D12_RESOURCE_FLAG_NONE, ..from };
        assert_eq!(cast_shape(&from, &to), CastShape::Probe64);
        let cases = [
            (D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R32_FLOAT, ..from }, CastShape::OtherPair),
            (D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..from }, CastShape::OtherDimension),
            (D3D12_RESOURCE_DESC { MipLevels: 2, ..from }, CastShape::OtherMips),
            (D3D12_RESOURCE_DESC { DepthOrArraySize: 6, ..from }, CastShape::OtherLayers),
            (D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 1 }, ..from }, CastShape::OtherSamples),
            (D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..from }, CastShape::OtherLayout),
            (D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..from }, CastShape::OtherFlags),
            (D3D12_RESOURCE_DESC { Width: 256, ..from }, CastShape::OtherExtent),
        ];
        for (changed, expected) in cases {
            assert_eq!(cast_shape(&changed, &to), expected);
        }
        let changed_to = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, ..to };
        assert_eq!(cast_shape(&from, &changed_to), CastShape::OtherFlags);
    }
}

/// Since the start: alias layouts made again because the textures they
/// were made for changed ([`through_fits`]).
static THROUGH_STALE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The most levels times layers [`alias`] copies (a cube of nine levels).
const ALIAS_PARTS: u32 = 54;

// SAFETY: a device-local buffer only lists record copies with.
unsafe impl Send for Through {}
// SAFETY: as above.
unsafe impl Sync for Through {}

/// The copy buffers of [`alias`], by the placed view's texture.
static THROUGH: Mutex<Option<HashMap<usize, Arc<Through>>>> = Mutex::new(None);

/// The copy of an alias ([`alias`]) that a list's prelude records when the
/// stamps say the view is out of date (`VICTORY_COPY_SKIP`,
/// [`crate::copyskip`]): the host copies of the written texture and of the
/// view, and the buffer between them (none: the two are of one format,
/// `crate::resource::cast_texture`).
#[derive(Clone)]
pub(crate) struct AliasCopy {
    pub(crate) from: std::sync::Arc<crate::resource::HostTexture>,
    pub(crate) to: std::sync::Arc<crate::resource::HostTexture>,
    through: Option<Arc<Through>>,
}

impl AliasCopy {
    /// Whether the copy is due, at the prelude of the list that reads the
    /// view; if it is, notes it as made, with the stamps as they stand
    /// (the lists before this one in submission order have left them).
    pub(crate) fn due(&self) -> bool {
        let (source, own) = (
            self.from.written.load(std::sync::atomic::Ordering::Relaxed),
            self.to.written.load(std::sync::atomic::Ordering::Relaxed),
        );
        let state = self.from.state.load(std::sync::atomic::Ordering::Relaxed);
        if self.to.copied_from.current(source, own, state) {
            return false;
        }
        self.to.copied_from.copied(source, own);
        true
    }

    /// Records the copy into `list`, the two textures already in the copy
    /// states.
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList) {
        record_alias(list, &self.from.texture, &self.to.texture, self.through.as_deref(), AliasRecord::Prelude);
    }
}

/// Alias copies recorded since the last frame-rate line: straight from the one texture into the other, and through a buffer.
pub(crate) static ALIAS_COPIES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether the two textures of an alias copy are of one format and shape:
/// one copy brings all of it over ([`crate::resource::cast_texture`]).
fn alias_alike(from: &D3D12_RESOURCE_DESC, to: &D3D12_RESOURCE_DESC) -> bool {
    let shape = |d: &D3D12_RESOURCE_DESC| {
        (d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format, d.SampleDesc.Count, d.SampleDesc.Quality)
    };
    shape(from) == shape(to)
}

/// The copy of an alias, both textures in the copy states: whole and
/// straight, or `through` the buffer.
fn record_alias(list: &ID3D12GraphicsCommandList, from: &ID3D12Resource, to: &ID3D12Resource, through: Option<&Through>, origin: AliasRecord) {
    ALIAS_COPIES[usize::from(through.is_some())].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(through) = through else {
        // SAFETY: an open list; live textures of one description, in the copy states.
        unsafe { list.CopyResource(to, from) };
        return;
    };
    note_cast_copy(through, origin);
    record_alias_copy(list, from, to, through);
}

/// The two copies through the buffer: the written texture's levels into it
/// as that format lays them out, and out of it as the view's does. Both
/// textures are in the copy states; the buffer rests in the common state
/// between copies. Each call is timed with `VICTORY_STALL_LOG`.
fn record_alias_copy(list: &ID3D12GraphicsCommandList, from: &ID3D12Resource, to: &ID3D12Resource, through: &Through) {
    let part = |texture: &ID3D12Resource, index: usize| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index as u32,
        },
    };
    let rows = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(&through.buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, read, written) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // Built only when a call was slow: nothing is allocated for the others.
    let slow = |site: &'static str| {
        move || {
            format!(
                "{site}: from {} to {} through {}",
                crate::copyskip::describe_texture(from),
                crate::copyskip::describe_texture(to),
                crate::copyskip::describe_through(&through.buffer)
            )
        }
    };
    // SAFETY: an open list and live resources; the buffer is as big as
    // the footprints and rests in the common state between copies.
    unsafe {
        list.ResourceBarrier(&[crate::host::transition(&through.buffer, common, written)]);
        for (index, (of_written, _)) in through.parts.iter().enumerate() {
            let started = crate::copyskip::start();
            list.CopyTextureRegion(&rows(of_written), 0, 0, 0, &part(from, index), None);
            crate::copyskip::stop(started, "alias copy, into the buffer", slow("level"));
        }
        list.ResourceBarrier(&[crate::host::transition(&through.buffer, written, read)]);
        for (index, (_, of_read)) in through.parts.iter().enumerate() {
            let started = crate::copyskip::start();
            list.CopyTextureRegion(&part(to, index), 0, 0, 0, &rows(of_read), None);
            crate::copyskip::stop(started, "alias copy, out of the buffer", slow("level"));
        }
        list.ResourceBarrier(&[crate::host::transition(&through.buffer, read, common)]);
    }
}

/// Brings `placed`, the texture of a view the title placed in the memory
/// of `source` in another format (`crate::resource::alias_of`), up to date
/// with what the host wrote to `source`: the texels of every level and
/// layer are copied as they are, through a buffer (the host copies between
/// two formats of one texel width in no other way). Recorded the first time
/// the list reads the view
/// and again whenever the list used `source` in another way since (wrote
/// it, or read it itself). Leaves `placed` in the copy destination state,
/// as [`upload`] does. False if the copy cannot be made: the caller fills
/// the texture from title memory, as before.
pub(crate) fn alias(list: &HostList, placed: This, source: This) -> bool {
    const TARGET_OR_UNORDERED: u32 = 0x4 | 0x8;
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    // (All of its levels: the copy is level by level.)
    crate::resource::want_level(placed, 0);
    let (Some(to), Some(from)) = (
        crate::resource::host_resource(placed),
        crate::resource::host_resource(source),
    ) else {
        return false;
    };
    let Some(host) = host() else { return false };
    // SAFETY: live textures.
    let (of_from, of_to) = unsafe { (from.GetDesc(), to.GetDesc()) };
    let through = if alias_alike(&of_from, &of_to) {
        None
    } else {
        let mut map = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        // Made for these two textures as they are, or made again
        // ([`through_fits`]).
        let stale = match map.get(&(placed as usize)) {
            Some(through) if through.fits(&of_from, &of_to) => None,
            Some(_) => map.remove(&(placed as usize)),
            None => None,
        };
        if let Some(stale) = stale {
            let n = THROUGH_STALE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                let formats = |(w, r): &AliasPart| (w.Footprint.Format.0, r.Footprint.Format.0);
                tracing::info!(
                    times = n,
                    view = ?placed,
                    texture = ?source,
                    parts = stale.parts.len(),
                    made_for = ?stale.parts.first().map(formats),
                    formats_now = ?(of_from.Format.0, of_to.Format.0),
                    parts_now = ?(alias_parts(&of_from), alias_parts(&of_to)),
                    "an alias copy's layouts were made for other textures: made again"
                );
            }
        }
        Some(match map.get(&(placed as usize)) {
            Some(through) => through.clone(),
            None => {
                let parts = alias_parts(&of_from);
                if parts == 0 || parts > ALIAS_PARTS || parts != alias_parts(&of_to) {
                    return false;
                }
                let mut rows = [(); 2]
                    .map(|()| vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts as usize]);
                let mut bytes = [0u64; 2];
                // SAFETY: plain queries; the out pointers are ours and
                // hold `parts` layouts each.
                unsafe {
                    host.device.GetCopyableFootprints(
                        &of_from,
                        0,
                        parts,
                        0,
                        Some(rows[0].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[0]),
                    );
                    host.device.GetCopyableFootprints(
                        &of_to,
                        0,
                        parts,
                        0,
                        Some(rows[1].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[1]),
                    );
                }
                let alike = rows[0].iter().zip(&rows[1]).all(|(a, b)| {
                    let (fa, fb) = (a.Footprint, b.Footprint);
                    a.Offset == b.Offset
                        && (fa.Width, fa.Height, fa.Depth, fa.RowPitch)
                            == (fb.Width, fb.Height, fb.Depth, fb.RowPitch)
                });
                if bytes[0] == 0 || bytes[0] != bytes[1] || !alike {
                    return false;
                }
                let Some(buffer) = host.uav_buffer_queued(bytes[0]) else {
                    return false;
                };
                crate::host::name(&buffer, || {
                    format!(
                        "alias copy {}x{} f{} to f{}",
                        of_from.Width, of_from.Height, of_from.Format.0, of_to.Format.0
                    )
                });
                tracing::info!(
                    view = ?placed,
                    texture = ?source,
                    width = of_from.Width,
                    height = of_from.Height,
                    parts,
                    written_as = of_from.Format.0,
                    read_as = of_to.Format.0,
                    "a view placed in the memory of a texture the host writes, in another format: read from that texture by a copy on the host"
                );
                let [of_written, of_read] = rows;
                let through = Arc::new(Through {
                    buffer,
                    written: of_from,
                    read: of_to,
                    parts: of_written.into_iter().zip(of_read).collect(),
                });
                crate::resource::mark_texture_tracked(placed, TRACKED_THROUGH);
                map.insert(placed as usize, through.clone());
                through
            }
        })
    };
    let first = list.first_use(placed as usize);
    // With `VICTORY_COPY_SKIP` the first read of a view in a list leaves
    // the copy to the list's prelude, which runs in submission order and
    // leaves it out when neither texture was written since the last copy
    // into the view. Not for a list that wrote the source before this
    // read (the copy then has to be where the write ended), nor a view made
    // level by level on demand (`card_writes` records its first writes here).
    if first
        && crate::copyskip::skip_on()
        && let (Some(from_copy), Some(to_copy)) =
            (crate::resource::host_copy(source), crate::resource::host_copy(placed))
        && to_copy.tiled.is_none()
        && !list.wrote_in_list(&from_copy)
    {
        if let Some(through) = &through {
            list.keep(&through.buffer);
        }
        list.defer_alias(AliasCopy { from: from_copy, to: to_copy, through });
        return true;
    }
    // The source's first use in the list records nothing (its prelude
    // brings it to the state); a use in another way since the last copy
    // shows as a change of state.
    let before = list.transition(source, COPY_SOURCE).map(|(texture, before, state)| {
        let barrier = crate::host::transition(
            texture,
            D3D12_RESOURCE_STATES(before as i32),
            D3D12_RESOURCE_STATES(state as i32),
        );
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
        before
    });
    if !first && before.is_none() {
        return true;
    }
    card_writes(list, placed, to, None);
    crate::list::ensure_state(list, placed, COPY_DEST);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("alias copy of {source:?} into {placed:?}"));
    let origin = if before.is_some_and(|b| b & TARGET_OR_UNORDERED != 0) { AliasRecord::RestoreWritable } else { AliasRecord::Immediate };
    record_alias(&list.list, from, to, through.as_deref(), origin);
    if let Some(through) = &through {
        list.keep(&through.buffer);
    }
    // A draw that also writes the source (a view of it handled before
    // this one) needs it in that state again; the next read of the alias
    // then copies once more, as it must after a write.
    if let Some(before) = before
        && before & TARGET_OR_UNORDERED != 0
    {
        crate::list::ensure_state(list, source, before);
    }
    true
}

/// Whether a texture refresh that finds the runtime remapping title memory
/// goes on without waiting for it (`VICTORY_TEXTURE_NO_WAIT=1`; off by
/// default).
///
/// A texture whose memory is all mapped is read in place, under a lock
/// the runtime takes alone while it changes a mapping
/// (`crate::watch::title_memory_reading`), so that no page goes away under
/// the read. While the world streams in the runtime remaps all the time,
/// and each of the frame's 150-360 refreshes waited for it: runs 99-101
/// have 4, 15 and 16 frame lines with over 300 ms of "textures", up to
/// 3,708 ms, and on every one of them the wait for this lock is the whole
/// of it (1,345 of 1,381 ms; 3,630 of 3,708; the write-watch askings 3-12
/// ms, the texture's own lock 0).
///
/// With the switch the refresh asks for the lock without waiting. If the
/// runtime has it, the texture is read through the kernel instead, which
/// needs no lock: it fails if a page is not there, and then the texture is
/// left as it is and read at its next refresh, a frame later. A read
/// through the kernel costs about 0.6 ms a megabyte against 0.3 in place.
///
/// What changes for the picture: a texture that arrives while the runtime
/// is remapping may show a frame later. A staging buffer that holds nothing
/// yet is filled with what is there all the same ([`fill_unlocked`]): a list
/// has recorded the upload from it by then.
fn no_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_NO_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a refresh that does not wait ([`no_wait`]) and finds a page
/// missing fills a staging buffer that was never filled from the pages that
/// are there (`VICTORY_TEXTURE_FILL=0`: it was left as it was made).
///
/// Left for the next refresh, it was uploaded as it was: the upload is
/// recorded before the refresh, and a texture picked by index has no next
/// refresh (its staging buffer goes with the upload). A texture the title
/// holds only the smaller levels of is never all there, so whenever the
/// runtime was remapping at that moment, its levels became zeros on the
/// card, good ones too: of 16,135 textures a recorded frame's slots show,
/// 2,382 had zeros in the first level shown; 137 of that frame's 787 repeated
/// uploads put zeros over a filled level (run pic1-1; 68,700 refreshes left
/// in the 150 s of world of run play1).
fn fill_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_FILL").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line, with [`no_wait`]: refreshes that read
/// through the kernel because title memory was being remapped, and those
/// left for the next refresh because a page was not there; staging buffers
/// filled from the pages there ([`fill_unlocked`]), and of them those that
/// got less than was mapped (their slots are looked at again).
pub(crate) static UNLOCKED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Since the last frame-rate line, exact refreshes (for a bake) that found
/// the runtime remapping title memory ([`exact_unlocked`]): read whole
/// through the kernel without waiting, and those that had to wait (a page
/// was not there).
pub(crate) static EXACT_UNLOCKED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a guarded texture the guard saw no write to is read and
/// digested at most once a frame (`VICTORY_TEXTURE_LOOK_ONCE=1`, off by
/// default). Without it such a texture, while it is hot or on its turn, is
/// read whole at every check: once per submission whose lists sample it,
/// and again after every step of that submission that writes title memory
/// (17-30 submissions a frame). With it, a check in the frame the texture
/// was last read whole in finds nothing to do. A write the guard saw is
/// read as before; exact refreshes (bakes) are never passed over.
///
/// What it saves is time of the threads that refresh, not frame time: the
/// frame line's "textures" (the submitting thread's wall time) was 0.9 ms
/// of 24 in ordinary frames and 9.75 of 390 while the world streamed in
/// with ray tracing (logs of 2026-11-26), and in streaming the submitting
/// thread stands about 178 ms a frame waiting for translation. How much
/// the hashing of second looks is shows in [`look_once_line`] with the
/// switch off; if it is small the switch has nothing to give.
///
/// The risk, said plainly: a texture written by a way the guard cannot see
/// (another view of its pages) between two samplings in one frame shows
/// the older bytes to the later one; written so every frame, it stays one
/// write behind for the later sampling as long as that goes on. A texture
/// that is not hot is still found within eight frames, as now. It relies
/// on the frame counter advancing, as the turns of [`Staging::refresh`]
/// already do.
fn look_once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_LOOK_ONCE").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line, guarded textures the guard saw no write
/// to that went to a read anyway (hot or on their turn) and their bytes;
/// of them, those that had been read whole in the same frame already and
/// their bytes; and with [`look_once`], those passed over for that and
/// their bytes. Kept whether the switch is on or not.
pub(crate) static LOOK_ONCE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Whether a texture last read whole in frame `looked` (`None`: not since
/// it was made or forgotten) was read whole in `frame` already. A frame
/// counter that moved on during the read makes the next look a first one.
fn looked_already(looked: Option<u64>, frame: u64) -> bool {
    looked == Some(frame)
}

/// The periodic line of [`LOOK_ONCE`], per frame (`frames` since the last).
pub(crate) fn look_once_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if frames <= 0.0 {
        return;
    }
    let [looks, bytes, again, again_bytes, skipped, skipped_bytes] =
        [0, 1, 2, 3, 4, 5].map(|i| LOOK_ONCE[i].swap(0, Relaxed) as f64 / frames);
    if looks + skipped > 0.0 {
        tracing::info!(
            "guarded textures read with no write told, per frame: {looks:.1} ({:.1} MB), of them {again:.1} ({:.1} MB) \
             read whole in the same frame already; {skipped:.1} ({:.1} MB) passed over for that \
             (VICTORY_TEXTURE_LOOK_ONCE=1: now {})",
            bytes / 1e6,
            again_bytes / 1e6,
            skipped_bytes / 1e6,
            if look_once() { "on" } else { "off" }
        );
    }
}

/// Whether an exact refresh (the uploads before a bake, `BAKING`) that
/// finds the runtime remapping title memory first reads the texture whole
/// through the kernel, and waits for the remapping to end only if a page of
/// it is not there (`VICTORY_EXACT_NO_WAIT=0`: it always waits, as before).
/// A read through the kernel that succeeds got every byte as title memory
/// holds it at that moment, which is what waiting gave; it fails, rather
/// than reading something else, where a page is away. Waiting made the
/// texture refreshes of a cutscene second 866 ms a frame, 808 of them
/// waiting for title memory to hold still (diag run of 2026-11-26 15:58,
/// with `VICTORY_TEXTURE_NO_WAIT=1`, where only exact refreshes wait).
fn exact_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_EXACT_NO_WAIT").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line, of texture refreshes on every thread, in
/// microseconds: waiting for the texture's own lock (another thread is
/// refreshing the same texture), asking the write watch and the guards,
/// waiting for title memory to hold still (the lock the runtime takes
/// alone while it remaps, `crate::watch::title_memory_reading`), and the
/// refreshes in all.
///
/// While the world streams in, the frame line's "textures" is seconds a
/// frame in some runs and tenths in others for the same megabytes (2,566
/// ms for 110 MB in run 93, 314 ms for 132 MB in run 91; before these
/// counters, runs 81, 83, 85 and 94 each had lines of 1.5-2.9 s), and the
/// submitting thread is not running while it lasts (run 93: 240-310 ms of
/// its own time a frame beside 1,100-1,800 ms of "textures"): it waits.
/// These say for what.
pub(crate) static REFRESH_WAITS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// `f`'s result, its time added to [`REFRESH_WAITS`]' place `slot`.
fn waited<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    REFRESH_WAITS[slot].fetch_add(started.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    out
}

thread_local! {
    /// Room to read a texture's memory into: one buffer per submitting
    /// thread. Each texture kept its own, a second copy in memory of every
    /// write-watched or partly mapped texture ever sampled, for the run.
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Calls `f` with `size` bytes of scratch, to be filled by the reader.
fn with_read<R>(size: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
    with_read_policy(size, crate::toggled_off!("VICTORY_TEXTURE_READ_CAP"), f)
}

/// Cap only retained scratch, not the size of a texture read. Large reads
/// use a transient exact-size buffer without displacing the small cache.
const MAX_RETAINED_READ: usize = 2 << 20;

fn with_read_policy<R>(size: usize, cap: bool, f: impl FnOnce(&mut [u8]) -> R) -> R {
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if cap {
            // A live A/B flip may leave an oversized cache from the old
            // policy. Never keep it alongside a new large allocation.
            if read.capacity() > MAX_RETAINED_READ {
                *read = Vec::new();
            }
            if size > MAX_RETAINED_READ {
                return f(&mut vec![0; size]);
            }
            if size > read.capacity() {
                // Grow geometrically, but never request more than the cap
                // just because the preceding small read was near it.
                let capacity = size.max(read.capacity().saturating_mul(2)).min(MAX_RETAINED_READ);
                let additional = capacity - read.len();
                read.reserve_exact(additional);
            }
        }
        if read.len() < size {
            read.resize(size, 0);
        }
        let result = f(&mut read[..size]);
        if cap && read.capacity() > MAX_RETAINED_READ {
            *read = Vec::new();
        }
        result
    })
}

/// Whether a texture all of whose memory is mapped is read through the
/// kernel's copy instead of in place (`VICTORY_TEXTURE_COPY=1`; off by
/// default). Round 3 of the memory work read every such texture that way
/// to be safe from pages taken away under the read; it cost 0.6 ms per MB
/// against 0.3 in place (90-105 ms a frame while the world streams in, runs
/// 72 and 73, against 20-40), and both runs with it lost the graphics
/// device, for a reason not found. The read in place is safe now for
/// another reason (`crate::watch::title_memory_reading`); this switch is
/// left to tell whether the copy was what lost the device.
fn through_copy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_COPY").is_some_and(|v| v == "1"))
}

/// Calls `f` with the `size` bytes of title memory at `memory`, read
/// through the kernel into this thread's read buffer; pages that are not
/// there read as zeros. The bytes are those a read in place would see.
fn with_title<R>(memory: *const u8, size: usize, f: impl FnOnce(&[u8]) -> R) -> R {
    with_read(size, |read| {
        crate::host::copy_mapped(read.as_mut_ptr(), memory, size, false);
        f(read)
    })
}

/// Staging metadata alive (also that only a list still holds) and its original
/// upload footprint. This is not the bytes currently held by `UploadMem`.
static STAGED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `VICTORY_TEXTURE_RAM_AUDIT=1` counts live texture upload suballocations;
/// off by default, with no counter writes or periodic log when disabled.
/// A pooled slice being dropped does NOT mean its containing OS/driver upload
/// block was decommitted. Inspect `pool::memory` for whole-block ownership.
fn upload_mem_audit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_RAM_AUDIT").is_some_and(|v| v == "1"))
}

/// [count, bytes] for live `UploadMem` objects when the audit is enabled.
static UPLOAD_MEM_LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn upload_mem_add(live: &[std::sync::atomic::AtomicU64; 2], bytes: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    live[0].fetch_add(1, Relaxed);
    live[1].fetch_add(bytes, Relaxed);
}

fn upload_mem_sub(live: &[std::sync::atomic::AtomicU64; 2], bytes: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    live[0].fetch_sub(1, Relaxed);
    live[1].fetch_sub(bytes, Relaxed);
}

#[cfg(test)]
mod upload_mem_accounting_tests {
    use super::{upload_mem_add, upload_mem_sub};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[test]
    fn live_bytes_follow_construction_and_release_independently_of_staging_metadata() {
        let live = [AtomicU64::new(0), AtomicU64::new(0)];
        upload_mem_add(&live, 8 << 20);
        upload_mem_add(&live, 16 << 20);
        assert_eq!([live[0].load(Relaxed), live[1].load(Relaxed)], [2, 24 << 20]);
        upload_mem_sub(&live, 8 << 20);
        assert_eq!([live[0].load(Relaxed), live[1].load(Relaxed)], [1, 16 << 20]);
        upload_mem_sub(&live, 16 << 20);
        assert_eq!([live[0].load(Relaxed), live[1].load(Relaxed)], [0, 0]);
    }
}

/// Snapshot of live upload suballocations, not resident/committed OS bytes.
/// Both counters are relaxed: a snapshot during concurrent creation/drop can
/// see a transiently inconsistent count and total. Zero if audit is disabled.
pub(crate) fn live_upload_memory() -> [u64; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    [UPLOAD_MEM_LIVE[0].load(Relaxed), UPLOAD_MEM_LIVE[1].load(Relaxed)]
}

/// The existing once-per-second sweep reports only when explicitly requested.
fn upload_mem_audit_line() {
    if !upload_mem_audit() {
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    let [upload_count, upload_bytes] = live_upload_memory();
    tracing::info!(
        staged_count = STAGED[0].load(Relaxed),
        staged_logical_bytes = STAGED[1].load(Relaxed),
        live_upload_count = upload_count,
        live_upload_bytes = upload_bytes,
        "texture upload memory: staging logical footprint vs live UploadMem slices (not OS committed bytes)"
    );
}

pub(crate) fn live_staging_bytes() -> u64 {
    STAGED[1].load(std::sync::atomic::Ordering::Relaxed)
}

impl Drop for Staging {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        STAGED[0].fetch_sub(1, Relaxed);
        STAGED[1].fetch_sub(self.bytes, Relaxed);
    }
}

/// For the memory line: staging buffers alive, their bytes, and how many
/// of them their texture still has (the others wait for a list's reset).
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 3] {
    use std::sync::atomic::Ordering::Relaxed;
    let kept: u64 = STAGING.iter().map(|bucket| bucket.read().len() as u64).sum();
    [STAGED[0].load(Relaxed), STAGED[1].load(Relaxed), kept]
}

/// Staging buffers let go as idle since the start, and their bytes.
static LET_GO: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// For the memory line: staging buffers let go as idle, and their bytes.
#[cfg(feature = "diagnostics")]
pub(crate) fn let_go() -> [u64; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    [LET_GO[0].load(Relaxed), LET_GO[1].load(Relaxed)]
}

/// Lets go of the staging buffers no list recorded a use of for `IDLE_MS`
/// and `IDLE_FRAMES` frames and no list holds: a staging buffer is system memory the size of its
/// texture, kept so that an unchanged texture is not uploaded again, and
/// those of textures no longer sampled were kept for the run (2,246 of
/// them, 2.1 GB, at the end of run 24). The next list that samples such a
/// texture makes a staging buffer anew, detiles and uploads once more.
/// Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    use std::sync::atomic::Ordering::Relaxed;
    const IDLE_FRAMES: u64 = 4;
    upload_mem_audit_line();
    let mut idle_ms = None;
    // A list that recorded an upload or a check holds the staging until it
    // is reset: one only the table holds is named by no list, recorded or
    // running.
    let (mut went, mut bytes) = (0u64, 0u64);
    let drop_upload = staging_drop_upload();
    let unlocked = retire_unlocked();
    for bucket in STAGING.iter() {
        let mut detached = Vec::new();
        {
            let mut map = bucket.write();
            if map.is_empty() {
                continue;
            }
            let idle_ms = *idle_ms.get_or_insert_with(|| {
                crate::host::ram_idle_ms(crate::residency::headroom())
            });
            map.retain(|_, s| {
                let keep = Arc::strong_count(s) > 1
                    || !crate::host::long_ago(s.used.load(Relaxed), idle_ms, IDLE_FRAMES);
                if !keep {
                    // The clean-upload path may already have released this entry's
                    // backing. Count only memory still owned by the idle entry.
                    let had_upload = Arc::get_mut(s).is_some_and(|s| {
                        s.last.get_mut().unwrap_or_else(|e| e.into_inner()).upload.is_some()
                    });
                    if unlocked {
                        // `retain` removes the registry's Arc; keep one until the
                        // bucket write lock is gone so the upload piece cannot return
                        // to the pool while the bucket is locked.
                        detached.push((Some(Arc::clone(s)), None));
                    }
                    if had_upload {
                        LET_GO[0].fetch_add(1, Relaxed);
                        LET_GO[1].fetch_add(s.bytes, Relaxed);
                        went += 1;
                        bytes += s.bytes;
                    }
                } else if drop_upload
                    && Arc::strong_count(s) == 1
                    && !s.on_demand
                    && s.uploaded.load(Relaxed)
                    && !s.dirty.load(Relaxed)
                    && crate::host::long_ago(s.uploaded_at.load(Relaxed), 2_000, IDLE_FRAMES)
                    && let Ok(mut last) = s.last.try_lock()
                    && s.uploaded.load(Relaxed)
                    && !s.dirty.load(Relaxed)
                    && let Some(upload) = last.upload.take()
                {
                    if unlocked {
                        detached.push((None, Some(upload)));
                    } else {
                        drop(upload);
                    }
                    LET_GO[0].fetch_add(1, Relaxed);
                    LET_GO[1].fetch_add(s.bytes, Relaxed);
                    went += 1;
                    bytes += s.bytes;
                }
                keep
            });
        }
        if unlocked {
            // Release in traversal order after this bucket's write lock is
            // dropped. No list held these objects when detached, and nothing
            // new can obtain the detached upload.
            for (staging, upload) in detached {
                drop(staging);
                drop(upload);
            }
        }
    }
    if went > 0 {
        crate::host::trail_sweep(|| format!("sweep: {went} staging buffers of textures let go ({} KiB), held by no list", bytes >> 10));
    }
}

/// Textures the host GPU wrote by a copy or resolve: their contents are on
/// the host, not in title memory, which stays as it was.
static HOST_WRITTEN: crate::sharded::RwLock<Option<std::collections::HashSet<usize>>> = crate::sharded::RwLock::new(None);

/// A host copy or resolve writes `resource`.
pub(crate) fn host_written(resource: This) {
    let new = {
        // (Most calls name a texture the title copies into every frame: the
        // writers' lock is not taken for those.)
        let known = HOST_WRITTEN
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|set| set.contains(&(resource as usize)));
        !known && {
            crate::resource::mark_texture_tracked(resource, TRACKED_HOST_WRITTEN);
            let mut set = HOST_WRITTEN.write().unwrap_or_else(|e| e.into_inner());
            set.get_or_insert_with(Default::default).insert(resource as usize)
        }
    };
    // Diagnostics (run 177): where its title memory is, for placed views
    // the title reads that memory through ([`placed_in_host_written`]).
    if new && let Some((at, desc)) = crate::resource::texture_memory(resource) {
        // SAFETY: 56 bytes in the description's layout.
        let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
        let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
        if !at.is_null() && bytes > 0 {
            HOST_WRITTEN_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    at as u64,
                    HostWrittenEntry {
                        bytes,
                        width: words[4],
                        height: words[6],
                        layers_levels: words[7],
                        format: words[8],
                        resource: resource as usize,
                    },
                );
        }
    }
}

/// The title memory of textures the host copied into, by address (and reverse-
/// indexed by resource pointer for O(log N) removal in [`forget`]).
static HOST_WRITTEN_AT: LazyLock<Mutex<HostWrittenAt>> =
    LazyLock::new(|| Mutex::new(HostWrittenAt::default()));

/// A texture the title placed at `address` (description words `desc`) was
/// made: says so once if it lies in the memory of a texture the host
/// copied into ([`host_written`]). Its own host copy is filled from title
/// memory, which the copy never reached: the copied texels are on the
/// card in the other texture, where no shader that reads this view finds
/// them.
pub(crate) fn placed_in_host_written(address: u64, desc: &[u32; 14]) {
    let hit = HOST_WRITTEN_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .lookup(address);
    if let Some((at, HostWrittenEntry { bytes, width, height, layers_levels, format, .. })) = hit {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
            tracing::warn!(
                view_address = format_args!("{address:#x}"),
                view_offset = address - at,
                view_width = desc[4],
                view_height = desc[6],
                view_layers_levels = format_args!("{:#x}", desc[7]),
                view_format = desc[8],
                copied_address = format_args!("{at:#x}"),
                copied_bytes = bytes,
                copied_width = width,
                copied_height = height,
                copied_layers_levels = format_args!("{layers_levels:#x}"),
                copied_format = format,
                id = "E-GPU-TEXTURE-HERO-LEAD-PLACED-TEXTURE",
                "HERO LEAD: a placed texture view lies in the memory of a texture the host copied into: it is filled from title memory, which the copy never reached"
            );
        }
    }
}

/// Whether the host GPU wrote `resource` by a copy or resolve
/// ([`host_written`]): its host copy cannot be made again from title
/// memory.
pub(crate) fn host_wrote(resource: usize) -> bool {
    HOST_WRITTEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&resource))
}

/// The title released a texture resource; `tracked` is its `Hosted::tracked`
/// membership bitmask so only tables the resource actually entered are locked.
pub(crate) fn forget(resource: usize, tracked: u8) {
    if tracked & TRACKED_STAGING != 0 {
        drop(STAGING.remove_if_present(resource));
    }
    if tracked & TRACKED_HOST_WRITTEN != 0 {
        if host_wrote(resource)
            && let Some(set) = HOST_WRITTEN.write().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            set.remove(&resource);
        }
        // Its memory may be given to other textures now (run 177: most of the
        // "HERO LEAD" lines were views in memory a released texture had held).
        HOST_WRITTEN_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(resource);
    }
    if tracked & TRACKED_THROUGH != 0 {
        let mut through = THROUGH.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(through) = through.as_mut() {
            through.remove(&resource);
        }
    }
}

/// Whether `resource`'s host copy takes its contents from title memory:
/// a texture the host GPU does not render to or write.
pub(crate) fn title_written(texture: &ID3D12Resource) -> bool {
    const TARGET_DEPTH_UNORDERED: i32 = 0x7;
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Flags.0 & TARGET_DEPTH_UNORDERED == 0
}

/// Records, once per list, the copy of `resource`'s staging buffer into
/// its host copy, and the detiling that refreshes the staging buffer at
/// submission if the memory changed. Leaves the texture in the copy
/// destination state.
pub(crate) fn upload(list: &HostList, resource: This, _texture: &ID3D12Resource) {
    upload_from(list, resource, 0);
}

thread_local! {
    /// The thread records uploads for a draw that bakes from them.
    pub(crate) static BAKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The thread records the upload of a texture picked by index, of which
    /// that many bytes were found mapped just now (`u64::MAX`: not asked).
    pub(crate) static PICKING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Whether a staging buffer made for one upload of a texture picked by index
/// is filled without asking the write watch and the guards
/// (`VICTORY_TEXTURE_ONCE=0`: with, as before). What they say is for the next
/// refresh, and there is none: the buffer goes with the upload. Asking guards
/// the texture's blocks (a change of protection, under the lock every other
/// refresh wants), and the title's next write there faults to open them.
fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_ONCE").is_none_or(|v| v != "0"))
}

/// A 128-bit digest of `bytes`, to tell a texture's memory changed: four
/// lanes of folded multiplications over 64 bytes at a time. (Not a
/// cryptographic one, which took 0.27 ms a megabyte, four times the detiling
/// it was to spare; nobody makes up textures to collide.)
pub(crate) fn digest(bytes: &[u8]) -> Digest {
    const K: [u64; 8] = [
        0xa076_1d64_78bd_642f,
        0xe703_7ed1_a0b4_28db,
        0x8ebc_6af0_9c88_c6e3,
        0x5899_65cc_7537_4cc3,
        0x1d8e_4e27_c47d_124f,
        0xeb44_acca_b455_d165,
        0x9e37_79b9_7f4a_7c15,
        0xc2b2_ae3d_27d4_eb4f,
    ];
    let fold = |a: u64, b: u64| {
        let p = u128::from(a) * u128::from(b);
        p as u64 ^ (p >> 64) as u64
    };
    let word = |b: &[u8]| {
        let mut w = [0; 8];
        w[..b.len()].copy_from_slice(b);
        u64::from_le_bytes(w)
    };
    let mut lanes = [K[0], K[1], K[2], K[3]];
    let mut step = |block: &[u8; 64]| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let a = word(&block[16 * i..16 * i + 8]);
            let b = word(&block[16 * i + 8..16 * i + 16]);
            // (What went in is added again: a product with a factor of zero
            // forgets neither the lane nor the block.)
            *lane = fold(a ^ K[4 + i], b ^ *lane).wrapping_add(a.rotate_left(23) ^ lane.rotate_left(41)) ^ b;
        }
    };
    let (blocks, rest) = bytes.as_chunks::<64>();
    for block in blocks {
        step(block);
    }
    let mut last = [0u8; 64];
    last[..rest.len()].copy_from_slice(rest);
    step(&last);
    let len = bytes.len() as u64;
    let low = fold(lanes[0] ^ K[1], lanes[1] ^ len) ^ fold(lanes[2] ^ K[3], lanes[3] ^ K[5]);
    let high = fold(lanes[0].rotate_left(32) ^ K[6], lanes[2] ^ len) ^ fold(lanes[1].rotate_left(32) ^ K[7], lanes[3] ^ K[2]);
    Digest(u128::from(low) << 64 | u128::from(high))
}

/// See [`digest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Digest(pub(crate) u128);

/// [`upload`] of the levels from `first` on, the ones a view shows: of a
/// texture the title placed there may be no memory of the larger ones, and
/// what lies there is another texture's. (After victory-amd 4436f8f1.)
/// Whether `list` has recorded [`upload_from`]'s upload of `resource`
/// from level `first` (or been asked to: see [`UPLOAD_STAGED`]).
pub(crate) fn upload_listed(list: &HostList, resource: This, first: u32) -> bool {
    let first = if crate::resource::held_only() { first } else { 0 };
    list.used(upload_key(resource, first))
}

/// The key [`upload_from`] asks `HostList::first_use` with.
fn upload_key(resource: This, first: u32) -> usize {
    1 << 63 | (resource as usize) << 4 | first as usize & 15
}

thread_local! {
    /// Set by [`upload_from`] when it found or made the texture's staging
    /// buffer (its upload is recorded or checked at submission): for a
    /// caller that must know the upload happened.
    pub(crate) static UPLOAD_STAGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn upload_from(list: &HostList, resource: This, first: u32) {
    let first = if crate::resource::held_only() { first } else { 0 };
    // Once a list for each first level; check per-list first before taking the
    // global `HOST_WRITTEN` read lock.
    if !list.first_use(upload_key(resource, first)) {
        return;
    }
    let host_written = HOST_WRITTEN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&(resource as usize)));
    // shortcut: a texture the host copied into keeps the host's contents
    // even if the title later writes its memory too.
    if host_written {
        return;
    }
    if !list.first_use(resource as usize) && staged_from(resource) <= first {
        return;
    }
    let Some(copy) = crate::resource::host_copy(resource) else {
        return;
    };
    let texture = &copy.texture;
    ahead::listed(&copy);
    let Some(staging) = staging(resource, &copy, first) else {
        return;
    };
    UPLOAD_STAGED.set(true);
    use std::sync::atomic::Ordering::Relaxed;
    let baking = BAKING.get();
    if baking {
        staging.exact.store(true, Relaxed);
    }
    let picking = PICKING.get();
    if picking.is_none() {
        // A draw samples it through a table: kept and checked from here on.
        staging.once.store(false, Relaxed);
    }
    staging.used.store(crate::host::moment(), Relaxed);
    // Levels on demand: a view of the texture now starts at another
    // level, or another texture now starts inside its span, with no byte
    // of its memory changed. The levels are judged anew: detiled again at
    // this list's submission, and uploaded by this list.
    if staging.on_demand && staging.judgement() != staging.judged() {
        staging.forget();
        staging.dirty.store(true, Relaxed);
    }
    // Levels on demand: the last upload left a held level without tiles
    // (the card had no room, or no heap could be had), and nothing else
    // would record an upload again until the title writes the texture: the
    // level stayed empty, the texture blurred or black. Asked again about
    // once a second, and only when the card has room; the staging buffer
    // still holds the level's bytes.
    if staging.on_demand {
        let since = staging.waiting.load(Relaxed);
        if since != 0 && crate::host::long_ago(since, 1000, 2) {
            if crate::resource::room_lately() {
                staging.waiting.store(0, Relaxed);
                staging.dirty.store(true, Relaxed);
                crate::tiles::STATS[10].fetch_add(1, Relaxed);
            } else {
                staging.waiting.store(crate::host::moment().max(1), Relaxed);
            }
        }
    }
    // The video decoder cycles CPU-written linear plane buffers. Keep a
    // dedicated per-list upload buffer through the list's GPU fence so
    // concurrent frames never overwrite each other or stall on staging hashes.
    if staging.movie_plane() {
        let (at, len) = staging.memory();
        // `VICTORY_VIDEO_PLANES`: the host copy already holds the frame the player last said was complete.
        let stated = crate::video_planes::stated(at);
        if let Some(number) = stated {
            let held = staging.plane_held.load(Relaxed) == number;
            crate::video_planes::counted(held);
            if held {
                return;
            }
        }
        let footprint = staging.footprints[0].Footprint;
        let pitch = footprint.RowPitch as usize;
        let bytes = pitch * staging.rows[0] as usize;
        let plane = staging.clone();
        let Some(source) = list.plane_upload(bytes as u64, (at, len), move |dst| {
            fill_plane(&plane.layout, at, len, dst, bytes, pitch);
        }) else {
            once!(id = "E-GPU-TEXTURE-UPLOAD-BUFFER-CPU-WRITTEN", "no upload buffer for a CPU-written movie plane");
            return;
        };
        record_upload(list, resource, texture, &staging, &source, 0);
        staging.uploaded.store(true, Relaxed);
        if let Some(number) = stated {
            // Said once the list is submitted: a list recorded before that uploads for itself.
            let held = staging.plane_held.clone();
            list.defer_host(move || held.store(number, Relaxed));
        }
        return;
    }
    // With `VICTORY_PRELUDE_UPLOADS=1`: whether to upload is decided when
    // the list is submitted, after the check that refreshes the staging
    // buffer, and the copy goes on the list's prelude ([`PreludeUpload`]).
    if prelude_uploads() && !baking {
        if no_wait() && fill_unlocked() {
            let there = match picking {
                Some(there) if there != u64::MAX => there,
                _ => mapped_bytes(staging.memory, staging.read),
            };
            staging.expected.store(there, Relaxed);
        }
        let on_demand = if staging.on_demand { crate::resource::host_tiled(resource) } else { None };
        list.defer_prelude_upload(PreludeUpload { staging, copy, on_demand });
        return;
    }
    // The host texture has the staging buffer's contents: only the check
    // at submission is left, and what it finds changed the next list that
    // samples the texture uploads (a frame late where every list of the
    // frame was recorded before that check). During a one-shot bake we
    // always record the copy so any change found at submission lands in
    // VRAM before the bake draw executes.
    if !baking && staging.uploaded.load(Relaxed) && !staging.dirty.load(Relaxed) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexSkipped, 1);
        list.defer_texture(staging);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::TexUploads, 1);
    if no_wait() && fill_unlocked() {
        let there = match picking {
            Some(there) if there != u64::MAX => there,
            _ => mapped_bytes(staging.memory, staging.read),
        };
        staging.expected.store(there, Relaxed);
    }
    // (Recorded before the check that detiles it: its zeros now, if it was
    // handed out without them.)
    staging.zero_if_unwritten();
    let upload_src = {
        let mut last = staging.last.lock().unwrap_or_else(|e| e.into_inner());
        if staging.ensure_upload(&mut last).is_none() {
            return;
        }
        last.upload.as_ref().map(|u| (u.buffer.clone(), u.base))
    };
    let Some((src_buf, src_base)) = upload_src else {
        return;
    };
    record_upload(list, resource, texture, &staging, &src_buf, src_base);
    // When the list is submitted, its copy takes what the staging buffer
    // holds by then: noted before the check below, which sets `dirty`
    // again if it detiles (the next list then uploads once more).
    {
        let staging = staging.clone();
        list.defer_host(move || {
            staging.uploaded.store(true, Relaxed);
            staging.uploaded_at.store(crate::host::moment(), Relaxed);
            staging.dirty.store(false, Relaxed);
        });
    }
    // A host copy that took the place of one with fewer levels: the slots
    // that show that one are made again once this upload has run.
    if staging.first == staging.level0 && copy.grown.swap(false, Relaxed) {
        let start = staging.memory as u64;
        list.defer_host(move || crate::descriptor::host::levels_changed_after(start));
    }
    let noted = staging.clone();
    // Levels on demand (`crate::tiles`): after the check below, in the
    // order of this list's steps, and before the list is executed, the
    // levels the staging buffer holds as the title's are given the card's
    // memory if they have none. The list copies every level, so each one
    // given here is written whole by it (the rest are copies into no
    // memory, which the card drops).
    let on_demand = if staging.on_demand { crate::resource::host_tiled(resource) } else { None };
    let Some(on_demand) = on_demand else {
        // Once per submission however many of its lists sample the texture.
        list.defer_texture(staging);
        // Then what the list's copy puts in the host copy is known.
        list.defer_host(move || noted.note_held());
        return;
    };
    list.defer_texture(staging.clone());
    list.defer_host(move || {
        let waiting = on_demand.uploaded(staging.detiled.load(Relaxed), staging.memory as u64);
        staging.waiting.store(if waiting { crate::host::moment().max(1) } else { 0 }, Relaxed);
        // A texture picked by index has no staging buffer after this
        // upload: its slots are made due again by the texture pass.
        if waiting {
            crate::descriptor::host::levels_waiting(staging.memory as u64);
        }
    });
}

/// Whether title textures that lists sample are uploaded on each list's
/// prelude at submission, when the check that refreshes the staging buffer
/// has run, if it changed or was never uploaded (`VICTORY_PRELUDE_UPLOADS=0`
/// turns it off; on by default). Bakes and movie planes keep the old way
/// either way.
///
/// Ported from Belobug/VIctory-Belobug-AMD 5d6bd84 ("Upload title textures
/// in submission prelude to fix frame-order & flickering"), where it is the
/// only way. Recorded when the list samples a texture, an upload is left out
/// if the staging buffer held what the host copy holds at that moment; the
/// check at submission may then find the memory changed and detile it, and
/// only the next list that samples the texture uploads that: a frame late
/// when every list of the frame was recorded before the check (a ring of
/// video buffers then shows an old picture, a texture streamed in shows the
/// last one for a frame). Decided at submission, the copy takes what the
/// check found, in the submission that samples it. A candidate of the
/// flicker at scene loads (analysis 6.12).
pub(crate) fn prelude_uploads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRELUDE_UPLOADS").is_none_or(|v| v != "0"))
}

/// Whether the prelude of the list being submitted records the upload into
/// a host texture ([`PreludeUpload::finish_refresh`]): `Some(first upload)`
/// when it was never uploaded or its staging buffer was detiled since the
/// last upload; `None` when the host texture holds what the staging buffer
/// holds. (Ported from Belobug/VIctory-Belobug-AMD 5d6bd84.)
fn claim_upload(uploaded: &std::sync::atomic::AtomicBool, dirty: &std::sync::atomic::AtomicBool) -> Option<bool> {
    use std::sync::atomic::Ordering::AcqRel;
    let was_uploaded = uploaded.swap(true, AcqRel);
    let was_dirty = dirty.swap(false, AcqRel);
    (!was_uploaded || was_dirty).then_some(!was_uploaded)
}

/// A clean, already uploaded texture needs no buffer and keeps the cheap skip.
/// A due upload must have bytes before `claim_upload` clears its dirty flag.
fn claim_ready_upload(
    uploaded: &std::sync::atomic::AtomicBool,
    dirty: &std::sync::atomic::AtomicBool,
    has_upload: impl FnOnce() -> bool,
) -> Option<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    if uploaded.load(Relaxed) && !dirty.load(Relaxed) {
        // Nothing needs a copy. Do not swap the flags here: a refresh may
        // mark it dirty between the loads, with no upload buffer to claim.
        return None;
    }
    if !has_upload() {
        return None;
    }
    claim_upload(uploaded, dirty)
}

/// Notes a whole read of a guarded texture: the frame it was read in
/// ([`look_once`]) and, for a look the guard told no write of (`blind`:
/// whether it was a second look in its frame), the counts of [`LOOK_ONCE`].
/// Called only where all of the texture was read, so the line counts reads
/// and not looks that went on to a throttle or a failed read.
fn note_looked(last: &mut Last, looked: Option<u64>, blind: Option<bool>, size: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    last.looked = looked;
    if let Some(again) = blind {
        LOOK_ONCE[0].fetch_add(1, Relaxed);
        LOOK_ONCE[1].fetch_add(size as u64, Relaxed);
        if again {
            LOOK_ONCE[2].fetch_add(1, Relaxed);
            LOOK_ONCE[3].fetch_add(size as u64, Relaxed);
        }
    }
}

/// A title texture a list samples, its upload decided at the list's
/// submission ([`prelude_uploads`]): its staging buffer, its host copy (both
/// held by the list until it is reset), and its levels on demand. (Ported
/// from Belobug/VIctory-Belobug-AMD 5d6bd84, without its texture store's
/// prefill, which this tree does not have.)
#[derive(Clone)]
pub(crate) struct PreludeUpload {
    staging: Arc<Staging>,
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    on_demand: Option<crate::resource::OnDemand>,
}

impl PreludeUpload {
    /// The staging buffer, for the submission's check (`Step::Texture`).
    pub(crate) fn staging(&self) -> Arc<Staging> {
        self.staging.clone()
    }

    /// On the submitting thread, once the check that refreshes the staging
    /// buffer has run for this submission: `Some(first upload)` if the
    /// list's prelude records the copy into the host texture, with what the
    /// list's own upload noted when it was recorded (a host copy grown, the
    /// levels on demand given memory, what the host copy holds).
    pub(crate) fn finish_refresh(&self) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(first_upload) = claim_ready_upload(&self.staging.uploaded, &self.staging.dirty, || {
            let mut last = self.staging.last.lock().unwrap_or_else(|e| e.into_inner());
            if last.upload.is_none() {
                on_missing_upload(&mut last, &self.staging.exact);
                return false;
            }
            true
        }) else {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexSkipped, 1);
            return None;
        };
        self.staging.uploaded_at.store(crate::host::moment(), Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexUploads, 1);
        // A piece handed out without its zeros that nothing detiled whole is
        // zero-filled here, before the prelude is recorded under the list's
        // states lock: `record` would make the submit thread wait for `last`
        // there, with that lock held. A load and nothing more once the flag
        // is clear.
        self.staging.zero_if_unwritten();
        // A host copy that took the place of one with fewer levels: the slots
        // that show that one are made again once this upload has run.
        if self.staging.first == self.staging.level0 && self.copy.grown.swap(false, Relaxed) {
            crate::descriptor::host::levels_changed_after(self.staging.memory as u64);
        }
        // Levels on demand (`crate::tiles`): the held levels the staging
        // buffer holds as the title's are given the card's memory before the
        // prelude copies into them; else what the host copy now holds is
        // noted.
        match &self.on_demand {
            Some(on_demand) => {
                let waiting = on_demand.uploaded(self.staging.detiled.load(Relaxed), self.staging.memory as u64);
                self.staging.waiting.store(if waiting { crate::host::moment().max(1) } else { 0 }, Relaxed);
                // A texture picked by index has no staging buffer after this
                // upload: its slots are made due again by the texture pass.
                if waiting {
                    crate::descriptor::host::levels_waiting(self.staging.memory as u64);
                }
            }
            None => self.staging.note_held(),
        }
        Some(first_upload)
    }

    /// Records the copy of the staging buffer into the host texture on
    /// `list` (the prelude), the host texture in the copy destination state.
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList) {
        // (Done in `finish_refresh` already; kept for any other caller.)
        self.staging.zero_if_unwritten();
        let last = self.staging.last.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref upload) = last.upload else {
            return;
        };
        let texture = &self.copy.texture;
        // The staging buffer lives as long as `self.staging`, which the
        // list's steps hold until it is reset.
        for (i, footprint) in self.staging.footprints.iter().enumerate() {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: self.staging.first - self.staging.level0 + i as u32,
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(&upload.buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: upload.base + footprint.Offset,
                        ..*footprint
                    },
                },
            };
            // SAFETY: an open list; both locations name live resources.
            unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        }
    }
}

fn record_upload(
    list: &HostList,
    resource: This,
    texture: &ID3D12Resource,
    staging: &Staging,
    source: &ID3D12Resource,
    base: u64,
) {
    use std::sync::atomic::Ordering::Relaxed;
    const COPY_DEST: u32 = 0x400;
    // A texture cut from a block may lie where another did: what the card
    // holds of that one is done with before the first upload into this one.
    if crate::pool::on() && !staging.uploaded.load(Relaxed) {
        let aliasing = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResourceAfter: unsafe { std::mem::transmute_copy(texture) },
                }),
            },
        };
        // SAFETY: an open list and a live texture.
        unsafe { list.list.barriers(&[aliasing]) };
    }
    crate::list::ensure_state(list, resource, COPY_DEST);
    // The staging/plane upload buffer lives until the list is reset.
    for (i, footprint) in staging.footprints.iter().enumerate() {
        #[cfg(feature = "diagnostics")]
        {
            let f = footprint.Footprint;
            // SAFETY: live resources.
            let (gpu, d) = unsafe { (source.GetGPUVirtualAddress(), texture.GetDesc()) };
            let len = u64::from(f.RowPitch) * u64::from(staging.rows[i]) * u64::from(f.Depth);
            list.note_read(
                || {
                    format!(
                        "texture upload {resource:?} ({}x{}x{} f{} mips {}) sub {i} of {} from staging {gpu:#x}+{:#x}: offset {:#x} {}x{}x{} pitch {}",
                        d.Width,
                        d.Height,
                        d.DepthOrArraySize,
                        d.Format.0,
                        d.MipLevels,
                        staging.footprints.len(),
                        staging.size,
                        base + footprint.Offset,
                        f.Width,
                        f.Height,
                        f.Depth,
                        f.RowPitch
                    )
                },
                (gpu + base + footprint.Offset, len),
            );
        }
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: staging.first - staging.level0 + i as u32,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: base + footprint.Offset,
                    ..*footprint
                },
            },
        };
        // SAFETY: an open list; both locations name live resources.
        unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

fn fill_plane(
    layout: &victory_formats::texture::Layout,
    at: usize,
    len: usize,
    dst: usize,
    bytes: usize,
    pitch: usize,
) {
    let _pin = crate::watch::title_memory_reading();
    // SAFETY: the list owns this full upload allocation until its GPU work completes.
    let out = unsafe { std::slice::from_raw_parts_mut(dst as *mut u8, bytes) };
    let mip = &layout.mips[0];
    if mip.offset == 0
        && mip.pitch as usize * layout.desc.element_bytes as usize == pitch
        && bytes <= len
        && crate::host::read_into(at as *const _, out)
    {
        return;
    }
    with_read(len, |read| {
        crate::host::copy_mapped(read.as_mut_ptr(), at as *const u8, len, false);
        if let Err(error) = layout.detile(read, 0, 0, out, pitch, bytes) {
            out.fill(0);
            once!(id = "E-GPU-TEXTURE-COULD-COPY-LINEAR-PLANE", "could not copy the linear plane into the list's upload buffer: {error:?}");
        }
    });
}

/// Levels on demand: the levels a list claimed for its zeros
/// (`crate::tiles::Tiled::claim`), held by the list's submission-time
/// step. A list that is reset without having been submitted gives the
/// claim up, or the next list that writes those levels would send no zeros
/// and what its write does not cover would be what the tiles' last owner
/// left.
struct Claimed {
    on_demand: crate::resource::OnDemand,
    fresh: u32,
    ran: std::sync::atomic::AtomicBool,
}

impl Drop for Claimed {
    fn drop(&mut self) {
        if self.fresh != 0
            && !*self.ran.get_mut()
            && let Some(tiled) = self.on_demand.tiled()
        {
            tiled.unclaim(self.fresh);
        }
    }
}

/// Records copies of zeros into every subresource of `texture`, which is in
/// the copy destination state.
pub(crate) fn zeros(list: &HostList, host: &crate::host::Host, texture: &ID3D12Resource) {
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize) };
    let count = u32::from(d.MipLevels) * layers;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut bytes = 0u64;
    // SAFETY: outputs for `count` subresources.
    unsafe {
        host.device
            .GetCopyableFootprints(&d, 0, count, 0, Some(footprints.as_mut_ptr()), None, None, Some(&mut bytes));
    }
    if bytes == 0 || bytes == u64::MAX {
        return;
    }
    let Some((buffer, data)) = list.upload(host, bytes) else {
        return;
    };
    // SAFETY: a mapped buffer of `bytes` bytes, just made.
    unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above; the list holds the buffer until it is reset.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        // SAFETY: an open list; both locations name live resources.
        unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

/// Levels on demand (`crate::tiles`): the card itself is about to write
/// title texture `resource` in `list` (a copy or a resolve into level
/// `level`, or into every level). If its host copy `texture` was made
/// without memory, the levels written get theirs when the list is
/// submitted, ahead of it on the queue; the ones that have none yet are
/// first written with zeros, here in the same list, so that what the
/// card's write does not cover is not what the tiles' last owner left.
/// To be called before the list is brought to the state of that write.
/// shortcut: two lists that write the same new level, submitted in the
/// other order than recorded, lose the first one's write under the zeros
/// of the other; so does an upload recorded and not yet submitted.
pub(crate) fn card_writes(list: &HostList, resource: This, texture: &ID3D12Resource, level: Option<u32>) {
    let Some(on_demand) = crate::resource::host_tiled(resource) else {
        return;
    };
    let Some(tiled) = on_demand.tiled() else {
        return;
    };
    let levels = match level {
        Some(level) => tiled.with_level(level),
        None => tiled.every_level(),
    };
    if levels == 0 {
        return;
    }
    let fresh = tiled.claim(levels);
    // Of them, the ones whose zeros could not be recorded.
    let mut unzeroed = if host().is_none() { fresh } else { 0 };
    if fresh != 0
        && let Some(host) = host()
    {
        const COPY_DEST: u32 = 0x400;
        crate::list::ensure_state(list, resource, COPY_DEST);
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        for level in (0..u32::from(d.MipLevels).min(32)).filter(|&level| fresh & (1u32 << level) != 0) {
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes = 0u64;
            // SAFETY: outputs for one subresource.
            unsafe {
                host.device
                    .GetCopyableFootprints(&d, level, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes));
            }
            let Some((buffer, data)) = list.upload(host, bytes) else {
                // (With the levels that share its tiles, if it is one of
                // the small ones.)
                unzeroed |= tiled.with_level(level);
                continue;
            };
            // SAFETY: a mapped buffer of `bytes` bytes, just made.
            unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: level },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above; the list holds the buffer until it is reset.
                pResource: unsafe { std::mem::transmute_copy(&buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            // SAFETY: an open list; both locations name live resources.
            unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        }
    }
    // A new level without its zeros gets no tiles from this list: the
    // card's write into it is lost (the level reads zeros, as before the
    // write), which is less wrong than a part write over what the tiles'
    // last owner left. The next list that writes it claims it again.
    unzeroed &= fresh;
    if unzeroed != 0 {
        tiled.unclaim(unzeroed);
    }
    let levels = levels & !unzeroed;
    if levels == 0 {
        return;
    }
    let memory = crate::resource::texture_memory(resource).map_or(0, |(memory, _)| memory as u64);
    let step = Claimed {
        on_demand,
        fresh: fresh & !unzeroed,
        ran: std::sync::atomic::AtomicBool::new(false),
    };
    list.defer_host(move || {
        step.ran.store(true, std::sync::atomic::Ordering::Relaxed);
        step.on_demand.card_wrote(levels, memory);
    });
}

/// A missing staging upload has no new bytes to commit. Re-arm the read even
/// for one-shot textures and when write-watch has seen no newer title write.
/// Do not change `dirty`/`uploaded`: neither an allocation nor a GPU copy ran.
fn on_missing_upload(last: &mut Last, exact: &std::sync::atomic::AtomicBool) {
    use std::sync::atomic::Ordering::Relaxed;
    last.hash = None;
    last.asked = 0;
    exact.store(true, Relaxed);
}

impl Staging {
    /// Levels on demand: what says, beside the mapping, which levels of
    /// the texture are the title's now. First the lowest level a live view
    /// of the texture shows (0 without a view that says): the title's own
    /// word, a texture it holds from level 3 on is viewed from level 3.
    /// Then where the next texture placed in this one's span starts, in
    /// bytes from this one's start (`u64::MAX`: none does): for a texture
    /// viewed from level 0 although a neighbour sits where its large
    /// levels would be.
    fn judgement(&self) -> [u64; 2] {
        let start = self.memory as u64;
        let first = crate::descriptor::host::first_viewed(start).map_or(0, u64::from);
        // The levels over `VICTORY_TEXTURE_MAX_DIM` are not the card's.
        let d = &self.layout.desc;
        let first = first.max(u64::from(crate::tiles::capped_levels(u64::from(d.width), u64::from(d.height), d.mips)));
        let limit = crate::descriptor::host::next_start(start, start.saturating_add(self.layout.size))
            .map_or(u64::MAX, |at| at - start);
        [first, limit]
    }

    /// What [`Staging::judgement`] said at the last detiling.
    fn judged(&self) -> [u64; 2] {
        use std::sync::atomic::Ordering::Relaxed;
        [self.judged[0].load(Relaxed), self.judged[1].load(Relaxed)]
    }

    /// Levels on demand: the levels that are the title's now, a bit a
    /// level. A level is held if no view starts above it, its bytes end
    /// before the next texture starts, and all of them are mapped. The
    /// smallest levels share the texture's first block and are held
    /// together. (The console layout: that block first, then the other
    /// levels from the smallest up, level 0 last:
    /// `victory_formats::texture::Layout`.) A texture this cannot tell
    /// the levels of holds them all.
    fn held_levels(&self, [first, limit]: [u64; 2]) -> u32 {
        let mips = &self.layout.mips;
        if self.layout.slices != 1 || mips.is_empty() || mips.len() > 32 {
            return u32::MAX;
        }
        let tail = (self.layout.first_tail_mip as usize).min(mips.len());
        let there = |from: u64, to: u64| {
            to > from && to <= limit && committed(self.memory.wrapping_add(from as usize), (to - from) as usize)
        };
        let mut held = 0u32;
        for (level, m) in mips.iter().enumerate().take(tail) {
            let end = if level == 0 { self.layout.slice_size } else { mips[level - 1].offset };
            if level as u64 >= first && there(m.offset, end) {
                held |= 1 << level;
            }
        }
        if tail < mips.len() && there(0, self.layout.alignment.min(self.layout.slice_size)) {
            for level in tail..mips.len() {
                if level as u64 >= first {
                    held |= 1 << level;
                }
            }
        }
        held
    }

    /// Forgets what the staging buffer was last filled from: the next
    /// refresh detiles anew, whether the memory changed or not.
    fn forget(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Last::default();
    }

    /// The title memory the texture is read from: address and bytes.
    pub(crate) fn memory(&self) -> (usize, usize) {
        (self.memory as usize, self.read)
    }

    /// The title's level and the array slice of the staging buffer's part
    /// `i`.
    fn part(&self, i: usize) -> (u32, u32) {
        let mips = self.mips - self.first;
        (self.first + i as u32 % mips, i as u32 / mips)
    }

    /// The host copy holds what the staging buffer was filled from
    /// ([`unchanged`]).
    fn note_held(&self) {
        let hash = self.last.lock().unwrap_or_else(|e| e.into_inner()).hash;
        *self.holds.lock().unwrap_or_else(|e| e.into_inner()) = hash.map(|hash| (self.first, hash));
    }

    /// Detiles the texture memory into the staging buffer if it changed
    /// since the last time (and is mapped at all).
    pub(crate) fn refresh(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let started = std::time::Instant::now();
        let _texture = crate::timeline::span("a texture's refresh");
        let read = self.refresh_now();
        let preparing = &crate::host::PREPARING;
        preparing[2].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        preparing[3].fetch_add(read as u64, Relaxed);
    }

    /// For the read-ahead threads ([`ahead::read_soon`]), on a thread of
    /// theirs: the refresh the submission would do, only for a buffer read
    /// once (no draw samples it through a table, which would ask the write
    /// watch and guard its pages), not marked exact by a bake (that read
    /// belongs to the submission) and not uploaded. None: held back by
    /// those, or by a refresh that was tried and read nothing (a submission's:
    /// its copy may be in flight, nothing is written to the buffer after it);
    /// Some(false): it was filled already, the submission (or another list's)
    /// came first; Some(true): read here. Decided and read under one hold of
    /// `last`, so a submission cannot come between the look and the read.
    pub(crate) fn refresh_soon(&self, skip_busy: bool) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.once.load(Relaxed) || self.exact.load(Relaxed) || self.uploaded.load(Relaxed) {
            return None;
        }
        let started = std::time::Instant::now();
        let _texture = crate::timeline::span("a texture's refresh");
        let mut last = if skip_busy {
            match self.last.try_lock() {
                Ok(last) => last,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                // The submission still owns the authoritative refresh.
                // A speculative worker can go straight to its next job.
                Err(std::sync::TryLockError::WouldBlock) => return None,
            }
        } else {
            waited(0, || self.last.lock().unwrap_or_else(|e| e.into_inner()))
        };
        if last.hash.is_some() {
            return Some(false);
        }
        if last.tried {
            return None;
        }
        let read = self.refresh_locked(&mut last);
        let elapsed = started.elapsed().as_micros() as u64;
        REFRESH_WAITS[3].fetch_add(elapsed, Relaxed);
        let preparing = &crate::host::PREPARING;
        preparing[2].fetch_add(elapsed, Relaxed);
        preparing[3].fetch_add(read as u64, Relaxed);
        Some(read > 0)
    }

    /// Whether `refresh` of this buffer is quick: it reads at most `limit`
    /// bytes of title memory, or it was read ahead already and returns at
    /// once. A flush that has only such buffers due is worth a probe on the
    /// submitting thread, waking the kept threads costs more than the
    /// refresh (see `host/lean.rs`). Never blocks: a held `last` means
    /// another thread is refreshing this buffer, which is not quick for
    /// the caller to wait on, so the answer is false.
    pub(crate) fn cheap(&self, limit: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        // looked at first: a small buffer another thread is refreshing would
        // block the caller on `last` all the same
        let Ok(last) = self.last.try_lock() else {
            return false;
        };
        if self.read <= limit {
            return true;
        }
        // the same test `refresh_locked` returns 0 on
        self.once.load(Relaxed) && !self.exact.load(Relaxed) && last.hash.is_some()
    }

    fn movie_plane(&self) -> bool {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;
        let desc = &self.layout.desc;
        !self.on_demand
            && desc.dimension == victory_formats::texture::Dimension::Tex2d
            && desc.swizzle.0 == 0
            && desc.depth == 1
            && desc.mips == 1
            && desc.samples == 1
            && self.footprints.len() == 1
            && self.footprints[0].Offset == 0
            && self.footprints[0].Footprint.Format == DXGI_FORMAT_R8_UNORM
    }

    /// Returns the bytes of title memory read.
    fn refresh_now(&self) -> usize {
        let whole = std::time::Instant::now();
        let read = self.refresh_timed();
        REFRESH_WAITS[3].fetch_add(whole.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        read
    }

    fn refresh_timed(&self) -> usize {
        let mut last = waited(0, || self.last.lock().unwrap_or_else(|e| e.into_inner()));
        self.refresh_locked(&mut last)
    }

    /// The refresh, `last` (this buffer's) held by the caller.
    fn refresh_locked(&self, last: &mut Last) -> usize {
        let size = self.read;
        let start = self.memory as usize;
        last.tried = true;
        let exact = self.exact.swap(false, std::sync::atomic::Ordering::Relaxed);
        let alone = self.once.load(std::sync::atomic::Ordering::Relaxed);
        if alone && !exact && last.hash.is_some() {
            return 0;
        }
        if !alone && let Some((now, written)) = waited(1, || crate::watch::writes(start, start + size, false)) {
            if !exact && last.asked != 0 && written.iter().all(|&(_, w)| w <= last.asked) {
                return 0;
            }
            last.asked = now;
            // Read through the copy, which stands unmapped pages: memory of
            // big pools is too slow to ask page by page.
            with_read(size, |read| {
                crate::host::copy_mapped(read.as_mut_ptr(), self.memory, size, false);
                self.detile(last, read);
            });
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexWatched, size as u64);
            return size;
        }
        // View memory has no write-watch, and a texture there was hashed
        // whole at every check: 229 MB and 51 ms a frame in a gameplay view
        // where two textures change (run 58). It is guarded now, as buffers
        // in view memory are: a write of the title's to it faults once and
        // is noted, a mapping is announced by the runtime. While neither
        // happened the texture is as it was. What the guard cannot see (a
        // write to the same pages through another view) is still found by
        // the hash, which is taken every eighth frame only, by the
        // texture's address, so the textures take turns.
        // `VICTORY_TEXTURE_GUARD=0` hashes at every check, as before.
        static GUARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        // The guard saw no write: a change the hash finds came another way.
        let mut blind = false;
        // The frame the guard's check below read, noted in `last.looked`
        // where the texture is then read whole ([`look_once`]).
        let mut looked = None;
        // With no write told: whether this look is a second one in its frame,
        // counted on [`LOOK_ONCE`] only where the texture is then read whole
        // ([`note_looked`]).
        let mut blind_look = None;
        if !alone
            && *GUARD.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_GUARD").is_none_or(|v| v != "0"))
            && let Some((now, written)) = waited(1, || crate::watch::writes(start, start + size, true))
        {
            const HASH_EVERY: u64 = 8;
            let unwritten = last.asked != 0 && written.iter().all(|&(_, w)| w <= last.asked);
            last.asked = now;
            let frame = crate::frame::current();
            let turn = frame
                .wrapping_add((start >> 16) as u64)
                .is_multiple_of(HASH_EVERY);
            // A texture starts hot: one written that way from its first
            // frames on changes before the hash has ever caught it.
            if last.hot_until == 0 {
                last.hot_until = frame + HOT_FRAMES;
            }
            let hot = hot_textures() && frame < last.hot_until;
            if !exact && unwritten && !turn && !hot {
                return 0;
            }
            looked = Some(frame);
            // Hot or on its turn with no write told: read whole at every
            // such check today, possibly several times in one frame.
            if !exact && unwritten {
                use std::sync::atomic::Ordering::Relaxed;
                let again = looked_already(last.looked, frame);
                if again && look_once() {
                    LOOK_ONCE[4].fetch_add(1, Relaxed);
                    LOOK_ONCE[5].fetch_add(size as u64, Relaxed);
                    return 0;
                }
                blind_look = Some(again);
            }
            blind = unwritten;
        }
        // A change the guard did not see: hashed at every check for a while.
        let found_blind = |last: &mut Last| {
            if blind && hot_textures() {
                last.hot_until = crate::frame::current() + HOT_FRAMES;
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexHot, 1);
            }
        };
        // From here on the texture's memory may be read in place. Held until
        // that read is done: the runtime changes what title memory shows
        // only with this taken alone, so what `committed` finds mapped
        // stays mapped (see `crate::watch::title_memory_reading`; without
        // it a page went between the asking and the read in runs 71 and
        // 74).
        let _mapped = if no_wait() && !exact {
            // Not waited for: while the runtime remaps title memory the
            // texture is read through the kernel instead, whole or not at
            // all (`no_wait`).
            let Some(mapped) = crate::watch::title_memory_reading_now() else {
                return self.refresh_unlocked(last, size, looked, blind_look);
            };
            mapped
        } else if exact && exact_unlocked() {
            match crate::watch::title_memory_reading_now() {
                Some(mapped) => mapped,
                None => match self.refresh_exact_unlocked(last, size, looked, blind_look) {
                    Some(read) => {
                        if read {
                            found_blind(last);
                        }
                        return size;
                    }
                    None => waited(2, crate::watch::title_memory_reading),
                },
            }
        } else {
            waited(2, crate::watch::title_memory_reading)
        };
        if !committed(self.memory, size) {
            // Partly mapped: a streamed texture with only some mips' pages
            // there, the usual state while it streams in. Read through the
            // copy, which stands unmapped pages (zeros), and upload what
            // is there; nothing at all mapped changes nothing.
            // shortcut: read again at most every 30 frames (reading around
            // unmapped pages is slow, and nothing tells us when pages
            // arrive): a mip that streams in shows up to 30 frames late.
            let frame = crate::frame::current();
            if !exact && last.partial.is_some_and(|at| frame < at + 30) {
                return 0;
            }
            last.partial = Some(frame);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
            let changed = with_read(size, |read| {
                crate::host::copy_mapped(read.as_mut_ptr(), self.memory, size, false);
                let hash = digest(read);
                if last.hash == Some(hash) {
                    return false;
                }
                last.hash = Some(hash);
                if read.iter().all(|&b| b == 0) {
                    return false;
                }
                self.detile(last, read);
                true
            });
            #[cfg(feature = "diagnostics")]
            if changed {
                crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
            }
            if changed {
                found_blind(last);
            }
            return size;
        }
        // (A texture with pages in views the runtime keeps in its books
        // alone, `VICTORY_SOFT_VIEWS`, has no memory to read in place: its
        // bytes come from the pages, through the copy. `_mapped` is held: no
        // view becomes one of those before the read in place below is done.)
        if through_copy() || !crate::watch::soft_runs(start, size).is_empty() {
            return with_title(self.memory, size, |tiled| {
                let hash = digest(tiled);
                note_looked(last, looked, blind_look, size);
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
                if last.hash == Some(hash) {
                    return size;
                }
                last.hash = Some(hash);
                found_blind(last);
                self.detile(last, tiled);
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
                size
            });
        }
        // SAFETY: committed memory of the texture's layout size, and it
        // stays committed while `_mapped` is held.
        let tiled = unsafe { std::slice::from_raw_parts(self.memory, size) };
        let hash = digest(tiled);
        note_looked(last, looked, blind_look, size);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexHashed, size as u64);
        if last.hash == Some(hash) {
            return size;
        }
        last.hash = Some(hash);
        found_blind(last);
        self.detile(last, tiled);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::TexChanged, size as u64);
        size
    }

    /// A refresh while the runtime is remapping title memory ([`no_wait`]):
    /// the texture is read through the kernel, which fails if a page of it
    /// is not there at this moment. Then a staging buffer that was filled
    /// before keeps what it holds and the texture is looked at again at its
    /// next refresh (what was learnt about writes to it is forgotten, so
    /// that it is not passed over as unwritten); one never filled takes the
    /// pages that are there ([`Staging::fill`]). Returns the bytes read.
    fn refresh_unlocked(&self, last: &mut Last, size: usize, looked: Option<u64>, blind_look: Option<bool>) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let read = with_read(size, |read| {
            if !crate::host::read_into(self.memory, read) {
                return false;
            }
            note_looked(last, looked, blind_look, size);
            let hash = digest(read);
            if last.hash != Some(hash) {
                last.hash = Some(hash);
                self.detile(last, read);
            }
            true
        });
        if read {
            UNLOCKED[0].fetch_add(1, Relaxed);
            size
        } else if last.hash.is_none() && fill_unlocked() {
            self.fill(last, size)
        } else {
            UNLOCKED[1].fetch_add(1, Relaxed);
            last.asked = 0;
            0
        }
    }

    /// An exact refresh (for a bake) that finds the runtime remapping
    /// title memory ([`exact_unlocked`]): the texture is read whole through
    /// the kernel, which needs no lock and fails if a page of it is not
    /// there; read, it is what title memory holds now, as a read under the
    /// lock would be. `Some(changed)` if read (and detiled if it changed),
    /// `None` if a page was missing: then the refresh waits for the lock
    /// as before.
    fn refresh_exact_unlocked(
        &self,
        last: &mut Last,
        size: usize,
        looked: Option<u64>,
        blind_look: Option<bool>,
    ) -> Option<bool> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut changed = false;
        let read = with_read(size, |read| {
            if !crate::host::read_into(self.memory, read) {
                return false;
            }
            note_looked(last, looked, blind_look, size);
            let hash = digest(read);
            if last.hash != Some(hash) {
                last.hash = Some(hash);
                self.detile(last, read);
                changed = true;
            }
            true
        });
        EXACT_UNLOCKED[usize::from(!read)].fetch_add(1, Relaxed);
        read.then_some(changed)
    }

    /// The first filling of the staging buffer while the runtime is
    /// remapping title memory, of a texture not all of which can be read:
    /// with the pages that are there, zeros for the others, as a partly
    /// mapped texture is filled under the lock. Pages that are away only
    /// for the moment of a change (the runtime unmaps the rest of a view to
    /// change one page of it) are read when that change is over. If less
    /// was read than was mapped when the upload was recorded, or is mapped
    /// now, the texture's slots are looked at again.
    fn fill(&self, last: &mut Last, size: usize) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let start = self.memory as u64;
        let mut there = 0;
        let got = with_read(size, |read| {
            let mut got = 0;
            for _ in 0..4 {
                got = crate::host::read_there(self.memory, read) as u64;
                there = mapped_bytes(self.memory, size);
                if got >= there.max(self.expected.load(Relaxed)) {
                    break;
                }
                crate::watch::change_over();
            }
            if got != 0 {
                last.hash = Some(digest(read));
                self.detile(last, read);
            }
            got
        });
        last.partial = Some(crate::frame::current());
        UNLOCKED[2].fetch_add(1, Relaxed);
        if got < there.max(self.expected.load(Relaxed)) {
            UNLOCKED[3].fetch_add(1, Relaxed);
            last.asked = 0;
            crate::descriptor::host::read_short(start);
        } else {
            crate::descriptor::host::read_all(start);
        }
        size
    }

    /// Detiles `tiled` (the texture's memory) into the staging buffer.
    /// Ensures `last.upload` holds mapped upload memory, allocating a transient
    /// upload piece if a previous clean upload buffer was released by
    /// `VICTORY_STAGING_DROP_UPLOAD=1`. Returns its mapped base pointer.
    fn ensure_upload(&self, last: &mut Last) -> Option<*mut u8> {
        if let Some(ref u) = last.upload {
            return Some(u.data);
        }
        let host = host()?;
        let mem = match crate::pool::staging(host, self.bytes, false, false) {
            Some((piece, buffer, base, data, _)) => UploadMem::new(buffer, base, Some(piece), data, self.bytes),
            None => {
                // Speculative refresh must not bypass the staging growth
                // budget through a committed upload fallback. Required
                // uploads still attempt allocation; detile re-arms a failed
                // refresh without claiming a copy.
                if PICKING.get().is_some() && !BAKING.get() && !crate::residency::allow_staging_growth(false) {
                    return None;
                }
                let (buffer, data) = host.upload_buffer(self.bytes)?;
                UploadMem::new(buffer, 0, None, data, self.bytes)
            }
        };
        let data = mem.data;
        last.upload = Some(mem);
        self.unzeroed.store(false, std::sync::atomic::Ordering::Relaxed);
        Some(data)
    }

    fn detile(&self, last: &mut Last, tiled: &[u8]) {
        let Some(data) = self.ensure_upload(last) else {
            on_missing_upload(last, &self.exact);
            return;
        };
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        // Levels on demand: which levels are the title's is judged here,
        // once, for what the staging buffer holds from now on. The step
        // that gives levels their memory goes by this answer.
        let held = if self.on_demand {
            use std::sync::atomic::Ordering::Relaxed;
            let judged = self.judgement();
            self.judged[0].store(judged[0], Relaxed);
            self.judged[1].store(judged[1], Relaxed);
            let held = self.held_levels(judged);
            self.detiled.store(held, Relaxed);
            held
        } else {
            u32::MAX
        };
        #[cfg(feature = "diagnostics")]
        if tiled.iter().all(|&b| b == 0) {
            tracing::debug!(
                memory = ?self.memory,
                desc = ?self.layout.desc,
                "a sampled texture's memory is all zero (not streamed yet, or a failed BCPack read)"
            );
        }
        // (Never set without `VICTORY_STAGING_NO_ZERO`.)
        let unzeroed = self.unzeroed.load(std::sync::atomic::Ordering::Relaxed);
        let mut failed = false;
        for (i, (footprint, &rows)) in self.footprints.iter().zip(&self.rows).enumerate() {
            let (mip, slice) = self.part(i);
            let f = footprint.Footprint;
            let pitch = f.RowPitch as usize;
            // The last row of the last subresource is not padded to its pitch
            // (VIctory 4fc9d70): to the end of the buffer at most, where a
            // block of the pool goes on with another texture's.
            let len = (pitch * rows as usize * f.Depth as usize)
                .min(self.bytes.saturating_sub(footprint.Offset) as usize);
            // SAFETY: the subresource's part of the mapped staging buffer.
            let linear = unsafe {
                std::slice::from_raw_parts_mut(data.add(footprint.Offset as usize), len)
            };
            if mip < 32 && held & (1 << mip) == 0 {
                // Not the title's: zeros, not what lies in that memory.
                linear.fill(0);
                continue;
            }
            // A piece handed out as it was (`unzeroed`): after a failure
            // this subresource and every later one are zeros, as a piece
            // zero-filled when made would hold them.
            if failed {
                linear.fill(0);
                continue;
            }
            if let Err(e) =
                self.layout
                    .detile(tiled, mip, slice, linear, pitch, pitch * rows as usize)
            {
                tracing::warn!(?e, mip, slice, id = "E-GPU-TEXTURE-TEXTURE-DETILED", "texture not detiled");
                if !unzeroed {
                    return;
                }
                linear.fill(0);
                failed = true;
            } else if self.widen != 0 {
                // A console-only format in its wider stand-in
                // (`VICTORY_CONSOLE_FORMATS=1`): the texels the detiling
                // wrote at each row's start, widened in place.
                crate::resource::widen_texels(
                    self.widen,
                    linear,
                    pitch,
                    f.Width as usize,
                    rows as usize,
                    f.Depth as usize,
                );
            }
            if i == 0 {
                crate::keyicons::detiled(self.format, f.Width, f.Height, pitch, linear);
            }
        }
        // Every byte a copy reads is written now ([`detile_covers`]).
        if unzeroed {
            self.unzeroed.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Where a copy from the staging buffer is recorded: a piece handed out
    /// without its zero-fill that nothing has detiled whole (the texture's
    /// memory was never mapped, or its read failed) is zero-filled now, as
    /// it would have been when made, so the copy uploads zeros and not the
    /// texels of the texture that used the piece before. Under `last`'s
    /// lock, where the detiling writes the buffer.
    fn zero_if_unwritten(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.unzeroed.load(Relaxed) {
            return;
        }
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if self.unzeroed.swap(false, Relaxed)
            && let Some(ref u) = last.upload
        {
            // SAFETY: the staging buffer's own bytes of its mapping, written
            // only under `last`'s lock, which is held.
            unsafe { std::ptr::write_bytes(u.data, 0, self.bytes as usize) };
            STAGING_ZEROS[1].fetch_add(1, Relaxed);
        }
    }
}

/// Lets go of a title texture's staging buffer (lists that recorded an
/// upload from it hold it until they have run); the next upload makes one
/// anew.
/// Returns the buffer let go of: no later upload finds it, so its flags
/// change no more but by its own refresh ([`ahead::read_soon`]).
pub(crate) fn unstage(resource: This) -> Option<Arc<Staging>> {
    STAGING.bucket(resource as usize).write().remove(&(resource as usize))
}

/// Where a staged title texture's memory is: address and bytes.
pub(crate) fn staged_memory(resource: This) -> Option<(u64, u64)> {
    let map = STAGING.bucket(resource as usize).read();
    let (at, len) = map.get(&(resource as usize))?.memory();
    Some((at as u64, len as u64))
}

/// Whether [`unchanged`], [`fingerprint`] and [`crate::host::read_there`]
/// skip redundant zero-fills and intermediate copies (`VICTORY_TEXTURE_FAST_SAME=0`
/// turns it off; on by default, flips live under `VICTORY_AB`).
///
/// Where the bytes are: title memory -> CPU registers (`digest`) directly in
/// one pass instead of `title memory -> READ Vec (zero-fill + rep movsb) -> digest`.
/// Only when `title_memory_reading_now()` holds, no soft views cover the span,
/// and [`all_there`] confirms every page is readable; otherwise falls back to
/// `with_read` + `read_there`.
pub(crate) fn fast_same() -> bool {
    crate::toggled!("VICTORY_TEXTURE_FAST_SAME")
}

/// Whether the looks at a texture picked by index, after its upload, ask the
/// write watch instead of reading the memory (`VICTORY_TEX_TOLD=0` turns it
/// off; on by default, A/B-able in a diagnostics build).
///
/// A look reads 48 KiB and compares ([`fingerprint`]): it sees nothing of
/// the rest of a big texture, and costs a read for each of tens of
/// thousands of slots. With this on, a texture of [`TOLD_FROM`] bytes or
/// more is looked at by asking the journal of writes (`crate::watch::writes`
/// with the guards, as the textures read through tables are): its blocks are
/// guarded at the first ask, so a write of the title's through any view of
/// their pages faults once and is noted, and what the runtime tells of (a
/// read into the pages, a mapping, shader writes landing) is noted as it is
/// for buffers. The print of such a texture is [`TOLD`] and the number of the
/// asking it was made at; it is unchanged while no page of the texture was
/// noted written under a higher number. Smaller textures share 64 KiB blocks
/// with their neighbours (a write to one would name the others) and keep the
/// hash, as does memory the watch does not know. Safe to flip live: a print
/// of the other kind never compares equal, and is a change once.
pub(crate) fn told_on() -> bool {
    crate::toggled!("VICTORY_TEX_TOLD")
}

/// Smallest texture looked at through the write watch ([`told_on`]).
const TOLD_FROM: u64 = 64 << 10;
/// Marks a print made from the journal's asking number and not from bytes.
const TOLD: u64 = 1 << 63;

/// Since the start, with `VICTORY_TEX_TOLD`: prints made from the journal
/// (the texture's blocks asked and guarded), looks the journal found
/// unchanged, looks it found changed, and prints made by the hash for
/// memory the watch does not know.
pub(crate) static TOLD_LOOKS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The print of a texture's memory just uploaded or found changed
/// ([`fingerprint`], or with [`told_on`] the journal's: see there).
pub(crate) fn print(at: u64, len: u64) -> u64 {
    if !told_on() {
        return fingerprint(at, len);
    }
    told_print(at, len, 0)
}

/// The print at a look after an upload whose print was `prev`: `prev` itself
/// if nothing changed.
pub(crate) fn print_again(at: u64, len: u64, prev: u64) -> u64 {
    if !told_on() {
        return fingerprint(at, len);
    }
    told_print(at, len, prev)
}

fn told_print(at: u64, len: u64, prev: u64) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    let hashed = |at, len| fingerprint(at, len) & !TOLD | 1;
    if len < TOLD_FROM {
        return hashed(at, len);
    }
    let Some((now, written)) = crate::watch::writes(at as usize, (at + len) as usize, true) else {
        TOLD_LOOKS[3].fetch_add(1, Relaxed);
        return hashed(at, len);
    };
    if prev & TOLD != 0 {
        // (A number above the asking just made is not one: a print of the
        // hash that has the bit by chance, from before the switch flipped.)
        let was = prev & !TOLD;
        if was <= now && written.iter().all(|&(_, w)| w <= was) {
            TOLD_LOOKS[1].fetch_add(1, Relaxed);
            return prev;
        }
        TOLD_LOOKS[2].fetch_add(1, Relaxed);
    }
    TOLD_LOOKS[0].fetch_add(1, Relaxed);
    TOLD | now.max(1)
}

/// A fingerprint of the title memory `[at, at + len)`, never 0: of all of
/// it up to 48 KiB, else of 16 KiB at its start, its middle and its end
/// (a texture streams in whole mips; the small ones lie first). Read
/// through the kernel, so pages not there count as zeros.
pub(crate) fn fingerprint(at: u64, len: u64) -> u64 {
    const WINDOW: usize = 16 << 10;
    thread_local! {
        static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let fast = fast_same();
    let len = len as usize;
    let mut print = 0u128;
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < 3 * WINDOW {
            read.resize(3 * WINDOW, 0);
        }
        let mut take = |from: usize, bytes: usize| {
            if !fast {
                read[..bytes].fill(0);
            }
            crate::host::copy_mapped(read.as_mut_ptr(), (at as usize + from) as *const u8, bytes, false);
            print = print.rotate_left(37) ^ digest(&read[..bytes]).0;
        };
        if len <= 3 * WINDOW {
            take(0, len);
        } else {
            take(0, WINDOW);
            take((len / 2) & !0xfff, WINDOW);
            take(len - WINDOW, WINDOW);
        }
    });
    let first = (print as u64 ^ (print >> 64) as u64).to_le_bytes();
    u64::from_le_bytes(first) | 1
}

/// Whether a title texture has a staging buffer: a list recorded its
/// upload, and the lists that sample it check it at submission.
/// For the frame listing: whether a list has uploaded `resource`'s staging
/// buffer, and whether it was detiled since. None: it has none.
#[cfg(feature = "diagnostics")]
pub(crate) fn staged_state(resource: This) -> Option<(bool, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    let map = STAGING.bucket(resource as usize).read();
    let staging = map.get(&(resource as usize))?;
    Some((staging.uploaded.load(Relaxed), staging.dirty.load(Relaxed)))
}

/// The first level a title texture's staging buffer holds; `u32::MAX`
/// without one.
fn staged_from(resource: This) -> u32 {
    let map = STAGING.bucket(resource as usize).read();
    map.get(&(resource as usize))
        .map_or(u32::MAX, |s| s.first)
}

/// Whether the levels from `first` on of `resource`'s host copy were filled
/// from the bytes title memory holds now: an upload would bring nothing new.
/// (Of 787 repeated uploads of a frame that streams 398 were equal in every
/// byte, and a texture uploaded again costs a staging buffer, a detiling and
/// a copy more than this look.) `VICTORY_TEXTURE_SAME=0`: not asked.
pub(crate) fn unchanged(resource: This, first: u32) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_SAME").is_none_or(|v| v != "0")) {
        return false;
    }
    let Some(copy) = crate::resource::made_copy(resource) else {
        return false;
    };
    let Some((from, held)) = *copy.holds.lock().unwrap_or_else(|e| e.into_inner()) else {
        return false;
    };
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else {
        return false;
    };
    let Some(layout) = crate::resource::texture_layout(&desc) else {
        return false;
    };
    let layout = &layout.planes[0].layout;
    if from > crate::resource::read_from(layout, first).max(copy.base) {
        return false;
    }
    let size = layout.bytes_from(from) as usize;
    digest_for_unchanged(memory, size, fast_same()) == Some(held)
}

/// Computes the content digest of `[memory, memory + size)` for [`unchanged`],
/// hashing in place when `fast` is true and pages are readable without soft views.
fn digest_for_unchanged(memory: *const u8, size: usize, fast: bool) -> Option<Digest> {
    if fast
        && let Some(_mapped) = crate::watch::title_memory_reading_now()
        && crate::watch::soft_runs(memory as usize, size).is_empty()
        && all_there(memory, size)
    {
        // SAFETY: `_mapped` prevents concurrent unmap/remap of title memory,
        // `soft_runs` is empty, and `all_there` verified every page is readable.
        let tiled = unsafe { std::slice::from_raw_parts(memory, size) };
        return Some(digest(tiled));
    }
    with_read(size, |read| {
        if crate::host::read_there(memory, read) == 0 {
            return None;
        }
        Some(digest(read))
    })
}

/// Where the levels from `first` on of a title texture are: address and
/// bytes.
pub(crate) fn title_span(resource: This, first: u32) -> Option<(u64, u64)> {
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let layout = crate::resource::texture_layout(&desc)?;
    let layout = &layout.planes[0].layout;
    Some((memory as u64, layout.bytes_from(crate::resource::read_from(layout, first))))
}

pub(crate) fn is_staged(resource: This) -> bool {
    STAGING.bucket(resource as usize).read().contains_key(&(resource as usize))
}

/// The bytes of a title texture's memory, and whether all of it is mapped,
/// if the texture has been staged for upload.
/// (Whether it is mapped is asked only if `ask`; else it counts as mapped.)
/// Only of a texture at an address the title mapped
/// ([`crate::resource::at_title_address`]): the memory of any other is all
/// there while it lives. The pass over textures picked by index asked it of
/// every texture object it took, 20,000-57,000 every 5 seconds, most of them
/// read through tables (a question per 256 pages: 18-111 us for 1-16 MB,
/// milliseconds when the pages had left the working set, and each such page
/// read back into it), for 66 found not all there in a whole run
/// (coolfox-20261126-223059); the pass's unattributed time went with their
/// count, 13 us each. Of one at a title address, the runtime's views of
/// physical pages answer where they cover the memory ([`all_there`]: one
/// look, under a microsecond), as they do for placed textures
/// ([`mapped_bytes`]). `VICTORY_STAGED_ASK_ALL=1`: Windows is asked of every
/// texture, as before.
pub(crate) fn staged(resource: This, ask: bool) -> Option<(u64, bool)> {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let s = {
        let map = STAGING.bucket(resource as usize).read();
        map.get(&(resource as usize))?.clone()
    };
    let whole = !ask
        || if *ALL.get_or_init(|| std::env::var_os("VICTORY_STAGED_ASK_ALL").is_some_and(|v| v == "1")) {
            committed(s.memory, s.read)
        } else {
            !crate::resource::at_title_address(resource) || all_there(s.memory, s.read)
        };
    Some((s.read as u64, whole))
}

/// Whether all of `[at, at + len)` is mapped: by the runtime's views of
/// physical pages where any lies there (as [`mapped_bytes`] asks), else by
/// asking Windows ([`committed`]).
fn all_there(at: *const u8, len: usize) -> bool {
    match by_views().then(|| crate::inplace::shown_bytes(at as usize, len)).flatten() {
        Some(there) => there >= len as u64,
        None => committed(at, len),
    }
}

/// Whether how much of title memory is mapped is asked of the runtime's
/// views of physical pages first (`VICTORY_MAPPED_BY_VIEWS=0`: of Windows).
fn by_views() -> bool {
    static BY_VIEWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BY_VIEWS.get_or_init(|| std::env::var_os("VICTORY_MAPPED_BY_VIEWS").is_none_or(|v| v != "0"))
}

/// Whether `[at, at + len)` is committed memory (streamed textures may be
/// unmapped until their pages arrive).
pub(crate) fn committed(at: *const u8, len: usize) -> bool {
    if crate::watch::soft().is_some() {
        // Views the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`)
        // are committed as far as the title goes, and stay as they are;
        // Windows is asked about what lies between them.
        let runs = crate::watch::soft_runs(at as usize, len);
        if runs.is_empty() {
            return committed_there(at, len);
        }
        let (mut from, end) = (at as usize, at as usize + len);
        for (run, bytes) in runs {
            if run > from && !committed_there(from as *const u8, run - from) {
                return false;
            }
            from = run + bytes;
        }
        return from >= end || committed_there(from as *const u8, end - from);
    }
    // Memory the runtime mapped lazily is committed as far as the title
    // goes: made real before Windows is asked.
    crate::watch::materialize(at as usize, len);
    committed_there(at, len)
}

/// [`committed`], of memory the host has mapped or has not.
fn committed_there(at: *const u8, len: usize) -> bool {
    if by_query() {
        return committed_by_query(at, len);
    }
    if len == 0 {
        return true;
    }
    let (there, of) = readable(at as usize, len, true);
    there == of
}

/// Whether the two questions above and below are put to `VirtualQuery`, as
/// they were (`VICTORY_COMMITTED_QUERY=1`). `VirtualQuery` answers with the
/// length of the run of pages in the same state, which it finds by walking
/// the page tables to the run's end: 8.8 ms for one question in the title's
/// 1.1 GB block (round 6). The pass over the heap's views asks three or
/// more of them for every texture slot that is due, 3,000 slots a frame
/// when the card has no room (run 75): that pass then ran 208-264 ms, and
/// while it ran the submitting thread's write-watch askings waited behind
/// the walks (run 76: 8-22 askings a frame of 6-21 ms each, 46-172 ms).
fn by_query() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COMMITTED_QUERY").is_some_and(|v| v == "1"))
}

/// Of the kernel's pages that hold `[at, at + len)` (`len > 0`): how many
/// can be read, and how many there are; with `all`, it stops at the first
/// that cannot. One question to the kernel for up to 256 pages at once
/// (`QueryWorkingSetEx`: the state of each page asked about, no walk); a
/// page not in the working set may still be there (never touched, or
/// trimmed), and a one-byte read through the kernel says.
/// A page that is committed and may not be read counts as not there, which
/// is what the callers ask for: they read or write the memory next.
fn readable(at: usize, len: usize, all: bool) -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const KERNEL_PAGE: usize = 4096;
    let (first, last) = (at / KERNEL_PAGE, at.saturating_add(len - 1) / KERNEL_PAGE);
    let of = last - first + 1;
    let mut there = 0;
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut page = first;
    while page <= last {
        let n = (last - page + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            entry.VirtualAddress = ((page + i) * KERNEL_PAGE) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (i, entry) in info[..n].iter().enumerate() {
            // Bit 0 of the answer: the page is in the working set.
            // SAFETY: plain data the query filled in.
            let valid = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(((page + i) * KERNEL_PAGE) as *const u8, &mut byte) {
                there += 1;
            } else if all {
                return (there, of);
            }
        }
        page += n;
    }
    (there, of)
}

fn committed_by_query(at: *const u8, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut p = at as usize;
    let end = p + len;
    while p < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        if n == 0 || info.State != MEM_COMMIT {
            return false;
        }
        p = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

/// How many bytes of `[at, at + len)` are committed memory: all of a
/// texture that is there, some of one streaming in (its smaller mips lie
/// at the start of its memory, and their pages are mapped first), none of
/// one not there. With neither the first nor the last page committed the
/// answer is none without a look at the pages between (two queries for the
/// slots whose texture is away, which are asked again and again).
pub(crate) fn mapped_bytes(at: *const u8, len: usize) -> u64 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    if len == 0 {
        return 0;
    }
    let start = at as usize;
    let end = start.saturating_add(len);
    // Streamed textures lie in views of physical pages, of which the runtime
    // knows which are there: one look, where the host was asked for every
    // 64 KiB of the texture (and once more for each that is not there).
    // `VICTORY_MAPPED_BY_VIEWS=0`: the host is asked, as before.
    if by_views()
        && let Some(there) = crate::inplace::shown_bytes(start, len)
    {
        return there;
    }
    if !committed(at, 1) && !committed((end - 1) as *const u8, 1) {
        return 0;
    }
    if !by_query() {
        static BY_PAGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *BY_PAGE.get_or_init(|| std::env::var_os("VICTORY_MAPPED_BY_PAGE").is_some_and(|v| v == "1")) {
            // By page, without the walk: whole pages, cut to the range.
            let (there, _) = readable(start, len, false);
            return (there as u64 * 4096).min(len as u64);
        }
        // By 64 KiB block, one page asked of each: the title's memory is
        // mapped in blocks of that size (the console's page), and the
        // answer is a measure of how much of a texture has arrived, not a
        // promise that every byte can be read (the upload reads through the
        // kernel). By page, a texture half there cost a failed kernel read
        // for each of its missing pages, every frame it stayed due: 1,663
        // textures "uploaded in part" kept the pass over the heap's views at
        // 90-160 ms a frame (run 81). `VICTORY_MAPPED_BY_PAGE=1`: by page.
        const BLOCK: usize = 64 << 10;
        let mut there = 0u64;
        let mut block = start & !(BLOCK - 1);
        while block < end {
            let (lo, hi) = (block.max(start), block.saturating_add(BLOCK).min(end));
            if readable(lo, 1, true).0 == 1 {
                there += (hi - lo) as u64;
            }
            block = block.saturating_add(BLOCK);
        }
        return there;
    }
    let (mut p, mut there) = (start, 0u64);
    while p < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(p as *const _, &mut info, size_of_val(&info)) };
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if n == 0 || next <= p {
            break;
        }
        if info.State == MEM_COMMIT {
            there += (next - p) as u64;
        }
        p = next;
    }
    there
}

/// The staging state of a title texture, made on first use.
fn staging(resource: This, copy: &crate::resource::HostTexture, first: u32) -> Option<Arc<Staging>> {
    let texture = &copy.texture;
    // Asked before the table is locked: the sweep lets go of a staging
    // buffer with its texture's host side locked, in that order.
    let on_demand = crate::resource::host_tiled(resource).is_some();
    // Nearly always the buffer is there: found with the bucket lock shared.
    // The check is made again under the bucket write lock that makes one.
    let bucket = STAGING.bucket(resource as usize);
    if let Some(s) = bucket.read().get(&(resource as usize))
        && s.first <= first.max(copy.base)
        && s.serial == copy.serial
    {
        return Some(s.clone());
    }
    let mut map = bucket.write();
    if let Some(s) = map.get(&(resource as usize))
        && s.first <= first.max(copy.base)
        && s.serial == copy.serial
    {
        return Some(s.clone());
    }
    let (memory, desc) = crate::resource::texture_memory(resource)?;
    let Some(layout) = crate::resource::texture_layout(&desc).map(|t| t.planes[0].layout.clone())
    else {
        once!(
            ?desc,
            id = "E-GPU-TEXTURE-TEXTURE-CONTENTS-WITHOUT-CONSOLE",
            "texture contents without a console layout not uploaded"
        );
        return None;
    };
    if layout.desc.swizzle.xor() {
        once!(?desc, id = "E-GPU-TEXTURE-TEXTURE-CONTENTS-XOR-MODE", "texture contents in an XOR mode not uploaded");
        return None;
    }
    let host = host()?;
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    // A console-only format whose host copy has the same number, without a
    // stand-in (`VICTORY_CONSOLE_FORMATS` off): that number is another
    // format on the host, with other texels. Not uploaded, as before these
    // formats had a console layout.
    if crate::resource::console_unconverted(resource) {
        once!(?desc, id = "E-GPU-TEXTURE-TEXTURE-CONTENTS-NO-STAND-IN", "texture contents in a console-only format without a stand-in not uploaded");
        return None;
    }
    let level0 = copy.base;
    let mips = level0 + u32::from(d.MipLevels);
    let first = crate::resource::read_from(&layout, first).max(level0).min(mips - 1);
    let read = layout.bytes_from(first) as usize;
    let count = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        mips - first
    } else {
        (mips - first) * u32::from(d.DepthOrArraySize)
    };
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
    let mut rows = vec![0u32; count as usize];
    let mut total = 0;
    // With `VICTORY_STAGING_NO_ZERO`, the bytes of each row a copy reads too.
    let no_zero = crate::pool::no_zero();
    let mut row_bytes = if no_zero { vec![0u64; count as usize] } else { Vec::new() };
    // SAFETY: outputs for `count` subresources.
    unsafe {
        host.device.GetCopyableFootprints(
            &d,
            first - level0,
            count,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            if no_zero { Some(row_bytes.as_mut_ptr()) } else { None },
            Some(&mut total),
        );
    }
    // Staging made for one upload goes with it; the rest stays with its texture.
    let single = once() && !on_demand && PICKING.get().is_some();
    // A piece may be handed out without its zero-fill only where the
    // detiling writes all that the copies read; as `Staging::part` counts
    // subresources.
    let leave = no_zero && {
        let levels = mips - first;
        detile_covers((0..count as usize).map(|i| {
            let mip = first + i as u32 % levels;
            let level = layout
                .mips
                .get(mip as usize)
                .map(|m| (u64::from(m.width) * u64::from(layout.desc.element_bytes), m.height, m.depth));
            (level, (row_bytes[i], rows[i], footprints[i].Footprint.Depth))
        }))
    };
    let (piece, buffer, base, data, unzeroed) = match crate::pool::staging(host, total, !single, leave) {
        Some((piece, buffer, base, data, again)) => {
            if no_zero && again {
                STAGING_ZEROS[if leave { 0 } else { 2 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            (Some(piece), buffer, base, data, leave && again)
        }
        None => {
            let speculative = PICKING.get().is_some() && !BAKING.get();
            if crate::residency::upload_refused()
                || (speculative && !crate::residency::allow_staging_growth(false))
            {
                crate::residency::note_staging_deferred();
                return None;
            }
            let (buffer, data) = host.upload_buffer(total)?;
            crate::host::name(&buffer, || {
                format!(
                    "staging of {resource:?} {}x{}x{} f{}",
                    d.Width, d.Height, d.DepthOrArraySize, d.Format.0
                )
            });
            // (A buffer of its own is zeros as made.)
            (None, buffer, 0, data, false)
        }
    };
    tracing::debug!(?desc, total, "texture contents uploaded from title memory");
    STAGED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    STAGED[1].fetch_add(total, std::sync::atomic::Ordering::Relaxed);
    let s = Arc::new(Staging {
        #[cfg(feature = "diagnostics")]
        size: total,
        footprints,
        rows,
        format: d.Format,
        layout,
        widen: crate::resource::widened_format(resource),
        mips,
        first,
        level0,
        read,
        serial: copy.serial,
        holds: copy.holds.clone(),
        once: std::sync::atomic::AtomicBool::new(single),
        bytes: total,
        memory,
        last: Mutex::new(Last {
            upload: Some(UploadMem::new(buffer, base, piece, data, total)),
            ..Default::default()
        }),
        dirty: std::sync::atomic::AtomicBool::new(true),
        uploaded: std::sync::atomic::AtomicBool::new(false),
        uploaded_at: std::sync::atomic::AtomicU64::new(0),
        used: std::sync::atomic::AtomicU64::new(crate::host::moment()),
        expected: std::sync::atomic::AtomicU64::new(0),
        on_demand,
        detiled: std::sync::atomic::AtomicU32::new(0),
        judged: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
        waiting: std::sync::atomic::AtomicU64::new(0),
        exact: std::sync::atomic::AtomicBool::new(BAKING.get()),
        unzeroed: std::sync::atomic::AtomicBool::new(unzeroed),
        plane_held: Arc::default(),
    });
    crate::resource::mark_texture_tracked(resource, TRACKED_STAGING);
    map.insert(resource as usize, s.clone());
    Some(s)
}

#[cfg(test)]
mod title_memory_tests {
    use super::with_title;

    #[test]
    fn texture_read_cap_releases_only_oversized_scratch_after_full_read() {
        use super::{MAX_RETAINED_READ, READ, with_read_policy};
        READ.with(|read| *read.borrow_mut() = Vec::new());
        let small = vec![0x5a; 64 << 10];
        let big = vec![0xa5; MAX_RETAINED_READ + 4096];
        let read = |source: &[u8], cap| {
            with_read_policy(source.len(), cap, |out| {
                assert_eq!(out.len(), source.len());
                assert_eq!(crate::host::read_there(source.as_ptr(), out), source.len());
                assert_eq!(out, source);
                super::digest(out)
            })
        };
        assert_eq!(read(&small, true), super::digest(&small));
        READ.with(|read| assert_eq!(read.borrow().len(), small.len()));
        assert_eq!(read(&big, false), super::digest(&big));
        READ.with(|read| assert!(read.borrow().capacity() > MAX_RETAINED_READ));
        assert_eq!(read(&big, true), super::digest(&big));
        READ.with(|read| assert_eq!(read.borrow().capacity(), 0));
        assert_eq!(read(&small, true), super::digest(&small));
        READ.with(|read| assert!(read.borrow().capacity() <= MAX_RETAINED_READ));
    }

    #[test]
    fn texture_read_cap_keeps_small_cache_across_large_reads_and_bounded_growth() {
        use super::{MAX_RETAINED_READ, READ, with_read_policy};
        READ.with(|read| *read.borrow_mut() = Vec::new());
        let near = MAX_RETAINED_READ * 3 / 4;
        with_read_policy(near, true, |out| out.fill(0x37));
        let before = READ.with(|read| (read.borrow().as_ptr(), read.borrow().capacity()));
        let source = vec![0x5a; MAX_RETAINED_READ + 4096];
        for _ in 0..2 {
            with_read_policy(source.len(), true, |out| {
                assert_eq!(crate::host::read_there(source.as_ptr(), out), source.len());
                assert_eq!(out, source);
            });
            READ.with(|read| {
                let read = read.borrow();
                assert_eq!((read.as_ptr(), read.capacity()), before);
                assert!(read.iter().all(|&b| b == 0x37));
            });
        }
        with_read_policy(MAX_RETAINED_READ, true, |out| {
            assert_eq!(out.len(), MAX_RETAINED_READ);
            assert!(out[..near].iter().all(|&b| b == 0x37));
        });
        READ.with(|read| assert_eq!(read.borrow().capacity(), MAX_RETAINED_READ));
    }

    /// Whether memory is all there is answered by the runtime's views of
    /// physical pages where they lie, and by Windows where none does.
    #[test]
    fn all_there_asks_the_views_where_they_lie() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const BLOCK: usize = 64 << 10;
        // SAFETY: a reservation of our own, its first two blocks committed.
        let at = unsafe {
            let at = VirtualAlloc(std::ptr::null(), 4 * BLOCK, MEM_RESERVE, PAGE_READWRITE);
            VirtualAlloc(at, 2 * BLOCK, MEM_COMMIT, PAGE_READWRITE);
            at as usize
        };
        let there = |len| super::all_there(at as *const u8, len);
        assert!(there(2 * BLOCK));
        assert!(!there(3 * BLOCK));
        // The runtime's views of the first two blocks answer for them.
        for block in 0..2 {
            crate::title_memory::title_memory_view(at + block * BLOCK, BLOCK, 9, 0);
        }
        assert!(there(2 * BLOCK));
        assert!(!there(3 * BLOCK));
        crate::inplace::views_gone(at, 4 * BLOCK);
        // SAFETY: our reservation, released whole.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// Title memory whose tail is reserved and not committed reads through
    /// the copy as its bytes and then zeros, without a fault; so does
    /// memory a page of which is taken away between two reads, and the
    /// zeros are zeros whatever the read buffer held before.
    #[test]
    fn an_uncommitted_tail_reads_as_zeros() {
        use windows_sys::Win32::System::Memory::*;
        const HEAD: usize = 0xb_0000;
        const SIZE: usize = 0x20_0000;
        // SAFETY: a private reservation of our own; only committed pages
        // are written in place, and nothing else reads them in place.
        unsafe {
            // The read buffer holds something else first.
            let other = vec![0x77u8; SIZE];
            with_title(other.as_ptr(), SIZE, |bytes| assert!(bytes.iter().all(|&b| b == 0x77)));
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            assert_eq!(VirtualAlloc(base.cast(), HEAD, MEM_COMMIT, PAGE_READWRITE), base.cast());
            base.write_bytes(0x5a, HEAD);
            with_title(base, SIZE, |bytes| {
                assert!(bytes[..HEAD].iter().all(|&b| b == 0x5a), "what is mapped");
                assert!(bytes[HEAD..].iter().all(|&b| b == 0), "what is not: zeros");
            });
            // The title takes a page in the middle away: zeros from then
            // on, the rest as before.
            assert_ne!(VirtualFree(base.add(0x4_0000).cast(), 0x1_0000, MEM_DECOMMIT), 0);
            with_title(base, SIZE, |bytes| {
                assert!(bytes[..0x4_0000].iter().all(|&b| b == 0x5a));
                assert!(bytes[0x4_0000..0x5_0000].iter().all(|&b| b == 0));
                assert!(bytes[0x5_0000..HEAD].iter().all(|&b| b == 0x5a));
                assert!(bytes[HEAD..].iter().all(|&b| b == 0));
            });
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
    }

    /// The texture both device-loss runs named last (16 texels wide, 4 or 8
    /// high, format 10, layout 0x100, console flags 0x300000; its memory
    /// began 0x300 into a page in run 73 and 0x700 in run 72, and here also
    /// 0xf00, so that a page line runs through it): what the detiling is
    /// given and what it writes are the same read in place and read through
    /// the copy, and the rows it writes end where the staging buffer the
    /// host sizes for it ends (896 bytes for 4 rows of 128 bytes 256 apart,
    /// 1,920 for 8).
    #[test]
    fn the_small_texture_of_runs_72_and_73_detiles_the_same_both_ways() {
        use windows_sys::Win32::System::Memory::*;
        for (height, within) in [(4u32, 0x300usize), (8, 0x700), (4, 0xf00), (8, 0xf00)] {
            // The description as the log printed it, word for word.
            let words: [u32; 14] = [3, 0, 0, 0, 16, 0, height, 65537, 10, 1, 0, 256, 3_145_728, 0];
            // SAFETY: fourteen words are a resource description (56 bytes,
            // plain numbers).
            let desc: crate::resource::ResourceDesc = unsafe { std::mem::transmute(words) };
            let layout = crate::resource::texture_layout(&desc)
                .expect("a console layout")
                .planes[0]
                .layout
                .clone();
            let size = layout.size as usize;
            let (row, pitch) = (16 * 8, 256usize);
            assert!(size >= row * height as usize, "the layout holds every texel");
            // Committed pages and a reserved one after them; the texture
            // begins `within` bytes into the first, as the title placed it.
            // SAFETY: our own reservation; the committed part is written
            // and read in place, by this thread alone.
            unsafe {
                let pages = size.div_ceil(4096) + 1;
                let base = VirtualAlloc(std::ptr::null(), (pages + 1) * 4096, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
                assert!(!base.is_null());
                assert_eq!(VirtualAlloc(base.cast(), pages * 4096, MEM_COMMIT, PAGE_READWRITE), base.cast());
                for i in 0..pages * 4096 {
                    base.add(i).write((i * 7 + i / 251) as u8);
                }
                let memory = base.add(within);
                let in_place = std::slice::from_raw_parts(memory, size);
                // The bytes: the same in place and through the copy.
                with_title(memory, size, |copied| assert_eq!(copied, in_place));
                // What the detiling writes: the same, and inside the bytes
                // the host's staging buffer for this texture has.
                let staged = (height as usize - 1) * pitch + row;
                assert_eq!(staged, if height == 4 { 896 } else { 1920 });
                let detile = |tiled: &[u8]| {
                    // The slice `Staging::detile` hands over: whole rows.
                    let mut linear = vec![0xeeu8; pitch * height as usize];
                    layout
                        .detile(tiled, 0, 0, &mut linear, pitch, pitch * height as usize)
                        .expect("detiled");
                    linear
                };
                let direct = detile(in_place);
                let through = with_title(memory, size, |copied| detile(copied));
                assert_eq!(direct, through);
                for y in 0..height as usize {
                    assert!(direct[y * pitch..][..row].iter().any(|&b| b != 0xee), "row {y} written");
                    assert!(direct[y * pitch + row..(y + 1) * pitch].iter().all(|&b| b == 0xee), "nothing past row {y}");
                }
                // A buffer of exactly the staged bytes is enough.
                let mut exact = vec![0u8; staged];
                layout
                    .detile(in_place, 0, 0, &mut exact, pitch, pitch * height as usize)
                    .expect("the staging buffer's bytes are enough");
                assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
            }
        }
    }
}

/// [`detile_covers`]: when a staging piece may keep what it held.
#[cfg(test)]
mod detile_covers_tests {
    use super::detile_covers;

    /// Levels the detiling writes as large as the copies read, or larger,
    /// cover; a level wider, higher or deeper on the host, or one the
    /// layout does not have, does not; nothing to copy covers.
    #[test]
    fn the_detiling_must_write_all_a_copy_reads() {
        // A 64x64 block-compressed level (16 blocks of 16 bytes a row) and
        // its next.
        let same = [(Some((256, 16, 1)), (256, 16, 1)), (Some((128, 8, 1)), (128, 8, 1))];
        assert!(detile_covers(same));
        assert!(detile_covers([(Some((272, 17, 1)), (256, 16, 1))]));
        // The host's top level rounded up to whole blocks: a row more.
        assert!(!detile_covers([(Some((256, 16, 1)), (256, 17, 1))]));
        assert!(!detile_covers([(Some((240, 16, 1)), (256, 16, 1))]));
        assert!(!detile_covers([(Some((256, 16, 4)), (256, 16, 8))]));
        assert!(!detile_covers([(Some((256, 16, 1)), (256, 16, 1)), (None, (16, 1, 1))]));
        assert!(detile_covers([]));
    }
}

/// [`looked_already`]: what `VICTORY_TEXTURE_LOOK_ONCE` passes over.
#[cfg(test)]
mod look_once_tests {
    use super::{Last, looked_already};

    /// A texture never read whole, or forgotten, is read at its first look
    /// of a frame; one read whole in this frame is passed over; one read in
    /// the frame before, or read while the counter moved on, is read again.
    #[test]
    fn only_a_second_look_in_the_same_frame_is_passed_over() {
        assert!(!looked_already(Last::default().looked, 0));
        assert!(!looked_already(None, 7));
        assert!(looked_already(Some(7), 7));
        assert!(!looked_already(Some(6), 7));
        assert!(!looked_already(Some(7), 8));
    }
}

/// [`claim_upload`] (ported from Belobug/VIctory-Belobug-AMD 5d6bd84).
#[cfg(test)]
mod prelude_upload_tests {
    use super::{claim_ready_upload, claim_upload, on_missing_upload, Last};
    use std::sync::atomic::{AtomicBool, Ordering::{Relaxed, Release}};

    #[test]
    fn missing_upload_rearms_hash_and_write_watch_without_phantom_claim() {
        let (uploaded, dirty, exact) = (AtomicBool::new(true), AtomicBool::new(true), AtomicBool::new(false));
        let mut last = Last { hash: Some(super::digest(&[2u8, 3])), asked: 42, ..Last::default() };

        // The title changed A to B, but staging allocation failed after the
        // new hash was recorded. This is the same helper as `Staging::detile`.
        on_missing_upload(&mut last, &exact);
        assert!(last.hash.is_none());
        assert_eq!(last.asked, 0);
        assert!(exact.load(Relaxed));
        assert!(uploaded.load(Relaxed));
        assert!(dirty.load(Relaxed));

        // `finish_refresh` must not claim a GPU copy without a source buffer.
        assert_eq!(claim_ready_upload(&uploaded, &dirty, || {
            on_missing_upload(&mut last, &exact);
            false
        }), None);
        assert!(uploaded.load(Relaxed));
        assert!(dirty.load(Relaxed));

        // The next exact refresh obtains an upload buffer and detiles B;
        // the normal dirty/claim path then records precisely one copy.
        last.hash = Some(super::digest(&[2u8, 3]));
        dirty.store(true, Release);
        assert_eq!(claim_ready_upload(&uploaded, &dirty, || true), Some(false));
        assert!(!dirty.load(Relaxed));
        assert!(uploaded.load(Relaxed));
        assert_eq!(claim_ready_upload(&uploaded, &dirty, || panic!("clean skip needs no lock")), None);
    }

    #[test]
    fn first_upload_without_bytes_is_not_claimed_then_recovers() {
        let (uploaded, dirty, exact) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
        let mut last = Last { hash: Some(super::digest(&[1u8])), asked: 13, ..Last::default() };
        assert_eq!(claim_ready_upload(&uploaded, &dirty, || {
            on_missing_upload(&mut last, &exact);
            false
        }), None);
        assert!(!uploaded.load(Relaxed));
        assert!(!dirty.load(Relaxed));
        assert!(last.hash.is_none());
        assert_eq!(last.asked, 0);
        assert!(exact.load(Relaxed));
        assert_eq!(claim_ready_upload(&uploaded, &dirty, || true), Some(true));
        assert!(uploaded.load(Relaxed));
    }

    /// The first upload is claimed, a second list of the submission skips,
    /// an unchanged texture skips, a changed one is claimed in the same
    /// submission, every time it changes.
    #[test]
    fn first_upload_clean_skip_and_immediate_same_frame_reupload() {
        let uploaded = AtomicBool::new(false);
        let dirty = AtomicBool::new(true);
        assert_eq!(claim_upload(&uploaded, &dirty), Some(true));
        assert_eq!(claim_upload(&uploaded, &dirty), None);
        assert_eq!(claim_upload(&uploaded, &dirty), None);
        dirty.store(true, Release);
        assert_eq!(claim_upload(&uploaded, &dirty), Some(false));
        dirty.store(true, Release);
        assert_eq!(claim_upload(&uploaded, &dirty), Some(false));
    }

    /// A ring of three buffers written in turn (a video's) never shows a
    /// picture older than the one its buffer holds, a held picture
    /// included.
    #[test]
    fn three_buffer_ring_never_displays_stale_frame() {
        let ring: [(AtomicBool, AtomicBool); 3] = std::array::from_fn(|_| (AtomicBool::new(false), AtomicBool::new(true)));
        let mut shown = [0u32; 3];
        let schedule = [
            (0, 1, true),
            (1, 2, true),
            (2, 3, true),
            (0, 4, true),
            (1, 5, true),
            (1, 5, false),
            (2, 6, true),
            (0, 7, true),
            (1, 8, true),
            (2, 9, true),
            (0, 10, true),
            (1, 11, true),
        ];
        for (slot, picture, changed) in schedule {
            let (uploaded, dirty) = &ring[slot];
            if changed {
                dirty.store(true, Release);
            }
            if claim_upload(uploaded, dirty).is_some() {
                shown[slot] = picture;
            }
            assert_eq!(shown[slot], picture, "slot {slot} shows picture {} instead of {picture}", shown[slot]);
        }
    }
}

/// How long this PC's card takes to make the allocations a staged texture needs, for
/// `cargo test -p victory-gpu allocation_costs -- --ignored --nocapture`.
#[cfg(test)]
mod allocation_costs {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn texture(size: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size),
            Height: size,
            DepthOrArraySize: 1,
            MipLevels: 0,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    fn buffer(size: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    fn committed(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, flags: D3D12_HEAP_FLAGS, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
        let mut out = None;
        // SAFETY: plain creation.
        unsafe { device.CreateCommittedResource(&heap, flags, desc, state, None, &mut out) }.expect("committed");
        out.unwrap()
    }

    fn timed(what: &str, n: usize, threads: usize, make: &(dyn Fn(usize) -> ID3D12Resource + Sync)) {
        let began = std::time::Instant::now();
        let all: Vec<_> = std::thread::scope(|s| {
            (0..threads)
                .map(|t| s.spawn(move || (t..n).step_by(threads).map(make).collect::<Vec<_>>()))
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });
        let took = began.elapsed().as_secs_f64() * 1e3;
        println!("{what}, {threads} thread(s): {n} in {took:.1} ms, {:.0} us each", took * 1e3 / n as f64);
        drop(all);
    }

    /// What a look at how much of a texture is there costs: by questions to
    /// the host, and by the runtime's record of its views.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn look_costs() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const BLOCK: usize = 64 << 10;
        for (name, blocks, there) in [("350 KB, all there", 6, 6), ("22 MB, all there", 350, 350), ("22 MB, 1 MB there", 350, 16)] {
            let make = || {
                // SAFETY: a reservation of our own, of which the first part
                // is committed and touched.
                unsafe {
                    let at = VirtualAlloc(std::ptr::null(), blocks * BLOCK, MEM_RESERVE, PAGE_READWRITE);
                    VirtualAlloc(at, there * BLOCK, MEM_COMMIT, PAGE_READWRITE);
                    std::ptr::write_bytes(at.cast::<u8>(), 1, there * BLOCK);
                    at as usize
                }
            };
            let (asked, noted) = (make(), make());
            for block in 0..there {
                crate::title_memory::title_memory_view(noted + block * BLOCK, BLOCK, 9, 0);
            }
            for (how, at) in [("asking the host", asked), ("by the views", noted)] {
                const N: u32 = 200;
                let began = std::time::Instant::now();
                for _ in 0..N {
                    assert_eq!(super::mapped_bytes(at as *const u8, blocks * BLOCK), (there * BLOCK) as u64);
                }
                println!("{name}, {how}: {:.1} us a look", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
            }
            crate::inplace::views_gone(noted, blocks * BLOCK);
        }
    }

    /// What the pass over textures picked by index pays per slot outside its
    /// timed parts (2026-11-26): asking whether a staged texture's memory is
    /// all there (`staged(_, true)`, a question per 256 pages), and the
    /// fingerprint of 48 KiB made after each upload and each texture found
    /// the same. For `cargo test -p victory-gpu --release --lib pass_costs --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn pass_costs() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        for mb in [1usize, 4, 16] {
            let len = mb << 20;
            // SAFETY: memory of our own, committed and touched.
            let at = unsafe {
                let at = VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                std::ptr::write_bytes(at.cast::<u8>(), 1, len);
                at as usize
            };
            const N: u32 = 200;
            let began = std::time::Instant::now();
            for _ in 0..N {
                assert!(super::committed(at as *const u8, len));
            }
            println!("{mb} MB, all in the working set: whether it is all there, {:.1} us", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
            // Pages out of the working set (trimmed, as Windows does to a
            // process under pressure) are asked again by a read of a byte.
            let mut worst = 0f64;
            for _ in 0..5 {
                // SAFETY: our own process.
                unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
                let began = std::time::Instant::now();
                assert!(super::committed(at as *const u8, len));
                worst = worst.max(began.elapsed().as_secs_f64() * 1e6);
            }
            println!("{mb} MB, just trimmed from the working set: {worst:.1} us");
            let began = std::time::Instant::now();
            for _ in 0..N {
                std::hint::black_box(super::fingerprint(at as u64, len as u64));
            }
            println!("{mb} MB: a fingerprint, {:.1} us", began.elapsed().as_secs_f64() * 1e6 / f64::from(N));
        }
    }

    /// The digest tells every length and every changed byte apart, zeros
    /// among them.
    #[test]
    fn a_digest_tells_bytes_apart() {
        use super::digest;
        let zeros = [0u8; 400];
        let mut seen: Vec<super::Digest> = (0..400).map(|n| digest(&zeros[..n])).collect();
        for at in 0..400 {
            for value in [1u8, 0x80, 0xff] {
                let mut bytes = zeros;
                bytes[at] = value;
                seen.push(digest(&bytes));
            }
        }
        let text: Vec<u8> = (0..400u32).map(|i| ((i * 37) >> 2) as u8).collect();
        for at in 0..399 {
            let mut bytes = text.clone();
            bytes.swap(at, at + 1);
            if bytes != text {
                seen.push(digest(&bytes));
            }
        }
        seen.push(digest(&text));
        let n = seen.len();
        seen.sort_unstable_by_key(|d| d.0);
        seen.dedup();
        assert_eq!(seen.len(), n);
        assert_eq!(digest(&text), digest(&text.clone()));
    }

    /// What a texture met for the first time costs, by step, in
    /// milliseconds a megabyte on one thread: for whether a store of
    /// detiled copies on disk could be worth it (its key is a hash of the
    /// title's bytes, so reading and hashing them stay; `VICTORY_BENCH_FILE`
    /// is a big file to read past the system's cache).
    #[test]
    #[ignore = "a measurement, not a check"]
    fn cold_texture_costs() {
        let Some(host) = crate::host::host() else { return };
        let desc = [3u32, 0, 0, 0, 1024, 0, 1024, 0xb_0001, 98, 1, 0, 0x105, 0, 0];
        // SAFETY: 56 bytes in the description's layout.
        let desc = unsafe { desc.as_ptr().cast::<crate::resource::ResourceDesc>().read_unaligned() };
        let layout = crate::resource::texture_layout(&desc).unwrap().planes[0].layout.clone();
        let size = layout.size as usize;
        let title: Vec<u8> = (0..size).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let (_buffer, up) = host.upload_buffer(2 * layout.size).unwrap();
        // SAFETY: the mapping.
        let up = unsafe { std::slice::from_raw_parts_mut(up, 2 * size) };
        let mut read = vec![0u8; size];
        const N: u32 = 200;
        let per_mb = |t: std::time::Duration| t.as_secs_f64() * 1e3 / (f64::from(N) * size as f64 / 1e6);
        let timed = |what: &str, f: &mut dyn FnMut()| {
            f();
            let started = std::time::Instant::now();
            (0..N).for_each(|_| f());
            println!("{what}: {:.3} ms/MB", per_mb(started.elapsed()));
        };
        timed("read through the kernel or a safe copy", &mut || {
            std::hint::black_box(crate::host::read_into(title.as_ptr(), &mut read));
        });
        timed("blake3", &mut || {
            std::hint::black_box(blake3::hash(&title));
        });
        timed("digest", &mut || {
            std::hint::black_box(super::digest(&title));
        });
        timed("detiled into upload memory", &mut || {
            let mut at = 0;
            for (mip, m) in layout.mips.iter().enumerate() {
                let pitch = (m.width as usize * 16).next_multiple_of(256);
                let len = pitch * m.height as usize;
                layout.detile(&title, mip as u32, 0, &mut up[at..at + len], pitch, len).unwrap();
                at += len.next_multiple_of(512);
            }
        });
        timed("copied into upload memory", &mut || up[..size].copy_from_slice(&title));
        if let Some(file) = std::env::var_os("VICTORY_BENCH_FILE") {
            use std::os::windows::fs::{FileExt, OpenOptionsExt};
            const NO_BUFFERING: u32 = 0x2000_0000;
            let file = std::fs::OpenOptions::new().read(true).custom_flags(NO_BUFFERING).open(file).unwrap();
            let len = file.metadata().unwrap().len();
            let mut block = vec![0u8; size + 4096];
            let skew = block.as_ptr().align_offset(4096);
            let n = size / 4096 * 4096;
            let mut at = 0u64;
            timed("read from the disk, one request at a time", &mut || {
                at = (at + 7919 * 4096 * 64) % (len - n as u64) / 4096 * 4096;
                file.seek_read(&mut block[skew..skew + n], at).unwrap();
            });
        }
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn allocation_costs() {
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        let not_zeroed = D3D12_HEAP_FLAG_CREATE_NOT_ZEROED;
        const N: usize = 1000;
        for size in [128u32, 512, 1024] {
            let (t, b) = (texture(size), buffer(u64::from(size * size) * 4 / 3 + 65536));
            println!("-- BC7 {size}x{size}");
            for threads in [1, 4, 8] {
                timed("texture committed", N, threads, &|_| committed(device, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_FLAG_NONE, &t));
                timed("texture committed not zeroed", N, threads, &|_| committed(device, D3D12_HEAP_TYPE_DEFAULT, not_zeroed, &t));
                let mapped = |flags| {
                    let b = &b;
                    move |_| {
                        let r = committed(device, D3D12_HEAP_TYPE_UPLOAD, flags, b);
                        let mut data = std::ptr::null_mut();
                        // SAFETY: a live upload buffer.
                        unsafe { r.Map(0, None, Some(&mut data)) }.unwrap();
                        // SAFETY: the first byte of the mapping (its first touch).
                        unsafe { data.cast::<u8>().write_volatile(1) };
                        r
                    }
                };
                timed("staging committed and mapped", N, threads, &mapped(D3D12_HEAP_FLAG_NONE));
                timed("staging committed and mapped, not zeroed", N, threads, &mapped(not_zeroed));
            }
            // SAFETY: plain query.
            let info = unsafe { device.GetResourceAllocationInfo(0, &[t]) };
            let per_heap = ((64u64 << 20) / info.SizeInBytes).max(1) as usize;
            let heaps: Vec<ID3D12Heap> = (0..N.div_ceil(per_heap))
                .map(|_| {
                    let desc = D3D12_HEAP_DESC {
                        SizeInBytes: per_heap as u64 * info.SizeInBytes,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | not_zeroed,
                        ..Default::default()
                    };
                    let mut heap = None;
                    let _call = crate::freeze::call("CreateHeap (a heap of textures)", desc.SizeInBytes);
                    // SAFETY: plain creation.
                    unsafe { device.CreateHeap(&desc, &mut heap) }.expect("heap");
                    heap.unwrap()
                })
                .collect();
            let place = |i: usize| {
                let mut out: Option<ID3D12Resource> = None;
                let at = (i % per_heap) as u64 * info.SizeInBytes;
                // SAFETY: a part of a live heap no other texture has.
                unsafe { device.CreatePlacedResource(&heaps[i / per_heap], at, &t, D3D12_RESOURCE_STATE_COMMON, None, &mut out) }.expect("placed");
                out.unwrap()
            };
            timed("texture placed in 64 MB heaps", N, 1, &place);
            timed("texture placed in 64 MB heaps", N, 8, &place);
        }
    }

    #[test]
    fn fast_same_matches_unchanged_and_fingerprint_on_constructed_texture() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, MEM_RELEASE};
        let len = 128 << 10;
        // SAFETY: private committed page range for test input.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        assert!(!at.is_null());
        // SAFETY: `at` owns `len` writable bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(at, len) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((i * 31) ^ (i >> 7)) as u8;
        }
        let expected_digest = super::digest(bytes);
        assert_eq!(super::digest_for_unchanged(at, len, false), Some(expected_digest));
        assert_eq!(super::digest_for_unchanged(at, len, true), Some(expected_digest));
        let mut scratch = vec![0xAAu8; len];
        assert_eq!(crate::host::read_there(at, &mut scratch), len);
        assert_eq!(super::digest(&scratch), expected_digest);
        // `read_into` matches `read_there` and produces the exact same digest.
        let mut fast_buf = vec![0x55u8; len];
        assert!(crate::host::read_into(at, &mut fast_buf));
        assert_eq!(super::digest(&fast_buf), expected_digest);
        assert_eq!(super::fingerprint(at as u64, len as u64), super::fingerprint(at as u64, len as u64));
        // SAFETY: allocated above with `VirtualAlloc`.
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
    }
}
