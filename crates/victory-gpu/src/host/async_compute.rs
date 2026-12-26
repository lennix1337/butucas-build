//! `VICTORY_ASYNC_COMPUTE=1`: the title's compute queues run on a host queue
//! of the compute type, beside the direct queue (off by default; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_ASYNC_COMPUTE` in a diagnostics build).
//!
//! Before it every submission of every title queue went to the one host direct
//! queue, in the order the layer sent them, so the card could not run a
//! compute submission beside the drawing it was independent of. The console
//! runs them side by side (the title is written for it), and the card was
//! measured busy for 86% of a frame at 76 to 95 W of 220: not saturated.
//!
//! What it does, in the order the bytes and the work go:
//!
//! 1. **The list's type is its queue's.** A D3D12 list runs only on a queue of
//!    its own type (a compute list on the direct queue removes the device,
//!    `examples/list_type_probe.rs` shows it), and the type is fixed when the
//!    list is made, which is long before anything says what the submission
//!    holds. So a host list is made as a compute list when the title's list
//!    is one ([`engine_for`]) and the switch is on, and from then on goes to
//!    the compute queue whatever it turns out to need. What a compute list
//!    cannot do is handled where it arises, below, or refused honestly
//!    ([`unsupported`]: it says why, once, and the switch goes off for the
//!    lists made after it; those that exist keep their queue).
//! 2. **States.** A compute queue may only move a resource between compute
//!    states ([`two_queues::COMPUTE_STATES`]). The layer keeps a title
//!    texture in the state of its last use, which a drawing list may have
//!    left as a render target or a pixel shader read. A compute list's own
//!    commands are restricted to compute states where they are recorded
//!    (`HostList::for_engine`: the pixel read becomes the non-pixel one, the
//!    texture's both read states of a shader read lose the pixel half). Its
//!    prelude (the moves from the real states) is split by what a compute
//!    queue may do: the moves out of or into a drawing state are recorded in
//!    a direct list, the handoff, which runs first on the direct queue;
//!    the rest stays in a compute prelude in front of the list.
//! 3. **Fences.** A submission is a sequence of segments, one per run of lists
//!    of one type ([`program`]). Between two segments on different queues
//!    there is a wait of the later one for a signal behind the earlier one,
//!    on a fence of ours per queue (`ld` signalled by the direct queue,
//!    `lc` by the compute queue; values only rise). What the layer itself
//!    puts between submissions comes from [`Deps`], one wait of a queue for
//!    the last signal of the other behind what the submission shares with it:
//!    a texture it names (their states move in submission order), the copies
//!    in the card's memory and their compare (hashes are read and written in
//!    order), the steps done on the card, tile mappings, a memory value that
//!    a flight on the other queue will write, and what is ours (the present).
//!    The title's own fences are not mirrored on the card: its waits are
//!    held on the CPU until what they wait for has landed (`crate::queue`),
//!    which is later than any wait of the card would end.
//! 4. **Completion stays one number.** The line of flights, the relay and
//!    every settle go by the value `fence` has reached. A submission with a
//!    compute part ends on the direct queue's fence through the retire queue
//!    (a copy queue that only waits and signals): it waits for the signals of
//!    its parts and then signals its number, in the order of the numbers, so
//!    that the value only rises and "it reached N" still means "everything up
//!    to N has run". A direct-only submission signals the number itself, as
//!    before, as long as no earlier submission is still to be retired that
//!    way; with no compute list made the code does what it did.
//!
//! Where the bytes are: none move here. Lists of ours that touch the card's
//! copies of the title's memory stay on the direct queue (the sends that bring
//! changed bytes up, the card steps) and are waited for by the compute lists
//! behind them; the compare after a compute submission is recorded as a
//! compute list and runs behind its lists on the compute queue, and the
//! next sends wait for it ([`before_sends`]).
//!
//! Not done, said plainly: the depth plane's pass (a draw) cannot be recorded
//! in a compute list; DLSS in a compute list stays with the title's own
//! upscaling (`crate::streamline::upscale`); the title list that asked for DLSS is pinned to direct host lists from its
//! next reset (`crate::list::pin_direct`); without
//! `VICTORY_LATE_WAIT`, or when the title's submissions do not all reach the host
//! through the late path (`VICTORY_CUT_WAITS=0`, `VICTORY_SPLIT_WAITS=0` or
//! `VICTORY_QUEUE_WAIT=0` without `VICTORY_ASYNC_SUBMIT`: the synchronous path
//! puts every list on the direct queue), the switch does nothing.
//!
//! Orders the calls keep, because the numbers of `ld` are taken when a
//! submission is handed over and signalled when the send thread runs it: what
//! the layer puts on the direct queue inline (tile mappings and the signal
//! behind them, the sends' list, the relay's fetch) goes after the send
//! thread was waited for, and the fetch waits for the compute parts of the
//! flights it claims to have run behind ([`before_fetch`]).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::two_queues::{COMPUTE, COMPUTE_STATES, Engine, Why};
use super::*;

/// Whether the switch was asked for (`VICTORY_ASYNC_COMPUTE=1`; with
/// `VICTORY_AB` naming it, on and off while the title runs). Lists made while
/// it is on are compute lists and stay so; a list made while it is off is
/// a direct list as before, so the toggle is safe at any moment.
fn asked() -> bool {
    crate::asked_for!("VICTORY_ASYNC_COMPUTE")
}

/// [`unsupported`] was said: no list is made as a compute list from then on.
static BROKEN: AtomicBool = AtomicBool::new(false);

/// A compute host list was made: flights are tracked from then on even if
/// the switch goes off, because compute flights may still be in the air.
static EVER: AtomicBool = AtomicBool::new(false);

/// Whether title compute lists are made as compute lists now.
///
/// Besides the switch, a working queue and `VICTORY_LATE_WAIT`, every
/// submission of a title queue must reach the host through
/// `Host::execute_late` / `execute_parts` (the path that runs [`flight`]):
/// the synchronous `Host::execute` puts the lists on the direct queue whatever
/// their type, which removes the device for a compute list. That is so when
/// the lists are cut at their waits (`queue::cuts`, on unless
/// `VICTORY_CUT_WAITS=0`, `VICTORY_SPLIT_WAITS=0` or `VICTORY_QUEUE_WAIT=0`)
/// or the queue's line is the thread's (`VICTORY_ASYNC_SUBMIT`).
pub(crate) fn on() -> bool {
    asked()
        && !BROKEN.load(Relaxed)
        && late()
        && (crate::queue::cuts() || crate::queue::through_the_line())
        && state().is_some()
}

/// The queue a host list for a title list of type `kind` is made for.
pub(crate) fn engine_for(kind: u32) -> Engine {
    if kind == COMPUTE && on() {
        EVER.store(true, Relaxed);
        Engine::Compute
    } else {
        Engine::Direct
    }
}

/// Whether the thread that makes host lists ahead should keep compute ones.
pub(crate) fn lists_wanted() -> bool {
    EVER.load(Relaxed) && on()
}

/// `VICTORY_ASYNC_NO_ORDER=1`, a bound and not a fix (off by default, read
/// once per switch, A/B-able with `VICTORY_AB=<s>,VICTORY_ASYNC_COMPUTE,VICTORY_ASYNC_NO_ORDER`):
/// with `VICTORY_ASYNC_COMPUTE` on, the two queues wait for each other only
/// for the title's own memory values (`Why::Value`) and for the handoff of a
/// texture's state (the direct queue's signal before a compute part). Dropped:
/// the layer's waits of both queues from `Deps::place` (copies, steps,
/// textures, tiles, ours), the compute part's wait for the sends' list, the
/// direct queue's waits for the compute queue before the sends, tile mappings
/// and the relay's fetch, and the direct tail's wait for the compute lists of
/// its own submission. Kept: the retire queue and its host fence order. The
/// picture can be wrong (a send may overwrite bytes or hashes a compute list
/// still reads); it measures what the layer's order costs the card
/// (claude/async-live: the trace of the live switch shows the queues running
/// 1 ms of 6.6 s together, the replay's two queues overlap by design).
fn no_order() -> bool {
    crate::asked_for!("VICTORY_ASYNC_NO_ORDER")
}

