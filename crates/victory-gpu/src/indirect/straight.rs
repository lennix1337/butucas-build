//! Indirect executions that read the title's own arguments
//! (`VICTORY_CLAMP_SKIP=1`, off by default).
//!
//! Where the bytes are: the title's argument records are in a copy in the
//! card's memory (`Shadow::carded`), written there by the title's own
//! compute passes or sent up from the CPU's side by the refresh of the list.
//! Each execution of one record had them copied and bounded by a pass of ours
//! into a scratch buffer (the clamps of `super`), and read them from there:
//! 192 passes and their barriers a frame, 1.07 ms of the card in the replay of
//! the street frame (`--skip-clamps`). With the switch on, such an execution
//! reads the copy where it lies; the only thing left in the list is the wait
//! for every earlier shader write that the clamp made first (and only where
//! the title's own barrier just before has not made it: [`super::first_wait`]).
//! Who reads the result: the card's command processor, once, as the title meant.
//!
//! What the clamp did besides bounding: nothing the picture can see while
//! the records are the title's own. In the street save, 69 s of play with the
//! census on (`VICTORY_CLAMP_CENSUS=1`), 3,500 records a frame, and every
//! bound cut nothing: no draw of 2^23 vertices or more, no instances cut, no
//! dispatch cut or over 2^20 groups, no mesh dispatch over 65,535 groups or cut
//! in y or z, no record of all ones, no refusal by the list's budget. What the
//! clamp is for is a record that is not the title's (a pass we drop or
//! translate wrongly leaves whatever the memory held: a draw of four billion
//! vertices runs until the host resets the display driver). So the clamp
//! stays where such a record may be:
//!
//! - while a host pipeline is queued and not made (`pipeline::making`), and for
//!   [`quiet_for`] milliseconds (20 s) after, from the start of the process: a
//!   dispatch of a program not made yet is dropped, and the records it should
//!   have written are whatever the memory held (the loading and the first
//!   seconds of a world, where programs are still being made). Programs the
//!   host refused or left out on purpose are dropped every frame in the
//!   street (150 draws and dispatches a frame, the census above ran with
//!   them) and do not move the guard;
//! - for a record not 4-byte aligned, a stride below the kind's least, a
//!   count buffer, more than one record, or a copy that is not in the card's
//!   memory (the clamp's scratch buffer is where the card reads it fast).
//!
//! Not kept: the budget of a list (2^27 vertex instances or threads, over
//! which records run empty): that is the guard of a run of garbage records.
//!
//! Threads: the list threads, one execution at a time; the guard looks at the
//! drop counter and the clock once in 64 executions of a thread.
//!
//! `VICTORY_CLAMP_GONE=1` (off by default, live with `VICTORY_AB`) is the same
//! with the wait taken from the title instead of made by us. The wait above
//! cost more than the clamps it replaced (960 enhanced barriers a frame
//! against 130 clamp passes: card busy +1.85 ms live) because each execution
//! after a shader write needed one of ours. The title has made that wait
//! already: before it reads a buffer as indirect arguments it writes an
//! enhanced buffer barrier on it whose access after is `INDIRECT_ARGUMENT`
//! (seen in the logs of its barrier shapes: unordered access to indirect
//! argument, sync from all shading to execute indirect). We used to turn
//! that into one global unordered access barrier, which does not publish a
//! write to the command processor's read (the hang of the first version
//! above). With the switch such a group is made a buffer barrier on the
//! host copy, with the title's own scopes (`list::barrier_groups_scoped`,
//! what `VICTORY_BARRIER_PRECISE` does for every group), in place of the
//! global one, and the list notes the copy as made visible to indirect
//! reads ([`crate::draw::State::name_indirect`]). An execution of one record
//! that reads a copy so noted reads it where it lies and records nothing of
//! ours: no barrier, no pass. Any other (the copy not named in this list,
//! because the title waited in another list or the barrier was not
//! understood) is clamped as before. The note ends when a call that
//! also names indirect reads names the copy for something else, when
//! something is copied to a title buffer, and at the list's reset.
//!
//! A copy no shader can write (its host buffer was made without unordered
//! access, [`crate::shadow::Shadow::shaders_cannot_write`]) is read where it
//! lies whether a barrier named it or not, while its bytes come only through
//! the up queue's fenced copies ([`crate::host::copies_arrive_fenced`]): it
//! holds what the title's CPU wrote, so there is no producer to wait for and
//! no record that the title did not compute. The flags are the buffer's own
//! and do not change, so no list recorded later can make the claim wrong.
//!
//! Trust: a shader write to the arguments after the title's
//! barrier and before the read, with no barrier of the title's between, would
//! be a race on the console too.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// Whether executions read the title's records where they lie
/// (`VICTORY_CLAMP_SKIP=1`; `VICTORY_AB=<s>,VICTORY_CLAMP_SKIP` in an `ab`
/// build). With it off every execution is clamped as before.
pub(crate) fn on() -> bool {
    crate::toggled_off!("VICTORY_CLAMP_SKIP") || gone()
}

