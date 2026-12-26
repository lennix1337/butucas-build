//! Counters of the ray-tracing layer (`C_*` and `P_*` indices), the per-program counts and
//! the refusals a build can end in (`Refusal`), read by the periodic stats line.
//! Written from every thread that touches a structure; atomics only.
//! Must not take a lock: it is called on paths the title waits for.
//! Neighbours: `census.rs` (the report), every other file of this layer.

use super::*;

// ---- counts ----

pub(super) static TIER: AtomicU64 = AtomicU64::new(0);

pub(super) const C_BUILDS: usize = 0;
pub(super) const C_UPDATES: usize = 1;
pub(super) const C_REHYDRATES: usize = 2;
pub(super) const C_COPIES: usize = 3;
pub(super) const C_UPDATE_WITHOUT: usize = 4;
pub(super) const C_TOPS: usize = 5;
pub(super) const C_FREED: usize = 6;
pub(super) const C_FREED_OTHER: usize = 7;
pub(super) const C_COPY_WITHOUT: usize = 8;
pub(super) const C_NO_MEMORY: usize = 9;
pub(super) const C_NO_LIST: usize = 10;
pub(super) const C_IN_PLACE: usize = 11;
pub(super) const C_DECODED: usize = 12;
/// Geometries of vertex format 16 decoded, and their vertices.
pub(super) const C_POSITIONS: usize = 13;
pub(super) const C_POSITION_VERTICES: usize = 14;
/// The title's build, rehydrate and copy calls.
pub(super) const C_CALL_BUILDS: usize = 15;
pub(super) const C_CALL_REHYDRATES: usize = 16;
pub(super) const C_CALL_COPIES: usize = 17;
/// Copies in the compacting mode made as host compactions, and their bytes before
/// and after; compactions refused because the source was built without
/// ALLOW_COMPACTION, or because its current compacted size is unavailable; other modes (no-op).
pub(super) const C_COMPACTED: usize = 18;
pub(super) const C_COMPACTED_FROM: usize = 19;
pub(super) const C_COMPACTED_TO: usize = 20;
pub(super) const C_COMPACT_UNFLAGGED: usize = 21;
pub(super) const C_COMPACT_UNREAD: usize = 22;
pub(super) const C_COPY_OTHER_MODE: usize = 23;
/// The title's post-build asks for a compacted size, the ones given (copied into
/// its destination), the ones of a structure built without ALLOW_COMPACTION, the ones whose
/// destination has no copy the title reads back (none, the GPU's own memory, a buffer
/// object's upload); asks of another info type.
pub(super) const C_POST_ASKED: usize = 24;
pub(super) const C_POST_GIVEN: usize = 25;
pub(super) const C_POST_UNFLAGGED: usize = 26;
pub(super) const C_POST_NO_COPY: usize = 27;
pub(super) const C_POST_OTHER_TYPE: usize = 28;
/// Compacted-size asks of a structure built with ALLOW_COMPACTION whose call's
/// post-build buffer could not be made.
pub(super) const C_POST_NO_BUFFER: usize = 29;
/// Geometry transforms put in lists' upload memory at the title's call ([`place_transforms`]).
pub(super) const C_TRANSFORMS: usize = 30;
/// The title's prebuilds answered with the host's sizes, of a bottom level and of a top level;
/// answered by the console library (no host ray tracing); given a stream description.
pub(super) const C_PREBUILD_BOTTOM: usize = 31;
pub(super) const C_PREBUILD_TOP: usize = 32;
pub(super) const C_PREBUILD_CONSOLE: usize = 33;
pub(super) const C_PREBUILD_STREAM: usize = 34;
/// Structures ended with the streamed memory their title address lies in ([`released`]), and
/// of them those that lay in no [`Slab`] (made by no rehydrate: none is expected there);
/// rehydrates at an address where a structure stands ([`rehydrated`]); instances of a top-level
/// build naming a structure ended with its memory (diagnostics builds, [`count_instances`]);
/// [`Slab`]s made and released.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) const C_ENDED_WITH_MEMORY: usize = 35;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) const C_ENDED_UNLEASED: usize = 36;
pub(super) const C_REHYDRATE_OVER: usize = 37;
#[cfg(feature = "diagnostics")]
pub(super) const C_NAMED_ENDED: usize = 38;
pub(super) const C_SLABS_MADE: usize = 39;
pub(super) const C_SLABS_RELEASED: usize = 40;
/// The title's structure memory ([`block`], [`freed`]): blocks made as host buffers,
/// released at the title's free, made by the title's own function (no buffer could be made);
/// builds and copies refused because the host's size is larger than the range the title gave
/// them, and because their address is in no range the title handed out of a block of ours;
/// frees of an address that is neither a range the arena handed out nor a block; buffers kept
/// aside for meeting streamed memory's range.
pub(super) const C_BLOCKS_MADE: usize = 41;
pub(super) const C_BLOCKS_RELEASED: usize = 42;
pub(super) const C_BLOCKS_TITLE: usize = 43;
pub(super) const C_LARGER: usize = 44;
pub(super) const C_UNPLACED: usize = 45;
pub(super) const C_FREED_NEITHER: usize = 46;
pub(super) const C_ASIDE: usize = 47;
/// BLAS builds/updates and compactions recorded into slab leases, separate
/// from placement misses. These count recording, not GPU completion.
pub(super) const C_LEASE_BUILD: usize = 48;
pub(super) const C_LEASE_COPY: usize = 49;
pub(super) const C_LIVE_UPLOAD_HIT: usize = 50;
pub(super) const C_LIVE_UPLOAD_BYTES: usize = 51;
/// Updates of a structure whose update before left another compacted size than its full
/// build's ([`Structure::resized`]).
pub(super) const C_UPDATE_RESIZED: usize = 52;
/// Refusals of a build by [`Refusal`], from here; then prebuilds answered 0, by [`Refusal`],
/// from [`C_PREBUILD_ZERO`].
pub(super) const C_REFUSED: usize = 53;
/// Structure buffers made before streamed memory's range was reserved that meet it
/// ([`window_opened`]; a total, not a count since the last report).
#[allow(dead_code)]
pub(super) static MET_AT_OPEN: AtomicU64 = AtomicU64::new(0);
pub(super) const C_PREBUILD_ZERO: usize = C_REFUSED + Refusal::ALL.len();
pub(super) static C: [AtomicU64; C_PREBUILD_ZERO + Refusal::ALL.len()] = [const { AtomicU64::new(0) }; C_PREBUILD_ZERO + Refusal::ALL.len()];

