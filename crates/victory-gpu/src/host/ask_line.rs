//! `VICTORY_ASK_LINE=1` (off by default; live with `VICTORY_AB=<s>,VICTORY_ASK_LINE`
//! in an `ab` or diagnostics build): one asking of the write watch for a
//! submission and for the translated lists behind it in the line, kept for the
//! submissions that follow.
//!
//! Where the cost is. `GetWriteWatch` with its reset costs 3 to 4 us for each
//! 2 MiB page table in which it finds a written page (a flush of the
//! translation buffers of every core the process runs on), 0.4 us a call and
//! 2 to 4 ns for each page it walks (`watch::tight`). A submission asks about
//! the ranges its lists refresh, and the lane prepares some 9.8 of them a
//! frame, each asking again about the same big copies: 274 askings and 873 MB
//! walked a frame, 2.8 ms of the submitting thread and the same pages' tables
//! flushed once for each asking that meets a write there.
//!
//! Where the bytes are. None move here. What is changed is how often the
//! kernel is asked: the journal (`watch::Journal`) already keeps, for each
//! 64 KiB page, the number of the asking that last found it written, and a
//! copy keeps the number it took each page at.
//!
//! Rule 1 (the title may write what the card reads until it submits the
//! list). A list in the line was submitted: every write it needs was made
//! before. One asking that begins after the lists were seen in the line holds
//! them all. A submission whose lists were all in the line when the asking
//! began is answered from it. A list put in the line later is not in the
//! asking's set; a submission that has one asks the kernel anew (and ends the
//! standing asking first, so that nothing answers for it from the old
//! journal). What the title writes after the asking to the pages of a covered
//! list is what it may write for lists it submits later (rule 2 keeps it away
//! from the bytes the covered lists read); the kernel's bit for it stays set,
//! nothing here resets it, and the next asking finds it. A copy taken on the
//! asking's answers is stamped with the asking's own number, which is older
//! than the copy's bytes, never newer: a page noted after it is taken again.
//! Rule 2 (what the title is told has run): nothing here changes when a list
//! is told to have run. Writes of our own to title memory are noted when they
//! are told (`watch::wrote`, `watch::carry_told` for the landing, the notice
//! of a file read and the like) as they are while any asking stands.
//! Rule 3 (a byte moves once, only if it changed): a page written between the
//! asking and a refresh is taken again (a stamp older than its note), so a
//! byte the title wrote late moves twice; the others move once.
//!
//! When the standing asking ends: a submission with a list it does not hold
//! (a list without a summary too), a step of ours that may write title memory
//! (`end` after `Step::Run`), a settle of flights for stale title bytes
//! (`Host::settle_stale`: what the landing wrote is asked about again), title
//! memory mapped or unmapped (`watch::carry_break`), and age: after
//! `VICTORY_ASK_LINE_MS` (8) the writes noted since are many and other threads
//! asking about its ranges are answered from an old journal.
//!
//! What it adds: the summaries of up to `VICTORY_ASK_LINE_LISTS` (32) lists of
//! the line are looked at once for each fresh asking, under the line's lock.
//! The stats line says how many submissions were covered.

use super::summary::Summary;
use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Whether the standing asking is made and kept (`VICTORY_ASK_LINE=1`).
pub(super) fn on() -> bool {
    crate::toggled_off!("VICTORY_ASK_LINE")
}

fn number(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// Most lists of the line one asking holds besides the submission's own.
fn lists_most() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| number("VICTORY_ASK_LINE_LISTS", 32))
}

/// The longest the standing asking is kept.
fn age_most() -> std::time::Duration {
    static N: OnceLock<u64> = OnceLock::new();
    std::time::Duration::from_millis(*N.get_or_init(|| number("VICTORY_ASK_LINE_MS", 8) as u64))
}

/// The standing asking: its handle, the lists it was made for (their
/// summaries, held so that an address is not another list's), by address, and
/// when.
struct Carried {
    handle: u64,
    lists: Vec<Arc<Summary>>,
    since: Instant,
}

impl Carried {
    fn holds(&self, summary: &Arc<Summary>) -> bool {
        let at = Arc::as_ptr(summary) as usize;
        self.lists.binary_search_by_key(&at, |held| Arc::as_ptr(held) as usize).is_ok()
    }
}

