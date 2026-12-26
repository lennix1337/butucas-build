//! Streamed mip levels held on the card only, under handles (`VICTORY_STREAM_PAGER`).
//!
//! Ported from the fork CNF-Larp by recklessfish (its `larp-gpu` `mips`), GPL-3;
//! what differs here is said where it differs. The registry of the handles'
//! host textures is `crate::texevents`, the drain that sends their copies
//! `crate::host` `mips_queue`, their memory `crate::texheap`.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/victory` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`crate::host` `mips_queue`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire_resource`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). It is freed with the last of them, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `VICTORY_MIPS_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing, and the kept side is dropped least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). The opt-in trim cap and floor below avoid this churn while
//! the reported use is still within budget; over-budget eviction is unchanged.
//! Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **Loaded handles** (the third kind): a texture the title places with its
//! bytes (a resource's, `tex_init_loaded_q`, replaced whole in the front
//! end) is held under a handle of its own ([`hand_out_loaded`]): its bytes
//! are detiled at once into upload memory and its upload queued for the
//! next drain; its level set never changes. Its texture rests in the
//! shader-read and copy-source states. The title may ask for a resource
//! object at the handle (`crate::resource` `at_handle`): the object's
//! texture is the handle's, resting in that state between lists
//! ([`object_asked`]). The handle lives while the texture's memory field
//! or an object names it ([`field_names`], [`object_gone`]). The title's
//! CPU readers of loaded texels get plain images of a level
//! ([`level_image`], [`memory_start`]). At the end of the place, the pages
//! of title memory that held only loaded textures' bytes go back to the
//! system ([`placed`]).
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or an object of another description than the handle's; a handle
//! of one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk of
//! the streaming arena; a CPU reader's loaded texture with an object, or a
//! level not read back; pages the system would not take back; bytes landing past a
//! buffer, at a handle, or twice in a buffer (requests that overlap); a
//! view requesting a finer level while its change is pending (the registry
//! retains the ordered predecessor and clamps to its levels); a release
//! with buffers still to land or detile; a failed or cancelled buffer;
//! missing pieces in a change that had a failed buffer; a
//! level's place in the layout disagreeing with a read's bytes; a read with
//! no change open; of the kept textures: a mip texture with no name; a name
//! found with another description than the change's (the name does not
//! name one texture); a read made for a change answered from the store;
//! levels detiled again that differ from what filled the found texture
//! (`VICTORY_MIPS_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

/// `VICTORY_STREAM_PAGER=1`: the title's mip streaming reads into transient
/// buffers under handles and its levels live on the card only (module
/// comment). Off by default. Asked for, the front end (`apps/victory`
/// `mips.rs`) replaces the title's mip functions with calls of this module,
/// together with the pager's hooks, all or none, and arms it ([`arm`])
/// before any title code runs; where it cannot (a fact missing, bytes that
/// differ, the placement hook not in), the pager is refused with it
/// ([`refused`]) and mips stay as before.
///
/// The handles take the place of the pager's ranges for mip levels, and the
/// replaced pager no longer builds the allocator the title's mip functions
/// take from: one does not go in without the other. `VICTORY_PIECES` is independent
/// (geometry, not textures); `VICTORY_COPYBACK` copies back what shaders
/// wrote to title memory, and a mip handle's texture is never written by a
/// shader, so it has nothing to copy back for one.
pub fn on() -> bool {
    ARMED.load(Relaxed)
}

/// Set once by the front end, before title code runs.
static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Every replacement of the front end is in: handles are handed out from
/// now on. Called once, before any title code runs.
pub fn arm() {
    ARMED.store(true, Relaxed);
}

/// How a message of the front end goes ([`say`]).
pub enum Say {
    /// A debug line.
    Note,
    /// A premise of the front end's found wrong (said once a kind there).
    Warn,
    /// A branch of the title's that is not transcribed was reached: the
    /// process stops after this.
    Stop,
}

/// A message of the front end (`apps/victory` `mips.rs`, which logs
/// through the layer).
pub fn say(how: Say, what: &str) {
    match how {
        Say::Note => tracing::debug!("mips: {what}"),
        Say::Warn => tracing::warn!(id = "E-GPU-MIPS-FRONT", "mips: {what}"),
        Say::Stop => tracing::error!(id = "E-GPU-MIPS-UNREACHED", "mips: {what}"),
    }
}

/// `VICTORY_STREAM_PAGER=1` was asked for and the front end could not
/// replace the title's mip functions (`why`): said, and the pager and mips
/// stay as before.
pub fn refused(why: &str) {
    tracing::warn!(id = "E-GPU-MIPS-REFUSED", "VICTORY_STREAM_PAGER=1 refused: the mip functions cannot be replaced with the pager: {why}; the title's pager and mips stay");
}

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle below bit 62 that may be set.
const RECORD_MASK: u64 = (1 << (INDEX_BITS + GENERATION_BITS)) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// The pieces done of a change as one bit mask of levels per slice (a layout
/// has at most 16 levels, `texture::MAX_MIPS`): a completion is one OR, not a
/// tree node, and a test is one AND. A level of 16 or more is never recorded
/// (it cannot be a piece of a layout) and a slice is only counted as far as it
/// has been written. Same answers as the set of pairs it replaces.
#[derive(Default, Clone)]
struct PieceMasks(Vec<u16>);

impl PieceMasks {
    #[cfg(test)]
    fn from_pieces(pieces: impl IntoIterator<Item = (u32, u32)>) -> Self {
        let mut m = Self::default();
        m.extend(pieces);
        m
    }
    fn contains(&self, &(level, slice): &(u32, u32)) -> bool {
        level < 16 && self.0.get(slice as usize).is_some_and(|bits| bits >> level & 1 != 0)
    }
    fn extend(&mut self, pieces: impl IntoIterator<Item = (u32, u32)>) {
        for (level, slice) in pieces {
            if level >= 16 {
                continue;
            }
            let slice = slice as usize;
            // A slice index is a layout's (at most a few thousand); a wild one
            // is refused instead of resizing the mask list to it.
            if slice >= 1 << 16 {
                continue;
            }
            if slice >= self.0.len() {
                self.0.resize(slice + 1, 0);
            }
            self.0[slice] |= 1 << level;
        }
    }
}

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: PieceMasks,
    failures: PieceFailures,
    read_failed: bool,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The first level of the last change opened.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are. Once published, the image is immutable for
    /// this handle generation: later level reloads do not accumulate slices.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own part ([`hand_out_loaded`]); none for a mip
    /// handle.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
struct Memory {
    at: *mut u8,
    len: usize,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
// SAFETY: same as `Send`: disjoint worker writes, read only after every byte lands.
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: the box `zeroed` made, freed only here.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
    unsent_reap: UnsentReap,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

/// For the memory owners line: textures the store holds by name, those of
/// them no handle shows (the cache), the cache's bytes, and the handles
/// alive. `None` while another thread is at the handles.
pub(crate) fn owned_now() -> Option<(usize, usize, u64, usize)> {
    let g = MIPS.try_lock().ok()?;
    Some(g.as_ref().map_or((0, 0, 0, 0), |m| {
        (m.store.by_name.len(), m.store.kept.len(), m.store.kept_bytes, m.slots.len().saturating_sub(m.free.len()))
    }))
}

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut g = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Mips::default))
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`crate::host` `mips_queue`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload {
        into: Arc<Hosted>,
        buffer: ID3D12Resource,
        piece: Option<Arc<crate::pool::StagingPiece>>,
        copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, subresources: Vec<(u32, u32)> },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    OPS.lock().unwrap_or_else(|e| e.into_inner()).extend(ops);
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    std::mem::take(&mut *OPS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        done: PieceMasks::default(),
        failures: PieceFailures::default(),
        read_failed: false,
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
    });
}

/// The levels of `r`'s description.
fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// The first title level `r` will hold once its open changes are complete:
/// the shown texture's (none for a texture the host could not make), moved on
/// by each change [`complete`] will publish, one answered from the store or
/// one whose kept levels are all in its predecessor. Coarser than `r.target`
/// after a change that was not published.
fn will_hold(r: &Record) -> u32 {
    let shown = r.shown.as_ref().filter(|(_, _, hosted)| !hosted.unmade());
    let shown = shown.map_or_else(|| levels_of(r), |(first, ..)| *first);
    r.changes.iter().fold(shown, |held, c| if c.found || c.new.1 >= held { c.first } else { held })
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    let (handle, rejected) = with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        insert(m, record)
    });
    drop(rejected);
    handle
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use; return a rejected record for release outside MIPS.
fn insert(m: &mut Mips, record: Record) -> (u64, Option<Record>) {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            // The caller drops a rejected record after releasing MIPS.
            return (HANDLE, Some(record));
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    (handle_of(index, slot.generation), None)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or a loaded handle's: [`OTHER_KIND`]).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) -> Option<Unsent> {
    let (index, _) = parts(handle)?;
    let slot = m.slots.get_mut(index as usize)?;
    if let Some(l) = slot.record.as_ref().and_then(|r| r.loaded.as_ref()) {
        m.unsent_reap.pending.remove(&(l.sent, handle));
    }
    // A final staging-piece drop takes the pool lock, which may be held
    // through a driver allocation. Leave that release outside MIPS.
    let unsent = slot.record.as_mut().and_then(|r| r.loaded.as_mut()).and_then(|l| l.unsent.take());
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
    unsent
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
///
/// Returns the level the growth's reads stop short of: they bring
/// `[first, end)`. That is the level set asked for before, unless a change
/// was not published (a failed read, no upload memory, no texture): then
/// the levels the handle lacks are asked for again with the new ones. Once
/// per request of the title, so a host short of memory is not asked again
/// by itself. A drop returns `first`, a handle not known 0.
pub fn set_levels(handle: u64, first: u32) -> u32 {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            premise(kind, || format!("set_levels({handle:#x}, {first})"));
            return 0;
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return 0 };
        let before = r.target;
        add(if first < before { GROWN } else { SHRUNK }, 1);
        let end = if first < before { before.max(will_hold(r)) } else { first };
        open_change(&mut m.store, r, first, (first, end));
        end
    })
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // Every read keeps this allocation; zeroing megabytes need not hold MIPS.
    // No request can name it until the map insertion below has returned.
    let memory = Memory::zeroed(len as usize);
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    let unsent = with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().map(|c| u64::from(c.open)).sum::<u64>(),
            Err(kind) => {
                premise(kind, || format!("release({handle:#x})"));
                return None;
            }
        };
        if pending != 0 {
            premise(RELEASE_PENDING, || format!("handle {handle:#x} released with {pending} buffers still to land or detile (dropped as they finish)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            let_go(&mut m.store, r);
        }
        free(m, handle)
    });
    drop(unsent);
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // A view can name a finer level before its change completes.
            // The descriptor registry still chooses an ordered predecessor
            // and clamps to the levels that texture holds. When the predecessor
            // is complete, clamping is normal and supported (logged once at
            // info); only an incomplete predecessor is a wrong premise.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && let Some(c) = r.changes.iter().find(|c| c.first <= first)
            {
                if r.shown_whole {
                    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !SAID.swap(true, Relaxed) {
                        tracing::info!(
                            supported_early_view = true,
                            what = format!(
                                "a view of handle {handle:#x} from level {first}, published from {shown}, complete predecessor true, change {}, first {}, issued {}, open buffers {}, via_device {via_device}",
                                c.id, c.first, c.issued, c.open
                            ),
                            "mip handles: view requested a finer mip range while its change was pending (clamped to complete resident predecessor; said once)"
                        );
                    }
                } else {
                    premise(EARLY_VIEW, || {
                        format!("a view of handle {handle:#x} from level {first}, published from {shown}, complete predecessor {}, change {}, first {}, issued {}, open buffers {}, via_device {via_device}", r.shown_whole, c.id, c.first, c.issued, c.open)
                    });
                }
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`victory_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// A storage request into `into` ended, `ok` or failed (`victory_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<victory_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        if !ok && !b.failed {
            let handle = b.handle;
            premise(FAILED_BUFFER, || format!("a request into handle {handle:#x}'s buffer failed or was cancelled: offset {from:#x}, bytes {len:#x}, covered {:#x}/{size:#x}, change {:?}", b.covered, b.change));
        }
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        // The original CPU image is never replaced in this generation.
        // A reload after publication needs only the GPU detile.
        let cpu = r.range.cpu_read && r.cpu_image.is_none();
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.read_failed |= b.failed;
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            if d.upload.is_some() {
                make_ahead(&hosted);
            }
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    let mut upload = d.upload;
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        // Queued under the handles' lock, before a completion it allows.
        if let Some(upload) = upload.take() {
            queue([upload]);
        }
        // Another storage worker may have completed the image while this
        // one was detiling. Recheck under the same generation lock.
        accept_cpu_slices(r, &shape, d.cpu);
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.done.extend(d.done.iter().copied());
        c.failures.upload.extend(d.failures.upload);
        c.failures.detile.extend(d.failures.detile);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
    // A stale/released handle never publishes its piece. Drop it with no
    // MIPS lock held; there is no GPU consumer in that case.
    drop(upload);
}

/// Ask a single off-chain worker to create the texture that the existing
/// upload drain will need. The bounded queue holds only weak references;
/// an abandoned change is not kept alive by it. Full queue, allocation
/// refusal or thread failure all leave creation to demand as before.
fn make_ahead(hosted: &Arc<Hosted>) {
    use std::sync::{OnceLock, Weak, mpsc};
    if !crate::texevents::make_ahead_on() || !hosted.queue_early() {
        return;
    }
    static MAKER: OnceLock<Option<mpsc::SyncSender<Weak<Hosted>>>> = OnceLock::new();
    let maker = MAKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Weak<Hosted>>(256);
        std::thread::Builder::new()
            .name("victory-mip-maker".into())
            .spawn(move || {
                crate::cores::register_off_chain_thread();
                for weak in rx {
                    let Some(hosted) = weak.upgrade() else { continue };
                    // The queue must not make a texture held by nothing but
                    // this worker's temporary reference.
                    let made = Arc::strong_count(&hosted) > 1
                        && matches!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hosted.make_early())), Ok(Some(())));
                    if !made {
                        hosted.unqueue_early();
                    }
                }
            })
            .ok()?;
        Some(tx)
    });
    if !maker.as_ref().is_some_and(|tx| tx.try_send(Arc::downgrade(hosted)).is_ok()) {
        hosted.unqueue_early();
    }
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    failures: PieceFailures,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