/// Whether the wait comes from the title's own barriers (`VICTORY_CLAMP_GONE=1`,
/// see above; `VICTORY_AB=<s>,VICTORY_CLAMP_GONE` in an `ab` build).
pub(crate) fn gone() -> bool {
    (crate::toggled_off!("VICTORY_CLAMP_GONE") || crate::toggled_off!("VICTORY_CLAMP_PROVED")) && enhanced_barriers()
}

/// Whether the notes follow the rule the title's own barrier builder obeys, per barrier and per write
/// (`VICTORY_CLAMP_PROVED=1`, off by default, read once; `VICTORY_AB=<s>,VICTORY_CLAMP_PROVED` in an `ab` build).
/// It replaces the notes of `VICTORY_CLAMP_GONE` (and ignores `VICTORY_CLAMP_CARRY` and `VICTORY_CLAMP_RANGE`):
///
/// - The title moves a buffer between states with whole-buffer barriers (offset 0, size all: read from the title's own
///   barrier builder and its table from states to sync and access bits, which are in the title folder's notes). Only a
///   barrier whose sync after has the execute-indirect stage and whose access after has the indirect-argument bit,
///   and whose sync before has the shading stages that produce, publishes writes to the front end
///   ([`crate::list::enhanced::Scoped::publishes`]). Barriers seen in its logs that do: unordered access to
///   indirect (0x10 to 0x200), to indirect and shader resource (0x10 to 0x280), and to indirect, shader resource and
///   unordered access (0x10 to 0x290, the last one readable and writable at once). A unordered access to unordered
///   access barrier (the one between a write and its read in a state that is both) publishes nothing.
/// - A note is a title address range, the buffer the barrier named, in this list only. It ends at the next barrier on
///   an overlapping buffer (whatever it asks for: leaving the state is how the title opens a write, and an overlap
///   is how another buffer would write the same bytes), at a copy into it, and at the list's reset. A buffer the
///   barrier made readable and writable at once ("volatile") also ends at the next dispatch, draw that stores, or
///   indirect execution of ours or the title's that may store, because nothing the title asks for sits between
///   that write and the read.
pub(crate) fn proved() -> bool {
    crate::toggled_off!("VICTORY_CLAMP_PROVED") && enhanced_barriers()
}

/// A selection candidate has a covering title barrier (19: read-only, 20: also writable).
/// It is counted before the layout and quiet guards, so this is not an admitted or recorded straight read.
pub(crate) fn proved_candidate(volatile: bool) {
    COUNTS[19 + usize::from(volatile)].fetch_add(1, Relaxed);
}

/// Whether the device has enhanced barriers: without them a buffer barrier
/// here is an unordered access barrier, which does not make a write visible to
/// the command processor's read of arguments (the hang above). Not known
/// before the host is up: off until it is.
fn enhanced_barriers() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&yes) = SUPPORTED.get() {
        return yes;
    }
    let Some(host) = crate::host::host() else { return false };
    *SUPPORTED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        }
        .is_ok()
            && o.EnhancedBarriersSupported.as_bool()
    })
}

/// Whether an execution on a copy the title names for indirect reads in
/// another list or frame reads it where it lies (`VICTORY_CLAMP_CARRY=1`, off
/// by default, read once; needs `VICTORY_CLAMP_GONE`). It rests on the title
/// naming a copy for every shader write of it if it ever names it, which is
/// not proved.
pub(crate) fn carry() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !proved() && *ON.get_or_init(|| std::env::var("VICTORY_CLAMP_CARRY").is_ok_and(|v| v == "1"))
}

