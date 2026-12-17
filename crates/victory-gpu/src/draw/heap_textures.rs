//! The texture side of the heap pass (`State::heap_textures`): which slots of the view heap hold a
//! texture the card must have, the recheck schedule, per-frame texture budget and the counters of it.
//! Runs on the list threads and, for the warm part, the aside thread.
//! Must not read card memory back; a slot is looked at again only when the schedule says so.
//! Neighbours: `heap_buffers.rs` (the buffer side), `bake.rs`, `descriptor/host/texture_slots.rs`.

use super::*;

/// Textures brought up to date for shaders that pick them by index
/// ([`State::heap_textures`]), the bytes of their memory, and the slots
/// still waiting.
pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
/// Passes that made no texture because the card had no room
/// (`crate::resource::room`), for the memory line.
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);

/// Frames after a whole upload of a texture picked by index at which its
/// memory is looked at again, each counted from the look before.
const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

/// Frames between the looks at a large texture's memory once the scheduled
/// ones are used, and the cap on how many (`VICTORY_RECHECK_LARGE=<frames>`,
/// off by default: the schedule above, as before). Nine frame-sized textures
/// at neighbouring slots were found rewritten 576 frames after their upload,
/// at the last scheduled look, by a title that writes them through no view
/// the guards watch, with no descriptor written; the write itself came some
/// time after the third look and was shown late all that while. A look reads
/// 48 KiB whatever the texture's size and there are few large textures, so
/// looking every so many frames costs next to nothing; small textures keep
/// the schedule (there are tens of thousands of them). Read once.
fn recheck_large() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| std::env::var("VICTORY_RECHECK_LARGE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Frames to the look number `look` (from 1) at a texture of `len` bytes,
/// or none if it is the last: [`RECHECK_FRAMES`], and for a texture of a
/// MiB or more with [`recheck_large`] on, at most that many frames apart
/// for 40 looks.
fn recheck_wait(look: usize, len: u64) -> Option<u64> {
    let every = recheck_large();
    if every == 0 || len < 1 << 20 || look > 40 {
        return RECHECK_FRAMES.get(look).copied();
    }
    Some(RECHECK_FRAMES.get(look).copied().unwrap_or(every).min(every))
}

/// Whether the look that found slot `index` changed after its upload is
/// told in the log: the first of each slot, then every 64th of it, for at
/// most 512 slots (the others are not told).
/// By the pass's total count a single texture the title rewrites every
/// frame (one slot, 105 lines in a run) used the whole budget of 200 lines
/// and hid every other slot, which is what the lines are for: telling
/// which textures change with nothing to tell of it (and, with `guarded`,
/// whether the write watch had their memory at all).
fn changed_slot_logged(index: u32) -> bool {
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<u32, u32>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() >= 512 && !seen.contains_key(&index) {
        return false;
    }
    let count = seen.entry(index).or_insert(0);
    *count += 1;
    *count == 1 || count.is_multiple_of(64)
}

/// Looks at uploaded textures picked by index that found the memory as it
/// was, and that found it changed (uploaded again), since the start.
pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Uploads of textures already on the card made while it had no room for
/// new ones, since the start.
pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

/// Whether a pass over the textures picked by index on a full card holds
/// back the slots that need a new host copy (`VICTORY_FULL_CARD_PASS=0`:
/// no, as before: they stay due, each pass looks at the same ones again
/// and stops at the 257th). Held back, such a slot is looked at again
/// after about four seconds or as soon as the card has room, and the pass
/// goes on to the slots behind it: the ones whose host copy exists and
/// only wants bringing up to date, and the ones whose memory went (letting
/// their host copies go is what makes room). What is uploaded while the
/// card has room is the same either way.
fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

/// Whether a texture that has its host copy is still brought up to date
/// while the card has no room for new ones (`VICTORY_REUPLOAD_WHEN_FULL=0`:
/// no).
fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

/// Whether textures picked by index are looked at again after their upload
/// (`VICTORY_HEAP_RECHECK=0`: no).
fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
/// Times a placed texture's slot was passed over because its memory is not
/// mapped.
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
/// Slots the pass found up to date already: their texture is uploaded by
/// the draws that read it through a table (it has a staging buffer).
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
/// The queue of textures picked by index at the last pass
/// (`TextureQueue::census`): slots in it, due, waiting for their memory,
/// uploaded in part, the frames the oldest due one has waited, and those
/// uploaded whole that wait for a look again.
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Since the start: looks at a slot uploaded in part that found no more of
/// its memory mapped; uploads of textures not all mapped; and of those,
/// the ones whose first page was not there (asked by the first page alone,
/// as before, they counted as not there at all).
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Microseconds the pass over textures picked by index spent, since the
/// last 5-second line, on: looks again at slots uploaded whole (a
/// fingerprint of 48 KiB), asking how much of a texture's memory is mapped,
/// asking whether a host copy holds what memory holds (a digest of all of
/// it), staging uploads (`readable`); the passes in all; making host copies
/// (`resource::host_resource`: creation, residency); and making the slots'
/// views (`mirror`, the placed texture's resource). In the first runs with
/// the line (2026-11-26 16:52) the first four were a third of the passes'
/// time. The pass stops at `VICTORY_TEXTURE_STAGE_MS` (16 in
/// the launcher), and in play it ran 18-20 ms a frame for about 20
/// textures: these say what took the time.
/// In nanoseconds: in microseconds each call lost what it took below the
/// next whole one, and a slot asks five or six such short questions.
pub(crate) static HEAP_TEXTURE_NANOS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// `f`'s result, its time added to [`HEAP_TEXTURE_NANOS`]' place `slot`.
#[inline]
fn timed<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    if !tracing::enabled!(tracing::Level::INFO) {
        return f();
    }
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_NANOS[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Nanoseconds of the pass over textures picked by index outside the parts
/// of [`HEAP_TEXTURE_NANOS`], since the last 5-second line (2026-11-26 in a
/// cutscene: 846 of 1,408 ms were none of those): telling the queue what
/// came of each slot (`TextureQueue`, its lock included); reading the slots'
/// records (the view a slot holds, what its host slot was made from);
/// fingerprints made after an upload or a look that found the host copy
/// the same (for the looks again, `RECHECK_FRAMES`); handing first uploads
/// to the copy queue ahead (`texture::ahead`: the staging buffer is made
/// here); slots shown after their upload, flipped, or made at once; asking
/// whether a staged texture's memory is all there (`texture::staged`); the
/// other checks of an upload (the device, the staging map, the commit
/// reserve); and the pass's work before its loop over the slots (not in
/// [`HEAP_TEXTURE_NANOS`]' place 4: what was due made due, the slots due
/// found and ordered, the flips and remade views of earlier uploads).
pub(crate) static HEAP_TEXTURE_REST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// `f`'s result, its time added to [`HEAP_TEXTURE_REST`]' place `slot`.
#[inline]
fn rest<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    if !tracing::enabled!(tracing::Level::INFO) {
        return f();
    }
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_REST[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Slots the pass took up since the last 5-second line, and what came of
/// them: looked at again after an upload and found unchanged; memory not
/// mapped; no more of it mapped than at its upload in part; nothing to
/// bring up to date (a texture the host writes, no texture); held back for
/// want of room on the card; the host copy held those bytes; uploaded by
/// the copy queue ahead; uploaded in the pass's list; read through tables
/// (the draws upload it). Places: [`slot_outcome`].
pub(crate) static HEAP_TEXTURE_SLOTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
/// Places of [`HEAP_TEXTURE_SLOTS`].
mod slot_outcome {
    pub(super) const TAKEN: usize = 0;
    pub(super) const UNCHANGED: usize = 1;
    pub(super) const AWAY: usize = 2;
    pub(super) const NO_MORE: usize = 3;
    pub(super) const NOTHING: usize = 4;
    pub(super) const HELD: usize = 5;
    pub(super) const SAME: usize = 6;
    pub(super) const AHEAD: usize = 7;
    pub(super) const LISTED: usize = 8;
    pub(super) const TABLED: usize = 9;
}

fn outcome(which: usize) {
    HEAP_TEXTURE_SLOTS[which].fetch_add(1, Ordering::Relaxed);
}

/// Whether the pass over textures picked by index tells the queue what came
/// of its slots a batch at a time ([`Tells`]), and takes what the queue
/// knows of a slot looked at again with the slots due
/// (`HostHeap::texture_slots_due_known`; `VICTORY_QUEUE_BATCH=0`: each told
/// and asked at its turn, a take of the queue's lock each, as before).
fn queue_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_BATCH").is_none_or(|v| v != "0"))
}

/// What the pass over textures picked by index found of its slots, told to
/// the queue [`Tells::BATCH`] slots at a time and when the pass ends
/// (`HostHeap::texture_slots_told`): a take of the queue's lock for a batch,
/// where each slot took it once or twice (90,000-250,000 slots in 5 s of a
/// cutscene, coolfox-20261126-233017, while the recording threads took it for
/// every record they made). A slot's entry is told of after a few more slots'
/// work, as it would be if the pass's thread had been held up for that long;
/// the queue drops what is told of a write that is not the one it holds
/// (`TextureQueue::same`), as before. With [`queue_batch`] off, each at once.
struct Tells<'a> {
    host: &'a crate::descriptor::host::HostHeap,
    told: Vec<(u32, u64, u64, crate::descriptor::host::Told)>,
}

impl Tells<'_> {
    /// Few slots' work (some microseconds each), so that a pass that takes
    /// the slots due meanwhile on another thread finds few of these told
    /// late.
    const BATCH: usize = 16;

    fn tell(&mut self, index: u32, write: u64, what: crate::descriptor::host::Told) {
        use crate::descriptor::host::Told;
        let host = self.host;
        if !queue_batch() {
            rest(0, || match what {
                Told::Done(again) => host.texture_slot_done(index, write, again),
                Told::Recheck(due, at, print, looks, uploaded) => {
                    host.texture_slot_recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(frame, most) => host.texture_slot_later(index, write, frame, most),
                Told::Held(due) => host.texture_slot_held(index, write, due),
            });
            return;
        }
        self.told.push((index, write, crate::frame::current(), what));
        if self.told.len() >= Self::BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.told.is_empty() {
            let host = self.host;
            rest(0, || host.texture_slots_told(&mut self.told));
        }
    }
}

impl Drop for Tells<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Of [`HEAP_TEXTURE_REST`]' place 4 (slots shown after their upload,
/// flipped or made at once), since the last 5-second line: nanoseconds and
/// calls of slots made at once (`HostHeap::mirror` by the pass), of slots
/// shown after their upload (`texture_slot_show_after`), and of slots
/// flipped (`texture_slot_flip`, or made at once as they show an earlier
/// view of the same texture): [ns made, ns after, ns flipped, made, after,
/// flipped].
pub(crate) static HEAP_TEXTURE_SHOWN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// `f`'s result, its time added to [`HEAP_TEXTURE_REST`]' place 4 and to
/// [`HEAP_TEXTURE_SHOWN`]' place `which`.
#[inline]
fn shown<T>(which: usize, f: impl FnOnce() -> T) -> T {
    if !tracing::enabled!(tracing::Level::INFO) {
        return f();
    }
    let started = std::time::Instant::now();
    let out = f();
    let ns = started.elapsed().as_nanos() as u64;
    HEAP_TEXTURE_REST[4].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[which].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[3 + which].fetch_add(1, Ordering::Relaxed);
    out
}

/// Of the slots the pass found nothing to bring up to date for
/// ([`slot_outcome::NOTHING`]), since the last 5-second line: views of a
/// texture object the host renders to or writes (the queue held them for
/// nothing: a host texture is never uploaded); slots with no texture view
/// or no texture the host can make; slots whose host texture is the host's
/// own (a target, depth or unordered access texture placed in title
/// memory); and of all these, the ones the pass made at once.
pub(crate) static HEAP_TEXTURE_NOTHING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Of [`HEAP_TEXTURE_REST`]' place 7 (the passes' work before their loops),
/// since the last 5-second line, in nanoseconds: slots made due (room on the
/// card again, memory mapped, unmapped or written, levels waiting); views
/// made again and slots flipped after earlier uploads; the slots due taken
/// from the queue and ordered. (The rest of it: budgets, counts, the card
/// accounting line.)
pub(crate) static HEAP_TEXTURE_BEFORE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `f`'s result, its time added to [`HEAP_TEXTURE_BEFORE`]' place `slot`.
#[inline]
fn before<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    if !tracing::enabled!(tracing::Level::INFO) {
        return f();
    }
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_BEFORE[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// Passes since the last 5-second line by kind (the frame's, from
/// [`State::heap_buffers`]; the early one at a frame's first draw; before a
/// bake draw), their loops' nanoseconds by kind, and the passes that stopped
/// at their time and at their bytes.
pub(crate) static HEAP_TEXTURE_PASSES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// For `VICTORY_TEXTURE_FIRST_UPLOAD`, since the last 5-second line: passes
/// that served the never-uploaded slots before the looks again, looks again
/// left for later by a pass that stopped at its time or bytes, passes whose
/// byte budget `prefetch_limit` cut (pressured or critical commit), and the most frames the oldest slot waiting for
/// its first upload had waited at a pass's start. All count only with the
/// switch on, so the off path adds nothing.
pub(crate) static HEAP_TEXTURE_FIRST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `VICTORY_TEXTURE_FRAME_MS=<n>` (off by default, read once): cap the total
/// non-bake wall time (`early_textures` plus all lists' `heap_textures` passes,
/// including `before(...)` queue walks) in a single frame to `<n>` ms. Without
/// it, `heap_buffers` uses `VICTORY_TEXTURE_STAGE_MS` (250 ms, tripled on
/// catchup) per list and can stall a `victory-list-*` thread for 30-40 ms while
/// `victory-submit` waits for it. Synchronous decoration bake draws (`required`)
/// ignore this cap.
fn texture_frame_cap_ns() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| parse_texture_frame_cap_ns(std::env::var("VICTORY_TEXTURE_FRAME_MS").ok().as_deref()))
}