/// Only pieces whose places and footprints were already established may
/// be attributed to an unavailable upload or a failed detiling.
#[derive(Default)]
struct PieceFailures {
    upload: BTreeSet<(u32, u32)>,
    detile: BTreeSet<(u32, u32)>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct MissingPieces {
    uncovered: usize,
    upload: usize,
    detile: usize,
}

impl MissingPieces {
    fn count(&self) -> usize {
        self.uncovered + self.upload + self.detile
    }
}

fn missing_pieces(
    expected: impl Iterator<Item = (u32, u32)>,
    done: impl Fn(&(u32, u32)) -> bool,
    failures: &PieceFailures,
) -> MissingPieces {
    let mut missing = MissingPieces::default();
    for piece in expected.filter(|p| !done(p)) {
        if failures.detile.contains(&piece) {
            missing.detile += 1;
        } else if failures.upload.contains(&piece) {
            missing.upload += 1;
        } else {
            missing.uncovered += 1;
        }
    }
    missing
}

fn report_missing(subject: impl Fn() -> String, missing: &MissingPieces, read_failed: bool) {
    if missing.uncovered != 0 {
        premise(if read_failed { MISSING_AFTER_FAILED_BUFFER } else { PLACE }, || {
            format!("{}: {} pieces not accounted for by whole reads (failed read: {read_failed}): not uploaded", subject(), missing.uncovered)
        });
    }
    if missing.upload != 0 {
        premise(UPLOAD_UNAVAILABLE, || format!("{}: upload memory unavailable for {} whole pieces: not uploaded", subject(), missing.upload));
    }
    if missing.detile != 0 {
        premise(DETILE_FAILED, || format!("{}: detiling failed for {} whole pieces: not uploaded", subject(), missing.detile));
    }
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<victory_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &victory_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

/// Both the driver-reported footprint and the detiler's full pitched slice
/// must fit in the allocated cut, including the last row's padding.
fn upload_extent(f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, bytes: u64) -> Option<u64> {
    let pitched = u64::from(f.Footprint.RowPitch).checked_mul(u64::from(rows))?
        .checked_mul(u64::from(f.Footprint.Depth))?;
    Some(bytes.max(pitched))
}

/// A successful detile overwrites every active element, not row padding.
/// The hash, loaded-handle CPU image and CopyTextureRegion consume only
/// those active rows. Require exact dimensions; a rounded-up host format
/// or a mismatched plane must retain the original zero-fill.
fn mip_rows_covered(layout: &victory_formats::texture::Layout, mip: u32, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> bool {
    layout.desc.samples == 1 && layout.mips.get(mip as usize).is_some_and(|m| {
        row_bytes != 0 && rows != 0 && f.Footprint.Depth != 0
            && row_bytes <= u64::from(f.Footprint.RowPitch)
            && u64::from(m.width) * u64::from(layout.desc.element_bytes) == row_bytes
            && m.height == rows && m.depth == f.Footprint.Depth
    })
}

type UploadPart = (u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64);

// Count only successful slice publication candidates, not attempted detiles
// or allocated upload bytes. The original GPU detile and CPU detile become
// one detile into normal RAM plus a linear write to the upload footprint.
static MIP0_DETILE_SAVED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn mip0_single_detile() -> bool {
    crate::switch::mip0_single_detile()
}

/// The same tight image the old CPU path produced, also used to fill its
/// matching GPU footprint. Only one depth plane, no layout/format conversion.
/// The caller owns the exact upload cut until publication. Never read the
/// upload mapping (which may be write-combined); leave row padding untouched.
/// A refusal or failed tight detile leaves the original detile path available.
fn shared_mip0_image(
    layout: &victory_formats::texture::Layout,
    tiled: &[u8],
    slice: u32,
    f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    row_bytes: u64,
    upload: &mut [u8],
) -> Option<Vec<u8>> {
    use victory_formats::texture::Dimension;
    if layout.desc.dimension != Dimension::Tex2d || f.Footprint.Depth != 1
        || !mip_rows_covered(layout, 0, f, rows, row_bytes)
    {
        return None;
    }
    let width = usize::try_from(row_bytes).ok()?;
    let pitch = f.Footprint.RowPitch as usize;
    let rows = rows as usize;
    let len = width.checked_mul(rows)?;
    if upload.len() != pitch.checked_mul(rows)? {
        return None;
    }
    let mut image = vec![0u8; len];
    layout.detile(tiled, 0, slice, &mut image, width, len).ok()?;
    for (src, dst) in image.chunks_exact(width).zip(upload.chunks_exact_mut(pitch)) {
        dst[..width].copy_from_slice(src);
    }
    Some(image)
}

/// Footprints are placed before grouping. Each (slice, level) pair is unique;
/// preserve original slice/level execution order without temporary groups.
fn mip_slice_parts(parts: &mut [UploadPart]) -> impl Iterator<Item = &[UploadPart]> {
    parts.sort_unstable_by_key(|p| (p.1, p.0));
    parts.chunk_by(|a, b| a.1 == b.1)
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &victory_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> victory_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

/// A whole read already holds the layout's slices in their original places;
/// borrow its mip metadata instead of allocating a clone for every slice.
fn slice_layout<'a>(
    layout: &'a victory_formats::texture::Layout,
    whole: bool,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> (std::borrow::Cow<'a, victory_formats::texture::Layout>, u32) {
    use std::borrow::Cow;
    if whole {
        (Cow::Borrowed(layout), slice)
    } else {
        (Cow::Owned(relocated(layout, slice, offset, len, pieces, shift)), 0)
    }
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(victory_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled {
    let mut d = Detiled {
        upload: None,
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        failures: PieceFailures::default(),
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == victory_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                pieces.push((level, slice));
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        d.misplaced = true;
        return d;
    }
    // Each piece's footprint in the upload memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape, hosted, level, slice) else {
            d.misplaced = true;
            continue;
        };
        let Some((mut f, rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            d.misplaced = true;
            continue;
        };
        let Some(at) = total.checked_next_multiple_of(PLACEMENT) else {
            d.misplaced = true;
            continue;
        };
        f.Offset = at;
        // The CPU detiler exposes complete pitched rows, including the
        // final row's padding which GetCopyableFootprints may omit.
        let Some(extent) = upload_extent(&f, rows, n) else {
            d.misplaced = true;
            continue;
        };
        let Some(end) = at.checked_add(extent) else {
            d.misplaced = true;
            continue;
        };
        total = end;
        parts.push((level, slice, sub, f, rows, row_bytes));
    }
    if parts.is_empty() {
        return d;
    }
    // Every potential published footprint must be covered. Relocation
    // changes offsets/slices, not the dimensions of the detiled level.
    // If a slice's detile fails, none of its copies or hashes are published.
    let leave = crate::texevents::mip_staging_no_zero() && parts.iter().all(|&(level, _, _, f, rows, row_bytes)| {
        mip_rows_covered(layout, level - shift, &f, rows, row_bytes)
    });
    let Some(crate::texevents::UploadCut { buffer, offset: at, data, piece }) = crate::texevents::upload_memory(total, leave) else {
        add(NO_UPLOAD, 1);
        d.failures.upload.extend(parts.iter().map(|p| (p.0, p.1)));
        return d;
    };
    let mut copies = Vec::with_capacity(parts.len());
    for these in mip_slice_parts(&mut parts) {
        let slice = these[0].1;
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        let (r, in_layout) = slice_layout(layout, whole, slice, offset, len, &pieces, shift);
        // Level zero is the first part (sorted by slice, then level).
        // Only an unshifted CPU-readable 2D level with matching active rows
        // may reuse the original tight CPU image. The same relocated layout
        // and the same exclusively owned transient source feed both copies.
        let shared_image = if cpu && shift == 0 && mip0_single_detile() {
            let (level, _, _, f, rows, row_bytes) = these[0];
            if level == 0 && r.desc.dimension == victory_formats::texture::Dimension::Tex2d
                && f.Footprint.Depth == 1 && mip_rows_covered(r.as_ref(), 0, &f, rows, row_bytes)
            {
                let extent = u64::from(f.Footprint.RowPitch) * u64::from(rows);
                match (usize::try_from(f.Offset), usize::try_from(extent)) {
                    (Ok(from), Ok(n)) if f.Offset.checked_add(extent).is_some_and(|end| end <= total) => {
                        // SAFETY: this is the same full pitched footprint in
                        // our exclusive upload cut that detile_into would
                        // write. No upload or CPU image is published yet.
                        let dst = unsafe { std::slice::from_raw_parts_mut(data.add(from), n) };
                        shared_mip0_image(r.as_ref(), bytes, in_layout, &f, rows, row_bytes, dst)
                    }
                    _ => None,
                }
            } else {
                None
            }
        } else {
            None
        };
        let first = usize::from(shared_image.is_some());
        let detile_parts = these[first..].iter()
            .map(|&(mip, _, _, footprint, rows, _)| crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows });
        if !crate::texture::detile_into(r.as_ref(), bytes, data, detile_parts) {
            add(NOT_DETILED, 1);
            d.failures.detile.extend(these.iter().map(|p| (p.0, p.1)));
            continue;
        }
        for &(level, slice, sub, f, rows, row_bytes) in these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
        // The title's CPU reads level 0: a plain image of it, tight rows.
        if let Some(image) = shared_image {
            // Count only after every part of this slice detiled successfully.
            // Publish in the same place/order as the old second detile.
            MIP0_DETILE_SAVED[0].fetch_add(1, Relaxed);
            MIP0_DETILE_SAVED[1].fetch_add(image.len() as u64, Relaxed);
            d.cpu.push((slice, image));
        } else if cpu && these.iter().any(|p| p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    if !copies.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, piece, copies });
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

/// Only the first complete image is observable through cpu_image(handle).
/// Preserve the existing slice replacement order until that publication;
/// afterwards no consumer can observe another slice in this generation.
fn accept_cpu_slices(r: &mut Record, shape: &Shape, slices: Vec<(u32, Vec<u8>)>) {
    if r.cpu_image.is_some() {
        return; // also covers concurrent detiles begun before publication
    }
    r.cpu_slices.extend(slices);
    if r.range.cpu_read {
        r.cpu_image = cpu_image_of(r, shape);
    }
}

/// Assemble the immutable image directly in its final Arc allocation.
/// The old Vec->Arc conversion allocated and copied the entire image again.
fn join_cpu_slices(slices: BTreeMap<u32, Vec<u8>>) -> Arc<[u8]> {
    let total = slices.values().try_fold(0usize, |n, slice| n.checked_add(slice.len()))
        .expect("CPU mip image length overflow");
    let mut bytes = Arc::<[u8]>::new_uninit_slice(total);
    let dst = Arc::get_mut(&mut bytes).expect("new CPU mip image is unique").as_mut_ptr().cast::<u8>();
    let mut at = 0;
    for slice in slices.into_values() {
        // SAFETY: the exclusive Arc allocation has exactly total bytes;
        // each owned source slice is disjoint, copied in key order, and
        // dropped after its bytes are initialized in the final allocation.
        unsafe { std::ptr::copy_nonoverlapping(slice.as_ptr(), dst.add(at), slice.len()) };
        at += slice.len();
    }
    debug_assert_eq!(at, total);
    // SAFETY: every element was initialized exactly once above.
    unsafe { bytes.assume_init() }
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    Some(CpuImage {
        bytes: join_cpu_slices(slices),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        complete(store, handle, r, c);
    }
}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(store: &mut Store, handle: u64, r: &mut Record, c: Change) {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    if c.found {
        let Some(name) = c.name else { return };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let slices = if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = missing_pieces(
        (c.new.0..c.new.1.min(layout.desc.mips)).flat_map(|level| (0..slices).map(move |slice| (level, slice))),
        |p| c.done.contains(p),
        &c.failures,
    );
    report_missing(|| format!("handle {handle:#x} levels {}..{}", c.new.0, c.new.1), &missing, c.read_failed);
    // No incomplete level set may be published, including the first one.
    // The already queued uploads retain their own resources until drained.
    if missing.count() != 0 {
        return;
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut whole = true;
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let kept: Vec<u32> = (c.first..layout.desc.mips).filter(|l| !(c.new.0..c.new.1).contains(l)).collect();
    if !kept.is_empty() {
        match &r.shown {
            Some((_, old_shape, old)) => {
                if !r.shown_whole {
                    premise(INCOMPLETE_PREDECESSOR, || format!("handle {handle:#x}: cannot keep levels {kept:?} from an incomplete predecessor"));
                    return;
                }
                let mut subresources = Vec::new();
                let mut lacking = 0;
                let mut bytes = 0;
                for &level in &kept {
                    for slice in 0..slices {
                        match (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice)) {
                            (Some(from), Some(to)) => {
                                subresources.push((from, to));
                                bytes += footprint(hosted.desc(), to).map_or(0, |f| f.3);
                                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                add(CARD_COPIES, subresources.len() as u64);
                add(CARD_BYTES, bytes);
                if !subresources.is_empty() {
                    ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    // Retain the previous complete level set, or no entry before the
    // first complete change. Never expose unuploaded subresources.
    if !whole {
        return;
    }
    exchange(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    queued.extend(ops);
}

/// LARP #3769, restricted to complete, uniquely named BC textures with
/// no CPU reader, no open change and no separate compute queue. At most one
/// move (8 MiB) is outstanding; no new heap can be created by the move.
pub(crate) fn compact_sparse() {
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() { return; }
    if !crate::toggled_off!("VICTORY_MIPS_COMPACT") || !on()
        || crate::host::async_compute::tracking() || crate::residency::pressured()
    { return; }
    let [capacity, taken] = crate::pool::texture_bytes();
    // Three blocks of slack (192 MiB of 64 MiB blocks, 96 MiB of 32 MiB ones).
    if capacity.saturating_sub(taken) < 3 * crate::pool::texture_block_bytes() { return; }
    const LIMIT: u64 = 8 << 20;
    static PROGRESS: Mutex<(usize, Option<std::sync::Weak<Hosted>>)> = Mutex::new((0, None));
    let Ok(mut progress) = PROGRESS.try_lock() else { return; };
    if progress.1.as_ref().and_then(std::sync::Weak::upgrade).is_some_and(|h| !h.copied_before_any_reader()) { return; }
    // Keep the streaming lock only during selection and revalidation, not
    // while the driver creates a placed resource.
    let candidates = with_mips(|m| {
        let mut candidates = Vec::new();
        let len = m.slots.len();
        if len == 0 { return candidates; }
        for _ in 0..len.min(256) {
            let i = progress.0 % len;
            progress.0 = i + 1;
            let s = &m.slots[i];
            let Some(r) = &s.record else { continue; };
            let Some((first, shape, h)) = &r.shown else { continue; };
            let Some(name) = r.shown_name else { continue; };
            let Some(stored) = m.store.by_name.get(&name) else { continue; };
            if !r.shown_whole || r.loaded.is_some() || r.range.cpu_read || !r.changes.is_empty()
                || stored.users != 1 || !Arc::ptr_eq(&stored.hosted, h)
                || !h.copied_before_any_reader() || !h.bytes().is_some_and(|n| n <= LIMIT)
                || shape.levels().0 != shape.levels().1 || shape.layout().desc.block != 4
                || h.desc().Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || h.desc().Flags != D3D12_RESOURCE_FLAG_NONE || h.desc().SampleDesc.Count != 1
            { continue; }
            candidates.push((handle_of(i as u32, s.generation), name, *first, shape.clone(), h.clone()));
            if candidates.len() == 16 { break; }
        }
        candidates
    });
    for (handle, name, first, shape, old) in candidates {
        let Some(source) = old.made() else { continue; };
        let Some(new) = Hosted::for_compaction(&shape, source, LIMIT) else { continue; };
        let count = u32::from(old.desc().MipLevels) * u32::from(old.desc().DepthOrArraySize);
        if count == 0 { continue; }
        let moved = with_mips(|m| {
            let Ok(r) = record_in(&mut m.slots, handle) else { return false; };
            let Some(s) = m.store.by_name.get_mut(&name) else { return false; };
            if s.users != 1 || !Arc::ptr_eq(&s.hosted, &old) || r.shown_name != Some(name)
                || !r.changes.is_empty() || !r.shown_whole || r.loaded.is_some() || r.range.cpu_read
                || !r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &old))
            { return false; }
            exchange(handle, r, first, shape.clone(), new.clone(), vec![Op::Copy {
                from: old.clone(), into: new.clone(), subresources: (0..count).map(|i| (i, i)).collect(),
            }]);
            s.hosted = new.clone();
            r.shown = Some((first, shape, new.clone()));
            true
        });
        if moved {
            progress.1 = Some(Arc::downgrade(&new));
            return;
        }
    }
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
    /// Maximum prefix the title's CPU row reader can address for this width.
    pub row_prefix_len: usize,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Once an object was admitted the texture could have been modified,
    /// even after its last object goes away. Never use the original
    /// upload as a post-completion image in that case.
    ever_object: bool,
    /// Original bytes, including padding that a GPU image cannot reconstruct.
    /// Discarded before a resource object may change the texture.
    row_prefix: Option<Arc<[u8]>>,
    /// Its upload until the submission that carries it has finished
    /// ([`sent`]): where [`level_image`] reads its levels until then; and
    /// that submission's number (0: no drain has taken it yet). The drain's
    /// list travels with its submission's lists to the send thread, so the
    /// texture is in its resting state on the card only once that
    /// submission has finished.
    unsent: Option<Unsent>,
    sent: u64,
}

/// A submission is safe to read back from the card only after every earlier
/// submission has finished. The CPU reader and the optional sweep use this
/// same test while holding the handles' mutex.
fn upload_finished(sent: u64, finished: u64) -> bool {
    sent != 0 && finished >= sent
}

fn take_finished_upload<T>(sent: u64, finished: u64, upload: &mut Option<T>) -> Option<T> {
    if upload_finished(sent, finished) { upload.take() } else { None }
}

/// Exact sent-handle keys, not resource references. A released handle removes
/// its key; a live handle contributes at most one entry. A CPU reader that
/// already removed its upload leaves only a harmless key until its fence.
#[derive(Default)]
struct UnsentReap {
    pending: BTreeSet<(u64, u64)>,
    released_total: u64,
    stale_total: u64,
}

const UNSENT_REAP_BATCH: usize = 1024;

impl UnsentReap {
    /// Visit only eligible sent handles, at most one bounded batch. Verify
    /// both generation and exact submission before taking a reference.
    /// No COM Release under MIPS; the caller retires the returned clones.
    fn scan(&mut self, slots: &mut [Slot], finished: u64) -> Vec<Unsent> {
        let mut taken = Vec::new();
        for _ in 0..UNSENT_REAP_BATCH {
            let Some(&(sent, handle)) = self.pending.first() else { break };
            if !upload_finished(sent, finished) { break; }
            let _ = self.pending.pop_first();
            let upload = record_in(slots, handle).ok()
                .and_then(|r| r.loaded.as_mut())
                .filter(|l| l.sent == sent)
                .and_then(|l| take_finished_upload(sent, finished, &mut l.unsent));
            if let Some(upload) = upload {
                self.released_total += 1;
                taken.push(upload);
            } else {
                self.stale_total += 1;
            }
        }
        taken
    }
}

/// Live CPU-readable holder identities, not physical OS memory. Enabled
/// independently for a baseline even when the reaper is off. No resource
/// reference is held by this table.
static UNSENT_AUDIT: Mutex<Option<HashMap<usize, (u64, u64)>>> = Mutex::new(None);

fn unsent_audit_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAM_AUDIT").is_some_and(|v| v == "1"))
}

struct UploadHolder(usize);

impl UploadHolder {
    fn new(id: usize, capacity: u64) -> Option<Self> {
        if !unsent_audit_on() { return None; }
        let mut audit = UNSENT_AUDIT.lock().unwrap_or_else(|e| e.into_inner());
        let (refs, _) = audit.get_or_insert_with(HashMap::new).entry(id).or_insert((0, capacity));
        *refs += 1;
        Some(Self(id))
    }

    /// A CPU image reader keeps the same allocation alive after the handle's
    /// upload holder may be reaped.
    fn reader(&self) -> Option<Self> {
        let mut audit = UNSENT_AUDIT.lock().unwrap_or_else(|e| e.into_inner());
        let (refs, _) = audit.as_mut()?.get_mut(&self.0)?;
        *refs += 1;
        Some(Self(self.0))
    }
}

impl Drop for UploadHolder {
    fn drop(&mut self) {
        let mut audit = UNSENT_AUDIT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = audit.as_mut()
            && let Some((refs, _)) = map.get_mut(&self.0)
        {
            *refs -= 1;
            if *refs == 0 { map.remove(&self.0); }
        }
    }
}

fn unsent_audit_line(pending: usize, released: u64, stale: u64) {
    if !unsent_audit_on() { return; }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now.saturating_add(10_000), Relaxed, Relaxed).is_err() { return; }
    let figures = UNSENT_AUDIT.try_lock().ok().map(|audit| {
        audit.as_ref().map_or([0; 3], |map| [map.values().map(|v| v.0).sum(), map.len() as u64, map.values().map(|v| v.1).sum()])
    });
    tracing::info!(?figures, pending, released_holder_refs_total = released, stale_keys_total = stale,
        reaper = unsent_reap_on(), "mip upload holder audit: [live CPU holder refs, unique COM buffers, capacity bytes]; not OS reclaim");
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Drop this identity before the COM owner may disappear.
    _audit: Option<UploadHolder>,
    /// Keeps the memory mapped.
    _buffer: ID3D12Resource,
    /// The CPU reader owns the range as well as the COM buffer, even if the
    /// GPU copy's reference has already reached the retirement queue.
    _piece: Option<Arc<crate::pool::StagingPiece>>,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: the mapping of a live upload buffer the card only reads; it is
// read under the handles' lock.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let prefix_len = l.row_prefix_len.min(l.size as usize);
    let row_prefix: Option<Arc<[u8]>> = if l.memory != 0 && prefix_len != 0 {
        let read = |bytes: &mut [u8]| crate::host::read_into(l.memory as *const u8, bytes);
        let bytes = if reader_direct() {
            let bytes = shared_prefix(prefix_len, read);
            if let Some(bytes) = &bytes { reader_saved(4, bytes.len() as u64); }
            bytes
        } else {
            let mut bytes = vec![0; prefix_len];
            read(&mut bytes).then(|| bytes.into())
        };
        if bytes.is_some() {
            bytes
        } else {
            premise(PLACE, || {
                format!("loaded texture {texture:#x}: its {prefix_len} original row bytes are not readable")
            });
            None
        }
    } else {
        None
    };
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading { field: false, told: false, objects: 0, ever_object: false, row_prefix, unsent: None, sent: 0 })),
    };
    let mut ops = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if l.memory != 0 && l.size != 0 => {
            // SAFETY: the texture's bytes, which the title's own constructor
            // gave the card as its memory: committed and readable, written
            // by the storage read before the place.
            let bytes = unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) };
            let mips = shape.layout().desc.mips;
            let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false);
            if d.upload.is_some() {
                make_ahead(hosted);
            }
            let layout = shape.layout();
            let slices = if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
            let missing = if d.done.len() == (mips * slices) as usize {
                MissingPieces::default()
            } else {
                missing_pieces(
                    (0..mips).flat_map(|level| (0..slices).map(move |slice| (level, slice))),
                    |p| d.done.contains(p),
                    &d.failures,
                )
            };
            if d.misplaced {
                premise(PLACE, || {
                    format!(
                        "loaded texture {texture:#x}: some pieces are not in its {:#x} bytes \
                         where the layout puts them (size {:#x}): not uploaded",
                        l.size, layout.size
                    )
                });
            }
            report_missing(|| format!("loaded texture {texture:#x}"), &missing, false);
            if let Some(Op::Upload { buffer, piece, copies, .. }) = &d.upload
                && let Some(loading) = record.loaded.as_mut()
            {
                // SAFETY: a live committed upload buffer; GetDesc only reads its capacity.
                let buffer_bytes = unsafe { buffer.GetDesc() }.Width;
                let buffer_id = windows::core::Interface::as_raw(buffer) as usize;
                loading.unsent = Some(Unsent { _audit: UploadHolder::new(buffer_id, buffer_bytes), _buffer: buffer.clone(),
                    _piece: piece.clone(), base: d.base, copies: copies.clone() });
            }
            ops.extend(d.upload);
            ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
            record.shown = Some((0, shape.clone(), hosted.clone()));
        }
        _ => premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        }),
    }
    let (handle, rejected) = with_mips(|m| {
        let (handle, rejected) = insert(m, record);
        if handle == HANDLE {
            return (handle, rejected);
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows { handle: h, .. }) = ops.last_mut()
        {
            *h = handle;
            let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
            crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            queued.append(&mut ops);
        }
        (handle, rejected)
    });
    drop(rejected);
    drop(ops);
    if handle != HANDLE {
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    let unsent = with_mips(|m| {
        let r = record(m, handle).ok()?;
        let l = r.loaded.as_mut()?;
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return None;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle)
    });
    drop(unsent);
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// Refused (said).
    Refused,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`] (also when its texture
/// cannot be made: then it is gone here).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        // The layouts that write: render target, unordered access, depth
        // write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: refused"));
            return Err(AtHandle::Refused);
        };
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
            l.ever_object = true;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            // The object acquired a reference above; discard the raw snapshot
            // before giving an object that the title's lists may write.
            with_mips(|m| {
                if let Ok(r) = record(m, handle)
                    && let Some(l) = r.loaded.as_mut()
                {
                    l.row_prefix = None;
                }
            });
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: refused"));
            object_gone(handle);
            AtHandle::Refused
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    let unsent = with_mips(|m| {
        let r = record(m, handle).ok()?;
        let l = r.loaded.as_mut()?;
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return None;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle)
    });
    drop(unsent);
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// [`placed`]), or one this thread's place is making, which is known only
/// at its end ([`placed_arena_textures`]): the texture is noted for this
/// thread until then. (The fork also counted a texture in a chunk already
/// made final; this layer's final ranges are not told apart by kind, so a
/// texture is counted only when its own thread's place ends.)
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    // Word 0 is the dimension. A buffer is no texture: resources' chunks hold geometry too, and the
    // views of its buffers were counted as broken premises (88,065 times in one run of 19/12, and 137
    // warnings in one player session).
    if desc[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 {
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// Merged sorted intervals for O(log M) chunk containment queries when `chunks.len() > 8`.
fn merge_chunks(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if chunks.len() <= 8 {
        return Vec::new();
    }
    let mut v: Vec<(usize, usize)> = chunks.iter().map(|&(c, n)| (c, c.saturating_add(n))).collect();
    v.sort_unstable();
    let mut w = 0usize;
    for i in 0..v.len() {
        let (a, b) = v[i];
        if w > 0 && a <= v[w - 1].1 {
            v[w - 1].1 = v[w - 1].1.max(b);
        } else {
            v[w] = (a, b);
            w += 1;
        }
    }
    v.truncate(w);
    v
}

/// At the end of a place on this thread ([`placed`], with the place's
/// physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return;
    }
    let sorted = merge_chunks(chunks);
    for (address, view, desc) in notes {
        let at = address as usize;
        let hit = if sorted.is_empty() {
            chunks.iter().any(|&(c, n)| at >= c && at - c < n)
        } else {
            let i = sorted.partition_point(|&(c, _)| c <= at);
            i > 0 && at < sorted[i - 1].1
        };
        if hit {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain recorded the uploads queued ahead of `handle`'s exchange
/// into a list of submission `number` (`crate::host` `mips_queue`): a
/// loaded handle's levels are read on the card once that submission has
/// finished ([`level_image`]), and its upload memory goes then.
pub(crate) fn sent(handle: u64, number: u64) {
    with_mips(|m| {
        let mut pending = false;
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
            && l.sent == 0
        {
            l.sent = number;
            pending = l.unsent.is_some();
        }
        if pending && number != 0 && unsent_reap_on() {
            m.unsent_reap.pending.insert((number, handle));
        }
    });
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory until the submission that carries its upload has
/// finished; after, copied on the card into a read-back buffer by a list of
/// the layer's own on the queue, with a fence of its own, which this thread
/// waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    enum Got {
        Upload {
            audit: Option<UploadHolder>,
            buffer: ID3D12Resource,
            piece: Option<Arc<crate::pool::StagingPiece>>,
            base: *const u8,
            plan: Plan,
            finished: bool,
        },
        Card(Arc<Hosted>, Plan),
    }
    let mut released = None;
    let got = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                premise(kind, || format!("level_image({handle:#x}, {level})"));
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(l) = r.loaded.as_mut() else {
            premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
            return None;
        };
        if l.objects > 0 {
            premise(READ_OBJECT, || {
                format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
            });
            return None;
        }
        let Some((_, shape, hosted)) = r.shown.clone() else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
            return None;
        };
        let Some(mut plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
            return None;
        };
        // The upload has run: the texture holds its levels in its resting
        // state, and the upload memory goes.
        let finished = upload_finished(l.sent, crate::host::submissions().1);
        if finished {
            released = l.unsent.take();
            // The reaper can already have released the upload. If it has
            // not, reuse only a complete, still-owned, read-only image
            // never exposed as a resource object. No new retention.
            if !finished_upload_readable(l.ever_object, hosted.desc().Flags, reader_finished_upload())
                || !released.as_ref().is_some_and(|u| {
                    plan.parts.iter().all(|(sub, _)| u.copies.iter().any(|c| c.0 == *sub))
                })
            {
                return Some(Got::Card(hosted, plan));
            }
        }
        let upload = if finished { &released } else { &l.unsent };
        match upload {
            Some(u) => {
                if let Err(sub) = upload_footprints(&mut plan.parts, &u.copies) {
                    premise(NOT_READ, || {
                        format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                    });
                    return None;
                }
                Some(Got::Upload {
                    audit: u._audit.as_ref().and_then(UploadHolder::reader),
                    buffer: u._buffer.clone(),
                    piece: u._piece.clone(),
                    base: u.base,
                    plan,
                    finished,
                })
            }
            None => {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                None
            }
        }
    });
    drop(released);
    let got = got?;
    let (hosted, plan) = match got {
        Got::Upload { audit, buffer, piece, base, plan, finished } => {
            // SAFETY: the COM owner keeps the mapping alive and the piece
            // keeps the immutable detiled range out of the reusable pool.
            // Neither can disappear during this read, even if the handle
            // is released or its GPU upload finishes on another thread.
            let bytes: Arc<[u8]> = if reader_direct() {
                // SAFETY: the same held upload owns every footprint.
                let bytes = unsafe { tight_shared(base, &plan.parts, plan.rows, plan.row_bytes) };
                reader_saved(2, bytes.len() as u64);
                bytes
            } else {
                // SAFETY: the same held upload owns every footprint for this read.
                unsafe { tight_upload(base, &plan.parts, plan.rows, plan.row_bytes) }.into()
            };
            drop(audit);
            drop(buffer);
            drop(piece);
            add(IMAGES_UPLOAD, 1);
            if finished {
                FINISHED_READER_SAVED[0].fetch_add(1, Relaxed);
                FINISHED_READER_SAVED[1].fetch_add(plan.total, Relaxed);
            }
            return Some(plan.image(bytes));
        }
        Got::Card(hosted, plan) => (hosted, plan),
    };
    enum ReadImage { Padded(Vec<u8>), Shared(Arc<[u8]>) }
    let began = std::time::Instant::now();
    let read = crate::host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| {
            if reader_direct() {
                host.read_now(texture, &plan.parts, plan.total, |base| {
                    // SAFETY: dedicated readback stays mapped and owned,
                    // after the existing fence wait, until this returns.
                    ReadImage::Shared(unsafe { tight_shared(base, &plan.parts, plan.rows, plan.row_bytes) })
                })
            } else {
                host.read_now(texture, &plan.parts, plan.total, |base| {
                    // SAFETY: original full-footprint copy, while mapped.
                    ReadImage::Padded(unsafe { std::slice::from_raw_parts(base, plan.total as usize) }.to_vec())
                })
            }
        });
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    let bytes = match bytes {
        ReadImage::Shared(bytes) => {
            reader_saved(0, plan.total);
            reader_saved(2, bytes.len() as u64);
            bytes
        }
        // SAFETY: the original read-back Vec holds every footprint.
        ReadImage::Padded(bytes) => unsafe { tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) }.into(),
    };
    Some(plan.image(bytes))
}

/// Original placed bytes for the CPU row reader. Return only a prefix within
/// the placement, and never use it after a resource object was exposed.
/// A reader's cloned reference remains valid through handle release.
pub fn placed_row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    with_mips(|m| {
        let r = record(m, handle).ok()?;
        let bytes = r.loaded.as_ref()?.row_prefix.as_ref()?;
        (bytes.len() >= len.min(r.range.size as usize)).then(|| bytes.clone())
    })
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/victory`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`victory_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == victory_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Arc<[u8]>) -> CpuImage {
        CpuImage {
            bytes,
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// Replace read-back footprints with the detiler's actual offsets and
/// pitches in the existing plan, preserving level order.
fn upload_footprints(
    parts: &mut [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    copies: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) -> Result<(), u32> {
    for (sub, footprint) in parts {
        *footprint = copies.iter().find(|c| c.0 == *sub).ok_or(*sub)?.1;
    }
    Ok(())
}

#[test]
fn unsent_image_uses_upload_footprints_in_level_order() {
    let footprint = |offset, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: offset,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: 1, ..Default::default() },
    };
    let mut level = [(2, footprint(0, 2)), (6, footprint(4, 2))];
    let copies = [(6, footprint(0, 3)), (2, footprint(8, 4))];
    upload_footprints(&mut level, &copies).unwrap();
    let mapped = [21, 22, 0, 23, 24, 0, 0, 0, 11, 12, 0, 0, 13, 14];
    // SAFETY: both remapped footprints are within mapped.
    let image = unsafe { tight(mapped.as_ptr(), &level, 2, 2) };
    assert_eq!(image, [11, 12, 13, 14, 21, 22, 23, 24]);
    assert_eq!(upload_footprints(&mut level, &copies[..1]), Err(2));
}

/// Packs unsent rows directly from a write-combined upload mapping, using
/// AVX2 non-temporal streaming loads (`MOVNTDQA`) when 32-byte aligned.
///
/// # Safety
/// `base` holds every footprint in `parts`, the rows are immutable for the
/// duration of the read, and the producer's writes are ordered before this call.
unsafe fn tight_upload(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if row_bytes >= 32
        && std::arch::is_x86_feature_detected!("avx2")
        && parts.iter().all(|(_, f)| {
            (base.wrapping_add(f.Offset as usize) as usize).is_multiple_of(32)
                && f.Footprint.RowPitch.is_multiple_of(32)
        })
    {
        // SAFETY: AVX2 is available and every row starts on a 32-byte boundary.
        return unsafe { tight_upload_avx2(base, parts, rows, row_bytes) };
    }
    // SAFETY: the caller guarantees every footprint is mapped and immutable.
    unsafe { tight(base, parts, rows, row_bytes) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tight_upload_avx2(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    use std::arch::x86_64::{_mm_mfence, _mm256_storeu_si256, _mm256_stream_load_si256};

    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let capacity = parts
        .iter()
        .map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes)
        .sum();
    let mut out = Vec::with_capacity(capacity);

    // SAFETY: MFENCE drains pending write-combined stores before MOVNTDQA reads;
    // every 32-byte streaming load is aligned and within its row, followed by
    // the scalar tail.
    unsafe {
        _mm_mfence();
        for (_, f) in parts {
            let pitch = f.Footprint.RowPitch as usize;
            for row in 0..f.Footprint.Depth as usize * rows {
                let src = base.add(f.Offset as usize + row * pitch);
                let end = row_bytes - row_bytes % 32;
                let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
                for at in (0..end).step_by(32) {
                    _mm256_storeu_si256(
                        dst.add(at).cast(),
                        _mm256_stream_load_si256(src.add(at).cast()),
                    );
                }
                std::ptr::copy_nonoverlapping(src.add(end), dst.add(end), row_bytes - end);
                out.set_len(out.len() + row_bytes);
            }
        }
        _mm_mfence();
    }
    out
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            // SAFETY: the caller's.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), row_bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

/// VICTORY_MIP_READER_DIRECT=1 (off).
fn reader_direct() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIP_READER_DIRECT").is_some_and(|v| v == "1"))
}

/// VICTORY_MIP_READER_FINISHED_UPLOAD=1 (off): use an existing immutable
/// upload rather than issue a synchronous GPU readback. Never keep it
/// past the original fence-based release point.
fn reader_finished_upload() -> bool {
    crate::asked_for!("VICTORY_MIP_READER_FINISHED_UPLOAD")
}

static FINISHED_READER_SAVED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Successful synchronous readbacks avoided, and their padded extents.
pub(crate) fn finished_reader_avoided() -> Option<[u64; 2]> {
    reader_finished_upload().then(|| std::array::from_fn(|i| FINISHED_READER_SAVED[i].load(Relaxed)))
}

fn finished_upload_readable(ever_object: bool, flags: D3D12_RESOURCE_FLAGS, enabled: bool) -> bool {
    let writable = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    enabled && !ever_object && (flags & writable) == D3D12_RESOURCE_FLAG_NONE
}

#[test]
fn finished_upload_requires_immutable_unexposed_texture() {
    assert!(finished_upload_readable(false, D3D12_RESOURCE_FLAG_NONE, true));
    assert!(!finished_upload_readable(true, D3D12_RESOURCE_FLAG_NONE, true));
    assert!(!finished_upload_readable(false, D3D12_RESOURCE_FLAG_NONE, false));
    for flags in [D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS] {
        assert!(!finished_upload_readable(false, flags, true));
    }
}

// Successful calls and exact omitted copy extents, cumulative, in pairs:
// padded readback Vec, tight image Vec, original row-prefix Vec.
// Not OS commitment or resident bytes.
static READER_SAVED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
fn reader_saved(slot: usize, bytes: u64) {
    READER_SAVED[slot].fetch_add(1, Relaxed);
    READER_SAVED[slot + 1].fetch_add(bytes, Relaxed);
}
pub(crate) fn reader_avoided() -> Option<[u64; 6]> {
    reader_direct().then(|| std::array::from_fn(|i| READER_SAVED[i].load(Relaxed)))
}

/// Preserve the original zero initialization and publish only on success.
fn shared_prefix(len: usize, fill: impl FnOnce(&mut [u8]) -> bool) -> Option<Arc<[u8]>> {
    let mut bytes = Arc::<[u8]>::new_uninit_slice(len);
    let unique = Arc::get_mut(&mut bytes).expect("new prefix is unique");
    // SAFETY: initialize every byte before creating a mutable u8 slice.
    unsafe { unique.as_mut_ptr().write_bytes(0, len) };
    // SAFETY: all bytes initialized, no other owner exists.
    let mut bytes = unsafe { bytes.assume_init() };
    fill(Arc::get_mut(&mut bytes).expect("new prefix is unique")).then_some(bytes)
}

/// Copy just the useful rows directly to the final immutable allocation.
/// SAFETY: base holds every footprint, live until return.
unsafe fn tight_shared(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Arc<[u8]> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let len = parts.iter().try_fold(0usize, |n, (_, f)| {
        n.checked_add((f.Footprint.Depth as usize).checked_mul(rows)?.checked_mul(row_bytes)?)
    }).expect("CPU mip image length overflow");
    let mut bytes = Arc::<[u8]>::new_uninit_slice(len);
    let dst = Arc::get_mut(&mut bytes).expect("new CPU image is unique").as_mut_ptr().cast::<u8>();
    let mut at = 0usize;
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            assert!(row_bytes <= len - at);
            // SAFETY: caller's source, exclusive destination, exact extent.
            unsafe {
                std::ptr::copy_nonoverlapping(base.add(f.Offset as usize + row * pitch), dst.add(at), row_bytes);
            }
            at += row_bytes;
        }
    }
    assert_eq!(at, len);
    // SAFETY: each byte was initialized once in the loop above.
    unsafe { bytes.assume_init() }
}

#[test]
fn direct_reader_rows_match_buffered_with_depth_padding_and_offsets() {
    let footprint = |offset, pitch, depth| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: offset,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: depth, ..Default::default() },
    };
    let parts = [(7, footprint(32, 8, 2)), (2, footprint(4, 5, 1))];
    let backing: Vec<u8> = (0..80).map(|i| (i * 3) as u8).collect();
    // SAFETY: all useful rows lie within backing.
    let (old, new) = unsafe {
        (tight(backing.as_ptr(), &parts, 2, 3), tight_shared(backing.as_ptr(), &parts, 2, 3))
    };
    assert_eq!(&*new, &old[..]);
    assert_eq!(new.len(), 18);
    assert_eq!(&new[..3], &backing[32..35]);
    assert_eq!(&new[12..15], &backing[4..7]);
}

#[test]
fn direct_prefix_retains_zero_initialization_and_refuses_failed_reads() {
    let fill = |out: &mut [u8]| {
        assert!(out.iter().all(|&b| b == 0));
        out[..2].copy_from_slice(&[1, 2]);
        true
    };
    assert_eq!(&*shared_prefix(4, fill).unwrap(), &[1, 2, 0, 0]);
    assert!(shared_prefix(4, |out| { out[0] = 9; false }).is_none());
}

/// At the end of a place on this thread ([`placed`], with the place's
/// chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let live: Vec<bool> = with_mips(|m| notes.iter().map(|&(h, ..)| record(m, h).is_ok_and(|r| r.loaded.is_some())).collect());
    let sorted_chunks = merge_chunks(chunks);
    let in_chunks = |at: usize, len: usize| -> bool {
        if sorted_chunks.is_empty() {
            chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n)
        } else {
            let i = sorted_chunks.partition_point(|&(c, _)| c <= at);
            i > 0 && at + len <= sorted_chunks[i - 1].1
        }
    };
    let mut ranges = Vec::with_capacity(notes.len());
    for (&(_, at, len), live) in notes.iter().zip(live) {
        if !crate::pieces::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !in_chunks(at, len) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let noted: usize = merged.iter().map(|&(a, b)| b - a).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(a, b)| {
            let (a, b) = (a.next_multiple_of(SMALL), b / SMALL * SMALL);
            (a < b).then_some((a, b))
        })
        .collect();
    let given: usize = pages.iter().map(|&(a, b)| b - a).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
fn given_up(discarded: u64, reset: u64, refused: u64) {
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// The title placed a resource whose physical chunks are `chunks` (address
/// in window A as its map names it, bytes; none empty): heard from the
/// loader's placement hook (`victory_loader::on_placed`), on the thread
/// whose place constructors ran.
///
/// **The loaded textures' pages.** The place's loaded textures were handed
/// out with their bytes, detiled into upload memory then
/// ([`hand_out_loaded`]), and noted for this thread. Here the 4 KiB pages
/// that lie wholly inside those of this place's chunks ([`placed_pages`])
/// have their content given up to the system with the range left committed
/// ([`give_up`]). Nothing reads such a page after the place: its bytes are
/// textures', whose views and objects are the handles' (a view or an object
/// in a resource's chunk is counted, [`arena_texture`]), and the page holds
/// no buffer's byte. A later hand-out of the range writes it as ever.
pub fn placed(chunks: &[(usize, usize)]) {
    let given = placed_pages(chunks);
    placed_arena_textures(chunks);
    give_up(&given);
}

/// The content of `pages` (title memory, committed; sorted, apart) goes back
/// to the system, the range left committed: `DiscardVirtualMemory`, which
/// takes the pages out of the process's working set at once; where it
/// refuses, `VirtualAlloc` with `MEM_RESET`. What each did is counted
/// ([`given_up`]).
fn give_up(pages: &[(usize, usize)]) {
    use windows_sys::Win32::System::Memory::{DiscardVirtualMemory, MEM_RESET, PAGE_NOACCESS, VirtualAlloc};
    if pages.is_empty() {
        return;
    }
    let (mut discarded, mut reset, mut refused) = (0u64, 0u64, 0u64);
    for &(a, b) in pages {
        let len = b - a;
        // SAFETY: committed pages of a chunk the title just placed that hold
        // only loaded textures' bytes, which are in upload memory now and
        // which nothing reads here again ([`placed`]).
        if unsafe { DiscardVirtualMemory(a as *mut _, len) } == 0 {
            discarded += len as u64;
            continue;
        }
        // SAFETY: as above; the protection is ignored for a reset.
        if unsafe { VirtualAlloc(a as *const _, len, MEM_RESET, PAGE_NOACCESS) }.is_null() {
            refused += len as u64;
        } else {
            reset += len as u64;
        }
    }
    given_up(discarded, reset, refused);
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Frames after a drop when its bytes are taken to be free space of the
/// heaps by the allocator's own count: the slots that showed the texture keep it for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire_resource`).
const GOING_FRAMES: u64 = 3;

const KEPT_REPORT_FRAMES: u64 = 120;
const KEPT_EVICTED_NAMES: usize = 4096;

/// Counts actual store operations while a cache policy is being measured. These are
/// logical cache bytes, not blocks returned to the graphics memory manager.
#[derive(Default)]
struct KeptStats {
    hits_shown: u64,
    hits_kept: u64,
    misses: u64,
    indexed: u64,
    reloads: u64,
    evictions: u64,
    evicted_bytes: u64,
    cap_evictions: u64,
    cap_evicted_bytes: u64,
    drain_evictions: u64,
    drain_evicted_bytes: u64,
    reserve_capped_looks: u64,
    reserve_floor_looks: u64,
    history_resets: u64,
}

/// A texture of the store.
struct Stored {
    hosted: Arc<Hosted>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
#[derive(Default)]
struct Store {
    by_name: HashMap<Name, Stored>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// Bytes dropped that the system may count still: submissions started
    /// and the frame at the drop, the bytes.
    going: VecDeque<(u64, u64, u64)>,
    /// Logical bytes in the retirement FIFO when its cached accounting is on.
    going_bytes: u64,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: Option<u64>,
    /// The last frame that attempted additional over-budget eviction.
    drained_at: Option<u64>,
    /// Maximum idle mip bytes at the last budget query (opt-in only).
    limit: u64,
    stats: KeptStats,
    /// Keys expelled by the store; bounded to avoid unbounded tracing RAM.
    evicted_names: HashSet<Name>,
    reported_at: Option<u64>,
}

impl Store {
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            if kept_stats_on() {
                self.note_miss();
            }
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            if kept_stats_on() {
                self.note_miss();
            }
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            if kept_stats_on() {
                self.note_miss();
            }
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(FROM_KEPT, 1);
            if kept_stats_on() {
                self.stats.hits_kept += 1;
            }
        } else {
            add(FROM_SHOWN, 1);
            if kept_stats_on() {
                self.stats.hits_shown += 1;
            }
        }
        s.users += 1;
        Some((s.hosted.clone(), s.hashes.clone()))
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<Hosted>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(SUPERSEDED, 1);
        }
        self.by_name.insert(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes });
        if kept_stats_on() {
            self.note_indexed(name);
        }
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    /// Drops kept textures, least recently kept first, until the host
    /// textures' heaps have the free space the card's budget asks for
    /// (module comment, "The limit"; the bytes dropped whose textures may
    /// not have gone yet count as free). With no budget reported, nothing
    /// is kept. The budget is queried once a frame; the opt-in ceiling
    /// is enforced at every keep, including subsequent keeps in that frame.
    fn trim(&mut self) {
        if self.kept.is_empty() {
            // Retire accounting even without idle textures, without consuming
            // this frame's first actual card-budget query.
            if going_fifo_on() && !self.going.is_empty() {
                self.prune_going(crate::host::submissions().1, crate::frame::current());
            }
            return;
        }
        let frame = crate::frame::current();
        let capped = kept_cap_on();
        if self.looked == Some(frame) {
            if capped {
                self.trim_to_limit(frame);
            }
            self.drain_overbudget(frame, crate::cardmem::figures, None);
            return;
        }
        self.looked = Some(frame);
        let Some(f) = crate::cardmem::figures() else {
            premise(KEPT_NO_BUDGET, || "the system reports no budget for the card's memory: nothing is kept".into());
            self.limit = 0;
            while self.drop_oldest(frame).is_some() {}
            return;
        };
        if capped {
            self.limit = kept_limit(f.target(), kept_cap_override());
            self.trim_to_limit(frame);
        }
        let finished = crate::host::submissions().1;
        let mut going = if going_fifo_on() {
            self.prune_going(finished, frame);
            self.going_bytes
        } else {
            self.going.retain(|&(started, at, _)| finished < started || frame < at + GOING_FRAMES);
            self.going.iter().map(|g| g.2).sum()
        };
        let uncapped = reserve_ask(f, false);
        let asked = reserve_ask(f, crate::asked_for!("VICTORY_MIPS_TRIM_CAP"));
        if asked < uncapped {
            self.stats.reserve_capped_looks += 1;
        }
        if asked == 0 {
            self.drain_overbudget(frame, || Some(f), Some(going));
            return;
        }
        let [heaps, taken] = crate::texheap::bytes();
        let mut free = heaps.saturating_sub(taken).saturating_add(going);
        let goal = reserve_goal(f, free, self.kept_bytes, asked,
            capped.then_some(self.limit), crate::asked_for!("VICTORY_MIPS_TRIM_FLOOR"));
        if goal < asked {
            self.stats.reserve_floor_looks += 1;
        }
        while free < goal {
            let Some(bytes) = self.drop_oldest(frame) else { break };
            free = free.saturating_add(bytes);
            going = going.saturating_add(bytes);
        }
        self.drain_overbudget(frame, || Some(f), Some(going));
    }

    /// Additional eviction is attempted at most once per frame, after the
    /// ordinary reserve policy. Already retired logical bytes count against
    /// the request; a free texture slice alone does not return a heap to DXGI.
    fn drain_overbudget(&mut self, frame: u64, figures: impl FnOnce() -> Option<crate::cardmem::Figures>, going: Option<u64>) {
        if self.kept.is_empty() || self.drained_at == Some(frame) || !crate::asked_for!("VICTORY_MIPS_OVERBUDGET_DRAIN") {
            return;
        }
        let Some(f) = figures() else { return };
        self.drained_at = Some(frame);
        if f.budget == 0 || f.used <= f.budget {
            return;
        }
        let going = going.unwrap_or_else(|| {
            if going_fifo_on() { self.going_bytes } else { self.going.iter().map(|g| g.2).sum() }
        });
        let mut remaining = drain_bytes(f, going);
        while remaining > 0 {
            let Some(bytes) = self.drop_oldest(frame) else { break };
            self.stats.drain_evictions += 1;
            self.stats.drain_evicted_bytes += bytes;
            remaining = remaining.saturating_sub(bytes);
        }
    }

    fn trim_to_limit(&mut self, frame: u64) {
        let limit = self.limit;
        trim_kept_to(self, limit, |store| store.kept_bytes, |store| {
            let bytes = store.drop_oldest(frame)?;
            if kept_cap_on() {
                store.stats.cap_evictions += 1;
                store.stats.cap_evicted_bytes += bytes;
            }
            Some(bytes)
        });
    }

    /// Both serial and frame are sampled under MIPS's mutex; they only
    /// increase. The first unfinished or still lingering drop therefore
    /// prevents every following drop from expiring. This is accounting only.
    fn prune_going(&mut self, finished: u64, frame: u64) {
        while let Some(&(started, at, bytes)) = self.going.front() {
            if finished < started || frame < at.saturating_add(GOING_FRAMES) {
                break;
            }
            let _ = self.going.pop_front();
            self.going_bytes -= bytes;
        }
    }

    /// The least recently kept texture leaves the store (counted): its
    /// bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64) -> Option<u64> {
        let (_, name) = self.kept.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        self.going.push_back((crate::host::submissions().0, frame, s.bytes));
        if going_fifo_on() {
            self.going_bytes += s.bytes;
        }
        if kept_stats_on() {
            self.note_evicted(name, s.bytes);
        }
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED, 1);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED_BYTES, s.bytes);
        Some(s.bytes)
    }

    fn note_miss(&mut self) {
        self.stats.misses += 1;
    }

    fn note_evicted(&mut self, name: Name, bytes: u64) {
        self.stats.evictions += 1;
        self.stats.evicted_bytes += bytes;
        // Exact reload recognition within the bounded window. A reset loses
        // history, never invents a reload or changes the resource lifetime.
        if self.evicted_names.len() == KEPT_EVICTED_NAMES && !self.evicted_names.contains(&name) {
            self.evicted_names.clear();
            self.stats.history_resets += 1;
        }
        self.evicted_names.insert(name);
    }

    fn note_indexed(&mut self, name: Name) {
        self.stats.indexed += 1;
        if self.evicted_names.remove(&name) {
            self.stats.reloads += 1;
        }
    }

    fn take_report(&mut self, frame: u64) -> Option<(KeptStats, u64, u64, usize, usize, u64)> {
        let since = self.reported_at.unwrap_or(0);
        let elapsed = frame.saturating_sub(since);
        if elapsed < KEPT_REPORT_FRAMES {
            return None;
        }
        self.reported_at = Some(frame);
        Some((
            std::mem::take(&mut self.stats),
            elapsed,
            self.kept_bytes,
            self.kept.len(),
            self.evicted_names.len(),
            self.limit,
        ))
    }
}

