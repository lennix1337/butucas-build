//! Ported from the fork CNF-Larp by recklessfish (`VICTORY_PIECES`, off; needs `VICTORY_STREAM_PAGER=1`).
//!
//! Buffers of streamed memory on the card: pieces of the layer's own
//! buffers, named by addresses of the layer's.
//!
//! **What the title does.** A buffer object (`rage_gpu_buffer`) holds its
//! CPU memory at +0x18 and the address the GPU reads at +0x38 (for bind & 4
//! a constant-view record made from it). The title's `gbuf_create_resource`
//! is the one writer of both for the buffers it creates and those placed in
//! a streamed resource; on the console the two are the same bytes. The
//! streaming allocator's arena (`victory_hle::modules::pager`) holds the system copy of
//! every streamed buffer: the bytes the loader read, final from the place
//! to the release (`crate::streamed`), and a vertex copy's bytes, written
//! at each of its fills.
//!
//! **What is done with it.** The front end replaces `gbuf_create_resource`
//! (`apps/victory` `pieces.rs`): a buffer whose memory lies in the arena
//! gets a piece here ([`make`]), its +0x18 stays the system copy and its
//! +0x38 is the piece's address, and the title's readers of +0x38 as a GPU
//! address (the root view setters, the ray-tracing geometry, its views and
//! resource objects, made from it by the title's own callers) name the
//! piece. Its readers of +0x18 as one are rewritten to read +0x38.
//!
//! - **The address.** A range the front end reserves beside the arena at
//!   start-up, by the same call, and never backs with memory ([`open`]): a
//!   piece's address is a number under the title's 40 bits, held wherever
//!   the title and the layer hold a title address (views, records, the
//!   raw-view directory), told apart by a range test ([`holds`]), and a CPU
//!   access through one faults at once. Each [`LARGE`] bytes of the range
//!   is a slot: a large buffer's, or one of an own buffer's.
//! - **The buffers.** Large buffers: buffers on the card of [`LARGE`]
//!   bytes (one raw-view section, `crate::memory`), which shaders may write
//!   (the compute graph's constants are written by programs), made as they
//!   are needed; pieces take their first [`LARGE`] - [`TAIL`] bytes, so a
//!   read rounded up past a piece at the end (a constant view's size to
//!   256, the packed indices' estimate) stays inside the buffer. A piece
//!   over half of one gets a committed buffer of its own, of its size and
//!   the tail.
//! - **A large buffer's memory** is where its pieces lie. The buffer is a
//!   reserved one (`crate::sparse`, class `Geometry`), its memory mapped in
//!   chunks of [`CHUNK`]: a piece holds the chunks it lies on from its
//!   making until its space is free again, and a chunk no piece holds is
//!   unmapped after the reserved buffers' idle time. So the card holds the
//!   pieces' bytes on [`CHUNK`], not [`LARGE`] bytes a buffer: a drive as a
//!   Series S had 611 MB of pieces in four large buffers, 1,024 MB. Pieces
//!   are placed first fit, which keeps them low and the chunks few. Where
//!   the host cannot do it (`crate::sparse` has from which tier and why)
//!   the buffer is committed whole.
//! - **A piece** is a range of one: on 256 bytes (a constant view's
//!   alignment), its length the buffer's count times stride rounded up to
//!   256. Free space per large buffer: a first-fit list in 256-byte units.
//! - **Bytes up.** At the making the system copy's bytes are read into
//!   upload memory on the making thread (a placed buffer's are final then);
//!   a vertex copy's go up again at each fill ([`filled`]). The copies go
//!   to the copy queue ahead of the next host submission, which runs behind
//!   them (`crate::host` `pieces_queue::send`, [`take`]). A full upload buffer is kept and
//!   filled again once its copies have run ([`UPLOAD_KEPT`]). Upload bytes waiting are bounded
//!   ([`MOST`]): a making past the bound waits for a submission to take
//!   them, at most a second. The table's lock protects the table: upload
//!   memory is made with no lock held and installed under the lock
//!   afterwards ([`upload`]).
//! - **A piece lives as long as its buffer object.** It is made where the
//!   title makes the object's resource (`gbuf_create_resource`) and
//!   released where the title ends it: `gbuf_release`, which every buffer
//!   class's destructor reaches while the object has memory or a resource,
//!   and which the title also calls on an object it will make again
//!   ([`ended`], told by the front end's detour). Some placed objects the
//!   title never ends: their headers are file data in a chunk, gone when
//!   the chunk is used again.
//!   Those are released
//!   with the system copy: every piece whose system range meets memory the
//!   streaming allocator takes back, a block or a small page's slots
//!   (`victory_hle::modules::pager`, [`released`]), whatever the memory was handed out
//!   for. A released piece's space, and an own buffer's slots, are free
//!   again once the host submissions started before the release have
//!   finished. The title releases memory and waits for no GPU work, and
//!   nothing of its ties a release to the lists that name the buffer:
//!   a list it recorded before a release and sends after the rest reads
//!   what the space holds by then, as the console's card reads memory the
//!   title has freed.
//! - **Several buffer objects over the same bytes.** The title makes more
//!   than one buffer object over one range, or over a part of another's (a
//!   geometry's vertex buffer and its meshlet descriptors' buffers; the
//!   instance lists of map data, each a part of the data another object
//!   holds). Each object has a piece of its own, with the bytes as they
//!   are at its making: nothing is concluded from two objects' addresses
//!   meeting, as nothing tells whether the earlier one is still the
//!   title's. The title's CPU code writes no placed buffer's bytes after
//!   the load, so the copies are equal; a program's write through one
//!   object is not seen through another (the compute graph's constants,
//!   the one place the title does that, name their source's piece:
//!   [`alias_source`]). The makings over bytes a live piece has are
//!   counted, with those bytes.
//! - **Found** by address (a bind; the layer's reads, [`system`]), by
//!   system range (the release, the fills) and by buffer object (the
//!   compute graph's constants, [`alias_source`]).
//!
//! **A bind.** Each large or own buffer has one host copy object
//! (`Shadow::of_pieces`), owned (the card's memory is the only holder) and
//! never refreshed; `crate::shadow` `found` answers an address in the range
//! with it ([`answer`]) before anything else, so every path that reaches
//! the card through a title address serves pieces with no change. Shader
//! writes declared into one mark the piece ([`gpu_written`]): it is the
//! GPU's from then on, and nothing is copied back.
//!
//! **Where the layer itself reads or writes memory at an address it was
//! given**, a piece's address is not memory. A read goes to the piece's
//! system copy ([`readable`]), counted when a program was declared to
//! write the piece; a write is refused and counted ([`refused`]); none is
//! expected. A copy to or from a piece is made on the card (`crate::list`
//! `copy_owned`).
//!
//! A line of counts is written once a minute by the submission that takes the copies.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::shadow::Shadow;