pub(super) fn parse_texture_frame_cap_ns(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(|ms| ms.saturating_mul(1_000_000))
}

pub(super) struct FrameTextureBudget {
    frame: u64,
    spent_ns: u64,
    active: u32,
}

impl FrameTextureBudget {
    pub(super) const fn new() -> Self {
        Self { frame: u64::MAX, spent_ns: 0, active: 0 }
    }

    pub(super) fn try_enter(&mut self, frame: u64, cap_ns: u64) -> Option<u64> {
        if self.frame != frame {
            self.frame = frame;
            self.spent_ns = 0;
            self.active = 0;
        }
        if self.active > 0 || self.spent_ns >= cap_ns {
            return None;
        }
        self.active += 1;
        Some(cap_ns - self.spent_ns)
    }

    pub(super) fn exit(&mut self, frame: u64, elapsed_ns: u64) {
        if self.frame == frame {
            self.active = self.active.saturating_sub(1);
            self.spent_ns = self.spent_ns.saturating_add(elapsed_ns);
        }
    }
}

static FRAME_TEXTURE_BUDGET: std::sync::Mutex<FrameTextureBudget> =
    std::sync::Mutex::new(FrameTextureBudget::new());

impl State {
    /// The texture side of [`State::heap_buffers`]: textures the title fills
    /// itself (streamed pages, layout-library copies) whose views sit in the
    /// view heap are created (placed textures have no host texture until
    /// something reads them) and uploaded, as a table read would do, for
    /// shaders that pick them by a computed index. Within a budget of bytes
    /// per frame and in all; the rest waits for later lists and frames.
    /// The most recently written slots first (`TextureQueue::due`); slots
    /// draws read through tables are not in the queue.
    /// shortcut: uploaded once, and again only when the title rewrites the
    /// slot. A placed texture not all mapped yet is uploaded with what is
    /// there and looked at again (1, 2, 4, ... frames later, at most about
    /// a second): uploaded again when more of it is mapped. Pages mapped
    /// in place of others, and contents changed with no descriptor write,
    /// are missed (hook the page-mapping events for those).
    /// `VICTORY_HEAP_TEXTURES=0` turns it off.
    pub(super) fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return true;
        }
        /// Marks this thread as the pass's while it runs
        /// (`crate::descriptor::IN_TEXTURE_PASS`).
        struct InPass(bool);
        impl Drop for InPass {
            fn drop(&mut self) {
                crate::descriptor::IN_TEXTURE_PASS.set(self.0);
            }
        }
        let _in_pass = InPass(crate::descriptor::IN_TEXTURE_PASS.replace(true));
        let entered = std::time::Instant::now();
        let frame = crate::frame::current();
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        struct FrameBudgetRecord {
            frame: u64,
            entered: std::time::Instant,
            active: bool,
        }
        impl Drop for FrameBudgetRecord {
            fn drop(&mut self) {
                if self.active {
                    let ns = self.entered.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                    FRAME_TEXTURE_BUDGET
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .exit(self.frame, ns);
                }
            }
        }
        let frame_cap_ns = if !required {
            texture_frame_cap_ns().map(|cap_ns| {
                FRAME_TEXTURE_BUDGET
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_enter(frame, cap_ns)
            })
        } else {
            None
        };
        let frame_cap_ns = match frame_cap_ns {
            Some(None) => {
                if sync.is_none() {
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                }
                return false;
            }
            Some(Some(rem)) => Some(rem),
            None => None,
        };
        let _frame_budget_record = FrameBudgetRecord { frame, entered, active: frame_cap_ns.is_some() };
        let memory = crate::host::host().and_then(|h| h.video_memory());
        // `VICTORY_TEXTURE_STAGE_MB` sets it: a backlog of tens of thousands of
        // textures (a scene's first minutes) then drains in fewer frames.
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                if crate::residency::limited_host_ram() {
                    base.min(128 << 20)
                } else {
                    base
                }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        // No more of them are made while the card has no room
        // (`resource::room`): by what is alive now, not by what was ever
        // staged (4 GB in all, after which later textures stayed empty for
        // the run). The ones nothing names any more are let go, which
        // makes room again: so the slots are still looked at (the pass
        // returned here, and a slot whose texture had been streamed out
        // kept its host copy for as long as the card was full).
        let baking = crate::texture::BAKING.get();
        let must_serve = required || baking;
        let mut room = crate::resource::room(memory);
        // New blocks of textures only while the card has room for a block
        // beyond what it holds ([`crate::resource::blocks_room`]): else a
        // texture is cut from a free range or waits (as with no room).
        // One-shot bake passes (`must_serve`) bypass both gates so a ped
        // decoration draw does not sample a null descriptor and bake black.
        let _holes = crate::pool::OnlyHoles;
        let mut blocks_ok = crate::resource::blocks_room(memory);
        crate::pool::only_holes(!blocks_ok && !must_serve);
        // Bytes uploaded by this pass since the card was last asked
        // whether it has room: asked again every 32 MiB (a pass may upload
        // 192 MB and more, and one asking a pass let the queue run some
        // 400 MB past its line while the world loaded: run 193).
        let mut since_asked = 0u64;
        if !room && !must_serve {
            // Said on the first pass and then at most every 30 s, with the count of passes that found no
            // room since the start and what the card holds then (`memory`: the budget the layer plans
            // with, the use of the card's own memory, the PC's memory shared with it, its use): a single
            // line could not tell a pass from a minute of them.
            let passes = HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed) + 1;
            static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if said.is_none_or(|at| at.elapsed().as_secs() >= 30) {
                *said = Some(std::time::Instant::now());
                let mb = |bytes: u64| bytes >> 20;
                let [budget, used, shared_budget, shared_used] = memory.unwrap_or_default();
                let filled_tex_mb = mb(crate::resource::KINDS[1].load(Ordering::Relaxed));
                // HOST_TEXTURES holds the title-filled copies too; they are filled_tex, not targets.
                let targets_mb = mb(crate::resource::HOST_TEXTURES[1].load(Ordering::Relaxed).saturating_sub(crate::resource::KINDS[1].load(Ordering::Relaxed)));
                let queued_slots = HEAP_TEXTURES_QUEUE[0].load(Ordering::Relaxed);
                let due_slots = HEAP_TEXTURES_QUEUE[1].load(Ordering::Relaxed);
                let waiting_slots = HEAP_TEXTURES_QUEUE[5].load(Ordering::Relaxed);
                let room_terms_mb = crate::resource::room_terms(memory);
                crate::host::trail(|| {
                    format!(
                        "no-card-room: passes={passes} used={}M/{}M shared={}M filled_tex={filled_tex_mb}M targets={targets_mb}M queue=[slots={queued_slots} due={due_slots} wait={waiting_slots}] room_terms={room_terms_mb:?}",
                        mb(used),
                        mb(budget),
                        mb(shared_used),
                    )
                });
                tracing::warn!(
                    id = "E-DRAW-TEX-NO-CARD-ROOM",
                    passes,
                    card_in_use_mb = mb(used),
                    card_budget_mb = mb(budget),
                    shared_in_use_mb = mb(shared_used),
                    shared_budget_mb = mb(shared_budget),
                    filled_tex_mb,
                    targets_mb,
                    queued_slots,
                    due_slots,
                    waiting_slots,
                    // [budget, used, pool holes, held for buffers, held for targets, admission line], in MiB.
                    // This is an inexpensive snapshot, not the full texture/accounting walk.
                    room_terms_mb = ?room_terms_mb,
                    "textures picked by index: the card has no room for more; they wait ({passes} passes without room since the start; the card has {} MB in use of a budget of {} MB, {} MB of the PC's shared memory in use, filled_tex={filled_tex_mb} MB, targets={targets_mb} MB, queued={queued_slots}, due={due_slots})",
                    mb(used),
                    mb(budget),
                    mb(shared_used)
                );
            }
        }
        let mut refused = 0;
        before(0, || {
            // Room again: the slots held back while the card was full are
            // due now (`full_card_pass`).
            if room && blocks_ok {
                host.texture_slots_room(frame);
            }
            // Slots whose texture's memory the runtime mapped, unmapped or
            // wrote since the last pass are due again.
            host.texture_slots_remapped(frame);
            if baking {
                host.texture_slots_bake_written(frame);
            }
            host.texture_slots_short(frame);
        });
        before(1, || {
            // The slots of textures whose first level with memory (levels
            // on demand), or whose host copy for one with more levels,
            // changed since the last pass are made again from it; those
            // whose new view's upload has run are made from that.
            host.texture_views_remade();
            host.texture_slots_flip();
        });
        // And with room, the textures whose upload left a held level
        // without the card's memory are uploaded again.
        if room {
            before(0, || host.texture_slots_waiting(frame));
        }
        // (And what the queue knew of each, `known`: see `Tells`.)
        // `VICTORY_TEXTURE_FIRST_UPLOAD=1`: prefer new textures while the card
        // has room. Without room those first uploads need new card memory and
        // are held back; looking at them first can exhaust the pass before
        // reaching reuploads of copies already on the card. Those reuploads
        // use the same GPU bytes and keep materials current. A bake keeps its
        // own ordering. Not measured yet.
        let first_uploads = room && !required && !baking && crate::asked_for!("VICTORY_TEXTURE_FIRST_UPLOAD");
        let (mut due, mut known, census) = before(2, || {
            host.texture_slots_due_known(frame, if baking { 1 << 16 } else { 4096 }, first_uploads)
        });
        if first_uploads {
            HEAP_TEXTURE_FIRST[3].fetch_max(census[4], Ordering::Relaxed);
        }
        // (Those that are due later after all that are due.)
        let on_time = due.len();
        if baking {
            before(2, || {
                let taken: std::collections::HashSet<u32, std::hash::BuildHasherDefault<crate::host::AddressHash>> =
                    due.iter().map(|&(index, _)| index).collect();
                static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
                let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
                let (ahead, ahead_known, _) = host.texture_slots_due_known(frame + BAKE_AHEAD[usize::from(again)], 1 << 16, false);
                for (slot, knew) in ahead.into_iter().zip(ahead_known) {
                    if !taken.contains(&slot.0) {
                        due.push(slot);
                        known.push(knew);
                    }
                }
            });
        }
        HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
        for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
            count.store(now, Ordering::Relaxed);
        }
        // Where the card's memory is, and what the due slots would need
        // (`VICTORY_CARD_ACCOUNTING=1`; a line when the card first has no
        // room, and every five seconds after it).
        Self::card_accounting(heap, host, frame, room);
        // The frames in about four seconds, between 16 and 256: how long a
        // slot with nothing to upload waits at most for its next look. In
        // frames alone it was 120: four minutes at the opening cutscene's
        // half a frame per second, while the title streams by the clock.
        // (About a second before the runtime told of the memory it maps:
        // the looks are now only for what that does not tell.)
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        let most = (4000 / took).clamp(16, 256);
        // What a table entry of a texture a shader samples says.
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        // Also within a time per pass: the pass runs on a thread that
        // records the frame, and making and staging 192 MB of textures took
        // 1.6-2.2 s of each of the world's first twenty frames (run 20).
        // The rest waits for the next frames, as it does past the bytes.
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        // A backlog (a scene's first minutes: 22,000 slots due, 2-3 minutes of black
        // surfaces at 192 MB a frame) gets three times the bytes and the time until it
        // drains; `VICTORY_TEXTURE_CATCHUP=0` keeps the plain budget.
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        let (per_frame, span) = if catchup && on_time >= 1024 { (per_frame * 3, span * 3) } else { (per_frame, span) };
        // A run made early (`State::early_textures`) has a budget of its
        // own: its bytes on top of what the frame has spent so far.
        // (Not `most`: that is the longest wait between looks, used below.)
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        // Apply the shared frame ceiling after early-pass and catch-up budgets.
        // A bake samples its inputs immediately and cannot retry that draw.
        let bytes_at_most = if required || asked.is_some() {
            bytes_at_most
        } else {
            let limited = crate::residency::prefetch_limit(
                bytes_at_most,
                crate::residency::pressured(),
                crate::residency::critical_commit(),
                crate::residency::limited_host_ram(),
                crate::texture::live_staging_bytes(),
            );
            if first_uploads && limited < bytes_at_most {
                HEAP_TEXTURE_FIRST[2].fetch_add(1, Ordering::Relaxed);
            }
            limited
        };

        let began = std::time::Instant::now();
        HEAP_TEXTURE_REST[7].fetch_add(began.duration_since(entered).as_nanos() as u64, Ordering::Relaxed);
        // The frame's pass, the early one, or the one before a bake.
        let kind = match PASS_BUDGET.get() {
            None => 0,
            Some((_, _, false)) => 1,
            Some((_, _, true)) => 2,
        };
        HEAP_TEXTURE_PASSES[kind].fetch_add(1, Ordering::Relaxed);
        if sync.is_none() {
            BAKE_SERVED.store(0, Ordering::Relaxed);
        }
        let mut served = true;
        let mut tells = Tells { host, told: Vec::with_capacity(Tells::BATCH) };
        use crate::descriptor::host::Told;
        if first_uploads {
            HEAP_TEXTURE_FIRST[0].fetch_add(1, Ordering::Relaxed);
        }
        let mut items = due.into_iter().zip(known);
        while let Some(((index, write), knew)) = items.next() {
            let at_time = began.elapsed() > span
                || frame_cap_ns.is_some_and(|rem| (entered.elapsed().as_nanos() as u64) >= rem);
            if at_time || SPENT.load(Ordering::Relaxed) >= bytes_at_most {
                HEAP_TEXTURE_PASSES[if at_time { 6 } else { 7 }].fetch_add(1, Ordering::Relaxed);
                if first_uploads {
                    let left = usize::from(knew.is_some()) + items.filter(|(_, k)| k.is_some()).count();
                    HEAP_TEXTURE_FIRST[1].fetch_add(left as u64, Ordering::Relaxed);
                }
                served = false;
                break;
            }
            outcome(slot_outcome::TAKEN);
            let _ = crate::pool::no_hole();
            // A placed texture whose memory is not mapped (not streamed in
            // yet, or streamed out again: the heap keeps tens of thousands
            // of such views) gets no host texture; looked at again soon (a
            // title writes a texture's view before its pages are mapped,
            // and the pass runs early in a frame). One of which some is
            // mapped (a texture streaming in: its smaller mips lie at the
            // start of its memory and arrive first) is uploaded with what
            // is there, and again when more is. (It was uploaded again
            // every 120 frames, changed or not; and asked by its first
            // page alone, one whose first page is the one missing counted
            // as not there.)
            // A slot uploaded whole is looked at again a few times
            // (`RECHECK_FRAMES`): the title writes a texture's view, and
            // may fill the texture's memory itself only afterwards, with
            // no descriptor write and nothing from the runtime to tell of
            // it. The host copy then kept what the memory held at the
            // first look for the rest of the run. The look reads 48 KiB;
            // only a changed texture is uploaded again.
            // `VICTORY_HEAP_RECHECK=0`: uploaded once, as before.
            // One found changed by such a look is looked at in the next frame
            // again: the textures left that change unnoticed are ones the
            // title paints all the time through another view of their pages
            // (all their blocks are shown at other addresses too), and each
            // was shown four frames late, over and over.
            let mut again_in = RECHECK_FRAMES[0];
            // What the queue knew of it when the slots due were taken, while
            // its marks say it holds the write handed out still; else (or with
            // `VICTORY_QUEUE_BATCH=0`) asked now.
            let checked = match knew {
                knew if queue_batch() && host.texture_slot_write(index) == Some(write) => knew,
                _ => rest(0, || host.texture_slot_checked(index)),
            };
            if let Some((at, len, print, looks, uploaded)) = checked {
                let looked = timed(0, || crate::texture::print_again(at, len, print));
                if looked == print {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::UNCHANGED);
                    tells.tell(index, write, match recheck_wait(usize::from(looks) + 1, len) {
                        Some(wait) => Told::Recheck(frame + wait, (at, len), print, looks + 1, uploaded),
                        None => Told::Done(None),
                    });
                    continue;
                }
                if recheck_soon() {
                    again_in = 1;
                }
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                if changed_slot_logged(index) {
                    // Whether its pages are the title's at other addresses
                    // too: what is written there is told of there alone.
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    let guarded = crate::watch::guarded(at as usize, (at + len) as usize);
                    let by_watch = crate::texture::told_on();
                    macro_rules! say {
                        ($level:ident) => {
                            tracing::$level!(
                                first_level = first,
                                blocks_shown_elsewhere = elsewhere.len(),
                                slot = index,
                                address = format_args!("{at:#x}"),
                                bytes = len,
                                frames_after_upload = frame.saturating_sub(uploaded),
                                looks,
                                changed = n + 1,
                                guarded,
                                last_told = %crate::watch::last_told(at as usize, len as usize),
                                looked_by = if by_watch { "write watch" } else { "hash" },
                                id = "E-DRAW-TEX-CHANGED-AFTER-UPLOAD",
                                "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                            )
                        };
                    }
                    // The look through the write watch over memory it
                    // guards is the way such a write is found (the title
                    // paints these through other views of their pages): the
                    // texture is uploaded again at the next look, so this is
                    // a count at info. Where the watch does not hold the
                    // memory (small textures, 64 KiB blocks they share with
                    // others) the look is a hash of 48 KiB; that finds the
                    // change too, a few frames late, and uploads again.
                    // Nothing is dropped either way; what is open is the
                    // write through another view reaching the slot at once
                    // (the error ledger's entry for this kind).
                    say!(info);
                }
            }
            let mut partly = None;
            let mut there = None;
            // The view the slot holds now, read once for the looks below.
            let held = rest(1, || heap.handle(index).and_then(crate::descriptor::view));
            if let Some(View::Placed(false, resource, desc)) = &held {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(resource, first).unwrap_or(1);
                let mapped = timed(1, || crate::texture::mapped_bytes(address as *const u8, len as usize));
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::AWAY);
                    // Streamed out: what the slot showed is let go.
                    rest(0, || host.texture_slot_gone(index));
                    tells.tell(index, write, Told::Later(frame, most));
                    continue;
                }
                rest(0, || host.texture_slot_here(index));
                there = Some(mapped);
                if mapped < len {
                    if mapped <= rest(0, || host.texture_slot_mapped(index)) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        outcome(slot_outcome::NO_MORE);
                        tells.tell(index, write, Told::Later(frame, most));
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                }
            }
            // A texture object the host renders to or writes holds the
            // host's own contents: nothing to bring up to date, and this
            // pass is no use of it (its host copy is made when something
            // uses it, and its slots then: `descriptor::make_waiting`).
            if let Some(View::Shader(object, _)) = held
                && crate::resource::buffer_bytes(object as This).is_none()
                && !crate::resource::title_fills(object as This)
            {
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[0].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // A slot whose handle currently holds no recorded view (null,
            // cleared, or freed) has nothing to upload. Skip the late/mirror
            // detour unless the host slot still holds state that must be
            // cleared (`VICTORY_TEXTURE_SKIP_NON_TEX=1`, flips live under
            // `VICTORY_AB`).
            if held.is_none() && crate::asked_for!("VICTORY_TEXTURE_SKIP_NON_TEX") {
                if host.texture_slot_needs_clear(index)
                    && let Some(handle) = heap.handle(index)
                {
                    let _ = host.mirror(index, handle, true);
                }
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[1].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // From here on a host texture is made: not without room. The
            // slot stays due.
            // Not so a slot already made from this very view: its host
            // texture exists, and uploading it again takes none of the
            // card's memory. It was refused all the same, so a texture the
            // title filled after its first upload kept its empty host copy
            // from the moment the card reached the line, which is the first
            // world frame in eight launches of nine: the same slots were
            // found changed again at every pass and never uploaded (run
            // 179: 33,000 such findings), and the main character's face
            // had its colour only in the launches that entered the world
            // under the line. `VICTORY_REUPLOAD_WHEN_FULL=0`: refused, as
            // before.
            if !room && !must_serve {
                let has_its_texture = reupload_when_full()
                    && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle)));
                if !has_its_texture {
                    refused += 1;
                    outcome(slot_outcome::HELD);
                    if full_card_pass() {
                        // Held back for the frames of about four seconds
                        // (`most`), or until the card has room; the pass
                        // goes on, within a count that bounds one pass.
                        tells.tell(index, write, Told::Held(frame + most));
                        if refused > 1024 {
                            break;
                        }
                    } else if refused > 256 {
                        break;
                    }
                    continue;
                }
                let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(500) {
                    tracing::info!(
                        so_far = n,
                        slot = index,
                        id = "E-GPU-DRAW-TEXTURE-ALREADY-CARD-BROUGHT",
                        "a texture already on the card is brought up to date although the card has no room for new ones"
                    );
                }
            }
            // Gate new host texture creation / staging on commit reserve after
            // `mapped == 0` reclamation (`texture_slot_gone`) has run, and
            // before mirroring a slot to an unuploaded texture.
            if !rest(6, || crate::residency::admit_texture_pass(required)) {
                served = false;
                break;
            }
            // A slot that shows the texture by an earlier view of it (one
            // from another level) goes on doing so until the upload of what
            // the new one shows has run.
            let sync_bake = sync.is_some();
            let shows_other = !baking
                && !sync_bake
                && crate::resource::held_only()
                && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle)));
            // A slot that shows nothing of it yet, or something else, shows it
            // when the upload has run too.
            let late = !shows_other
                && !baking
                && !sync_bake
                && crate::descriptor::host::show_after()
                && rest(1, || heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle)));
            let (view, bake_key) = timed(6, || {
                if sync_bake {
                    match heap.handle(index).and_then(|handle| host.prepare_bake_slot(index, handle)) {
                        Some((view, key)) => (Some(view), Some(key)),
                        None => (None, None),
                    }
                } else if shows_other || late {
                    // The view read at the start of this slot's turn (read
                    // again, the views' table was asked twice a slot).
                    (held.clone(), None)
                } else {
                    (heap.handle(index).and_then(|handle| host.mirror(index, handle, true)), None)
                }
            });
            // (`nothing`: the slot has nothing to bring up to date.)
            let at_once = |nothing: bool| {
                if (late || bake_key.is_some()) && let Some(handle) = heap.handle(index) {
                    HEAP_TEXTURE_NOTHING[3].fetch_add(u64::from(nothing), Ordering::Relaxed);
                    shown(0, || {
                        let _ = host.mirror(index, handle, true);
                    });
                }
            };
            let placed = timed(6, || view.as_ref().and_then(crate::descriptor::host::placed_texture));
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            if crate::pool::no_hole() {
                refused += 1;
                host.texture_slot_held(index, write, frame + most);
                if refused > 1024 {
                    break;
                }
                continue;
            }
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once(true);
                    outcome(slot_outcome::NOTHING);
                    HEAP_TEXTURE_NOTHING[1].fetch_add(1, Ordering::Relaxed);
                    tells.tell(index, write, Told::Done(None));
                    continue;
                }
            };
            let texture = timed(5, || crate::resource::host_resource(resource));
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            // No free range in the blocks fits its host copy and no block
            // may be made: held back as when the card has no room.
            if crate::pool::no_hole() {
                refused += 1;
                host.texture_slot_held(index, write, frame + most);
                if refused > 1024 {
                    break;
                }
                continue;
            }
            let title_fills = rest(6, || texture.is_some_and(crate::texture::title_written));
            if !title_fills {
                at_once(true);
                // a render target, a depth or unordered access texture: the host's own
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[2].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            // A texture that has a staging buffer now is one draws read
            // through a table: they upload it, and check it at every
            // submission that samples it.
            let tabled = rest(6, || crate::texture::is_staged(resource));
            // The host copy holds these very bytes: nothing to upload.
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            let same = !tabled && timed(2, || crate::texture::unchanged(resource, first));
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::SAME);
                if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                    if let Some(copy) = crate::resource::host_copy(resource) {
                        sync.keep.push(copy);
                    }
                    sync.publish.push((index, handle, key));
                } else {
                    if shows_other && let Some(handle) = heap.handle(index) {
                        shown(2, || {
                            let _ = host.mirror(index, handle, true);
                        });
                    }
                    // Its bytes are in, or on the way there in a list before.
                    if late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource) {
                        if let Some(handle) = heap.handle(index) {
                            shown(1, || host.texture_slot_show_after(list, index, handle));
                        }
                    } else {
                        at_once(false);
                    }
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = rest(2, || {
                    let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                    memory.map(|(at, len)| (at, len, crate::texture::print(at, len)))
                });
                tells.tell(index, write, match memory {
                    Some((at, len, print)) => Told::Recheck(frame + again_in, (at, len), print, 0, frame),
                    None => Told::Done(again),
                });
                continue;
            }
            // The first upload of a texture no list has used: on a queue of
            // its own, and the slot shows it as soon as that has run.
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                rest(3, || {
                    crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
                })
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                rest(3, || {
                    if let Some(handle) = heap.handle(index) {
                        host.texture_slot_show_ahead(job, index, handle);
                    }
                    if let Taken::New(job) = ahead {
                        crate::texture::ahead::send(job);
                    }
                });
            }
            if ahead.is_none() && crate::residency::upload_refused() {
                served = false;
                break;
            }
            let late = late && ahead.is_none();
            let _ = crate::residency::take_staging_deferred();
            if let Some(view) = &view
                && ahead.is_none()
            {
                // (What was found mapped of it a moment ago is not asked
                // again, unless the host copy may need more.)
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                timed(3, || readable(list, sampled.kind, view));
                crate::texture::PICKING.set(None);
            }
            if ahead.is_none() && crate::pool::no_hole() {
                refused += 1;
                host.texture_slot_held(index, write, frame + most);
                if refused > 1024 {
                    break;
                }
                continue;
            }
            // A failed or deferred staging allocation leaves this slot due.
            // Publishing it or marking it served would lose the only retry for
            // some materials.
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                served = false;
                break;
            }
            if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                if let Some(copy) = crate::resource::host_copy(resource) {
                    sync.keep.push(copy);
                }
                sync.publish.push((index, handle, key));
            }
            if shows_other && let Some(handle) = heap.handle(index) {
                shown(2, || host.texture_slot_flip(list, index, handle));
            }
            if late && let Some(handle) = heap.handle(index) {
                shown(1, || host.texture_slot_show_after(list, index, handle));
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            // A texture view the host refuses removes the device: name it.
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = rest(6, crate::descriptor::host::device_removed)
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, id = "E-GPU-DRAW-HOST-DEVICE-WENT-WHILE-2", "the host device was found removed by the pass that makes textures picked by index ready (a poll after each slot: the removal may be older, so this slot is no sign of its cause); the slot it was at: {text}");
                crate::host::log_removal_context();
                return false;
            }
            let (bytes, whole) = rest(5, || crate::texture::staged(resource, there.is_none())).unwrap_or((0, true));
            // Not all of it there: looked at again next frame, and from
            // then on as a slot with nothing new (a placed texture: until
            // more of it is mapped; a texture object at an address the
            // title mapped: again in 120 frames, as before).
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                // Nothing was staged here, so nothing is counted or spent,
                // and the staging buffer stays: taking it away made the
                // next draw that reads the texture through a table stage,
                // detile and upload all of it once more.
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::TABLED);
                tells.tell(index, write, Told::Done(again));
                continue;
            }
            // Uploaded: the list holds the staging buffer until it has run;
            // a table read, or the next look at a texture not all mapped
            // yet, makes it anew. (Kept for those until now: every partly
            // streamed texture of the heap held a staging buffer of its full
            // size for good.)
            outcome(if ahead.is_some() { slot_outcome::AHEAD } else { slot_outcome::LISTED });
            let memory = rest(2, || {
                let memory = if again.is_none() && heap_recheck() { crate::texture::staged_memory(resource) } else { None };
                memory.map(|(at, len)| (at, len, crate::texture::print(at, len)))
            });
            let staged = rest(6, || crate::texture::unstage(resource));
            // Read by threads of ours from here, after the fingerprint for
            // the later look ([`crate::texture::ahead::read_ahead`]): not a
            // bake's, not one taken ahead, not one looked at again by
            // mapped bytes alone.
            if let Some(staging) = staged
                && crate::texture::ahead::read_ahead()
                && ahead.is_none()
                && sync.is_none()
                && !baking
                && memory.is_some()
            {
                crate::texture::ahead::read_soon(staging);
            }
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if room && since_asked >= 32 << 20 {
                since_asked = 0;
                let memory = rest(6, || crate::host::host().and_then(|h| h.video_memory()));
                room = crate::resource::room(memory);
                blocks_ok = crate::resource::blocks_room(memory);
                crate::pool::only_holes(!blocks_ok && !must_serve);
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            tells.tell(index, write, match memory {
                // Whole and uploaded: looked at again (see above).
                Some((at, len, print)) => Told::Recheck(frame + again_in, (at, len), print, 0, frame),
                None => Told::Done(again),
            });
        }
        // Told before anything after the loop looks at the queue.
        tells.flush();
        if sync.is_none() && baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        let took = began.elapsed().as_nanos() as u64;
        HEAP_TEXTURE_NANOS[4].fetch_add(took, Ordering::Relaxed);
        HEAP_TEXTURE_PASSES[3 + kind].fetch_add(took, Ordering::Relaxed);
        served
    }
}