/// Whether a title barrier that names indirect reads on a buffer no single host copy covers (another buffer or a
/// window overlaps it, so `shadow::title_cover` cannot tell) notes its address range as made visible to
/// indirect reads, and an execution whose record lies in a noted range reads it where it lies
/// (`VICTORY_CLAMP_RANGE=1`, off by default, read once; `VICTORY_AB=<s>,VICTORY_CLAMP_RANGE` in an `ab` build;
/// needs `VICTORY_CLAMP_GONE`). Until now such a barrier was made one global barrier for the front end and
/// noted no copy, so every execution after it kept its clamp (the street, 2,100 of 3,800 executions a frame,
/// "no barrier ever named the copy"). The barrier itself is unchanged, so it publishes every earlier shader write
/// to the command processor whatever the range; the note says only which reads the title ordered after it.
/// Same trust as the notes by copy: a shader write into a noted range after the barrier and before the read, with
/// no barrier of the title's between, would be a race on the console too. The note ends at a copy into the
/// range, at a title barrier on the same buffer that names no indirect reads, and at the list's reset;
/// with `VICTORY_CLAMP_CARRY` it also lasts across lists and frames, as the notes by copy do.
pub(crate) fn range_on() -> bool {
    crate::toggled_off!("VICTORY_CLAMP_RANGE") && gone() && !proved()
}

/// The address ranges a barrier of the title's ever named for indirect reads, in this process (a census of 1,024
/// at most, merged when equal; for `VICTORY_CLAMP_CARRY`).
static EVER_RANGES: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());

/// Notes `[from, to)` as ever named (`remember`), or whether `[from, to)` lies in a range that was.
pub(crate) fn ever_range(from: u64, to: u64, remember: bool) -> bool {
    let mut ever = EVER_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    if remember {
        if !ever.iter().any(|&(f, t)| f <= from && to <= t) && ever.len() < 1024 {
            ever.push((from, to));
        }
        return true;
    }
    ever.iter().any(|&(f, t)| f <= from && to <= t)
}

/// An execution read, where it lies, a record in a range a title barrier named for indirect reads (17).
pub(crate) fn ranged() {
    COUNTS[17].fetch_add(1, Relaxed);
}

/// An execution that stays clamped came after a title barrier in this list that names indirect reads on
/// the whole of memory (a global group), which no note covers (18): what a note of "everything" would take.
pub(crate) fn after_global() {
    COUNTS[18].fetch_add(1, Relaxed);
}

/// The access bit of an indirect argument read (`D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT`).
pub(crate) const INDIRECT_ARGUMENT: u32 = 0x200;

/// Milliseconds with no host pipeline being made after which a clamp may be left out
/// (`VICTORY_CLAMP_SKIP_QUIET_MS`, 20,000).
fn quiet_for() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_CLAMP_SKIP_QUIET_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000)
    })
}

/// Executions that read the title's records (0), that waited first (1), that
/// kept their clamp for a layout or a copy (2), for a pipeline being made (3),
/// for a copy no barrier of the title's named for indirect reads (4);
/// title barriers made buffer barriers that name one (5).
static COUNTS: [crate::sharded::Counter; 21] = [const { crate::sharded::Counter::new() }; 21];

/// Executions read where they lie because the title names their copy for
/// indirect reads in another list or an earlier frame (15), and title
/// barriers made one global barrier that publishes to the front end (16).
pub(crate) fn carried() {
    COUNTS[15].fetch_add(1, Relaxed);
}

pub(crate) fn global_extra() {
    COUNTS[16].fetch_add(1, Relaxed);
}

/// An execution read, where it lies, a copy no shader can write (12), counted
/// among the unnamed it would have been; and of the unnamed that stayed
/// clamped, those whose copy shaders can write but none was declared to yet
/// (13) and those a shader was declared to write (14).
pub(crate) fn unwritable() {
    COUNTS[12].fetch_add(1, Relaxed);
}

/// Of an execution that stays clamped: whether shaders were declared to write its copy.
pub(crate) fn writable(declared: bool) {
    COUNTS[13 + usize::from(declared)].fetch_add(1, Relaxed);
}