/// `VICTORY_ASYNC_RANGES=1` (off by default, read once, needs
/// `VICTORY_ASYNC_COMPUTE`; A/B-able): the direct queue waits for the compute
/// queue before the sends' list, and for a submission's copies in the card's
/// memory, only when the pieces concerned meet the pieces (of the copies in
/// the card's memory) that a compute submission still in the air declared,
/// compared or fetches ([`Span`]); not for the last one with copies, as
/// before. The title may not write what a list of its reads or writes until
/// it is told the list ran (rule 2), so a send or a compare that meets no
/// piece of an unfinished compute submission has no hazard of its own with it;
/// one that meets a piece (the ring memory the title gave to a new frame,
/// whose hashes the compare is still renewing) keeps its wait (rule 3). What
/// stays: the waits for tile mappings, the fetch, steps, textures, ours and
/// values. Not covered, as in the replay's two queues: the resource-state
/// moves the sends' list makes on a copy's whole buffer while a compute list
/// reads another piece of it.
fn ranges() -> bool {
    crate::asked_for!("VICTORY_ASYNC_RANGES")
}

/// `VICTORY_ASYNC_READS=1` (off by default, read once; does nothing unless `VICTORY_ASYNC_COMPUTE=1` was set at the
/// start too, so that no list is recorded without its moves noted): a texture both queues only
/// sample does not order them. Before, a submission waited for the other queue's last one that named a texture it
/// names, sampled or not (3.8 such waits a frame in the run of 19/12). With it, per texture and queue: a submission
/// that only samples it waits for the other queue's last one that did more than sample it, one that does more waits
/// for the other queue's last use of any kind. Only sampled: a texture no shader can write (no render target, depth
/// or unordered access flag), in one read state at the start and the end of every list of the submission that names
/// it, moved by none of them, and neither moved nor filled by their preludes. Not judged, so as before: everything
/// else. Not shown: what another part of the layer moves in a list of its own on the drawing queue, outside the
/// lists' states. Never run in the game; the replay does not run this path, and no test or run has checked which
/// textures a submission is judged to only sample ([`two_queues::probe`]): the test of this file covers the wait rule.
pub(super) fn reads_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_ASYNC_READS") && crate::switch::on("VICTORY_ASYNC_COMPUTE"))
}

/// Whether [`ranges`] is on and the switch it needs works.
pub(super) fn ranges_on() -> bool {
    ranges() && tracking()
}

/// Pieces `first..end` of one copy of title memory in the card's memory
/// (`shadow` is its address, only compared).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Span {
    pub(super) shadow: usize,
    pub(super) first: u32,
    pub(super) end: u32,
}

/// The spans sorted and merged, for [`meets`].
pub(super) fn normalize(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable();
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(last) if last.shadow == s.shadow && s.first <= last.end => last.end = last.end.max(s.end),
            _ => out.push(s),
        }
    }
    out
}

/// Whether two normalized lists of spans share a piece.
pub(super) fn meets(a: &[Span], b: &[Span]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (x, y) = (a[i], b[j]);
        if x.shadow != y.shadow {
            if x.shadow < y.shadow {
                i += 1;
            } else {
                j += 1;
            }
        } else if x.end <= y.first {
            i += 1;
        } else if y.end <= x.first {
            j += 1;
        } else {
            return true;
        }
    }
    false
}

/// The pieces the sends' list touches: `whole` copies entirely, the rest by
/// their ranges (a copy with very many ranges as a whole).
pub(super) fn spans_of_sends(
    dirty: &[(std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)],
    whole: &[std::sync::Arc<crate::shadow::Shadow>],
) -> Vec<Span> {
    let mut spans = Vec::new();
    for (shadow, ranges) in dirty {
        let id = std::sync::Arc::as_ptr(shadow) as usize;
        if ranges.is_empty() {
            continue;
        }
        if ranges.len() > 2048 || whole.iter().any(|s| std::sync::Arc::ptr_eq(s, shadow)) {
            spans.push(Span { shadow: id, first: 0, end: u32::MAX });
            continue;
        }
        for &(a, b) in ranges {
            let run = shadow.card_run(a, b);
            spans.push(Span { shadow: id, first: run.first, end: run.first.saturating_add(run.pieces.max(1)) });
        }
    }
    normalize(spans)
}

/// The spans of a plan's ranges (shadow, first piece, pieces), normalized; none
/// without [`ranges`].
pub(super) fn plan_spans<'a>(ranges: impl Iterator<Item = (&'a std::sync::Arc<crate::shadow::Shadow>, u32, u32)>) -> Vec<Span> {
    if !ranges_on() {
        return Vec::new();
    }
    normalize(
        ranges
            .map(|(shadow, first, pieces)| Span { shadow: std::sync::Arc::as_ptr(shadow) as usize, first, end: first.saturating_add(pieces.max(1)) })
            .collect(),
    )
}

/// Whether submissions are followed for what they share between the queues:
/// the switch is on, or compute lists were made and may still be in the air.
pub(crate) fn tracking() -> bool {
    EVER.load(Relaxed) || asked()
}

/// Something a compute list cannot hold was asked of one: said once per
/// reason, and no compute list is made from now on. What was asked is not
/// recorded (the caller leaves it out), so the submission it is in is wrong
/// the way the log says, and the next ones are as before.
pub(crate) fn unsupported(what: &str) {
    if !BROKEN.swap(true, Relaxed) {
        if workload_receipt::async_link::enabled() { workload_receipt::gap("async-title-operation-unsupported", 0); }
        tracing::warn!(
            id = "E-GPU-HOST-ASYNC-COMPUTE-VICTORY-ASYNC-COMPUTE-TITLE",
            "VICTORY_ASYNC_COMPUTE: {what}; the title's compute lists are direct lists from now on (the ones made already still run on the compute queue)"
        );
    }
}

/// The compute queue, the retire queue and the fences between the queues.
pub(super) struct State {
    pub(super) queue: ID3D12CommandQueue,
    /// A copy queue: it waits for the signals of a submission's parts and
    /// signals the host fence, in order.
    retire: ID3D12CommandQueue,
    /// Signalled by the direct queue behind a segment another queue waits for.
    ld: ID3D12Fence,
    /// Signalled by the compute queue behind each of its segments.
    lc: ID3D12Fence,
    /// The last value taken on `ld` and `lc`.
    next: [AtomicU64; 2],
}

// SAFETY: D3D12 queues and fences are free-threaded.
unsafe impl Send for State {}
// SAFETY: as above.
unsafe impl Sync for State {}

static STATE: OnceLock<Option<State>> = OnceLock::new();

/// The queues, made at the first ask; `None` if they could not be made.
pub(super) fn state() -> Option<&'static State> {
    STATE
        .get_or_init(|| {
            let host = host()?;
            // SAFETY: plain object creation on the host device.
            let made = unsafe {
                (|| -> windows::core::Result<State> {
                    let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                        ..Default::default()
                    })?;
                    #[cfg(feature = "ab")]
                    crate::replay::passes::queue(&queue, 'c');
                    let retire: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COPY,
                        ..Default::default()
                    })?;
                    Ok(State {
                        queue,
                        retire,
                        ld: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                        lc: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                        next: [AtomicU64::new(0), AtomicU64::new(0)],
                    })
                })()
            };
            match made {
                Ok(state) => {
                    tracing::info!("the title's compute lists run on a host compute queue (VICTORY_ASYNC_COMPUTE=1)");
                    Some(state)
                }
                Err(e) => {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-ASYNC-COMPUTE-HOST-COMPUTE-QUEUE-VICTORY", "no host compute queue (VICTORY_ASYNC_COMPUTE=1): the title's compute lists stay on the direct queue");
                    None
                }
            }
        })
        .as_ref()
}

/// What a wait or signal is on.
#[derive(Clone, Debug)]
pub(super) enum F {
    /// The host fence (the numbers of submissions).
    Host,
    Ld,
    Lc,
    /// A fence of someone else's (the heaps' records).
    Other(ID3D12Fence),
}

impl PartialEq for F {
    fn eq(&self, other: &F) -> bool {
        match (self, other) {
            (F::Host, F::Host) | (F::Ld, F::Ld) | (F::Lc, F::Lc) => true,
            (F::Other(a), F::Other(b)) => a.as_raw() == b.as_raw(),
            _ => false,
        }
    }
}

/// One call to a queue of a submission, in the order they are made.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Op {
    Wait(Engine, F, u64),
    /// `ExecuteCommandLists` of the lists `from..to` of the submission.
    Exec(Engine, usize, usize),
    Signal(Engine, F, u64),
    /// On the retire queue.
    RetireWait(F, u64),
    RetireSignal(F, u64),
}

/// How a submission's part on one queue is known to be done: the direct
/// queue's by the host fence reaching the number of the submission (it signals
/// that itself) or by `ld`; the compute queue's by `lc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tok {
    Host(u64),
    Link(u64),
}

/// A submission as the dependencies remember it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Parts {
    /// Its number among the submissions started ([`two_queues::Ask::number`]).
    pub(super) number: u64,
    /// Its part on the direct queue, if it has one.
    pub(super) d: Option<Tok>,
    /// Its part on the compute queue: the value of `lc` behind it (0: none).
    pub(super) c: u64,
}