/// `VICTORY_MIPS_GOING_FIFO=1` (off, read once): cache the logical bytes of
/// dropped idle mip textures and prune the monotonic finished prefix. The
/// existing retirement fences, linger and budget policy are unchanged.
fn going_fifo_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_MIPS_GOING_FIFO").is_some_and(|v| v == "1");
        crate::flight::read("VICTORY_MIPS_GOING_FIFO", if on { "on" } else { "off" });
        on
    })
}

/// `VICTORY_MIPS_KEPT_CAP=1`: bound idle mip textures independently of the
/// card's existing free-heap policy. Off by default; the policy still runs.
fn kept_cap_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIPS_KEPT_CAP").is_some_and(|v| v == "1"))
}

/// Keep the same counters on both sides of a live drain experiment.
fn kept_stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "ab")]
        if crate::ab::bit("VICTORY_MIPS_OVERBUDGET_DRAIN").is_some()
            || crate::ab::bit("VICTORY_MIPS_TRIM_CAP").is_some()
            || crate::ab::bit("VICTORY_MIPS_TRIM_FLOOR").is_some()
        {
            return true;
        }
        kept_cap_on() || crate::asked_for!("VICTORY_MIPS_OVERBUDGET_DRAIN")
            || crate::asked_for!("VICTORY_MIPS_TRIM_CAP") || crate::asked_for!("VICTORY_MIPS_TRIM_FLOOR")
    })
}