/// Whether the card's side is wired: the host copy kind of the buffers (`crate::shadow`), the sends
/// (`crate::host` `pieces_queue`) and the layer's readers of title addresses.
pub const INTEGRATED: bool = true;

/// Whether `VICTORY_PIECES=1` asks for pieces (read once). Not while the frame recorder is on: the copy queue's lists
/// are not in a capture.
pub fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("VICTORY_PIECES").is_ok_and(|v| v.trim() == "1");
        #[cfg(all(windows, feature = "diagnostics"))]
        if asked && crate::replay::record::on() {
            println!("pieces:        VICTORY_PIECES refused: not with the frame recorder (a capture does not hold the copy queue's lists)");
            return false;
        }
        asked
    })
}

/// The streaming pager's arena, start and length (0 before [`arena`]).
static ARENA: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The streaming pager's arena is `[base, base + len)` (`victory_hle::modules::pager`).
pub fn arena(base: usize, len: usize) {
    ARENA[0].store(base as u64, Relaxed);
    ARENA[1].store(len as u64, Relaxed);
}

/// Whether `[at, at + len)` lies in the streaming arena (as `arena` was told; nothing before that).
pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed), ARENA[1].load(Relaxed));
    (at as u64).wrapping_sub(base) < size && (at as u64 - base) + len as u64 <= size
}

/// A copy the copy queue is to make (the fork's `Host::copy_send`): `len` bytes from `offset` of upload buffer
/// `from` to offset `at` of buffer `to` on the card.
pub(crate) struct CopyUp {
    pub(crate) to: ID3D12Resource,
    pub(crate) from: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
    /// The hold on `from`'s upload buffer ([`Upload::held`]); none for a buffer of its own.
    pub(crate) held: Option<Arc<()>>,
}

macro_rules! said_once {
    ($once:expr, id = $id:literal, $text:literal) => {
        $once.call_once(|| tracing::warn!(id = $id, $text))
    };
}

/// A large buffer's bytes, and a slot of the address range.
pub(crate) const LARGE: u64 = 256 << 20;
/// The bytes at the end of every buffer no piece takes.
const TAIL: u64 = 1 << 20;
/// A piece's alignment and unit.
const UNIT: u64 = 256;
/// The units of a large buffer pieces may take.
const UNITS: u32 = ((LARGE - TAIL) / UNIT) as u32;
/// A piece over this many bytes gets a buffer of its own.
const OWN: u64 = LARGE / 2;
/// The bytes of a large buffer that get their memory together: large enough
/// that the pieces made and released each frame map and unmap few of them
/// (a mapping is an operation on the graphics queue, which the copy queue
/// then waits for: `Host::copies_behind_tiles`), small against what a
/// buffer holds.
const CHUNK: u64 = 4 << 20;
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const UPLOAD: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
/// The most upload bytes that wait for a submission before a making waits.
const MOST: u64 = 256 << 20;
/// The arena's bytes one entry of the index by system copy stands for.
const REACH: usize = 1 << 16;

/// The reserved range: start and length (0 before [`open`]).
static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The address range `[base, base + len)` was reserved for pieces (by the
/// front end, beside the arena, before the title runs).
pub fn open(base: usize, len: usize) {
    let slots = len as u64 / LARGE;
    RANGE[0].store(base as u64, Relaxed);
    RANGE[1].store(slots * LARGE, Relaxed);
    *SHADOWS.write().unwrap_or_else(|e| e.into_inner()) = vec![None; slots as usize];
    tracing::info!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", slots * LARGE),
        slots,
        "pieces: buffers of streamed memory are named by addresses in this range"
    );
}

/// The address range could not be reserved: no buffer gets a piece (said).
pub fn not_reserved(len: usize) {
    tracing::warn!(
        id = "E-GPU-PIECES-RANGE",
        len = format_args!("{len:#x}"),
        "pieces: their address range could not be reserved; streamed buffers are served from title memory"
    );
}

/// Whether `[at, at + len)` starts in the range of pieces' addresses.
#[inline]
pub fn holds(at: u64, len: u64) -> bool {
    let _ = len;
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    at.wrapping_sub(base) < size
}

/// The classes of buffer objects a piece is counted by: the vtables of a
/// buffer placed in a streamed resource (`gbuf_place_from_resource`) and of
/// a vertex buffer (`gbuf_vertex_buffer_create`; in the arena, a vertex
/// copy's). Set by the front end before the title runs.
static CLASSES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub fn classes(placed: usize, vertex: usize) {
    CLASSES[0].store(placed, Relaxed);
    CLASSES[1].store(vertex, Relaxed);
}

/// A piece's kind, by its buffer object's class; for the report only.
/// The class of placed buffers is also that of the title's plain buffer
/// objects whose bind has no vertex, index or constant bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Placed = 0,
    VertexCopy = 1,
    Other = 2,
}

fn kind_of(vtable: usize) -> Kind {
    if vtable != 0 && vtable == CLASSES[0].load(Relaxed) {
        Kind::Placed
    } else if vtable != 0 && vtable == CLASSES[1].load(Relaxed) {
        Kind::VertexCopy
    } else {
        Kind::Other
    }
}

struct Piece {
    /// Which making this is (a copy queued for an older one is dropped).
    id: u64,
    /// The slot of its buffer, its offset there and its bytes (on 256).
    slot: u32,
    offset: u64,
    len: u64,
    /// The system copy: the buffer object's memory, and the bytes it uses
    /// (count x stride).
    system: usize,
    used: usize,
    object: usize,
    kind: Kind,
    /// A program was declared to write it.
    written: bool,
    /// The chunks of its buffer it lies on, where the buffer is a reserved
    /// one: they keep their memory while this is held.
    span: Option<crate::sparse::Span>,
}

impl Piece {
    fn meets(&self, a: usize, b: usize) -> bool {
        self.system < b && a < self.system + self.used.max(1)
    }
}

/// A buffer of pieces: a large one (its free units) or one of its own.
struct Buffer {
    resource: ID3D12Resource,
    /// The slots it takes.
    slots: u32,
    /// A large buffer's free units: first unit → units, apart.
    free: Option<BTreeMap<u32, u32>>,
    /// A large buffer that is a reserved one: its memory follows its
    /// pieces' spans.
    sparse: Option<Arc<crate::sparse::Sparse>>,
}