/// A wait of a queue, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct W {
    pub(super) f: Fw,
    pub(super) value: u64,
    pub(super) why: Why,
}

/// The fences a wait is on (`F` without the foreign one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fw {
    Host,
    Ld,
    Lc,
}

impl From<Fw> for F {
    fn from(f: Fw) -> F {
        match f {
            Fw::Host => F::Host,
            Fw::Ld => F::Ld,
            Fw::Lc => F::Lc,
        }
    }
}

/// What the layer knows of a submission before its lists are sent.
pub(super) struct Ask<'a> {
    pub(super) number: u64,
    /// The submission has a part on the direct queue, and on the compute queue.
    pub(super) has: [bool; 2],
    /// Ours (the present's copy) rather than a title queue's.
    pub(super) ours: bool,
    /// Steps of it are done on the card behind the flights.
    pub(super) steps: bool,
    /// Tile mappings were made while it was prepared.
    pub(super) tiles: bool,
    /// It has sends to copies in the card's memory, or a compare behind it.
    pub(super) card: bool,
    /// The host textures its lists name.
    pub(super) textures: &'a [usize],
    /// With [`reads_on`]: those of them it only samples, sorted; `None` with the switch off.
    pub(super) reading: Option<&'a [usize]>,
    /// The number of the submission whose bottom-of-pipe write met a wait it
    /// passed (0: none).
    pub(super) after: u64,
    /// With [`ranges`]: the pieces of its copies in the card's memory that it
    /// compares or fetches, normalized.
    pub(super) spans: &'a [Span],
    pub(super) rt_read: bool,
    pub(super) rt_write: bool,
}

/// How many submissions are remembered for the waits for memory values.
const REMEMBERED: usize = 4096;

/// What each queue waits behind already, and what the last submissions
/// shared with it ([`Deps::place`]).
#[derive(Default)]
pub(super) struct Deps {
    /// The last submission with a part on each queue, and the last of them
    /// with copies in the card's memory.
    last: [Option<Parts>; 2],
    card: [Option<Parts>; 2],
    // Keep writers separately: a newer read must not hide an older write
    // when a traversal on the other queue needs that write to be complete.
    rt_access: [Option<Parts>; 2],
    rt_writer: [Option<Parts>; 2],
    /// The last submission that named each texture.
    textures: HashMap<usize, Parts>,
    /// With [`reads_on`], per texture and queue: the last submission with a part there that named it, and the last
    /// that did more than sample it.
    used: HashMap<usize, [Option<Parts>; 2]>,
    written: HashMap<usize, [Option<Parts>; 2]>,
    recent: VecDeque<Parts>,
    /// The highest value each queue waits for already: what the direct queue
    /// waits of `lc`, what the compute queue waits of the host fence and `ld`.
    waited_lc: u64,
    waited_host: u64,
    waited_ld: u64,
    /// The value of `ld` behind tile mappings made on the direct queue that
    /// the compute queue has not been told to wait for yet (0: none). Tile
    /// mappings are made inline on the direct queue, so a later submission
    /// with a compute part waits for them even if the one that made them had
    /// none ([`note_tiles`]).
    tiles_ld: u64,
    /// `(host fence value, lc value)` of the submissions with a compute part,
    /// in order: what a fetch behind flights up to a fence value waits for.
    computed: VecDeque<(u64, u64)>,
    /// With [`ranges`]: the number, the `lc` value and the spans of the
    /// submissions with a compute part and copies in the card's memory.
    ranged: VecDeque<(u64, u64, Vec<Span>)>,
}

impl Deps {
    /// The waits `queue` puts before the first of its lists of the submission
    /// `ask`; `finished`: those up to this number have landed.
    pub(super) fn place(&mut self, ask: &Ask, queue: Engine, finished: u64) -> Vec<W> {
        if !ask.has[queue as usize] {
            return Vec::new();
        }
        let other = match queue {
            Engine::Direct => Engine::Compute,
            Engine::Compute => Engine::Direct,
        };
        let mut best: [Option<(u64, Why)>; 3] = [None; 3];
        let mut behind = |dep: Option<Parts>, why: Why| {
            let Some(p) = dep else { return };
            if p.number == 0 || p.number <= finished || p.number == ask.number {
                return;
            }
            let (f, value) = match other {
                Engine::Compute if p.c > 0 => (Fw::Lc, p.c),
                Engine::Direct => match p.d {
                    Some(Tok::Host(n)) => (Fw::Host, n),
                    Some(Tok::Link(v)) => (Fw::Ld, v),
                    None => return,
                },
                Engine::Compute => return,
            };
            let slot = &mut best[f as usize];
            if slot.is_none_or(|(v, _)| value > v) {
                *slot = Some((value, why));
            }
        };
        let o = other as usize;
        if ask.ours {
            behind(self.last[o], Why::Ours);
        }
        if ask.steps {
            behind(self.last[o], Why::Steps);
        }
        if ask.tiles {
            behind(self.last[o], Why::Tiles);
        }
        if ask.rt_write {
            behind(self.rt_access[o], Why::Rt);
        } else if ask.rt_read {
            behind(self.rt_writer[o], Why::Rt);
        }
        if ask.card {
            if ranges() && queue == Engine::Direct {
                for (number, lc, spans) in &self.ranged {
                    if meets(ask.spans, spans) {
                        behind(Some(Parts { number: *number, d: None, c: *lc }), Why::Card);
                    }
                }
            } else {
                behind(self.card[o], Why::Card);
            }
        }
        for t in ask.textures {
            let last = match ask.reading {
                None => self.textures.get(t).copied(),
                Some(reading) => {
                    let of = if reading.binary_search(t).is_ok() { &self.written } else { &self.used };
                    of.get(t).and_then(|queues| queues[o])
                }
            };
            behind(last, Why::Texture);
        }
        if ask.after > finished {
            let at = self.recent.partition_point(|s| s.number < ask.after);
            behind(self.recent.get(at).copied().filter(|s| s.number == ask.after), Why::Value);
        }
        // Tile mappings made inline behind earlier direct-only submissions:
        // the compute queue waits for them once.
        if queue == Engine::Compute && self.tiles_ld > self.waited_ld {
            let slot = &mut best[Fw::Ld as usize];
            if slot.is_none_or(|(v, _)| self.tiles_ld > v) {
                *slot = Some((self.tiles_ld, Why::Tiles));
            }
        }
        let mut waits = Vec::new();
        for (f, slot) in [Fw::Host, Fw::Ld, Fw::Lc].into_iter().zip(best) {
            let Some((value, why)) = slot else { continue };
            let waited = match (queue, f) {
                (Engine::Direct, Fw::Lc) => &mut self.waited_lc,
                (Engine::Compute, Fw::Host) => &mut self.waited_host,
                (Engine::Compute, Fw::Ld) => &mut self.waited_ld,
                _ => continue,
            };
            if value > *waited {
                *waited = value;
                waits.push(W { f, value, why });
            }
        }
        waits
    }

    /// The submission `parts` is sent: what it shares is remembered.
    pub(super) fn record(&mut self, ask: &Ask, parts: Parts, finished: u64) {
        for e in [Engine::Direct, Engine::Compute] {
            if ask.has[e as usize] {
                self.last[e as usize] = Some(parts);
                if ask.card {
                    self.card[e as usize] = Some(parts);
                }
                if ask.rt_read || ask.rt_write {
                    self.rt_access[e as usize] = Some(parts);
                }
                if ask.rt_write {
                    self.rt_writer[e as usize] = Some(parts);
                }
            }
        }
        for &t in ask.textures {
            self.textures.insert(t, parts);
        }
        if let Some(reading) = ask.reading {
            for e in [Engine::Direct, Engine::Compute] {
                if !ask.has[e as usize] {
                    continue;
                }
                for &t in ask.textures {
                    self.used.entry(t).or_default()[e as usize] = Some(parts);
                    if reading.binary_search(&t).is_err() {
                        self.written.entry(t).or_default()[e as usize] = Some(parts);
                    }
                }
            }
            if self.used.len() > 4 * REMEMBERED {
                let landed = |queues: &[Option<Parts>; 2]| queues.iter().flatten().all(|p| p.number <= finished);
                self.used.retain(|_, queues| !landed(queues));
                self.written.retain(|_, queues| !landed(queues));
            }
        }
        if self.textures.len() > 4 * REMEMBERED {
            self.textures.retain(|_, s| s.number > finished);
        }
        self.recent.push_back(parts);
        if self.recent.len() > REMEMBERED {
            self.recent.pop_front();
        }
    }