/// `VICTORY_KEPT_MIPS_MB=<n>` overrides the target-based ceiling, only
/// when `VICTORY_MIPS_KEPT_CAP=1`. Zero keeps no idle textures. The existing
/// card pressure policy still applies, and no reported budget keeps none.
fn kept_cap_override() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| parse_kept_cap(std::env::var("VICTORY_KEPT_MIPS_MB").ok().as_deref()))
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    Some(mb.min(1 << 20) << 20)
}

fn kept_limit(target: u64, cap: Option<u64>) -> u64 {
    cap.unwrap_or_else(|| (target / 24).clamp(128 << 20, 512 << 20))
}

/// VICTORY_MIPS_TRIM_CAP=1 (off): adapt LARP #4834's bounded reserve
/// request. Near the target, other pools may consume the margin without
/// idle mip eviction returning any whole heap. Do not repeatedly ask
/// for more than the reserve. Unlike upstream, retain the existing full
/// request whenever the card is actually over budget or its budget is zero.
fn reserve_ask(f: crate::cardmem::Figures, cap: bool) -> u64 {
    let asked = f.used.saturating_add(f.reserve()).saturating_sub(f.target());
    if cap && f.budget != 0 && f.used <= f.budget { asked.min(f.reserve()) } else { asked }
}