/// What waits for the submissions started at a release to finish.
enum Rest {
    /// Units of a large buffer, with the chunks the piece held: a list
    /// started before the release may still read them.
    Units(u32, u32, u32, Option<crate::sparse::Span>),
    /// An own buffer's slots.
    Own(u32),
}

struct Upload {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
    /// Held by every cut of the buffer: by the thread that writes it, then by its copy until the
    /// submission the copy went ahead of has finished ([`retire`](crate::host::retire)). With no
    /// hold but this one, nothing writes or reads the buffer and it may be filled again.
    held: Arc<()>,
}

/// The full upload buffers kept to be filled again, at most: [`UPLOAD`] bytes each, beyond the one
/// being filled.
const UPLOAD_KEPT: usize = 2;

/// Full upload buffers are kept and filled again (`VICTORY_PIECES_UPLOAD_KEPT=0`: each is let go and
/// the next one made, as before). A creation is a call into the driver on a title thread: the log of
/// the run of 23/12 names 36 slow ones, 5 to 37 ms each.
fn upload_kept_on() -> bool {
    crate::toggled!("VICTORY_PIECES_UPLOAD_KEPT")
}

#[derive(Default)]
struct State {
    /// By first slot.
    buffers: BTreeMap<u32, Buffer>,
    /// Slots taken, by any buffer.
    taken: Vec<bool>,
    /// By address.
    pieces: BTreeMap<u64, Piece>,
    /// By each [`REACH`] bytes of the arena its system copy meets (pieces'
    /// system ranges may meet each other's).
    by_system: HashMap<usize, Vec<u64>>,
    /// A buffer object's piece.
    by_object: HashMap<usize, u64>,
    resting: VecDeque<(u64, Rest)>,
    /// Copies waiting for the next submission, and their bytes.
    copies: Vec<CopyUp>,
    bytes: u64,
    /// The submission drain that counted a reservation. A failed upload
    /// must not subtract bytes reserved by another thread after a drain.
    room_epoch: u64,
    upload: Option<Upload>,
    /// Full ones ([`UPLOAD_KEPT`]), the longest full first.
    upload_full: Vec<Upload>,
    next_id: u64,
    large_made: u64,
    own_made: u64,
}
// SAFETY: D3D12 objects are free-threaded; the upload mapping is written
// only by the thread that cut its range.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Signalled when a submission took what waited.
static DRAINED: Condvar = Condvar::new();

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The buffer of each slot (an own buffer's in each of its
/// slots), read at every bind without the state's lock.
static SHADOWS: RwLock<Vec<Option<Arc<Shadow>>>> = RwLock::new(Vec::new());

fn slot_of(address: u64) -> u32 {
    ((address - RANGE[0].load(Relaxed)) / LARGE) as u32
}

fn slot_address(slot: u32) -> u64 {
    RANGE[0].load(Relaxed) + u64::from(slot) * LARGE
}

impl State {
    /// The piece holding `address`.
    fn at(&self, address: u64) -> Option<(&u64, &Piece)> {
        self.pieces.range(..=address).next_back().filter(|(a, p)| address < **a + p.len.max(UNIT))
    }

    /// Live pieces whose system range meets `[a, b)`, by address.
    fn meeting(&self, a: usize, b: usize) -> Vec<u64> {
        let mut found = Vec::new();
        for part in a / REACH..=(b.max(a + 1) - 1) / REACH {
            let Some(there) = self.by_system.get(&part) else { continue };
            found.extend(there.iter().copied().filter(|address| self.pieces.get(address).is_some_and(|p| p.meets(a, b))));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// What waited for submissions that have now finished is free again.
    fn settle(&mut self) {
        let finished = crate::host::buried();
        while self.resting.front().is_some_and(|r| r.0 <= finished) {
            let Some((_, rest)) = self.resting.pop_front() else { break };
            add(SETTLED, 1);
            match rest {
                Rest::Units(slot, first, n, span) => {
                    if let Some(free) = self.buffers.get_mut(&slot).and_then(|b| b.free.as_mut()) {
                        give(free, first, n);
                    }
                    drop(span);
                }
                Rest::Own(slot) => {
                    if let Some(b) = self.buffers.remove(&slot) {
                        let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
                        for s in slot..slot + b.slots {
                            self.taken[s as usize] = false;
                            if let Some(e) = shadows.get_mut(s as usize)
                                && let Some(gone) = e.take()
                            {
                                gone.pieces_gone();
                            }
                        }
                        // Lists not yet run that still hold the host copy
                        // keep the buffer.
                        drop(b);
                    }
                }
            }
        }
    }

    /// The first run of `n` free slots.
    fn free_slots(&self, n: u32) -> Option<u32> {
        let mut run = 0;
        for (i, &t) in self.taken.iter().enumerate() {
            run = if t { 0 } else { run + 1 };
            if run == n {
                return Some(i as u32 + 1 - n);
            }
        }
        None
    }

    /// A buffer of `slots` slots, `size` bytes, its host copy over its
    /// slots' addresses; `large` with all its units free.
    fn new_buffer(&mut self, slots: u32, size: u64, large: bool) -> Option<u32> {
        if self.taken.is_empty() {
            self.taken = vec![false; (RANGE[1].load(Relaxed) / LARGE) as usize];
        }
        let Some(slot) = self.free_slots(slots) else {
            add(NO_SLOT, 1);
            said_once!(SAID_SLOTS, id = "E-GPU-PIECES-SLOTS", "pieces: their address range is full; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let host = crate::host::host()?;
        // A large buffer is a reserved one where the host can (module
        // comment): in the common state, as a committed one is.
        let sparse = if large {
            let sparse = crate::sparse::Sparse::new(
                size,
                CHUNK,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                crate::sparse::Class::Geometry,
            );
            if sparse.is_none() {
                crate::sparse::whole(crate::sparse::Class::Geometry);
            }
            sparse
        } else {
            None
        };
        let resource = match &sparse {
            Some(s) => Some(s.resource().clone()),
            None => host.uav_buffer(size),
        };
        let Some(resource) = resource else {
            add(NO_BUFFER, 1);
            said_once!(SAID_BUFFER, id = "E-GPU-PIECES-BUFFER", "pieces: no buffer on the card for more pieces; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        let start = slot_address(slot);
        crate::host::name(&resource, || {
            format!("pieces {start:#x}+{size:#x}, {}", if large { "large" } else { "a piece's own" })
        });
        let shadow = Arc::new(Shadow::of_pieces(resource.clone(), start, size));
        {
            let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
            for s in slot..slot + slots {
                self.taken[s as usize] = true;
                if let Some(e) = shadows.get_mut(s as usize) {
                    *e = Some(shadow.clone());
                }
            }
        }
        crate::shadow::pieces_changed();
        let free = large.then(|| BTreeMap::from([(0, UNITS)]));
        self.buffers.insert(slot, Buffer { resource, slots, free, sparse });
        if large {
            self.large_made += 1;
            add(LARGE_MADE, 1);
        } else {
            self.own_made += 1;
            add(OWN_MADE, 1);
        }
        Some(slot)
    }

    /// Room for a piece of `len` bytes: its slot and offset, and the chunks
    /// it holds of a reserved buffer. `None` too (counted with no buffer)
    /// where the card has no memory for a chunk it needs.
    fn room(&mut self, len: u64) -> Option<(u32, u64, Option<crate::sparse::Span>)> {
        if len > OWN {
            let size = (len + TAIL).next_multiple_of(1 << 16);
            let slot = self.new_buffer(size.div_ceil(LARGE) as u32, size, false)?;
            return Some((slot, 0, None));
        }
        let n = (len / UNIT) as u32;
        let mut found = None;
        for (&slot, b) in &mut self.buffers {
            let Some(free) = b.free.as_mut() else { continue };
            if let Some(first) = take_units(free, n) {
                found = Some((slot, first));
                break;
            }
        }
        let (slot, first) = match found {
            Some(found) => found,
            None => {
                let slot = self.new_buffer(1, LARGE, true)?;
                let free = self.buffers.get_mut(&slot)?.free.as_mut()?;
                (slot, take_units(free, n)?)
            }
        };
        let offset = u64::from(first) * UNIT;
        let b = self.buffers.get_mut(&slot)?;
        let span = match &b.sparse {
            Some(sparse) => match sparse.span(offset, len) {
                Some(span) => Some(span),
                None => {
                    if let Some(free) = b.free.as_mut() {
                        give(free, first, n);
                    }
                    add(NO_BUFFER, 1);
                    return None;
                }
            },
            None => None,
        };
        Some((slot, offset, span))
    }

    /// The piece at `address` is released: its space rests until the
    /// submissions started or queued now have finished.
    fn release(&mut self, address: u64) {
        let Some(p) = self.pieces.remove(&address) else { return };
        for part in p.system / REACH..=(p.system + p.used.max(1) - 1) / REACH {
            if let Some(there) = self.by_system.get_mut(&part) {
                there.retain(|&a| a != address);
                if there.is_empty() {
                    self.by_system.remove(&part);
                }
            }
        }
        if self.by_object.get(&p.object) == Some(&address) {
            self.by_object.remove(&p.object);
        }
        // (Those the title made and the host has not begun are counted.)
        let started = crate::host::next_submission() - 1;
        let own = self.buffers.get(&p.slot).is_some_and(|b| b.free.is_none());
        let rest = if own { Rest::Own(p.slot) } else { Rest::Units(p.slot, (p.offset / UNIT) as u32, (p.len / UNIT) as u32, p.span) };
        self.resting.push_back((started, rest));
    }

    /// Return a piece only if its initial copy was queued and it is still
    /// this making's piece. A refusal uses the ordinary retirement path;
    /// the address may already have been reused while the upload ran.
    fn finish_initial(&mut self, address: u64, id: u64, uploaded: bool) -> Option<u64> {
        if self.pieces.get(&address).is_none_or(|p| p.id != id) {
            return None;
        }
        if uploaded {
            Some(address)
        } else {
            self.release(address);
            None
        }
    }

    /// `len` bytes of upload memory, cut from the current upload buffer, or
    /// what must be made first. `made`, memory made for an earlier `Want`
    /// of the same `len`: a buffer of its own is taken; an upload buffer
    /// replaces the current one only if that still lacks room. A full buffer
    /// is replaced by a kept one nothing holds any more, if there is one, and
    /// is kept itself ([`UPLOAD_KEPT`]). What is not used any more (the made
    /// buffer, or a full one over the bound) is handed back, to be let go
    /// after the lock.
    fn cut(&mut self, len: u64, mut made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if len > OWN_UPLOAD {
            return match made {
                Some(Made::Own(buffer, data)) => Ok(((buffer, 0, data, None), None)),
                _ => Err(Want::Own(len)),
            };
        }
        let len16 = len.next_multiple_of(16);
        let mut gone = None;
        if self.upload.as_ref().is_none_or(|a| a.used + len16 > UPLOAD) {
            let next = match made.take() {
                Some(Made::Upload(a)) => a,
                _ => self.free_upload().ok_or(Want::Upload)?,
            };
            if let Some(full) = self.upload.replace(next) {
                if upload_kept_on() && !crate::residency::pressured() && self.upload_full.len() < UPLOAD_KEPT {
                    self.upload_full.push(full);
                } else {
                    gone = Some(Made::Upload(full));
                }
            }
        }
        let a = self.upload.as_mut().ok_or(Want::Upload)?;
        let at = a.used;
        a.used += len16;
        // SAFETY: inside the upload buffer's mapping (`UPLOAD` bytes).
        let data = unsafe { a.data.add(at as usize) };
        Ok(((a.buffer.clone(), at, data, Some(a.held.clone())), gone.or(made)))
    }

    /// A kept upload buffer that neither a writer nor a copy holds any more, empty again.
    fn free_upload(&mut self) -> Option<Upload> {
        // `get_mut`: the only hold, seen after whatever the last other one did.
        let i = self.upload_full.iter_mut().position(|u| Arc::get_mut(&mut u.held).is_some())?;
        let mut upload = self.upload_full.remove(i);
        upload.used = 0;
        add(UPLOAD_AGAIN, 1);
        Some(upload)
    }
}

/// Upload memory a cut lacks ([`State::cut`]): a buffer of its own of that
/// many bytes, or a new upload buffer.
enum Want {
    Own(u64),
    Upload,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(ID3D12Resource, *mut u8),
    Upload(Upload),
}

/// A cut of upload memory: the buffer, the offset in it, where the CPU
/// writes the bytes, and the hold on a shared buffer ([`Upload::held`]).
type Cut = (ID3D12Resource, u64, *mut u8, Option<Arc<()>>);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call.
fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(len)?;
            Made::Own(buffer, data)
        }
        Want::Upload => {
            let (buffer, data) = host.upload_buffer(UPLOAD)?;
            crate::host::name(&buffer, || "the pieces' upload memory".into());
            add(UPLOAD_MADE, 1);
            Made::Upload(Upload { buffer, data, used: 0, held: Arc::new(()) })
        }
    })
}

/// `len` bytes of upload memory: the buffer, the offset in it, where the
/// CPU writes them. `STATE` protects the table only: memory to be made (a
/// new upload buffer, or a buffer of its own over [`OWN_UPLOAD`]) is made
/// with the lock let go ([`make_upload`]), so that a submission's [`take`]
/// is not held up by a creation; then the lock is taken again and the cut
/// made with the new memory, which replaces the current buffer only if that
/// still lacks room (another cut may have made one meanwhile; the spare is
/// let go after the lock).
fn upload(len: u64) -> Option<Cut> {
    let want = {
        let mut g = state();
        match g.get_or_insert_with(State::default).cut(len, None) {
            Ok((cut, _)) => return Some(cut),
            Err(want) => want,
        }
    };
    let made = make_upload(want)?;
    let mut g = state();
    let (cut, spare) = g.get_or_insert_with(State::default).cut(len, Some(made)).ok()?;
    drop(g);
    drop(spare);
    Some(cut)
}

/// `n` units from the first free run that has them.
fn take_units(free: &mut BTreeMap<u32, u32>, n: u32) -> Option<u32> {
    let (&first, &len) = free.iter().find(|&(_, &len)| len >= n)?;
    free.remove(&first);
    if len > n {
        free.insert(first + n, len - n);
    }
    Some(first)
}

/// Units `[first, first + n)` free again, joined with their neighbours.
fn give(free: &mut BTreeMap<u32, u32>, mut first: u32, mut n: u32) {
    if let Some((&a, &len)) = free.range(..first).next_back()
        && a + len == first
    {
        free.remove(&a);
        first = a;
        n += len;
    }
    if let Some(&len) = free.get(&(first + n)) {
        free.remove(&(first + n));
        n += len;
    }
    free.insert(first, n);
}

static SAID_SLOTS: std::sync::Once = std::sync::Once::new();
static SAID_BUFFER: std::sync::Once = std::sync::Once::new();
static SAID_UPLOAD: std::sync::Once = std::sync::Once::new();


/// The title creates buffer object `object` (its vtable `vtable`, bind
/// `bind`) over `len` bytes of memory at `system` (`gbuf_create_resource`,
/// replaced by the front end). Memory in the arena gets a piece: its
/// address, which the object's +0x38 holds from now on, its bytes as they
/// are now on their way up. None for memory outside the arena, and
/// (counted) when the card or the range has no room: the buffer is then
/// served from title memory as any other.
pub fn make(object: usize, vtable: usize, system: usize, len: usize, _bind: u16) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    if !in_arena(system, len.max(1)) {
        // The object was made before, over memory in the arena, and not
        // ended since: that piece is not its any more.
        if let Some(s) = state().as_mut()
            && let Some(old) = s.by_object.get(&object).copied()
        {
            s.release(old);
            add(REMADE, 1);
        }
        return None;
    }
    let began = std::time::Instant::now();
    let kind = kind_of(vtable);
    let plen = (len as u64).max(1).next_multiple_of(UNIT);
    let (address, id) = {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        s.settle();
        // The same object made again with no end between: its piece is
        // not the title's any more.
        if let Some(&old) = s.by_object.get(&object) {
            s.release(old);
            add(REMADE, 1);
        }
        let meeting = s.meeting(system, system + len.max(1));
        let over = !meeting.is_empty();
        if over {
            add(OVER_LIVE, 1);
            let twice: usize = meeting
                .iter()
                .filter_map(|a| s.pieces.get(a))
                .map(|p| (system + len).min(p.system + p.used).saturating_sub(system.max(p.system)))
                .max()
                .unwrap_or(0);
            add(OVER_BYTES, twice as u64);
        }
        let Some((slot, offset, span)) = s.room(plen) else {
            add(REFUSED, 1);
            return None;
        };
        let address = slot_address(slot) + offset;
        s.next_id += 1;
        let id = s.next_id;
        s.pieces.insert(
            address,
            Piece {
                id,
                slot,
                offset,
                len: plen,
                system,
                used: len,
                object,
                kind,
                written: false,
                span,
            },
        );
        for part in system / REACH..=(system + len.max(1) - 1) / REACH {
            s.by_system.entry(part).or_default().push(address);
        }
        s.by_object.insert(object, address);
        (address, id)
    };
    let uploaded = go_up(address, id, system, len, 0, true);
    let result = state().as_mut().and_then(|s| s.finish_initial(address, id, uploaded));
    if result.is_none() {
        add(REFUSED, 1);
        return None;
    }
    add(MADE + kind as usize, 1);
    add(MADE_BYTES, len as u64);
    add(MADE_US, began.elapsed().as_micros() as u64);
    result
}

/// The piece made at `address` was not used after all (the title's
/// creation failed after it): released at once.
pub fn unmade(address: u64) {
    let mut g = state();
    if let Some(s) = g.as_mut() {
        s.release(address);
    }
}

/// The title ends buffer object `object`, whose memory is at `system`
/// (`gbuf_release`, before it runs): its piece is released. An object in
/// the arena with no piece is counted (one refused a piece, or one over a
/// piece's address: the compute graph's).
pub fn ended(object: usize, system: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    match s.by_object.get(&object).copied() {
        Some(address) => {
            s.release(address);
            add(ENDED, 1);
        }
        None if in_arena(system, 1) => add(ENDED_NO_PIECE, 1),
        None => {}
    }
}

/// `len` bytes of the system copy at `system` go up to `at` bytes into the
/// piece `id` at `address`, queued for the next submission; dropped if the
/// piece is gone by then. False if no copy could be queued; an empty copy
/// needs no upload. An unreadable initial copy is refused; later fills
/// retain their existing behavior. The making caller checks the result.
fn go_up(address: u64, id: u64, system: usize, len: usize, at: u64, initial: bool) -> bool {
    if len == 0 {
        return true;
    }
    let epoch = wait_for_room(len as u64);
    let upload = upload(len as u64);
    let Some((buffer, offset, data, held)) = upload else {
        add(NO_UPLOAD, 1);
        said_once!(SAID_UPLOAD, id = "E-GPU-PIECES-UPLOAD", "pieces: no upload memory; a piece's bytes did not go up (said once; counted)");
        release_room(len as u64, epoch);
        return false;
    };
    // SAFETY: the upload memory cut for these `len` bytes.
    let into = unsafe { std::slice::from_raw_parts_mut(data, len) };
    if !read_upload(system, into, initial) {
        release_room(len as u64, epoch);
        return false;
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    let Some(to) = s.pieces.get(&address).filter(|p| p.id == id).and_then(|p| Some((s.buffers.get(&p.slot)?.resource.clone(), p.offset)))
    else {
        s.cancel_room(len as u64, epoch);
        return false;
    };
    let (to, offset_in) = to;
    s.copies.push(CopyUp {
        to,
        from: buffer,
        offset,
        at: offset_in + at,
        len: len as u64,
        held,
    });
    true
}

fn read_upload(system: usize, into: &mut [u8], initial: bool) -> bool {
    let readable = crate::host::read_into(system as *const u8, into);
    if !readable {
        add(UNREADABLE, 1);
        if !initial {
            // The copy goes up anyway. A failed read may have written its first pages; the rest
            // must be zeros, as in memory just made, not what the buffer held before.
            into.fill(0);
            let _ = crate::host::read_into(system as *const u8, into);
        }
    }
    readable || !initial
}

/// Waits, if upload bytes over the bound wait for a submission, until one
/// took them (at most a second, counted); then counts `len` with them.
fn wait_for_room(len: u64) -> u64 {
    let mut g = state();
    let busy = |g: &Option<State>| g.as_ref().is_some_and(|s| s.bytes > 0 && s.bytes + len > MOST);
    if busy(&g) {
        add(WAITS, 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while busy(&g) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                add(WAIT_TIMEOUTS, 1);
                break;
            }
            g = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    let s = g.get_or_insert_with(State::default);
    s.bytes += len;
    s.room_epoch
}

impl State {
    fn cancel_room(&mut self, len: u64, epoch: u64) {
        if self.room_epoch == epoch {
            self.bytes = self.bytes.saturating_sub(len);
        }
    }
}

fn release_room(len: u64, epoch: u64) {
    if let Some(s) = state().as_mut() {
        s.cancel_room(len, epoch);
    }
}

/// The copies waiting for the submission about to start (`pieces_queue::send`,
/// ahead of its lists).
pub(crate) fn take() -> Vec<CopyUp> {
    let mut g = state();
    let Some(s) = g.as_mut() else { return Vec::new() };
    s.settle();
    line(s);
    let copies = std::mem::take(&mut s.copies);
    let had = s.bytes;
    s.bytes = 0;
    s.room_epoch = s.room_epoch.wrapping_add(1);
    let pressed = if crate::residency::pressured() { std::mem::take(&mut s.upload_full) } else { Vec::new() };
    drop(g);
    drop(pressed);
    if had != 0 {
        DRAINED.notify_all();
    }
    copies
}

/// The title finished writing a vertex copy whose vertex buffer uses `len`
/// bytes at `system` (`crate::streamed::filled`): those bytes of its pieces
/// go up again.
pub fn filled(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 || len == 0 {
        return;
    }
    let found: Vec<(u64, u64, usize, usize, u64)> = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let (a, b) = (system, system + len);
        let meeting = s.meeting(a, b);
        meeting
            .into_iter()
            .filter_map(|address| {
                let p = s.pieces.get(&address)?;
                let from = a.max(p.system);
                let to = b.min(p.system + p.used);
                (to > from).then(|| (address, p.id, from, to - from, (from - p.system) as u64))
            })
            .collect()
    };
    if found.is_empty() {
        add(FILLS_NO_PIECE, 1);
    }
    for (address, id, from, n, at) in found {
        go_up(address, id, from, n, at, false);
        add(FILLS, 1);
        add(FILL_BYTES, n as u64);
    }
}

/// The streaming allocator takes the memory `[system, system + len)` back
/// (`victory_hle::modules::pager`): the pieces whose system copies meet it are released.
pub fn released(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    for address in s.meeting(system, system + len.max(1)) {
        s.release(address);
        add(RELEASED, 1);
    }
}

/// The buffer that holds `address`, a piece's address (`crate::shadow` `found` is to ask before anything else);
/// None outside the range or in a slot with no buffer.
pub(crate) fn answer(address: u64) -> Option<Arc<Shadow>> {
    if !holds(address, 1) {
        return None;
    }
    SHADOWS.read().unwrap_or_else(|e| e.into_inner()).get(slot_of(address) as usize)?.clone()
}

/// The system copy of piece address `address`: where the CPU finds the
/// bytes the piece was made from. None for an address with no live piece.
pub fn system(address: u64) -> Option<u64> {
    if !holds(address, 1) {
        return None;
    }
    let g = state();
    let (a, p) = g.as_ref()?.at(address)?;
    Some(p.system as u64 + (address - a))
}

/// Who reads at an address it was given ([`readable`]).
#[derive(Clone, Copy)]
pub(crate) enum Reader {
    /// A fill of constants or of a list's scratch memory (`HostList::defer_fill`).
    Fill = 0,
    /// A table's constant view off 256 bytes inside a piece (`crate::draw`).
    Constants = 1,
    /// Rectangle expansion (`crate::draw`).
    Rects = 2,
    /// A `Map` of a resource object at a piece (`crate::resource`).
    Map = 5,
}


/// Where the layer reads `[at, at + len)` (an address it was given): a
/// piece's system copy for a piece's address (counted by reader, and apart
/// where a program was declared to write the piece: its bytes on the card
/// are not the system copy's), else `at`.
pub(crate) fn readable(at: u64, len: u64, reader: Reader) -> u64 {
    readable_piece(at, len, reader).0
}

/// The identity of the piece behind a system address recorded for a later read.
#[derive(Clone, Copy)]
pub(crate) struct PieceRead {
    base: u64,
    id: u64,
}

impl PieceRead {
    fn contains(self, s: &State, from: usize, len: usize) -> bool {
        s.pieces.get(&self.base).is_some_and(|p| {
            p.id == self.id && from.checked_sub(p.system)
                .and_then(|offset| offset.checked_add(len))
                .is_some_and(|end| end <= p.used)
        })
    }

    /// The pager invalidates the piece before decommit or reuse. Hold STATE
    /// only over the physical read; do not enter the pager or materialize views.
    pub(crate) fn copy(self, from: usize, dst: &mut [u8]) -> bool {
        let g = state();
        if !g.as_ref().is_some_and(|s| self.contains(s, from, dst.len())) {
            return false;
        }
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut done = 0;
        // SAFETY: dst is writable; the kernel checks readability. The piece
        // identity remains valid until STATE is released.
        let ok = unsafe {
            ReadProcessMemory(GetCurrentProcess(), from as *const _, dst.as_mut_ptr().cast(), dst.len(), &mut done)
        } != 0 && done == dst.len();
        drop(g);
        ok
    }
}

/// Resolve the system address and its generation in the same lookup.
pub(crate) fn readable_piece(at: u64, len: u64, reader: Reader) -> (u64, Option<PieceRead>) {
    if !holds(at, len) {
        return (at, None);
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return (at, None);
    };
    add(READS + reader as usize, 1);
    if p.written {
        add(READS_WRITTEN + reader as usize, 1);
    }
    (p.system as u64 + (at - a), Some(PieceRead { base: *a, id: p.id }))
}

/// [`readable`] for a piece no program was declared to write: None for
/// the address of one that was (its bytes on the card are not the system
/// copy's).
pub(crate) fn readable_unwritten(at: u64, len: u64, reader: Reader) -> Option<u64> {
    if !holds(at, len) {
        return Some(at);
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return Some(at);
    };
    if p.written {
        return None;
    }
    add(READS + reader as usize, 1);
    Some(p.system as u64 + (at - a))
}

/// Shaders were declared to write `[address, address + len)`, piece addresses (the host copy's declared writes):
/// the piece is the GPU's from now on.
pub(crate) fn gpu_written(address: u64, len: u64) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some(a) = s.at(address).map(|(a, _)| *a) else {
        add(WRITES_NO_PIECE, 1);
        return;
    };
    let Some(p) = s.pieces.get_mut(&a) else { return };
    p.written = true;
    add(WRITES + p.kind as usize, 1);
    add(WRITE_BYTES, len);
}

/// A write the layer would make itself at a piece's address.
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    /// A list's write of a value (`crate::list` `defer_write_on`).
    ListWrite = 1,
    /// A title copy made in memory, to or from a piece (`crate::host`
    /// `copy_mapped`).
    TitleCopy = 2,
}

const REFUSALS: [&str; 3] = ["post-build sizes", "list writes", "title copies in memory"];

/// A write at a piece's address is refused: counted, the first of each
/// kind said.
pub(crate) fn refused(what: Refused, at: u64, len: u64) {
    add(REFUSED_WRITES + what as usize, 1);
    static SAID: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    SAID[what as usize].call_once(|| {
        tracing::warn!(
            id = "E-GPU-PIECES-REFUSED",
            at = format_args!("{at:#x}"),
            len,
            "pieces: a write of the layer's own at a piece's address is refused ({}; said once per kind, counted)",
            REFUSALS[what as usize]
        )
    });
}

/// The compute graph's source object `object` (`gbuf_uav_alias_slot_create_q`,
/// replaced by the front end) asks for `size` bytes over its buffer: its
/// piece's address, the memory the title's new buffer is made at. None
/// (counted) for a source with no piece; a size past the piece's end is
/// counted and the piece's address given.
pub fn alias_source(object: usize, size: u64) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    let g = state();
    let s = g.as_ref()?;
    let Some(&address) = s.by_object.get(&object) else {
        add(ALIAS_NO_PIECE, 1);
        return None;
    };
    if s.at(address).is_some_and(|(a, p)| address - a + size > p.len) {
        add(ALIAS_PAST_END, 1);
    }
    Some(address)
}