    /// The compute queue's last signal that a submission with copies in the
    /// card's memory waits for, if the direct queue does not wait behind it
    /// yet and it has not landed: the sends that follow wait for it.
    fn compute_card(&mut self, finished: u64) -> Option<u64> {
        let p = self.card[Engine::Compute as usize]?;
        if p.number <= finished || p.c == 0 || p.c <= self.waited_lc {
            return None;
        }
        self.waited_lc = p.c;
        Some(p.c)
    }

    /// With [`ranges`]: the compute queue's last signal behind a submission
    /// in the air whose spans meet `sends`, if the direct queue does not wait
    /// behind it yet (values only rise, so it covers the earlier ones).
    fn compute_ranged(&mut self, sends: &[Span], finished: u64) -> Option<u64> {
        while self.ranged.front().is_some_and(|e| e.0 <= finished) {
            self.ranged.pop_front();
        }
        let best = self.ranged.iter().filter(|e| meets(sends, &e.2)).map(|e| e.1).max()?;
        if best <= self.waited_lc {
            return None;
        }
        self.waited_lc = best;
        Some(best)
    }

    /// The compute queue's last signal behind the submissions up to the host
    /// fence value `target`, if the direct queue does not wait behind it yet
    /// and they have not all landed (`completed`: the host fence's value).
    fn compute_through(&mut self, target: u64, completed: u64) -> Option<u64> {
        let &(fence, c) = self.computed.iter().rev().find(|(fence, _)| *fence <= target)?;
        if fence <= completed || c <= self.waited_lc {
            return None;
        }
        self.waited_lc = c;
        Some(c)
    }

    /// As [`Deps::compute_card`], for everything the compute queue was given
    /// (tile mappings).
    fn compute_last(&mut self, finished: u64) -> Option<u64> {
        let p = self.last[Engine::Compute as usize]?;
        if p.number <= finished || p.c == 0 || p.c <= self.waited_lc {
            return None;
        }
        self.waited_lc = p.c;
        Some(p.c)
    }
}

static DEPS: Mutex<Option<Deps>> = Mutex::new(None);

fn deps<R>(f: impl FnOnce(&mut Deps) -> R) -> R {
    f(DEPS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Deps::default))
}

/// The last submission whose part on the direct queue was signalled on the
/// host fence by the direct queue itself, and the last that is to be retired
/// ([`program`]'s `retire`): a direct-only submission may signal its own number
/// only when every earlier retired one has run, or the value would fall.
static LAST_DIRECT_SIGNALLED: AtomicU64 = AtomicU64::new(0);
static LAST_RETIRED: AtomicU64 = AtomicU64::new(0);

/// What [`program`] is given.
pub(super) struct Plan<'a> {
    /// The queue of each list of the submission, in order.
    pub(super) engines: &'a [Engine],
    /// The places in the lists where another call begins (one per part).
    pub(super) cuts: &'a [usize],
    /// The number of the submission among the fence's values.
    pub(super) fence: u64,
    /// Waits before the first segment of each queue.
    pub(super) waits: [Vec<W>; 2],
    /// Other waits before it: a fence of someone else's, the sends' list.
    pub(super) extra: [Vec<(F, u64)>; 2],
    /// The submission's value is signalled by the retire queue.
    pub(super) retire: bool,
    /// The last value the direct queue was to signal on the host fence behind
    /// a direct-only submission that may not have run: the retire queue comes
    /// behind it (0: none).
    pub(super) after_direct: u64,
    /// RT readers/writers never opt out of cross-queue ordering.
    pub(super) ordered_rt: bool,
}

/// The calls a submission makes, and how its parts are known to be done.
/// `link` gives the next value on `ld` (the direct queue) or `lc`.
pub(super) fn program(plan: &Plan, mut link: impl FnMut(Engine) -> u64) -> (Vec<Op>, Parts) {
    let engines = plan.engines;
    // The segments: runs of lists of one queue, cut where a part begins.
    let mut segs: Vec<(Engine, usize, usize)> = Vec::new();
    for (i, &e) in engines.iter().enumerate() {
        match segs.last_mut() {
            Some(last) if last.0 == e && !plan.cuts.contains(&i) => last.2 = i + 1,
            _ => segs.push((e, i, i + 1)),
        }
    }
    let first_of = |e: Engine| segs.iter().position(|s| s.0 == e);
    let last_of = |e: Engine| segs.iter().rposition(|s| s.0 == e);
    let mut ops = Vec::new();
    let mut parts = Parts::default();
    let mut chain: Option<(Engine, F, u64)> = None;
    for (i, &(e, from, to)) in segs.iter().enumerate() {
        if first_of(e) == Some(i) {
            for w in &plan.waits[e as usize] {
                ops.push(Op::Wait(e, w.f.into(), w.value));
            }
            for (f, v) in &plan.extra[e as usize] {
                ops.push(Op::Wait(e, f.clone(), *v));
            }
        }
        if let Some((from_queue, f, v)) = chain.take()
            && from_queue != e
            && !(no_order() && !plan.ordered_rt && from_queue == Engine::Compute)
        {
            ops.push(Op::Wait(e, f, v));
        }
        ops.push(Op::Exec(e, from, to));
        let next_other = segs.get(i + 1).is_some_and(|n| n.0 != e);
        let ends = last_of(e) == Some(i);
        if next_other || (ends && plan.retire) {
            let v = link(e);
            let f = if e == Engine::Direct { F::Ld } else { F::Lc };
            ops.push(Op::Signal(e, f.clone(), v));
            if next_other {
                chain = Some((e, f, v));
            }
            if ends {
                match e {
                    Engine::Direct => parts.d = Some(Tok::Link(v)),
                    Engine::Compute => parts.c = v,
                }
            }
        } else if ends {
            // The direct queue signals the number itself: only for a
            // submission with no compute part, which is not retired.
            debug_assert!(e == Engine::Direct);
            ops.push(Op::Signal(Engine::Direct, F::Host, plan.fence));
            parts.d = Some(Tok::Host(plan.fence));
        }
    }
    if plan.retire {
        if let Some(Tok::Link(v)) = parts.d {
            ops.push(Op::RetireWait(F::Ld, v));
        }
        if parts.c > 0 {
            ops.push(Op::RetireWait(F::Lc, parts.c));
        }
        if plan.after_direct > 0 {
            ops.push(Op::RetireWait(F::Host, plan.after_direct));
        }
        ops.push(Op::RetireSignal(F::Host, plan.fence));
    }
    (ops, parts)
}

/// What [`flight`] makes of a submission.
pub(super) struct Flown {
    pub(super) ops: Vec<Op>,
}

/// What the layer sends and finds out about a submission, for [`flight`].
pub(super) struct Sending<'a> {
    pub(super) number: u64,
    pub(super) fence: u64,
    pub(super) lists: &'a [Option<ID3D12CommandList>],
    pub(super) cuts: &'a [usize],
    pub(super) probe: &'a two_queues::Probe,
    pub(super) steps: bool,
    pub(super) card: bool,
    /// The value of `ld` the sends' list was signalled behind, if it was.
    pub(super) sent_ld: Option<u64>,
    /// With the heaps' records not made: the fence and value to wait for.
    pub(super) heaps: Option<(ID3D12Fence, u64)>,
    pub(super) finished: u64,
    /// The submission's calls and title calls, for the share of work.
    pub(super) calls: [u64; 2],
    /// With [`ranges`]: the pieces its plan compares or fetches (normalized).
    pub(super) spans: Vec<Span>,
    /// With [`reads_on`]: the textures its preludes fill or move for copies of their own, sorted.
    pub(super) touched: &'a [usize],
}