/// VICTORY_MIPS_TRIM_FLOOR=1 (off): adapt the second part of LARP #4834.
/// If the requested free space cannot be reached even by emptying the
/// idle cache, trim to a bounded floor instead. Requires the independent
/// kept-byte ceiling; never weakens eviction above the actual card budget.
/// This changes only retention of exact cached textures, not their pixels,
/// visibility, retirement or transfer correctness on subsequent misses.
fn reserve_goal(f: crate::cardmem::Figures, free: u64, kept: u64, asked: u64, limit: Option<u64>, floor: bool) -> u64 {
    if !floor || f.budget == 0 || f.used > f.budget || free.saturating_add(kept) >= asked {
        return asked;
    }
    let Some(limit) = limit else { return asked };
    if limit == 0 { return asked; }
    asked.min(f.reserve()).saturating_sub(limit).max(crate::texheap::BLOCK).min(asked)
}

/// VICTORY_MIPS_OVERBUDGET_DRAIN=1 (off, live with A/B): request additional
/// idle eviction only for excess beyond the known budget and pending drops,
/// limited to the existing reserve per frame (plus the last whole texture).
fn drain_bytes(f: crate::cardmem::Figures, going: u64) -> u64 {
    if f.budget == 0 { return 0; }
    f.used.saturating_sub(f.budget).saturating_sub(going).min(f.reserve())
}