// ---- counts ----

mod at {
    pub(super) const MADE: usize = 0; // by kind, 3
    pub(super) const MADE_BYTES: usize = 3;
    pub(super) const MADE_US: usize = 4;
    pub(super) const OVER_LIVE: usize = 5;
    pub(super) const REFUSED: usize = 6;
    pub(super) const NO_SLOT: usize = 7;
    pub(super) const NO_BUFFER: usize = 8;
    pub(super) const LARGE_MADE: usize = 9;
    pub(super) const OWN_MADE: usize = 10;
    pub(super) const RELEASED: usize = 11;
    pub(super) const SETTLED: usize = 12;
    pub(super) const FILLS: usize = 13;
    pub(super) const FILL_BYTES: usize = 14;
    pub(super) const FILLS_NO_PIECE: usize = 15;
    pub(super) const NO_UPLOAD: usize = 17;
    pub(super) const UNREADABLE: usize = 18;
    pub(super) const UPLOAD_MADE: usize = 46;
    pub(super) const UPLOAD_AGAIN: usize = 47;
    pub(super) const WAITS: usize = 19;
    pub(super) const WAIT_TIMEOUTS: usize = 20;
    pub(super) const READS: usize = 21; // by reader, 6
    pub(super) const READS_WRITTEN: usize = 27; // by reader, 6
    pub(super) const READ_NO_PIECE: usize = 33;
    pub(super) const WRITES: usize = 34; // by kind, 3
    pub(super) const WRITE_BYTES: usize = 37;
    pub(super) const WRITES_NO_PIECE: usize = 38;
    pub(super) const REFUSED_WRITES: usize = 39; // by kind, 3
    pub(super) const ALIAS_NO_PIECE: usize = 44;
    pub(super) const ALIAS_PAST_END: usize = 45;
    pub(super) const UPLOADED: usize = 48;
    pub(super) const UPLOADED_BYTES: usize = 49;
    pub(super) const REMADE: usize = 50;
    pub(super) const OVER_BYTES: usize = 51;
    pub(super) const ENDED: usize = 52;
    pub(super) const ENDED_NO_PIECE: usize = 53;
    pub(super) const COPY_WAITS: usize = 54;
    pub(super) const RECTS_GONE: usize = 55;
    pub(super) const COUNTS: usize = 56;
}
use at::*;