/// Used by the submitting thread, which prepares one submission at a time.
static CARRIED: Mutex<Option<Carried>> = Mutex::new(None);

/// Per frame: [0] submissions asked for, [1] answered by the standing asking,
/// [2] fresh askings made, [3] of them that asked about nothing, [4] lists of
/// the line they held besides the submission's own, [5] ended by a list not
/// held, [6] ended by age, [7] ended by a step or a settle, [8] ended because
/// title memory was mapped, [9] without a summary for every list.
static COUNT: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

fn count(i: usize, n: u64) {
    COUNT[i].fetch_add(n, Relaxed);
}

/// The standing asking ends: a step of ours may have written title memory
/// where the journal was not told, or flights were settled and what they
/// landed is to be asked about again.
pub(super) fn end() {
    let held = CARRIED.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(held) = held {
        count(7, 1);
        crate::watch::carry_end(held.handle);
    }
}

/// [`crate::watch::ask_once`] for the submission `runs`, whose ranges are
/// `ranges`: answered by the standing asking if every list of it was in the
/// line when that asking began, else the kernel is asked anew, about these
/// ranges and those of the translated lists behind, and that asking stands.
pub(super) fn ask(runs: &[&HostList], ranges: &[(usize, usize)]) {
    count(0, 1);
    let mine: Option<Vec<Arc<Summary>>> = runs.iter().map(|list| list.summary()).collect();
    let mut carried = CARRIED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mine) = mine else {
        count(9, 1);
        if let Some(held) = carried.take() {
            crate::watch::carry_end(held.handle);
        }
        drop(carried);
        crate::watch::ask_once(ranges);
        return;
    };
    if let Some(held) = carried.as_ref() {
        if held.since.elapsed() >= age_most() {
            count(6, 1);
        } else if !mine.iter().all(|summary| held.holds(summary)) {
            count(5, 1);
        } else if crate::watch::carry_use(held.handle) {
            count(1, 1);
            return;
        } else {
            count(8, 1);
        }
        if let Some(held) = carried.take() {
            crate::watch::carry_end(held.handle);
        }
    }
    // The line is looked at before the kernel is asked: what is in it now was
    // submitted before the asking begins.
    let (mut all, mut behind) = (ranges.to_vec(), Vec::new());
    crate::queue::with_line_lists(lists_most(), |hosts| {
        // One span for each copy over the lists behind: a copy's ranges
        // across many lists are one run for the kernel (as a submission's
        // are), not a call each.
        let mut spans: HashMap<usize, (usize, usize)> = HashMap::new();
        for host in hosts {
            let Some(summary) = host.summary() else {
                continue;
            };
            summary.spans.visit_list(&summary.front, |shadow, from, to| {
                if shadow.asked_ahead() {
                    let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert((from, to));
                    (span.0, span.1) = (span.0.min(from), span.1.max(to));
                }
            });
            behind.push(summary);
        }
        all.extend(spans.into_values());
    });
    count(4, behind.len() as u64);
    count(2, 1);
    let handle = crate::watch::carry_ask(&all);
    if handle == 0 {
        count(3, 1);
        return;
    }
    let mut lists = mine;
    lists.extend(behind);
    lists.sort_by_key(|summary| Arc::as_ptr(summary) as usize);
    lists.dedup_by_key(|summary| Arc::as_ptr(summary) as usize);
    *carried = Some(Carried { handle, lists, since: Instant::now() });
}

/// The frame line.
pub(super) fn line(frames: f64) {
    let n: Vec<f64> = COUNT.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
    if n[0] > 0.0 {
        tracing::info!(
            "the standing asking of the write watch (VICTORY_ASK_LINE) per frame: {:.1} submissions asked for, {:.1} answered by it, \
             {:.1} fresh askings ({:.1} asked nothing) holding {:.1} lists of the line besides their own; it ended {:.1} at a list it \
             did not hold, {:.1} by age, {:.1} by a step or a settle, {:.1} at a mapping of title memory; {:.1} had a list with no summary",
            n[0], n[1], n[2], n[3], n[4], n[5], n[6], n[7], n[8], n[9],
        );
    }
}