/// Drop only entries selected by the store's idle LRU. The callback does the
/// actual retirement and keeps its existing submission/linger accounting.
fn trim_kept_to<T>(
    store: &mut T,
    limit: u64,
    bytes: impl Fn(&T) -> u64,
    mut drop_oldest: impl FnMut(&mut T) -> Option<u64>,
) {
    while (limit == 0 || bytes(store) > limit) && drop_oldest(store).is_some() {}
}

/// The store's look at the card's memory once a submission
/// (`crate::host` `mips_queue`).
pub(crate) fn submission() {
    static TRIMMED: AtomicU64 = AtomicU64::new(0);
    let trim_once = crate::asked_for!("VICTORY_MIPS_TRIM_ONCE");
    if !unsent_reap_on() {
        if trim_once {
            if TRIMMED.load(Relaxed) <= crate::frame::current() {
                trim_submission(&MIPS, &TRIMMED, crate::frame::current, Store::trim);
            }
        } else {
            with_mips(|m| m.store.trim());
        }
        unsent_audit_line(0, 0, 0);
        return;
    }
    let finished = crate::host::submissions().1;
    let (released, pending, total, stale) = with_mips(|m| {
        if trim_once {
            trim_store_once(&mut m.store, &TRIMMED, crate::frame::current(), Store::trim);
        } else {
            m.store.trim();
        }
        let released = m.unsent_reap.scan(&mut m.slots, finished);
        (released, m.unsent_reap.pending.len(), m.unsent_reap.released_total, m.unsent_reap.stale_total)
    });
    // Do not call the driver's final COM Release under the MIPS mutex.
    // The normal host retirement retains each clone behind its own fence.
    for Unsent { _audit, _buffer, _piece, .. } in released {
        drop(_audit);
        crate::host::retire_resource(_buffer);
        drop(_piece);
    }
    unsent_audit_line(pending, total, stale);
}

/// `VICTORY_MIPS_TRIM_ONCE=1` (off, live with A/B): avoid repeated submission-side store
/// locks in one title frame. Release still trims on every keep; the rolling
/// upload reaper must retain its per-submission visits.
fn trim_submission(
    mips: &Mutex<Option<Mips>>,
    trimmed: &AtomicU64,
    frame: impl FnOnce() -> u64,
    trim: impl FnOnce(&mut Store),
) {
    let mut mips = mips.lock().unwrap_or_else(|e| e.into_inner());
    trim_store_once(&mut mips.get_or_insert_with(Mips::default).store, trimmed, frame(), trim);
}

// Both submission paths share the same once-per-frame policy under the store lock.
fn trim_store_once(store: &mut Store, trimmed: &AtomicU64, frame: u64, trim: impl FnOnce(&mut Store)) {
    let checked = frame.saturating_add(1);
    if trimmed.load(Relaxed) < checked {
        trim(store);
        trimmed.store(checked, Relaxed);
    }
}

/// `VICTORY_MIPS_UNSENT_REAP=1` (off by default): every mip submission
/// examines at most 1024 eligible, generation-tagged sent handles and retires their upload references
/// only after `host::submissions().1 >= sent`. Pooled mip uploads also
/// enable this sweep so long-lived CPU holders do not pin pool blocks.
/// The CPU reader uses that same condition under the handles' lock; no
/// GPU fence is shortened.
fn unsent_reap_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIPS_UNSENT_REAP").is_some_and(|v| v == "1")
        || crate::texevents::mip_staging_on())
}

/// Diagnostics builds with `VICTORY_MIPS_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_MIPS_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

/// The premises ([`premise`], module comment).
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const EARLY_VIEW: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const KEPT_UNNAMED: usize = 7;
const KEPT_OTHER_DESC: usize = 8;
const KEPT_READ: usize = 9;
const KEPT_DIFFERENT: usize = 10;
const KEPT_NO_BUDGET: usize = 11;
const OTHER_KIND: usize = 12;
const LAYOUT: usize = 13;
const MAPPED: usize = 14;
const ARENA: usize = 15;
const READ_OBJECT: usize = 16;
const NOT_READ: usize = 17;
const NOT_GIVEN: usize = 18;
const UPLOAD_UNAVAILABLE: usize = 19;
const DETILE_FAILED: usize = 20;
const RELEASE_PENDING: usize = 21;
const FAILED_BUFFER: usize = 22;
const MISSING_AFTER_FAILED_BUFFER: usize = 23;
const INCOMPLETE_PREDECESSOR: usize = 24;
const PREMISES: usize = 25;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a view requested a finer mip range while its change was pending (resident clamp)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (VICTORY_MIPS_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "whole mip pieces not uploaded because upload memory was unavailable",
    "whole mip pieces not uploaded because detiling failed",
    "a handle released with buffers still to land or detile",
    "a transient buffer received a failed or cancelled storage request",
    "uncovered pieces in a change that had a failed buffer (downstream of failed requests)",
    "a change cannot retain levels from an incomplete predecessor",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A lifecycle observation or a premise found wrong: counted, said once
/// per kind (with `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            premise = PREMISE_NAMES[kind],
            supported_early_view = kind == EARLY_VIEW,
            what = what(),
            id = "E-GPU-MIPS-PREMISE",
            "mip handles: a premise is wrong (said once a kind; counted in the line \"mip handles: premises\")"
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const NO_UPLOAD: usize = 14;
const NOT_DETILED: usize = 15;
const FROM_SHOWN: usize = 16;
const FROM_KEPT: usize = 17;
const NOT_FOUND: usize = 18;
const READS_SAVED: usize = 19;
const READ_BYTES_SAVED: usize = 20;
const KEPT_ENTERED: usize = 21;
const DROPPED: usize = 22;
const DROPPED_BYTES: usize = 23;
const SUPERSEDED: usize = 24;
const NOT_INDEXED: usize = 25;
const CHECK_COMPARED: usize = 26;
const CHECK_DIFFERENT: usize = 27;
const CHECK_UNCOMPARED: usize = 28;
const OBJECTS_ASKED: usize = 29;
const LOADED_HANDED: usize = 30;
const LOADED_RELEASED: usize = 31;
const LOADED_BYTES: usize = 32;
const UNNAMED: usize = 33;
const OBJECTS_MADE: usize = 34;
const IMAGES_UPLOAD: usize = 35;
const IMAGES_CARD: usize = 36;
const WAIT_US: usize = 37;
const DISCARDED_BYTES: usize = 38;
const RESET_BYTES: usize = 39;
const SHARED_BYTES: usize = 40;
const OUTSIDE_ARENA: usize = 41;
const OUTSIDE_BYTES: usize = 42;
const NOTES_UNUSED: usize = 43;
const COUNTS: usize = 44;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The drain made `n` slots showing a handle again (`crate::host` `mips_queue`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame; in every build the
/// premises found wrong since the start, when one of the counts moved since
/// the line last said them.
pub(crate) fn line(frames: f64) {
    crate::texevents::mip_pool_line();
    if mip0_single_detile() {
        let slices = MIP0_DETILE_SAVED[0].load(Relaxed);
        let bytes = MIP0_DETILE_SAVED[1].load(Relaxed);
        tracing::info!(slices, bytes,
            "mip0 single detile (cumulative successful slices; active bytes of one avoided detile, not avoided upload traffic)");
    }
    if kept_stats_on() {
        let report = with_mips(|m| m.store.take_report(crate::frame::current()));
        if let Some((stats, sampled_frames, kept_bytes, kept_textures, history_names, cap_bytes)) = report {
            let [pool_heaps, pool_taken] = crate::texheap::bytes();
            tracing::info!(
                sampled_frames,
                kept_bytes,
                kept_textures,
                cap_bytes,
                hits_kept = stats.hits_kept,
                hits_shown = stats.hits_shown,
                misses = stats.misses,
                indexed = stats.indexed,
                reloads_after_known_eviction = stats.reloads,
                evictions = stats.evictions,
                evicted_bytes = stats.evicted_bytes,
                cap_evictions = stats.cap_evictions,
                cap_evicted_bytes = stats.cap_evicted_bytes,
                drain_evictions = stats.drain_evictions,
                drain_evicted_bytes = stats.drain_evicted_bytes,
                reserve_capped_looks = stats.reserve_capped_looks,
                reserve_floor_looks = stats.reserve_floor_looks,
                history_names,
                history_resets = stats.history_resets,
                pool_heap_bytes = pool_heaps,
                pool_taken_bytes = pool_taken,
                "mip cache cap: logical idle bytes and pool occupancy; eviction does not prove GPU blocks returned to OS"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes; the \
                 registry: {}",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
                crate::texevents::line(),
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); \
                 detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload \
                 memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB \
                 (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena \
                 {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = {
                    let [heaps, taken] = crate::texheap::bytes();
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                };
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    // Said again when another kind is wrong or the counts have doubled since the line was
    // last said (they only rise). At any move of a count it was a warning a second.
    static SAID: AtomicU64 = AtomicU64::new(0);
    static SAID_KINDS: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    let kinds = wrong.iter().enumerate().fold(0u64, |m, (i, &n)| m | u64::from(n > 0) << i);
    if premises_due(sum, kinds, SAID.load(Relaxed), SAID_KINDS.load(Relaxed)) {
        SAID.store(sum, Relaxed);
        SAID_KINDS.store(kinds, Relaxed);
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!(
            premises = all.join("; "),
            id = "E-GPU-MIPS-PREMISES",
            "mip handles: premises found wrong since the start (said at a new kind and at each doubling)"
        );
    }
}

/// Whether the line of wrong premises is said: `sum` wrong of the `kinds` (a bit a kind) now,
/// against what was last said.
fn premises_due(sum: u64, kinds: u64, said: u64, said_kinds: u64) -> bool {
    kinds & !said_kinds != 0 || (sum > said && sum >= said.saturating_mul(2))
}

#[cfg(test)]
#[test]
fn the_premises_line_is_said_at_a_new_kind_and_at_a_doubling() {
    assert!(!premises_due(0, 0, 0, 0));
    assert!(premises_due(2, 1, 0, 0));
    assert!(!premises_due(3, 1, 2, 1));
    assert!(premises_due(4, 1, 2, 1));
    assert!(premises_due(3, 3, 2, 1));
}

#[cfg(test)]
mod missing_piece_tests {
    use super::{missing_pieces, MissingPieces, PieceFailures};
    use std::collections::BTreeSet;

    #[test]
    fn failed_first_change_never_publishes_its_unuploaded_levels() {
        use super::*;
        let mut key = [0; 14];
        key[0] = 3;
        key[4] = 64;
        key[6] = 64;
        key[7] = 1 | (3 << 16);
        key[8] = 26;
        key[9] = 1;
        key[11] = 1;
        let shape = crate::texevents::handle_shape(&key, 0).unwrap();
        let hosted = Hosted::test_described(&shape).unwrap();
        let mut record = Record {
            range: Range { kind: Kind::InPlace, texinfo: 0, class: 0, desc: key, first: 0, size: 0,
                cpu_read: false, shifted: false, content: None },
            key, shown: None, shown_name: None, shown_whole: false, shown_hashes: None,
            target: 0, changes: VecDeque::new(), next_change: 1,
            cpu_slices: BTreeMap::new(), cpu_image: None, loaded: None,
        };
        let change = || Change { id: 0, first: 0, new: (0, 3), shape: Some(shape.clone()), hosted: Some(hosted.clone()),
            open: 0, issued: true, done: PieceMasks::from_pieces([(2, 0)]), failures: PieceFailures::default(),
            read_failed: true, name: None, found: false, found_hashes: None, hashes: Hashes::new() };
        let mut store = Store::default();
        complete(&mut store, HANDLE, &mut record, change());
        assert!(record.shown.is_none());
        assert!(!record.shown_whole);
        // A failed growth must also preserve an already complete coarse
        // range rather than expose the finer, unuploaded subresources.
        let old_shape = crate::texevents::handle_shape(&key, 2).unwrap();
        let old = Hosted::test_described(&old_shape).unwrap();
        record.shown = Some((2, old_shape, old.clone()));
        record.shown_whole = true;
        complete(&mut store, HANDLE, &mut record, change());
        assert!(record.shown.as_ref().is_some_and(|(first, _, h)| *first == 2 && Arc::ptr_eq(h, &old)));
        assert!(record.shown_whole);
    }

    #[test]
    fn allocation_refusal_does_not_hide_uncovered_or_failed_detiling() {
        let mut failures = PieceFailures::default();
        failures.upload.extend([(0, 0), (1, 0), (2, 0)]);
        failures.detile.insert((2, 0));
        let mut done = BTreeSet::from([(0, 0)]);
        let expected = || (0..4).map(|level| (level, 0));
        let missing = missing_pieces(expected(), |p| done.contains(p), &failures);
        assert_eq!(missing, MissingPieces { uncovered: 1, upload: 1, detile: 1 });
        assert_eq!(missing.count(), 3);

        // Another complete read can supply a piece whose previous attempt failed.
        done.extend([(1, 0), (2, 0), (3, 0)]);
        assert_eq!(missing_pieces(expected(), |p| done.contains(p), &failures).count(), 0);
    }
}

#[cfg(test)]
mod slice_layout_tests {
    use super::slice_layout;
    use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};

    #[test]
    fn slice_groups_keep_old_order_and_every_placed_footprint() {
        use std::collections::BTreeSet;
        use windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT;
        for slices in [1u32, 2, 6, 17] {
            for levels in [1u32, 2, 7] {
                for sparse in [false, true] {
                    let mut parts: Vec<super::UploadPart> = Vec::new();
                    for level in 0..levels {
                        for slice in 0..slices {
                            if sparse && (level + slice) % 3 == 0 { continue; }
                            let f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: parts.len() as u64 * 512,
                                ..Default::default()
                            };
                            parts.push((level, slice, slice * levels + level, f, 7 + level, 16 + u64::from(slice)));
                        }
                    }
                    let fields = |p: &super::UploadPart| (p.0, p.1, p.2, p.3.Offset, p.4, p.5);
                    let old: Vec<Vec<_>> = parts.iter().map(|p| p.1).collect::<BTreeSet<_>>().into_iter()
                        .map(|slice| parts.iter().filter(|p| p.1 == slice).map(fields).collect()).collect();
                    let actual: Vec<Vec<_>> = super::mip_slice_parts(&mut parts)
                        .map(|group| group.iter().map(fields).collect()).collect();
                    assert_eq!(actual, old);
                }
            }
        }
    }

    #[test]
    fn single_mip0_detile_matches_both_old_outputs_and_preserves_other_mips() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_SUBRESOURCE_FOOTPRINT};
        // Odd dimensions and BC-like blocks exercise the tail/edge rows.
        // Two array slices exercise the original and relocated layouts.
        for (width, height, elem, block, swizzle) in [
            (65, 37, 4, 1, Swizzle::SW_4KB_S),
            (7, 5, 4, 1, Swizzle::LINEAR),
            (67, 35, 8, 4, Swizzle::SW_4KB_S),
        ] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex2d, width, height, depth: 2,
                mips: 2, element_bytes: elem, block, samples: 1, swizzle,
            }).unwrap();
            let mut tiled = vec![0; layout.size as usize];
            let pieces = [(0,0),(1,0),(0,1),(1,1)];
            let m = &layout.mips[0];
            let row = (m.width * elem) as usize;
            let n = row * m.height as usize;
            let pitch = row.next_multiple_of(256) + 256;
            let f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 512,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch as u32, Depth: 1, ..Default::default() },
            };
            let m1 = &layout.mips[1];
            let row1 = (m1.width * elem) as usize;
            let n1 = row1 * m1.height as usize;
            let pitch1 = row1.next_multiple_of(256);
            let f1 = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: (f.Offset as usize + pitch * m.height as usize).next_multiple_of(512) as u64,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch1 as u32, Depth: 1, ..Default::default() },
            };
            let end0 = f.Offset as usize + pitch * m.height as usize;
            let total = f1.Offset as usize + pitch1 * m1.height as usize + 16;
            for slice in 0..2 {
                let expected: Vec<u8> = (0..n).map(|i| (i.wrapping_mul(13) + 37 * slice as usize) as u8).collect();
                layout.tile(&mut tiled, 0, slice, &expected, row, n).unwrap();
                let other: Vec<u8> = (0..n1).map(|i| (i.wrapping_mul(7) + 53 * slice as usize) as u8).collect();
                layout.tile(&mut tiled, 1, slice, &other, row1, n1).unwrap();
                for whole in [true, false] {
                    let offset = if whole { 0 } else { u64::from(slice) * layout.slice_size };
                    let len = if whole { layout.size } else { layout.slice_size };
                    let (r, index) = slice_layout(&layout, whole, slice, offset, len, &pieces, 0);
                    let src = &tiled[offset as usize..(offset + len) as usize];
                    let part0 = crate::texture::Part { mip: 0, slice: index, footprint: f, rows: m.height };
                    let part1 = crate::texture::Part { mip: 1, slice: index, footprint: f1, rows: m1.height };
                    let mut old = vec![0xa5; total];
                    let mut candidate = old.clone();
                    let mut cpu = vec![0; n];
                    assert!(crate::texture::detile_into(&r, src, old.as_mut_ptr(), [part0, part1]));
                    r.detile(src, 0, index, &mut cpu, row, n).unwrap();
                    let actual = super::shared_mip0_image(&r, src, index, &f, m.height, row as u64,
                        &mut candidate[f.Offset as usize..end0]).unwrap();
                    assert!(crate::texture::detile_into(&r, src, candidate.as_mut_ptr(), [part1]));
                    assert_eq!(actual, cpu);
                    assert_eq!(actual, expected);
                    assert_eq!(candidate, old); // includes dirty padding, offsets, and level 1
                    assert_eq!(candidate[f.Offset as usize + row], 0xa5);
                }
            }
        }
    }

    #[test]
    fn single_mip0_detile_refuses_depth_format_extent_and_failed_source_without_writing() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_SUBRESOURCE_FOOTPRINT};
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width: 7, height: 5, depth: 1,
            mips: 1, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
        }).unwrap();
        let m = &layout.mips[0];
        let row = u64::from(m.width) * 4;
        let f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: 256, Depth: 1, ..Default::default() },
            ..Default::default()
        };
        let mut dst = vec![0xa5; 256 * m.height as usize];
        let src = vec![0; layout.size as usize];
        let mut deep = f;
        deep.Footprint.Depth = 2;
        let mut narrow = f;
        narrow.Footprint.RowPitch = 4;
        assert!(super::shared_mip0_image(&layout, &src, 0, &deep, m.height, row, &mut dst).is_none());
        assert!(super::shared_mip0_image(&layout, &src, 0, &narrow, m.height, row, &mut dst).is_none());
        assert!(super::shared_mip0_image(&layout, &src, 0, &f, m.height, row + 1, &mut dst).is_none());
        assert!(super::shared_mip0_image(&layout, &src, 0, &f, m.height, row, &mut dst[..1]).is_none());
        assert!(super::shared_mip0_image(&layout, &[], 0, &f, m.height, row, &mut dst).is_none());
        assert!(super::shared_mip0_image(&layout, &src, 1, &f, m.height, row, &mut dst).is_none());
        assert!(dst.iter().all(|&b| b == 0xa5));
        let volume = Layout::new(&Desc {
            dimension: Dimension::Tex3d, width: 8, height: 8, depth: 2,
            mips: 1, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
        }).unwrap();
        let vm = &volume.mips[0];
        assert!(super::shared_mip0_image(&volume, &vec![0; volume.size as usize], 0,
            &deep, vm.height, u64::from(vm.width) * 4, &mut dst).is_none());
        assert!(dst.iter().all(|&b| b == 0xa5));
    }

    #[test]
    fn covered_mip_rows_ignore_dirty_padding_in_every_consumer() {
        use windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT;
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width: 64, height: 64, depth: 2,
            mips: 2, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::SW_4KB_S,
        }).unwrap();
        let mut tiled = vec![0; layout.size as usize];
        let m = &layout.mips[1];
        let row_bytes = (m.width * layout.desc.element_bytes) as usize;
        let rows = m.height;
        let len = row_bytes * rows as usize;
        let pieces = [(4, 0), (4, 1)];
        let f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 512,
            Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                RowPitch: 256,
                Depth: 1,
                ..Default::default()
            },
        };
        assert!(super::mip_rows_covered(&layout, 1, &f, rows, row_bytes as u64));
        assert!(!super::mip_rows_covered(&layout, 1, &f, rows + 1, row_bytes as u64));
        assert!(!super::mip_rows_covered(&layout, 1, &f, rows, row_bytes as u64 + 1));
        assert!(!super::mip_rows_covered(&layout, 99, &f, rows, row_bytes as u64));
        let mut mismatch = f;
        mismatch.Footprint.Depth = 2;
        assert!(!super::mip_rows_covered(&layout, 1, &mismatch, rows, row_bytes as u64));
        mismatch = f;
        mismatch.Footprint.RowPitch = row_bytes as u32 - 1;
        assert!(!super::mip_rows_covered(&layout, 1, &mismatch, rows, row_bytes as u64));
        for slice in 0..2 {
            let image: Vec<u8> = (0..len).map(|i| (i + slice as usize * 17) as u8).collect();
            layout.tile(&mut tiled, 1, slice, &image, row_bytes, len).unwrap();
            let offset = u64::from(slice) * layout.slice_size;
            for whole in [true, false] {
                let (r, index) = slice_layout(&layout, whole, slice, offset, layout.slice_size, &pieces, 3);
                let src = if whole { &tiled[..] } else { &tiled[offset as usize..(offset + layout.slice_size) as usize] };
                let part = crate::texture::Part { mip: 1, slice: index, footprint: f, rows };
                let size = f.Offset as usize + f.Footprint.RowPitch as usize * rows as usize;
                let mut zero = vec![0u8; size];
                let mut dirty = vec![0xa5u8; size];
                assert!(crate::texture::detile_into(&r, src, zero.as_mut_ptr(), [part]));
                assert!(crate::texture::detile_into(&r, src, dirty.as_mut_ptr(), [part]));
                let copies = [(0, f)];
                // SAFETY: both full pitched allocations include the offset.
                unsafe {
                    assert_eq!(super::tight(zero.as_ptr(), &copies, rows, row_bytes as u32), image);
                    assert_eq!(super::tight(dirty.as_ptr(), &copies, rows, row_bytes as u32), image);
                    assert_eq!(super::piece_hash(zero.as_ptr(), &f, rows, row_bytes as u64), super::piece_hash(dirty.as_ptr(), &f, rows, row_bytes as u64));
                }
                assert_eq!(dirty[0], 0xa5);
                assert_eq!(dirty[f.Offset as usize + row_bytes], 0xa5);
                assert_eq!(zero[f.Offset as usize + row_bytes], 0);
            }
        }
    }

    #[test]
    fn whole_array_and_partial_slice_detile_the_same_bytes() {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 64,
            height: 64,
            depth: 2,
            mips: 2,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        }).unwrap();
        let mut tiled = vec![0; layout.size as usize];
        let pitch = 32 * 4;
        let len = pitch * 32;
        let pieces = [(4, 0), (4, 1)];
        for slice in 0..2 {
            let pixels: Vec<u8> = (0..len).map(|i| (i + 17 * slice as usize) as u8).collect();
            layout.tile(&mut tiled, 1, slice, &pixels, pitch, len).unwrap();
        }
        for slice in 0..2 {
            let (whole, index) = slice_layout(&layout, true, slice, 0, layout.size, &pieces, 3);
            assert!(std::ptr::eq(whole.as_ref(), &layout));
            assert_eq!(index, slice);
            let mut full_image = vec![0; len];
            whole.detile(&tiled, 1, index, &mut full_image, pitch, len).unwrap();

            let offset = u64::from(slice) * layout.slice_size;
            let (partial, index) = slice_layout(&layout, false, slice, offset, layout.slice_size, &pieces, 3);
            assert!(!std::ptr::eq(partial.as_ref(), &layout));
            assert_eq!(index, 0);
            let mut partial_image = vec![0; len];
            partial.detile(&tiled[offset as usize..(offset + layout.slice_size) as usize], 1, index, &mut partial_image, pitch, len).unwrap();
            let expected: Vec<u8> = (0..len).map(|i| (i + 17 * slice as usize) as u8).collect();
            assert_eq!(full_image, expected);
            assert_eq!(partial_image, expected);
        }
    }
}