/// Since the start.
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    COUNT[i].fetch_add(n, Relaxed);
}

/// The copy queue was told to wait for tile mappings of the pieces' buffers before a submission's copies.
pub(crate) fn copies_waited() {
    add(COPY_WAITS, 1);
}

/// The rectangle expansion found a piece's system copy gone at submission: its vertices were zeroed.
pub(crate) fn rects_gone() {
    add(RECTS_GONE, 1);
}

/// The copies a submission sent up.
pub(crate) fn sent(copies: &[CopyUp]) {
    add(UPLOADED, copies.len() as u64);
    add(UPLOADED_BYTES, copies.iter().map(|c| c.len).sum());
}

/// The counter line, once a minute (counts since the start).
fn line(s: &State) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|l| l.elapsed().as_secs() < 60) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let c = |i: usize| COUNT[i].load(Relaxed);
    let sum = |from: usize, n: usize| (from..from + n).map(c).sum::<u64>();
    let n = crate::sparse::counts(crate::sparse::Class::Geometry);
    let (heaps, tiles) = crate::hostmem::now(crate::hostmem::Pool::Geometry);
    println!(
        "pieces:        {} live; made {} ({} MB, {} ms), refused {} (slots {}, buffers {}, upload {}); remade {}, over live {} ({} MB); released {} by the pager, {} ended ({} with no piece), {} settled; fills {} ({} MB, {} with no piece); sent {} copies ({} MB), {} waits ({} gave up), {} unreadable, {} copy waits for mappings; upload buffers made {}, filled again {}",
        s.pieces.len(), sum(MADE, 3), c(MADE_BYTES) >> 20, c(MADE_US) / 1000, c(REFUSED), c(NO_SLOT), c(NO_BUFFER), c(NO_UPLOAD),
        c(REMADE), c(OVER_LIVE), c(OVER_BYTES) >> 20, c(RELEASED), c(ENDED), c(ENDED_NO_PIECE), c(SETTLED), c(FILLS),
        c(FILL_BYTES) >> 20, c(FILLS_NO_PIECE), c(UPLOADED), c(UPLOADED_BYTES) >> 20, c(WAITS), c(WAIT_TIMEOUTS), c(UNREADABLE), c(COPY_WAITS), c(UPLOAD_MADE), c(UPLOAD_AGAIN),
    );
    println!(
        "pieces:        large buffers made {}, own {}; reserved {} MB, {} MB with memory in {} chunks (tier {}, {} whole instead, {} refused, {} maps, {} unmaps); heaps {} MB, {} MB taken; reads {} (of written pieces {}, no piece {}), shader writes {} ({} MB, no piece {}); refused writes {}; alias no piece {}, past end {}; rects gone {}",
        c(LARGE_MADE), c(OWN_MADE), n.reserved >> 20, n.held >> 20, n.mapped, n.tier, n.whole, n.refused, n.maps, n.unmaps,
        heaps >> 20, tiles >> 20, sum(READS, 6), sum(READS_WRITTEN, 6), c(READ_NO_PIECE), sum(WRITES, 3), c(WRITE_BYTES) >> 20,
        c(WRITES_NO_PIECE), sum(REFUSED_WRITES, 3), c(ALIAS_NO_PIECE), c(ALIAS_PAST_END), c(RECTS_GONE),
    );
}