/// Per program of the site table (`victory_shader::emit::sites::program`): its structure
/// views bound to a host top level, to the empty one, its dispatches dropped before the host
/// side was ready, and its dispatches bound with its walks.
pub(super) const P_BOUND_HOST: usize = 0;
pub(super) const P_BOUND_EMPTY: usize = 1;
pub(super) const P_DROPPED: usize = 2;
#[allow(dead_code)]
pub(super) const P_WALKS_BOUND: usize = 3;
pub(super) static P: [[AtomicU64; 4]; victory_shader::emit::sites::PROGRAMS] =
    [const { [const { AtomicU64::new(0) }; 4] }; victory_shader::emit::sites::PROGRAMS];

/// The same counts (the first three) for each program outside the table whose structure
/// views its replacement declares (`shader_replace`, `<hash>.<stage>.views`), by hash, since
/// the last report.
#[cfg(feature = "diagnostics")]
pub(super) static DECLARED: Mutex<Vec<(String, [u64; 3])>> = Mutex::new(Vec::new());

/// Counts `what` for the program with this hash (as logs name it): in [`P`] if it is in the
/// table, else (diagnostics builds) in [`DECLARED`]: a structure slot outside the table is
/// one a replacement declares.
#[cfg_attr(not(feature = "diagnostics"), allow(clippy::needless_return))]
pub(super) fn count(hash: &str, what: usize) {
    // (a recognised program's number is past the table: it is counted by hash)
    if let Some(k) = u64::from_str_radix(hash, 16)
        .ok()
        .and_then(victory_shader::emit::sites::program)
        .filter(|&k| k < victory_shader::emit::sites::PROGRAMS)
    {
        P[k][what].fetch_add(1, Ordering::Relaxed);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if what < 3 {
        let mut d = DECLARED.lock().unwrap_or_else(|e| e.into_inner());
        match d.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1[what] += 1,
            None => {
                let mut n = [0; 3];
                n[what] = 1;
                d.push((hash.to_owned(), n));
            }
        }
    }
}
/// Bytes of the layer's own scratch (a rehydrate call's builds) of one call, the most.
pub(super) static SCRATCH_MOST: AtomicU64 = AtomicU64::new(0);
/// Preflight upper bound; unlike SCRATCH_MOST it includes later refusals.
pub(super) static SCRATCH_RESERVED_MOST: AtomicU64 = AtomicU64::new(0);
/// Batch reservation failures (including arithmetic overflow) before MAP admission.
pub(super) static SCRATCH_PREFLIGHT_FAILED: AtomicU64 = AtomicU64::new(0);
/// Backing decisions invalidated by a competing recording before admission.
pub(super) static STALE_BACKING: AtomicU64 = AtomicU64::new(0);
/// Builds and copies whose place a later list's had already taken in the map: recorded in their own
/// turn all the same, and dropped ([`behind_takes`]).
pub(super) static BUILT_BEHIND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Compactions into a range of their source's size, its compacted size not known at the title's call.
pub(super) static COMPACTED_BOUND: AtomicU64 = AtomicU64::new(0);
/// Exact list-local duplicate position-owner boxes/Arc clones avoided.
pub(super) static RT_POSITION_HOLD_HIT: AtomicU64 = AtomicU64::new(0);
/// Subset of existing upload reuse counters that hit outside the batch memo.
pub(super) static LIVE_LIST_UPLOAD_HIT: AtomicU64 = AtomicU64::new(0);
pub(super) static LIVE_LIST_UPLOAD_BYTES: AtomicU64 = AtomicU64::new(0);