/// Why an execution was clamped for want of a barrier of the title's that
/// named its copy (counts 6 to 8 of [`COUNTS`]; census of what the 4 % of
/// the first live run left out): no barrier of the title's ever named the
/// copy (its group was not read, the cover of its buffer was unknown, or it
/// names another copy: see 9 to 11), a barrier named it in another list, or
/// one named it in this list and a copy into it ended the note since.
pub(crate) const NEVER: usize = 0;
pub(crate) const OTHER_LIST: usize = 1;
pub(crate) const CLEARED: usize = 2;

/// The copies a barrier of the title's ever named for indirect reads, in this
/// process (a census of 4,096 at most; read only to tell a reason).
static EVER: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn ever_named(id: u64, remember: bool) -> bool {
    let mut ever = EVER.lock().unwrap_or_else(|e| e.into_inner());
    if remember {
        if !ever.contains(&id) && ever.len() < 4096 {
            ever.push(id);
        }
        return true;
    }
    ever.contains(&id)
}

/// A title barrier that names indirect reads was not made a buffer barrier:
/// its resource has no bytes we know (0), another buffer overlaps it or a
/// window does (1), or no host copy lies over it (2).
pub(crate) fn unresolved(why: usize) {
    COUNTS[9 + why].fetch_add(1, Relaxed);
}

/// A title barrier group was made buffer barriers that name indirect reads.
pub(crate) fn named_group() {
    COUNTS[5].fetch_add(1, Relaxed);
}
/// When a host pipeline was last being made (ms from the start).
static CHANGED: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Whether no host pipeline was queued and not yet made for [`quiet_for`] milliseconds.
fn quiet() -> bool {
    thread_local! {
        static LOOK: std::cell::Cell<(u32, bool)> = const { std::cell::Cell::new((0, false)) };
    }
    LOOK.with(|look| {
        let (n, was) = look.get();
        let now = if n % 64 == 0 {
            let now = now_ms();
            if crate::pipeline::making() > 0 {
                CHANGED.store(now, Relaxed);
            }
            now.saturating_sub(CHANGED.load(Relaxed)) >= quiet_for()
        } else {
            was
        };
        look.set((n.wrapping_add(1), now));
        now
    })
}

/// Whether the execution of `max` records of `kind` at `offset` of a copy,
/// `stride` apart, may read them where they lie ([`wait`] follows).
pub(crate) fn take(
    (kind, stride, max): (u32, u32, u32),
    offset: u64,
    counted: bool,
    carded: bool,
    unnamed: Option<usize>,
) -> bool {
    if counted || max != 1 || !carded || super::validate_layout((kind, stride, 1), offset, None).is_none() {
        COUNTS[2].fetch_add(1, Relaxed);
        return false;
    }
    if let Some(why) = unnamed {
        COUNTS[4].fetch_add(1, Relaxed);
        COUNTS[6 + why].fetch_add(1, Relaxed);
        return false;
    }
    if !quiet() {
        COUNTS[3].fetch_add(1, Relaxed);
        return false;
    }
    COUNTS[0].fetch_add(1, Relaxed);
    true
}

/// Before an execution that reads the title's records of `buffer`, when
/// shaders may have written them since the last one: the wait for every
/// earlier shader write that the clamp made first (unless the title's own
/// barrier just before is that wait), and then the buffer's writes made
/// visible to the card's front end, which reads arguments before the
/// shaders' own units see a plain unordered-access barrier (the sync of an
/// execution of arguments; the clamp's pass read them as a shader would).
pub(crate) fn wait(list: &HostList, buffer: &ID3D12Resource) {
    if super::first_wait(list) {
        // SAFETY: an open list; a barrier on every unordered-access resource.
        unsafe { list.list.barriers(&[super::uav_barrier()]) };
        list.list.waited();
    }
    // The scopes: everything before, to the execution of arguments; writes
    // by shaders and copies, to reads as indirect arguments.
    let scope = [
        D3D12_BARRIER_SYNC_ALL.0 as u32,
        D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 as u32,
        (D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_DEST).0 as u32,
        D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 as u32,
    ];
    list.keep_resource(buffer);
    // SAFETY: an open list; the buffer is held by it.
    unsafe { list.list.buffer_barriers(&[(buffer, scope)]) };
    COUNTS[1].fetch_add(1, Relaxed);
}