/// The calls for a submission that has a compute part or has to wait for a
/// compute submission; `None` for the rest (they go as before).
pub(super) fn flight(s: Sending<'_>) -> Option<Flown> {
    let st = state()?;
    if s.lists.is_empty() {
        return None;
    }
    let engines: Vec<Engine> = s
        .lists
        .iter()
        // SAFETY: a plain query of a list's type.
        .map(|l| match l.as_ref().map(|l| unsafe { l.GetType() }) {
            Some(D3D12_COMMAND_LIST_TYPE_COMPUTE) => Engine::Compute,
            _ => Engine::Direct,
        })
        .collect();
    let has = [
        engines.contains(&Engine::Direct) || engines.is_empty(),
        engines.contains(&Engine::Compute),
    ];
    let ours = s.probe.title().is_none();
    let reading: Option<Vec<usize>> = reads_on().then(|| {
        s.probe.reading().iter().copied().filter(|t| s.touched.binary_search(t).is_err()).collect()
    });
    let ask = Ask {
        reading: reading.as_deref(),
        number: s.number,
        has,
        ours,
        steps: s.steps,
        tiles: s.probe.tiles_changed(),
        card: s.card,
        textures: s.probe.textures(),
        after: s.probe.after(),
        spans: &s.spans,
        rt_read: s.probe.rt_read,
        rt_write: s.probe.rt_write,
    };
    let (waits, parts, ops) = {
        let mut guard = DEPS.lock().unwrap_or_else(|e| e.into_inner());
        let deps = guard.get_or_insert_with(Deps::default);
        let mut waits = [Engine::Direct, Engine::Compute].map(|q| deps.place(&ask, q, s.finished));
        let ordered_rt = ask.rt_read || ask.rt_write;
        if no_order() && !ordered_rt {
            // (A bound: only what the title's own memory-value waits ask for.)
            for w in &mut waits {
                w.retain(|w| w.why == Why::Value);
            }
        }
        let completed = host().map_or(u64::MAX, |h| {
            // SAFETY: a plain query of our own fence.
            unsafe { h.fence.GetCompletedValue() }
        });
        // Retired when it has a compute part, or an earlier retired one has
        // not run: the direct queue's own signal would come before its value.
        let retire = has[Engine::Compute as usize] || LAST_RETIRED.load(Relaxed) > completed;
        let waiting = waits.iter().any(|w| !w.is_empty());
        let mut extra: [Vec<(F, u64)>; 2] = [Vec::new(), Vec::new()];
        if has[Engine::Compute as usize] {
            if let Some(v) = s.sent_ld
                && (!no_order() || ordered_rt)
            {
                extra[Engine::Compute as usize].push((F::Ld, v));
            }
            if let Some((fence, value)) = s.heaps {
                extra[Engine::Compute as usize].push((F::Other(fence), value));
            }
        }
        if !retire && !waiting && !has[Engine::Compute as usize] {
            // A direct-only submission nothing holds up: as before. It is
            // remembered all the same, for the ones that come to wait for it.
            let parts = Parts { number: s.number, d: Some(Tok::Host(s.fence)), c: 0 };
            deps.record(&ask, parts, s.finished);
            LAST_DIRECT_SIGNALLED.store(s.fence, Relaxed);
            count(&ask, &waits, &parts, &s.calls, 0);
            return None;
        }
        let after_direct = {
            let last = LAST_DIRECT_SIGNALLED.load(Relaxed);
            if retire && last > completed && last > LAST_RETIRED.load(Relaxed) { last } else { 0 }
        };
        let plan = Plan {
            engines: &engines,
            cuts: s.cuts,
            fence: s.fence,
            waits: waits.clone(),
            extra,
            retire,
            after_direct,
            ordered_rt,
        };
        let (ops, parts) = program(&plan, |e| st.next[e as usize].fetch_add(1, Relaxed) + 1);
        let parts = Parts { number: s.number, ..parts };
        if parts.c > 0 {
            deps.computed.push_back((s.fence, parts.c));
            if deps.computed.len() > REMEMBERED {
                deps.computed.pop_front();
            }
        }
        if retire {
            LAST_RETIRED.store(s.fence, Relaxed);
        } else {
            LAST_DIRECT_SIGNALLED.store(s.fence, Relaxed);
        }
        deps.record(&ask, parts, s.finished);
        if parts.c > 0 && !s.spans.is_empty() {
            deps.ranged.push_back((s.number, parts.c, s.spans.to_vec()));
            if deps.ranged.len() > REMEMBERED {
                deps.ranged.pop_front();
            }
        }
        (waits, parts, ops)
    };
    count(&ask, &waits, &parts, &s.calls, engines.iter().filter(|&&e| e == Engine::Compute).count());
    crate::tally!("async_compute.split_submissions");
    Some(Flown { ops })
}

/// A wait for `value` of `lc` on the direct queue before the lists of ours that
/// bring the changed bytes of copies in the card's memory up (the sends'
/// list, run inline by `Host::card_before`): the compute queue's compare of
/// an earlier submission reads and writes the hashes they renew, and its lists
/// read the bytes. Nothing if no compute submission with copies is in the air.
pub(super) fn before_sends(host: &Host, dirty: &[(std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)], whole: &[std::sync::Arc<crate::shadow::Shadow>]) {
    if !tracking() || no_order() {
        return;
    }
    let Some(st) = state() else { return };
    let finished = FINISHED.load(std::sync::atomic::Ordering::Acquire);
    let waited = if ranges() {
        let sends = spans_of_sends(dirty, whole);
        deps(|d| d.compute_ranged(&sends, finished))
    } else {
        deps(|d| d.compute_card(finished))
    };
    if let Some(v) = waited {
        // SAFETY: our queue and fences.
        let _ = unsafe { host.queue.Wait(&st.lc, v) };
        STATS[S_SENDS_WAIT].fetch_add(1, Relaxed);
    }
}

/// The compute queue, if one was made (the pieces' copies are waited for on it too).
pub(super) fn compute_queue() -> Option<ID3D12CommandQueue> {
    state().map(|st| st.queue.clone())
}

/// As [`before_sends`], before tile mappings are made on the direct queue
/// (what the compute queue was given may use the old mappings).
pub(super) fn before_tiles(host: &Host) {
    if !tracking() {
        return;
    }
    let Some(st) = state() else { return };
    // The jobs of earlier submissions first, whether or not there is a wait
    // to make: the mappings (and the value of `ld` signalled behind them,
    // [`signal_after`]) are made inline on the queue, and the values of `ld` an
    // earlier job's calls signal were taken when it was handed over, so a
    // mapping made ahead of an unsent job would put the values of `ld` out of
    // the order they were taken in (a compute part waiting for the lower one
    // would see the higher one pass), and a compute submission waiting for
    // the mappings would run ahead of that job's direct part. A wait put on
    // the queue ahead of them would hold them behind a compute submission
    // that may wait for one of them.
    send_thread::wait_idle();
    let finished = FINISHED.load(std::sync::atomic::Ordering::Acquire);
    if no_order() {
        return;
    }
    if let Some(v) = deps(|d| d.compute_last(finished)) {
        // SAFETY: our queue and fences.
        let _ = unsafe { host.queue.Wait(&st.lc, v) };
        STATS[S_SENDS_WAIT].fetch_add(1, Relaxed);
    }
}

/// As [`before_sends`], before the relay's fetch of what flights up to the
/// host fence value `target` wrote is put on the direct queue: the fetch is
/// taken to have run behind them, and a flight with a compute part may still
/// run on the compute queue. The send thread was waited for already (the
/// flights are on their queues); the compute parts they wait for on the direct
/// queue are ahead of the fetch, so the wait cannot be for something behind it.
pub(super) fn before_fetch(host: &Host, target: u64) {
    if !tracking() || no_order() {
        return;
    }
    let Some(st) = state() else { return };
    // SAFETY: a plain query of our own fence.
    let completed = unsafe { host.fence.GetCompletedValue() };
    if let Some(v) = deps(|d| d.compute_through(target, completed)) {
        // SAFETY: our queue and fences.
        let _ = unsafe { host.queue.Wait(&st.lc, v) };
        STATS[S_SENDS_WAIT].fetch_add(1, Relaxed);
    }
}

/// Tile mappings were made on the direct queue and `ld` signalled behind them
/// (`value`): the next submission with a compute part waits for it, once,
/// whether or not the one that made them had a compute part itself.
pub(super) fn note_tiles(value: u64) {
    deps(|d| d.tiles_ld = d.tiles_ld.max(value));
}

/// Handoff lists made for compute lists since the last frame-rate line.
pub(super) static HANDOFFS: AtomicU64 = AtomicU64::new(0);

/// A value of `ld` signalled by the direct queue behind what was put on it
/// just now: for a compute part that must come after it. `None` if there is no
/// compute queue (nothing needs it then).
pub(super) fn signal_after(host: &Host) -> Option<u64> {
    let st = state()?;
    let v = st.next[Engine::Direct as usize].fetch_add(1, Relaxed) + 1;
    // SAFETY: our queue and fence.
    workload_receipt::async_link::signal(host, Engine::Direct, v, 0, true, || unsafe { host.queue.Signal(&st.ld, v) }).0.ok()?;
    STATS[S_LINKS].fetch_add(1, Relaxed);
    Some(v)
}

/// Runs the calls of a submission; every signal is made whatever else failed
/// (nothing waits for good on a value that is not signalled), and `at` is how
/// far it got when it stops.
pub(super) fn direct_link_completed() -> Option<u64> {
    let st = STATE.get()?.as_ref()?;
    // SAFETY: query only the immutable singleton direct link fence.
    Some(unsafe { st.ld.GetCompletedValue() })
}