#[cfg(test)]
mod initial_upload_tests {
    use super::*;

    #[test]
    fn unreadable_initial_source_is_refused_and_readable_source_recovers() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect};
        // SAFETY: test-owned virtual memory, initially inaccessible.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_NOACCESS) };
        assert!(!page.is_null());
        let mut staging = [0u8; 16];
        let refused = !read_upload(page as usize, &mut staging, true);
        let filled_unchanged = read_upload(page as usize, &mut staging, false);
        let mut old = 0;
        // SAFETY: the allocation belongs to this test and has no other users.
        let readable = unsafe { VirtualProtect(page, 4096, PAGE_READWRITE, &mut old) } != 0;
        let recovered = if readable {
            // SAFETY: the test made the first 4096 bytes writable.
            unsafe { std::ptr::write_bytes(page.cast::<u8>(), 0x5a, staging.len()) };
            read_upload(page as usize, &mut staging, true)
        } else {
            false
        };
        // SAFETY: release exactly the test-owned reservation.
        assert_ne!(unsafe { VirtualFree(page, 0, MEM_RELEASE) }, 0);
        assert!(refused);
        assert!(filled_unchanged);
        assert!(recovered);
        assert_eq!(staging, [0x5a; 16]);
    }

    #[test]
    fn cancelled_upload_does_not_debit_a_later_drain_epoch() {
        let mut state = State { bytes: 48, room_epoch: 1, ..Default::default() };
        state.cancel_room(16, 1);
        assert_eq!(state.bytes, 32);
        state.room_epoch += 1;
        state.bytes = 24;
        state.cancel_room(32, 1);
        assert_eq!(state.bytes, 24);
        state.cancel_room(8, 2);
        assert_eq!(state.bytes, 16);
    }

    #[test]
    fn refused_initial_copy_retires_only_its_own_generation() {
        let mut state = State::default();
        let address = 0x10000;
        let system = REACH;
        let object = 1;
        let piece = |id| Piece {
            id,
            slot: 0,
            offset: 0,
            len: UNIT,
            system,
            used: 16,
            object,
            kind: Kind::Placed,
            written: false,
            span: None,
        };
        state.pieces.insert(address, piece(1));
        state.by_object.insert(object, address);
        state.by_system.insert(system / REACH, vec![address]);

        assert_eq!(state.finish_initial(address, 1, false), None);
        assert!(!state.pieces.contains_key(&address));
        assert!(!state.by_object.contains_key(&object));
        assert!(state.meeting(system, system + 16).is_empty());
        assert!(matches!(state.resting.front(), Some((_, Rest::Units(0, 0, 1, None)))));
        assert!(state.copies.is_empty());

        // Simulate the same address being handed out after retirement.
        state.resting.clear();
        state.pieces.insert(address, piece(2));
        state.by_object.insert(object, address);
        state.by_system.insert(system / REACH, vec![address]);
        assert_eq!(state.finish_initial(address, 1, false), None);
        assert_eq!(state.finish_initial(address, 1, true), None);
        assert_eq!(state.pieces[&address].id, 2);
        assert_eq!(state.by_object[&object], address);
        assert_eq!(state.meeting(system, system + 16), vec![address]);
        assert!(state.resting.is_empty());
        assert_eq!(state.finish_initial(address, 2, true), Some(address));
    }

    #[test]
    fn deferred_piece_read_rejects_reuse_and_padding() {
        let mut s = State::default();
        let base = 0x10000;
        let system = REACH;
        let make = |id| Piece {
            id, slot: 0, offset: 0, len: UNIT, system, used: 48,
            object: 1, kind: Kind::Placed, written: false, span: None,
        };
        s.pieces.insert(base, make(1));
        let read = PieceRead { base, id: 1 };
        assert!(read.contains(&s, system + 16, 32));
        assert!(!read.contains(&s, system + 16, 33));
        assert!(!read.contains(&s, system - 1, 1));
        assert!(!read.contains(&s, system, usize::MAX));
        s.pieces.remove(&base);
        assert!(!read.contains(&s, system, 48));
        s.pieces.insert(base, make(2));
        assert!(!read.contains(&s, system, 48));
        assert!(PieceRead { base, id: 2 }.contains(&s, system, 48));
    }
}