#[cfg(test)]
mod kept_cap_tests {
    use super::{kept_limit, parse_kept_cap, trim_kept_to, Name, Store, KEPT_EVICTED_NAMES, KEPT_REPORT_FRAMES};

    #[test]
    fn reserve_trim_cap_and_floor_preserve_real_overbudget_eviction() {
        use crate::cardmem::Figures;
        use super::{reserve_ask, reserve_goal};
        const MB: u64 = 1 << 20;
        let near = Figures { budget: 8704 * MB, used: 8443 * MB };
        assert_eq!(reserve_ask(near, false), 827 * MB);
        let asked = reserve_ask(near, true);
        assert_eq!(asked, 544 * MB);
        let goal = |free, kept, limit, on| reserve_goal(near, free * MB, kept * MB, asked, limit, on);
        assert_eq!(goal(420, 120, Some(340 * MB), true), 204 * MB);
        assert_eq!(goal(420, 140, Some(340 * MB), true), asked);
        assert_eq!(goal(420, 120, Some(340 * MB), false), asked);
        assert_eq!(goal(420, 120, None, true), asked);
        assert_eq!(goal(420, 120, Some(0), true), asked);
        let over = Figures { used: 9000 * MB, ..near };
        assert_eq!(reserve_ask(over, true), reserve_ask(over, false));
        assert_eq!(reserve_goal(over, 0, 0, reserve_ask(over, true), Some(340 * MB), true), reserve_ask(over, false));
        let unknown = Figures { budget: 0, used: 0 };
        assert_eq!(reserve_ask(unknown, true), reserve_ask(unknown, false));
        assert_eq!(reserve_goal(unknown, 0, 0, MB, Some(MB), true), MB);
        for free in [0, 64, 204, 420, 544, 1024] {
            for kept in [0, 10, 120, 140, 512] {
                assert!(goal(free, kept, Some(340 * MB), true) <= asked);
            }
        }
        // Same idle LRU entries and whole-entry eviction; no live texture
        // enters this calculation. Reproduce the unreachable reserve and
        // verify the reachable-reserve case still drops the same entries.
        let remaining = |kept, target| {
            let mut free = 420 * MB;
            let mut entries = kept / 2;
            while free < target && entries > 0 {
                entries -= 1;
                free += 2 * MB;
            }
            entries * 2
        };
        assert_eq!(remaining(120, asked), 0);
        assert_eq!(remaining(120, goal(420, 120, Some(340 * MB), true)), 120);
        assert_eq!(remaining(140, asked), 16);
        assert_eq!(remaining(140, goal(420, 140, Some(340 * MB), true)), 16);
    }

    #[test]
    fn drain_is_bounded_by_known_excess_pending_retirement_and_reserve() {
        use crate::cardmem::Figures;
        use super::drain_bytes;
        assert_eq!(drain_bytes(Figures { budget: 0, used: 1 }, 0), 0);
        assert_eq!(drain_bytes(Figures { budget: 100, used: 100 }, 0), 0);
        assert_eq!(drain_bytes(Figures { budget: 100, used: 150 }, 50), 0);
        assert_eq!(drain_bytes(Figures { budget: 100, used: 150 }, 30), 20);
        let f = Figures { budget: 8 << 30, used: 10 << 30 };
        assert_eq!(drain_bytes(f, 0), f.reserve());
        // Free slices can satisfy the ordinary reserve policy while DXGI
        // still counts the blocks in full. Extra eviction can then be useful.
        let f = Figures { budget: 8 << 30, used: (8 << 30) + (64 << 20) };
        let holes = 2 << 30;
        assert!(holes >= f.used + f.reserve() - f.target());
        assert_eq!(drain_bytes(f, 0), 64 << 20);
        assert_eq!(drain_bytes(f, 64 << 20), 0);
    }

    #[test]
    fn retirement_fifo_matches_full_scan_and_keeps_both_expiry_conditions() {
        let mut store = Store::default();
        store.going.extend([(2, 10, 64), (2, 11, 128), (5, 11, 32), (7, 13, 256)]);
        store.going_bytes = 480;
        let mut expected = store.going.clone();
        for (finished, frame) in [(1, 12), (2, 12), (2, 13), (2, 14), (5, 14), (7, 15), (7, 16)] {
            expected.retain(|&(started, at, _)| finished < started || frame < at + super::GOING_FRAMES);
            store.prune_going(finished, frame);
            assert_eq!(store.going, expected);
            assert_eq!(store.going_bytes, expected.iter().map(|e| e.2).sum::<u64>());
        }
        assert_eq!(store.going_bytes, 0);
        assert!(store.kept.is_empty());
        assert_eq!(store.looked, None);
    }