pub(super) fn link_completed() -> Option<[u64;2]> {
    let st = STATE.get()?.as_ref()?;
    // SAFETY: existing immutable singleton physical link domains.
    Some(unsafe { [st.ld.GetCompletedValue(), st.lc.GetCompletedValue()] })
}

pub(super) fn run(ops: &[Op], at: &mut usize, lists: &[Option<ID3D12CommandList>], host: &Host,
    mut receipt: Option<workload_receipt::async_link::Job<'_>>,
    mut tops: Option<&mut crate::rt::TopExecution>, ordered_rt: bool) {
    use workload_receipt::async_link::{self, Bracket};
    let Some(st) = state() else {
        if ordered_rt { fail(format_args!("RT async execution has no queue state")); }
        if let Some(r) = &mut receipt { r.fail("async-plan-invalid"); }
        return;
    };
    let queue = |e: Engine| match e {
        Engine::Direct => &host.queue,
        Engine::Compute => &st.queue,
    };
    let fence = |f: &F| -> ID3D12Fence {
        match f {
            F::Host => host.fence.clone(),
            F::Ld => st.ld.clone(),
            F::Lc => st.lc.clone(),
            F::Other(f) => f.clone(),
        }
    };
    while *at < ops.len() {
        let op = &ops[*at];
        *at += 1;
        // SAFETY: closed lists of the right type for their queue (the
        // segments were cut by the type each list reports); our queues and
        // fences, or the heaps' records' fence, alive while it is held here.
        unsafe {
            match op {
                Op::Wait(e, f, v) => {
                    let result = queue(*e).Wait(&fence(f), *v);
                    if let Some(r) = &mut receipt { r.waited(result.is_ok()); }
                    if let Err(err) = result {
                        if ordered_rt { fail(format_args!("RT async queue dependency wait failed: {err}")); }
                        tracing::warn!(error = %err, id = "E-GPU-HOST-ASYNC-COMPUTE-QUEUE-TOLD-WAIT-ANOTHER", "a queue was not told to wait for another (VICTORY_ASYNC_COMPUTE)");
                    }
                }
                Op::Exec(e, from, to) => {
                    // New buffers of the lists, enqueued to be made resident
                    // (`VICTORY_RESIDENT_ASYNC`): this queue waits for them first.
                    let waited = match e {
                        Engine::Direct => &HOST_PAGED,
                        Engine::Compute => &COMPUTE_PAGED,
                    };
                    paged_before(queue(*e), waited);
                    let start = if receipt.is_some() { workload_receipt::begin() } else { 0 };
                    if let Some(tops) = &mut tops { tops.prepare(&lists[*from..*to]); }
                    queue(*e).ExecuteCommandLists(&lists[*from..*to]);
                    if let Some(r) = &mut receipt { r.executed(host, *e, &lists[*from..*to], start); }
                }
                Op::Signal(e, f, v) => {
                    let job = receipt.as_ref().map_or(0, |r| r.fence());
                    let result = match f {
                        F::Ld | F::Lc => {
                            let expected = if matches!(f, F::Ld) { Engine::Direct } else { Engine::Compute };
                            if expected != *e && async_link::enabled() {
                                workload_receipt::gap("async-engine-mismatch", job);
                                if let Some(r) = &mut receipt { r.fail("async-engine-mismatch"); }
                            }
                            // A rescue has no normal Job receipt; even though it
                            // still participates in link order, never witness D.
                            let witness = receipt.is_some() && expected == *e;
                            let (result, token) = async_link::signal(host, expected, *v, job, witness, || queue(*e).Signal(&fence(f), *v));
                            if let Some(r) = &mut receipt { r.linked(*e, token); }
                            result
                        }
                        _ => {
                            if matches!(f, F::Host) && let Some(tops) = tops.take() { tops.issue(&host.device, queue(*e)); }
                            let lo = Bracket::start(receipt.is_some());
                            let result = queue(*e).Signal(&fence(f), *v);
                            if let Some(r) = &mut receipt { r.direct_signal(*e, f, *v, Bracket::end(lo), result.is_ok()); }
                            result
                        }
                    };
                    if let Err(err) = result { fail(format_args!("a fence between the host queues was not signalled ({err})")); }
                }
                Op::RetireWait(f, v) => {
                    let lo = Bracket::start(receipt.is_some());
                    let result = st.retire.Wait(&fence(f), *v);
                    if let Some(r) = &mut receipt { r.retire_wait(f, *v, Bracket::end(lo), result.is_ok()); }
                    if ordered_rt && let Err(err) = result { fail(format_args!("RT async retirement join failed: {err}")); }
                }
                Op::RetireSignal(f, v) => {
                    if matches!(f, F::Host) && let Some(tops) = tops.take() { tops.issue(&host.device, &st.retire); }
                    let lo = Bracket::start(receipt.is_some());
                    let result = st.retire.Signal(&fence(f), *v);
                    if let Some(r) = &mut receipt { r.retire_signal(f, *v, Bracket::end(lo), result.is_ok()); }
                    if let Err(err) = result {
                        fail(format_args!("a retired submission was not signalled ({err})"));
                    }
                }
            }
        }
    }
    if tops.is_some() { fail(format_args!("RT async submission did not reach its completion signal")); }
    if let Some(r) = receipt { r.finish(host); }
}

/// After a panic: the signals that were not made, and the waits and signals
/// of the retire queue, so that nothing waits for good. The lists not yet
/// executed are not.
pub(super) fn rescue(ops: &[Op], at: &mut usize, host: &Host) {
    let rest: Vec<Op> = ops[*at..].iter().filter(|op| !matches!(op, Op::Exec(..) | Op::Wait(..))).cloned().collect();
    let mut done = 0;
    run(&rest, &mut done, &[], host, None, None, false);
    *at = ops.len();
}

// ---- what a run says of it ----

/// Since the last frame-rate line: submissions with no compute part, with
/// one, with both queues' parts; compute lists; title calls in compute lists
/// and in all the submissions' lists; retired submissions; waits of the
/// direct queue and of the compute queue; waits the sends' list and tile
/// mappings put on the direct queue for a compute submission; links signalled
/// inline; submissions with copies in the card's memory, with steps on the
/// card; then waits by [`Why`].
static STATS: [AtomicU64; 16 + 8] = [const { AtomicU64::new(0) }; 16 + 8];
const S_DIRECT: usize = 0;
const S_COMPUTE: usize = 1;
const S_MIXED: usize = 2;
const S_LISTS: usize = 3;
const S_CALLS_C: usize = 4;
const S_CALLS: usize = 5;
const S_RETIRED: usize = 6;
const S_WAITS_D: usize = 7;
const S_WAITS_C: usize = 8;
const S_SENDS_WAIT: usize = 9;
const S_LINKS: usize = 10;
const S_CARD: usize = 11;
const S_STEPS: usize = 12;
const S_WHY: usize = 16;

fn count(ask: &Ask, waits: &[Vec<W>; 2], parts: &Parts, calls: &[u64; 2], compute_lists: usize) {
    let compute = ask.has[Engine::Compute as usize];
    let direct = ask.has[Engine::Direct as usize];
    let kind = match (direct, compute) {
        (true, true) => S_MIXED,
        (_, true) => S_COMPUTE,
        _ => S_DIRECT,
    };
    STATS[kind].fetch_add(1, Relaxed);
    STATS[S_LISTS].fetch_add(compute_lists as u64, Relaxed);
    STATS[S_CALLS_C].fetch_add(calls[0], Relaxed);
    STATS[S_CALLS].fetch_add(calls[1], Relaxed);
    if matches!(parts.d, Some(Tok::Link(_))) || parts.c > 0 {
        STATS[S_RETIRED].fetch_add(1, Relaxed);
    }
    if compute && ask.card {
        STATS[S_CARD].fetch_add(1, Relaxed);
    }
    if compute && ask.steps {
        STATS[S_STEPS].fetch_add(1, Relaxed);
    }
    for (q, ws) in waits.iter().enumerate() {
        STATS[if q == 0 { S_WAITS_D } else { S_WAITS_C }].fetch_add(ws.len() as u64, Relaxed);
        for w in ws {
            STATS[S_WHY + w.why as usize].fetch_add(1, Relaxed);
        }
    }
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !tracking() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    if s[S_DIRECT] + s[S_COMPUTE] + s[S_MIXED] <= 0.0 {
        return;
    }
    let share = if s[S_CALLS] > 0.0 { 100.0 * s[S_CALLS_C] / s[S_CALLS] } else { 0.0 };
    tracing::info!(
        target: "victory_gpu::frames", "async compute per frame (VICTORY_ASYNC_COMPUTE): submissions of the direct queue {:.1}, of the compute queue {:.1} \
         ({:.1} lists, {:.0}% of the title's calls in submissions with a compute part: {:.0} of {:.0}), on both {:.1}, retired {:.1}; \
         of the compute ones {:.1} with copies in the card's memory, {:.1} with steps on the card; waits of the direct queue {:.1}, \
         of the compute queue {:.1}, by copies {:.1}, steps {:.1}, textures {:.1}, values {:.1}, tiles {:.1}, ours {:.1}, ray tracing {:.1}; \
         the sends' list and tile mappings waited for compute work {:.1}, links signalled {:.1}, handoffs {:.1}",
        s[S_DIRECT],
        s[S_COMPUTE],
        s[S_LISTS],
        share,
        s[S_CALLS_C],
        s[S_CALLS],
        s[S_MIXED],
        s[S_RETIRED],
        s[S_CARD],
        s[S_STEPS],
        s[S_WAITS_D],
        s[S_WAITS_C],
        s[S_WHY + Why::Card as usize],
        s[S_WHY + Why::Steps as usize],
        s[S_WHY + Why::Texture as usize],
        s[S_WHY + Why::Value as usize],
        s[S_WHY + Why::Tiles as usize],
        s[S_WHY + Why::Ours as usize],
        s[S_WHY + Why::Rt as usize],
        s[S_SENDS_WAIT],
        s[S_LINKS],
        HANDOFFS.swap(0, Relaxed) as f64 / frames,
    );
}