/// Actual host ExecuteIndirect commands recorded, split by the argument backing.
/// This is not a GPU completion receipt: a closed list can still be abandoned.
/// Merged calls contribute one command and the number of records they name.
struct Recorded {
    counts: [AtomicU64; 4],
}

impl Recorded {
    const fn new() -> Self {
        Self { counts: [const { AtomicU64::new(0) }; 4] }
    }

    fn add(&self, straight: bool, records: u32) {
        let i = if straight { 0 } else { 2 };
        self.counts[i].fetch_add(1, Relaxed);
        self.counts[i + 1].fetch_add(u64::from(records), Relaxed);
    }

    fn drain(&self) -> [u64; 4] {
        std::array::from_fn(|i| self.counts[i].swap(0, Relaxed))
    }
}

static RECORDED: Recorded = Recorded::new();

/// VICTORY_INDIRECT_PATH_CENSUS=1: count actual recording, including held
/// merges, separately from selector admission and clamp-pass diagnostics.
pub(crate) fn recorded(straight: bool, records: u32) {
    if crate::asked_for!("VICTORY_INDIRECT_PATH_CENSUS") {
        RECORDED.add(straight, records);
    }
}

/// The frame line: selector candidates and admissions, per frame.
pub(crate) fn line(frames: f64) {
    let [direct_calls, direct_records, scratch_calls, scratch_records] =
        RECORDED.drain().map(|n| n as f64 / frames);
    if direct_calls + scratch_calls != 0.0 {
        tracing::info!(
            "host ExecuteIndirect recorded per frame (not GPU completion): title backing {direct_calls:.0} calls, {direct_records:.0} maximum records; compatibility scratch {scratch_calls:.0} calls, {scratch_records:.0} maximum records"
        );
    }
    let [straight, waited, layout, recent, unnamed, groups, never, other, cleared, no_bytes, overlap, no_copy, unwritable, idle, written, carried, global, ranged, after_global, clean, volatile] =
        std::array::from_fn::<f64, 21, _>(|i| COUNTS[i].take() as f64 / frames);
    if !on() && straight + layout + recent + unnamed + groups == 0.0 {
        return;
    }
    tracing::info!(
        "indirect selections admitted to read the title's records without a clamp (VICTORY_CLAMP_SKIP: now {}, VICTORY_CLAMP_GONE: now {}), per frame: \
         {straight:.0}, {waited:.0} of them after a wait of ours; clamped as before for their layout or copy {layout:.0}, \
         while or within {} s of a pipeline being made {recent:.0}, for a copy the title's barriers did not name for indirect reads {unnamed:.0}; \
         title barrier groups made buffer barriers that name indirect reads {groups:.0}; of the unnamed: no barrier ever named the copy {never:.0}, \
         named in another list {other:.0}, named here and ended (by a copy into it, or with VICTORY_CLAMP_PROVED by a barrier on an overlapping buffer or a shader write) {cleared:.0}; naming barriers left global for want of bytes {no_bytes:.0}, \
         for an overlapping buffer or window {overlap:.0}, for no host copy {no_copy:.0}; of the straight, on copies no shader can write (made without \
         unordered access) {unwritable:.0}; of the clamped, on copies shaders can write: none declared yet {idle:.0}, declared {written:.0}; of the straight, on a copy the title names in another list or an earlier frame {carried:.0}; \
         title barriers made one global barrier for the front end {global:.0}; of the straight, on a record in an address range a title barrier named (VICTORY_CLAMP_RANGE: now {}) {ranged:.0}; of the clamped, after a global title barrier that names indirect reads in the same list {after_global:.0}; \
         VICTORY_CLAMP_PROVED: now {}, barrier-proof candidates before layout and pipeline quiet checks: readable only {clean:.0}, readable and writable with no shader write since {volatile:.0}",
        if on() { "on" } else { "off" },
        if gone() { "on" } else { "off" },
        quiet_for() / 1000,
        if range_on() { "on" } else { "off" },
        if proved() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod recorded_tests {
    use super::Recorded;

    #[test]
    fn physical_commands_distinguish_backing_and_merged_records() {
        let counts = Recorded::new();
        counts.add(true, 1);
        counts.add(true, 5);
        counts.add(false, 3);
        assert_eq!(counts.drain(), [2, 6, 1, 3]);
        assert_eq!(counts.drain(), [0; 4]);
    }
}