    #[test]
    fn submission_trim_rechecks_the_frame_under_the_store_lock() {
        use super::{Mips, trim_submission};
        use std::sync::{Barrier, Mutex, atomic::{AtomicU64, Ordering::Relaxed}};
        let mips = Mutex::new(None::<Mips>);
        let trimmed = AtomicU64::new(0);
        let frame = AtomicU64::new(0);
        let checks = AtomicU64::new(0);
        let start = Barrier::new(3);
        let proceed = Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    assert!(trimmed.load(Relaxed) <= frame.load(Relaxed));
                    start.wait();
                    proceed.wait();
                    trim_submission(&mips, &trimmed, || frame.load(Relaxed), |_| {
                        checks.fetch_add(1, Relaxed);
                    });
                });
            }
            start.wait();
            frame.store(1, Relaxed);
            proceed.wait();
        });
        assert_eq!(checks.load(Relaxed), 1);
        assert_eq!(trimmed.load(Relaxed), 2);
        trim_submission(&mips, &trimmed, || 1, |_| panic!("already checked"));
        trim_submission(&mips, &trimmed, || 2, |_| { checks.fetch_add(1, Relaxed); });
        assert_eq!(checks.load(Relaxed), 2);
    }

    #[test]
    fn cap_tracks_the_target_with_bounded_headroom() {
        assert_eq!(kept_limit(0, None), 128 << 20);
        assert_eq!(kept_limit(7680 << 20, None), 320 << 20);
        assert_eq!(kept_limit(u64::MAX, None), 512 << 20);
        assert_eq!(kept_limit(7680 << 20, Some(0)), 0);
        assert_eq!(kept_limit(7680 << 20, Some(1024 << 20)), 1024 << 20);
    }

    #[test]
    fn explicit_cap_parses_mib_including_zero_without_overflow() {
        for invalid in [None, Some(""), Some("-1"), Some("not a number")] {
            assert_eq!(parse_kept_cap(invalid), None);
        }
        assert_eq!(parse_kept_cap(Some(" 64 ")), Some(64 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }

    #[test]
    fn repeated_releases_in_one_frame_cannot_exceed_the_cap_or_drop_shown_textures() {
        // The LRU holds only entries with zero users; shown textures are
        // indexed separately and cannot be selected by drop_oldest.
        struct Fake {
            kept: std::collections::VecDeque<u64>,
            bytes: u64,
            shown: u64,
            dropped: u64,
        }
        let mut cache = Fake { kept: Default::default(), bytes: 0, shown: 256 << 20, dropped: 0 };
        let limit = kept_limit(7680 << 20, None);
        for _ in 0..7 {
            cache.kept.push_back(96 << 20);
            cache.bytes += 96 << 20;
            trim_kept_to(
                &mut cache,
                limit,
                |s| s.bytes,
                |s| {
                    let dropped = s.kept.pop_front()?;
                    s.bytes -= dropped;
                    s.dropped += dropped;
                    Some(dropped)
                },
            );
            assert!(cache.bytes <= limit);
        }
        assert_eq!(cache.bytes, 288 << 20);
        assert_eq!(cache.dropped, 384 << 20);
        assert_eq!(cache.shown, 256 << 20);
        trim_kept_to(&mut cache, limit, |s| s.bytes, |_| panic!("no excess bytes"));
    }

    #[test]
    fn zero_budget_drops_only_idle_entries() {
        let mut idle = (vec![0, 64 << 20, 32 << 20], 96 << 20);
        trim_kept_to(&mut idle, 0, |s| s.1, |s| {
            let released = s.0.pop()?;
            s.1 -= released;
            Some(released)
        });
        assert_eq!(idle.1, 0);
        assert!(idle.0.is_empty());
    }

    #[test]
    fn real_store_cache_accounting_recognizes_only_known_eviction_reloads() {
        let mut store = Store::default();
        let first = Name { path: 3, index: 8, first: 0 };
        let other = Name { path: 3, index: 9, first: 0 };
        assert!(store.find(first, &[0; 14], 0).is_none());
        store.note_miss();
        store.note_indexed(first);
        store.note_evicted(first, 64 << 20);
        store.note_miss();
        store.note_indexed(other);
        store.note_indexed(first);

        assert!(store.take_report(KEPT_REPORT_FRAMES - 1).is_none());
        let (stats, elapsed, kept, _, history, _) = store.take_report(KEPT_REPORT_FRAMES).unwrap();
        assert_eq!(elapsed, KEPT_REPORT_FRAMES);
        assert_eq!(kept, 0);
        assert_eq!(stats.misses, 2);
        assert_eq!(stats.indexed, 3);
        assert_eq!(stats.evictions, 1);
        assert_eq!(stats.evicted_bytes, 64 << 20);
        assert_eq!(stats.reloads, 1);
        assert_eq!(history, 0);
        assert!(store.take_report(KEPT_REPORT_FRAMES).is_none());
        let (empty, _, _, _, _, _) = store.take_report(2 * KEPT_REPORT_FRAMES).unwrap();
        assert_eq!(empty.evictions, 0);
        assert_eq!(empty.reloads, 0);
    }

    #[test]
    fn eviction_history_has_a_bounded_false_negative_only_window() {
        let mut store = Store::default();
        let first = Name { path: 0, index: 0, first: 0 };
        store.note_evicted(first, 1);
        for index in 1..=KEPT_EVICTED_NAMES {
            store.note_evicted(Name { path: 0, index: index as u32, first: 0 }, 1);
        }
        store.note_indexed(first);
        let (stats, _, _, _, names, _) = store.take_report(KEPT_REPORT_FRAMES).unwrap();
        assert_eq!(stats.evictions, KEPT_EVICTED_NAMES as u64 + 1);
        assert_eq!(stats.history_resets, 1);
        assert_eq!(stats.reloads, 0);
        assert_eq!(names, 1);
    }
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod unsent_reap_tests {
    use super::{Kind, Loading, Range, Record, Slot, STALE, UnsentReap, handle_of, record_in, take_finished_upload, upload_finished};
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn only_a_finished_real_submission_may_retire_an_upload() {
        let mut upload = Some(7u64);
        assert_eq!(take_finished_upload(0, 100, &mut upload), None, "not yet sent");
        assert_eq!(take_finished_upload(8, 7, &mut upload), None, "GPU still reading");
        assert_eq!(upload, Some(7));
        assert_eq!(take_finished_upload(8, 8, &mut upload), Some(7), "all submissions up to 8 finished");
        assert_eq!(take_finished_upload(8, 9, &mut upload), None, "idempotent after release");
        assert_eq!(upload, None);
    }

    #[test]
    fn failure_without_an_upload_and_later_cpu_image_use_share_the_original_fence_rule() {
        let mut failed: Option<u64> = None;
        assert_eq!(take_finished_upload(0, 90, &mut failed), None);
        assert!(!upload_finished(0, 90), "a failed or undrained upload must not take the card path");
        assert!(!upload_finished(11, 10), "CPU still needs its upload bytes before the fence");
        assert!(upload_finished(11, 11), "CPU level_image now selects card even if the sweep removed its clone");
        assert_eq!(take_finished_upload(11, 11, &mut failed), None);
    }

    #[test]
    fn returned_references_are_dropped_outside_the_registry_lock() {
        struct Guarded {
            lock: Arc<Mutex<()>>,
            count: Arc<AtomicUsize>,
        }
        impl Drop for Guarded {
            fn drop(&mut self) {
                assert!(self.lock.try_lock().is_ok(), "COM-like release must not happen under the registry lock");
                self.count.fetch_add(1, Ordering::Relaxed);
            }
        }
        let lock = Arc::new(Mutex::new(()));
        let count = Arc::new(AtomicUsize::new(0));
        let mut upload = Some(Guarded { lock: lock.clone(), count: count.clone() });
        let guard = lock.lock().unwrap();
        let released = take_finished_upload(5, 5, &mut upload).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        drop(guard);
        drop(released);
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn queued_gpu_and_cpu_holders_are_independent() {
        struct Piece(Arc<AtomicUsize>);
        impl Drop for Piece {
            fn drop(&mut self) { self.0.fetch_add(1, Ordering::Relaxed); }
        }
        for cpu_first in [false, true] {
            let drops = Arc::new(AtomicUsize::new(0));
            let queued = Arc::new(Piece(drops.clone()));
            let mut unsent = Some(queued.clone());
            let retired_batch = vec![queued.clone()];
            drop(queued);
            assert!(take_finished_upload(9, 8, &mut unsent).is_none());
            if cpu_first {
                drop(take_finished_upload(9, 9, &mut unsent));
                assert_eq!(drops.load(Ordering::Relaxed), 0, "GPU retirement still owns the cut");
                drop(retired_batch);
            } else {
                drop(retired_batch);
                assert_eq!(drops.load(Ordering::Relaxed), 0, "CPU holder still owns the cut");
                drop(take_finished_upload(9, 9, &mut unsent));
            }
            assert_eq!(drops.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn upload_cut_reserves_complete_pitched_rows_and_uses_absolute_copy_offsets() {
        use windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        f.Footprint.RowPitch = 256;
        f.Footprint.Depth = 2;
        f.Offset = 512;
        let rows = 3;
        let row_bytes = 17;
        // Six pitched rows, the final one has only 17 bytes in the driver
        // footprint. The CPU detiler may still access the full padding.
        assert_eq!(super::upload_extent(&f, rows, 5 * 256 + 17), Some(6 * 256));
        let offset = 4096usize;
        let mut backing = vec![0u8; offset + f.Offset as usize + 6 * 256];
        for row in 0..6 {
            let at = offset + f.Offset as usize + row * 256;
            backing[at..at + row_bytes].fill(row as u8 + 1);
        }
        // SAFETY: every pitched row is within backing; the two coordinate
        // systems refer to the same cut.
        let relative = unsafe { super::tight(backing.as_ptr().add(offset), &[(0, f)], rows, row_bytes as u32) };
        f.Offset += offset as u64;
        let absolute = unsafe { super::tight(backing.as_ptr(), &[(0, f)], rows, row_bytes as u32) };
        assert_eq!(relative, absolute);
        assert_eq!(absolute.len(), 6 * row_bytes);
        for (row, bytes) in absolute.chunks_exact(row_bytes).enumerate() {
            assert!(bytes.iter().all(|&b| b == row as u8 + 1));
        }
        f.Footprint.RowPitch = u32::MAX;
        f.Footprint.Depth = u32::MAX;
        assert_eq!(super::upload_extent(&f, u32::MAX, 1), None);
    }

    #[test]
    fn cpu_mip_slices_join_in_key_order_directly_into_shared_bytes() {
        let slices = BTreeMap::from([(7, vec![8, 9]), (1, vec![1, 2, 3]), (4, vec![])]);
        let bytes = super::join_cpu_slices(slices);
        assert_eq!(&*bytes, &[1, 2, 3, 8, 9]);
        assert!(super::join_cpu_slices(BTreeMap::new()).is_empty());
    }

    #[test]
    fn published_cpu_mip_image_refuses_late_slices_and_retains_first_image() {
        let mut key = [0; 14];
        key[0] = 3;
        key[4] = 64;
        key[6] = 64;
        key[7] = 1 | (3 << 16);
        key[8] = 26;
        key[9] = 1;
        key[11] = 1;
        let shape = crate::texevents::handle_shape(&key, 0).unwrap();
        let mut r = Record {
            range: Range { kind: Kind::InPlace, texinfo: 0, class: 0, desc: key, first: 0, size: 0,
                cpu_read: true, shifted: false, content: None },
            key, shown: None, shown_name: None, shown_whole: false, shown_hashes: None,
            target: 0, changes: VecDeque::new(), next_change: 1,
            cpu_slices: BTreeMap::new(), cpu_image: None, loaded: None,
        };
        let slices = shape.layout().slices;
        assert!(slices > 0);
        let expected: Vec<u8> = (0..slices).map(|i| i as u8 + 1).collect();
        // Complete the original image, including out-of-order delivery.
        for i in (0..slices).rev() {
            super::accept_cpu_slices(&mut r, &shape, vec![(i, vec![expected[i as usize]])]);
        }
        let first = r.cpu_image.as_ref().unwrap().bytes.clone();
        assert_eq!(&*first, &expected[..]);
        assert!(r.cpu_slices.is_empty());
        // A concurrent detile's result or a later mip reload must never
        // retain its own now-unobservable payload or replace the first image.
        for _ in 0..3 {
            super::accept_cpu_slices(&mut r, &shape, vec![(0, vec![99; 1024])]);
            assert!(r.cpu_slices.is_empty());
            assert!(Arc::ptr_eq(&first, &r.cpu_image.as_ref().unwrap().bytes));
        }
    }

    #[test]
    fn bounded_sweep_and_reused_generation_never_use_a_stale_handle() {
        let record = || Record {
            range: Range {
                kind: Kind::Whole, texinfo: 0, class: 0, desc: [0; 14], first: 0, size: 0,
                cpu_read: false, shifted: false, content: None,
            },
            key: [0; 14], shown: None, shown_name: None, shown_whole: false,
            shown_hashes: None, target: 0, changes: VecDeque::new(), next_change: 0,
            cpu_slices: BTreeMap::new(), cpu_image: None,
            loaded: Some(Box::new(Loading { field: false, told: false, objects: 0, ever_object: false, row_prefix: None, unsent: None, sent: 0 })),
        };
        let mut slots: Vec<Slot> = (0..1025).map(|_| Slot { generation: 1, record: Some(record()) }).collect();
        let mut sweep = UnsentReap::default();
        sweep.pending.extend((0..1025).map(|i| (99, handle_of(i, 1))));
        sweep.pending.insert((100, handle_of(0, 2)));
        assert!(sweep.scan(&mut slots, 98).is_empty());
        assert_eq!(sweep.pending.len(), 1026, "future fences stay queued");
        let stale = handle_of(0, 1);
        slots[0].record = Some(record());
        slots[0].generation = 2;
        assert!(matches!(record_in(&mut slots, stale), Err(STALE)));
        assert!(record_in(&mut slots, handle_of(0, 2)).is_ok());
        assert!(sweep.scan(&mut slots, 99).is_empty());
        assert_eq!(sweep.pending.len(), 2, "bounded 1024-key batch");
        assert_eq!(sweep.stale_total, 1024);
        assert!(sweep.scan(&mut slots, 99).is_empty());
        assert_eq!(sweep.pending.len(), 1);
        assert!(sweep.scan(&mut slots, 100).is_empty());
        assert!(sweep.pending.is_empty());
        assert_eq!(sweep.released_total, 0);
    }
}