/// Whether a state is one a compute queue may move a resource out of or into.
pub(super) fn compute_legal(state: u32) -> bool {
    state & !COMPUTE_STATES == 0
}

/// `wanted` as a compute list may take it: its compute bits, with the pixel
/// shader read as the non-pixel one. A state with no such bit (a render
/// target, depth) is what a compute list cannot record: the non-pixel read
/// stands in and the switch says so ([`unsupported`]).
pub(super) fn for_compute(wanted: u32) -> u32 {
    let legal = (wanted & COMPUTE_STATES) | if wanted & 0x80 != 0 { 0x40 } else { 0 };
    if legal == 0 && wanted != 0 {
        unsupported("a compute list was asked to put a texture in a drawing state (render target, depth, ...)");
        return 0x40;
    }
    legal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan<'a>(engines: &'a [Engine], cuts: &'a [usize], retire: bool) -> Plan<'a> {
        Plan { engines, cuts, fence: 7, waits: [Vec::new(), Vec::new()], extra: [Vec::new(), Vec::new()], retire, after_direct: 0, ordered_rt: false }
    }

    fn counter() -> impl FnMut(Engine) -> u64 {
        let mut next = [0u64; 2];
        move |e| {
            next[e as usize] += 1;
            next[e as usize]
        }
    }

    fn ask(number: u64, has: [bool; 2]) -> Ask<'static> {
        Ask { number, has, ours: false, steps: false, tiles: false, card: false, textures: &[], reading: None, after: 0, spans: &[], rt_read: false, rt_write: false }
    }

    #[test]
    fn textures_both_queues_only_sample_do_not_order_them() {
        let mut d = Deps::default();
        let lc = |value| vec![W { f: Fw::Lc, value, why: Why::Texture }];
        let on = |number, has, reading: &'static [usize]| Ask { textures: &[1], reading: Some(reading), ..ask(number, has) };
        // The compute queue writes texture 1, then samples it.
        d.record(&on(1, [false, true], &[]), Parts { number: 1, d: None, c: 1 }, 0);
        d.record(&on(2, [false, true], &[1]), Parts { number: 2, d: None, c: 2 }, 0);
        // A sampler on the drawing queue waits for the writer alone, a writer for the last sampler too.
        assert_eq!(d.place(&on(3, [true, false], &[1]), Engine::Direct, 0), lc(1));
        d.record(&on(3, [true, false], &[1]), Parts { number: 3, d: Some(Tok::Host(3)), c: 0 }, 0);
        assert_eq!(d.place(&on(4, [true, false], &[]), Engine::Direct, 0), lc(2));
    }

    #[test]
    fn rt_reads_wait_for_writers_even_after_later_reads() {
        let mut d = Deps::default();
        d.record(&Ask { rt_write: true, ..ask(1, [false, true]) }, Parts { number: 1, d: None, c: 1 }, 0);
        d.record(&Ask { rt_read: true, ..ask(2, [false, true]) }, Parts { number: 2, d: None, c: 2 }, 0);
        assert!(d.place(&ask(3, [true, false]), Engine::Direct, 0).is_empty());
        let read = Ask { rt_read: true, ..ask(3, [true, false]) };
        assert_eq!(d.place(&read, Engine::Direct, 0), vec![W { f: Fw::Lc, value: 1, why: Why::Rt }]);
        let write = Ask { rt_write: true, ..ask(4, [true, false]) };
        assert_eq!(d.place(&write, Engine::Direct, 0), vec![W { f: Fw::Lc, value: 2, why: Why::Rt }]);
        d.record(&write, Parts { number: 4, d: Some(Tok::Host(4)), c: 0 }, 0);
        let next = Ask { rt_read: true, ..ask(5, [false, true]) };
        assert_eq!(d.place(&next, Engine::Compute, 0), vec![W { f: Fw::Host, value: 4, why: Why::Rt }]);
    }

    /// A direct-only submission signals its own number on the host fence,
    /// as it always did.
    #[test]
    fn direct_only_signals_its_number() {
        use Engine::Direct as D;
        let (ops, parts) = program(&plan(&[D, D], &[], false), counter());
        assert_eq!(ops, vec![Op::Exec(D, 0, 2), Op::Signal(D, F::Host, 7)]);
        assert_eq!(parts, Parts { number: 0, d: Some(Tok::Host(7)), c: 0 });
    }

    /// A part cut keeps its call; the signal comes once, behind the last.
    #[test]
    fn cuts_make_calls_not_signals() {
        use Engine::Direct as D;
        let (ops, _) = program(&plan(&[D, D, D], &[1], false), counter());
        assert_eq!(ops, vec![Op::Exec(D, 0, 1), Op::Exec(D, 1, 3), Op::Signal(D, F::Host, 7)]);
    }

    /// A compute-only submission signals `lc`, and the retire queue turns that
    /// into the number on the host fence.
    #[test]
    fn compute_only_is_retired() {
        use Engine::Compute as C;
        let (ops, parts) = program(&plan(&[C, C], &[], true), counter());
        assert_eq!(
            ops,
            vec![Op::Exec(C, 0, 2), Op::Signal(C, F::Lc, 1), Op::RetireWait(F::Lc, 1), Op::RetireSignal(F::Host, 7)]
        );
        assert_eq!(parts, Parts { number: 0, d: None, c: 1 });
    }

    /// The handoff and the steps on the direct queue come first, the compute
    /// lists wait for them; the compare behind them is another compute list.
    #[test]
    fn a_direct_prefix_is_waited_for_by_the_compute_lists() {
        use Engine::{Compute as C, Direct as D};
        let mut p = plan(&[D, D, C, C, C], &[], true);
        p.extra[C as usize].push((F::Ld, 9));
        let (ops, parts) = program(&p, counter());
        assert_eq!(
            ops,
            vec![
                Op::Exec(D, 0, 2),
                Op::Signal(D, F::Ld, 1),
                Op::Wait(C, F::Ld, 9),
                Op::Wait(C, F::Ld, 1),
                Op::Exec(C, 2, 5),
                Op::Signal(C, F::Lc, 1),
                Op::RetireWait(F::Ld, 1),
                Op::RetireWait(F::Lc, 1),
                Op::RetireSignal(F::Host, 7),
            ]
        );
        assert_eq!(parts, Parts { number: 0, d: Some(Tok::Link(1)), c: 1 });
    }

    /// Compute lists with the compare of a direct list behind them: the
    /// direct queue waits for the compute queue in the middle.
    #[test]
    fn a_direct_tail_waits_for_the_compute_lists() {
        use Engine::{Compute as C, Direct as D};
        let (ops, _) = program(&plan(&[C, D], &[], true), counter());
        assert_eq!(
            ops,
            vec![
                Op::Exec(C, 0, 1),
                Op::Signal(C, F::Lc, 1),
                Op::Wait(D, F::Lc, 1),
                Op::Exec(D, 1, 2),
                Op::Signal(D, F::Ld, 1),
                Op::RetireWait(F::Ld, 1),
                Op::RetireWait(F::Lc, 1),
                Op::RetireSignal(F::Host, 7),
            ]
        );
    }

    /// A retired direct-only submission waits behind the direct signal of an
    /// earlier one that may not have run.
    #[test]
    fn a_retired_submission_comes_after_an_earlier_direct_signal() {
        use Engine::Direct as D;
        let mut p = plan(&[D], &[], true);
        p.after_direct = 5;
        let (ops, _) = program(&p, counter());
        assert_eq!(
            ops,
            vec![
                Op::Exec(D, 0, 1),
                Op::Signal(D, F::Ld, 1),
                Op::RetireWait(F::Ld, 1),
                Op::RetireWait(F::Host, 5),
                Op::RetireSignal(F::Host, 7),
            ]
        );
    }

    /// The waits of the dependencies come before a queue's first segment only.
    #[test]
    fn dependencies_wait_before_the_first_segment_of_their_queue() {
        use Engine::{Compute as C, Direct as D};
        let mut p = plan(&[D, C, D], &[], true);
        p.waits[D as usize].push(W { f: Fw::Lc, value: 4, why: Why::Texture });
        let (ops, _) = program(&p, counter());
        assert_eq!(ops[0], Op::Wait(D, F::Lc, 4));
        assert_eq!(ops.iter().filter(|op| matches!(op, Op::Wait(D, F::Lc, 4))).count(), 1);
    }

    /// A texture last named by the compute queue is waited for by the direct
    /// queue once; the same wait is not made twice.
    #[test]
    fn a_wait_is_put_where_it_is_new() {
        let mut d = Deps::default();
        let t = [1usize];
        let first = Ask { textures: &t, ..ask(1, [false, true]) };
        d.record(&first, Parts { number: 1, d: None, c: 3 }, 0);
        let second = Ask { textures: &t, ..ask(2, [true, false]) };
        let w = d.place(&second, Engine::Direct, 0);
        assert_eq!(w, vec![W { f: Fw::Lc, value: 3, why: Why::Texture }]);
        let third = Ask { textures: &t, ..ask(3, [true, false]) };
        assert!(d.place(&third, Engine::Direct, 0).is_empty());
    }

    /// Tile mappings made behind a direct-only submission are waited for by
    /// the next compute submission, once, though it names nothing of theirs.
    #[test]
    fn tile_mappings_are_waited_for_once_by_the_next_compute_part() {
        let mut d = Deps { tiles_ld: 6, ..Deps::default() };
        assert!(d.place(&ask(1, [true, false]), Engine::Direct, 0).is_empty());
        let w = d.place(&ask(2, [false, true]), Engine::Compute, 0);
        assert_eq!(w, vec![W { f: Fw::Ld, value: 6, why: Why::Tiles }]);
        assert!(d.place(&ask(3, [false, true]), Engine::Compute, 0).is_empty());
    }

    /// A fetch behind flights up to a fence value waits for the last compute
    /// part among them, not for later ones, and not for what has landed.
    #[test]
    fn a_fetch_waits_for_the_compute_parts_it_claims_to_run_behind() {
        let mut d = Deps::default();
        d.computed.extend([(3, 1), (5, 2), (9, 3)]);
        assert_eq!(d.compute_through(6, 0), Some(2));
        assert_eq!(d.compute_through(6, 0), None, "waited already");
        assert_eq!(d.compute_through(9, 0), Some(3));
        let mut e = Deps::default();
        e.computed.extend([(3, 1)]);
        assert_eq!(e.compute_through(4, 3), None, "landed");
        assert_eq!(e.compute_through(2, 0), None, "none that early");
    }

    /// What has landed is not waited for; neither is a part on the same queue.
    #[test]
    fn landed_and_same_queue_need_no_wait() {
        let mut d = Deps::default();
        let t = [1usize];
        d.record(&Ask { textures: &t, ..ask(1, [false, true]) }, Parts { number: 1, d: None, c: 1 }, 0);
        let again = Ask { textures: &t, ..ask(2, [true, false]) };
        assert!(d.place(&again, Engine::Direct, 1).is_empty(), "landed");
        let same = Ask { textures: &t, ..ask(3, [false, true]) };
        assert!(d.place(&same, Engine::Compute, 0).is_empty(), "the queue's own order");
    }

    /// The compute queue waits for a direct submission by its host number
    /// when the direct queue signalled it itself, by `ld` when it was retired.
    #[test]
    fn the_compute_queue_waits_by_the_direct_token() {
        let mut d = Deps::default();
        let t = [1usize, 2];
        d.record(&Ask { textures: &t[..1], ..ask(1, [true, false]) }, Parts { number: 1, d: Some(Tok::Host(11)), c: 0 }, 0);
        d.record(&Ask { textures: &t[1..], ..ask(2, [true, false]) }, Parts { number: 2, d: Some(Tok::Link(5)), c: 0 }, 0);
        let c = Ask { textures: &t, ..ask(3, [false, true]) };
        let w = d.place(&c, Engine::Compute, 0);
        assert!(w.contains(&W { f: Fw::Host, value: 11, why: Why::Texture }));
        assert!(w.contains(&W { f: Fw::Ld, value: 5, why: Why::Texture }));
    }

    /// Copies in the card's memory chain the queues: a submission with them
    /// comes behind the other queue's last one with them; steps and ours
    /// behind everything the other queue was given.
    #[test]
    fn card_steps_and_ours_wait_for_the_other_queues_last() {
        let mut d = Deps::default();
        d.record(&Ask { card: true, ..ask(1, [false, true]) }, Parts { number: 1, d: None, c: 1 }, 0);
        d.record(&ask(2, [false, true]), Parts { number: 2, d: None, c: 2 }, 0);
        let card = Ask { card: true, ..ask(3, [true, false]) };
        assert_eq!(d.place(&card, Engine::Direct, 0), vec![W { f: Fw::Lc, value: 1, why: Why::Card }]);
        let steps = Ask { steps: true, ..ask(4, [true, false]) };
        assert_eq!(d.place(&steps, Engine::Direct, 0), vec![W { f: Fw::Lc, value: 2, why: Why::Steps }]);
        let ours = Ask { ours: true, ..ask(5, [true, false]) };
        assert!(d.place(&ours, Engine::Direct, 0).is_empty(), "already waited behind");
    }

    /// A memory value a flight of the other queue writes: behind that flight.
    #[test]
    fn a_value_written_by_the_other_queue_is_waited_for() {
        let mut d = Deps::default();
        d.record(&ask(1, [true, false]), Parts { number: 1, d: Some(Tok::Host(1)), c: 0 }, 0);
        d.record(&ask(2, [false, true]), Parts { number: 2, d: None, c: 1 }, 0);
        let c = Ask { after: 1, ..ask(3, [false, true]) };
        assert_eq!(d.place(&c, Engine::Compute, 0), vec![W { f: Fw::Host, value: 1, why: Why::Value }]);
    }

    /// A send waits for a compute submission in the air only where their
    /// pieces meet, and for the last such one.
    #[test]
    fn ranges_wait_only_where_the_pieces_meet() {
        let sp = |shadow, first, end| Span { shadow, first, end };
        let a = normalize(vec![sp(1, 10, 12), sp(1, 0, 4), sp(1, 4, 6)]);
        assert_eq!(a, vec![sp(1, 0, 6), sp(1, 10, 12)]);
        assert!(meets(&a, &[sp(1, 5, 7)]));
        assert!(!meets(&a, &[sp(1, 6, 10)]));
        assert!(!meets(&a, &[sp(2, 0, 100)]));
        let mut d = Deps::default();
        d.ranged.push_back((1, 3, vec![sp(1, 0, 6)]));
        d.ranged.push_back((2, 5, vec![sp(2, 0, 6)]));
        assert_eq!(d.compute_ranged(&[sp(3, 0, 9)], 0), None);
        assert_eq!(d.compute_ranged(&[sp(1, 2, 3)], 0), Some(3));
        assert_eq!(d.compute_ranged(&[sp(1, 2, 3)], 0), None, "waited already");
        assert_eq!(d.compute_ranged(&[sp(1, 2, 3), sp(2, 1, 2)], 0), Some(5));
        assert_eq!(d.compute_ranged(&[sp(2, 1, 2)], 2), None, "landed");
    }

    #[test]
    fn compute_states_keep_their_bits_and_the_pixel_read_becomes_the_other() {
        assert_eq!(for_compute(0x8), 0x8);
        assert_eq!(for_compute(0x40 | 0x80), 0x40);
        assert_eq!(for_compute(0x80), 0x40);
        assert_eq!(for_compute(0), 0);
        assert!(compute_legal(0x40 | 0x800));
        assert!(!compute_legal(0x4));
        assert!(!compute_legal(0x80));
    }
}