/// Why a structure gets no host structure. Those [`header`] and [`describe`] find (a format, a
/// stride, procedural, the layout, a description that cannot be read) are of the description
/// alone, and the prebuild answers 0 for them; the others only a build's buffers show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    VertexFormat,
    IndexFormat,
    /// A stride that is not a multiple of the vertex format's component (the description), or
    /// a buffer's host address that is not on its element's size (the build).
    Alignment,
    /// A vertex, index or instance buffer with no host copy.
    NoCopy,
    Procedural,
    /// Descriptions through an array of pointers.
    Layout,
    /// A description that cannot be read.
    Unreadable,
    /// Vertex format 16 whose header (the 32 bytes before the vertex buffer) is not readable
    /// title memory.
    Header,
}

impl Refusal {
    pub(super) const ALL: [Refusal; 8] = [
        Refusal::VertexFormat,
        Refusal::IndexFormat,
        Refusal::Alignment,
        Refusal::NoCopy,
        Refusal::Procedural,
        Refusal::Layout,
        Refusal::Unreadable,
        Refusal::Header,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Refusal::VertexFormat => "vertex format",
            Refusal::IndexFormat => "index format",
            Refusal::Alignment => "alignment",
            Refusal::NoCopy => "no host copy",
            Refusal::Procedural => "procedural",
            Refusal::Layout => "array of pointers",
            Refusal::Unreadable => "unreadable",
            Refusal::Header => "format 16 header",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }

    /// A build refused.
    pub(super) fn count(self) {
        C[C_REFUSED + self.index()].fetch_add(1, Ordering::Relaxed);
    }

    /// A prebuild answered 0.
    pub(super) fn zero(self) {
        C[C_PREBUILD_ZERO + self.index()].fetch_add(1, Ordering::Relaxed);
    }
}
