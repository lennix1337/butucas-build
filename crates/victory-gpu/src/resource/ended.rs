//! What becomes of a title resource's record (`Resource`) after its last Release.
//!
//! The title may let go of a resource whose commands it recorded and has not submitted (console
//! memory outlives the object), and lists are translated beside the title on threads of ours: one
//! that has just found a view of the resource works with its address while the title's thread frees
//! it. The record was freed at once: the translating thread then took the lock of, and wrote the
//! new host copy into, memory of somebody else (run tags-1-1219-0307: the count it dropped was
//! another object's word; a write that lands says nothing and is found much later).
//!
//! So the last Release ends the record ([`super::create`], `Resource::end`: out of every table, its
//! host copy retired, none made any more) and its memory goes back only when nobody can have its
//! address: every translation that ran at the Release has ended ([`Reader`]), [`LISTS`] more
//! submissions than were known then have finished (lists recorded before, translated after), and
//! [`REST_MS`] have gone by. No copy of the title's bytes is made; the record's own memory (some
//! hundreds of bytes, and a committed resource's) stands that much longer.

use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};

/// Submissions that have to finish after the ones known at the Release.
const LISTS: u64 = 8;
/// And the least time, in milliseconds.
const REST_MS: u64 = 2_000;

/// Moves on with every Release: a translation notes it as it starts.
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// By translating thread, the epoch its running translation started in (0: none runs).
static READING: [AtomicU64; 128] = [const { AtomicU64::new(0) }; 128];
static THREADS: AtomicUsize = AtomicUsize::new(0);
/// Threads past the table's end that translate now: nothing is freed while one does.
static MORE: AtomicU64 = AtomicU64::new(0);

/// A translation running on this thread, from before its first look at a view to its end.
pub(crate) struct Reader(Option<usize>);

impl Reader {
    pub(crate) fn begin() -> Self {
        thread_local! {
            static PLACE: usize = THREADS.fetch_add(1, SeqCst);
        }
        let place = PLACE.with(|p| *p);
        match READING.get(place) {
            // (one inside another on the same thread: the outer one stands for both)
            Some(slot) if slot.load(SeqCst) != 0 => Self(None),
            Some(slot) => {
                slot.store(EPOCH.load(SeqCst), SeqCst);
                Self(Some(place))
            }
            None => {
                MORE.fetch_add(1, SeqCst);
                Self(Some(place))
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        match self.0 {
            Some(place) if place < READING.len() => READING[place].store(0, SeqCst),
            Some(_) => {
                MORE.fetch_sub(1, SeqCst);
            }
            None => {}
        }
    }
}

struct Ended {
    record: Box<Resource>,
    epoch: u64,
    submission: u64,
    at_ms: u64,
}
// SAFETY: an ended record is in no table and the title has let go of it: only the queue has it, and
// threads that read its address before its end, through its locks and atomics.
unsafe impl Send for Ended {}

static ENDED: Mutex<VecDeque<Ended>> = Mutex::new(VecDeque::new());

/// Keeps an ended record until nobody can have its address, and frees those that are there.
/// On the title's thread that made the last Release.
pub(super) fn keep(record: Box<Resource>) {
    let ended = Ended {
        record,
        epoch: EPOCH.fetch_add(1, SeqCst),
        submission: crate::host::next_submission() + LISTS,
        at_ms: crate::host::now_ms(),
    };
    ENDED.lock().unwrap_or_else(|e| e.into_inner()).push_back(ended);
    free(64);
}

/// Frees at most `most` records whose time has come, oldest first, outside the lock.
pub(crate) fn free(most: usize) {
    let mut gone = Vec::new();
    {
        // (another thread is at it: it or the next one frees them)
        let Ok(mut ended) = ENDED.try_lock() else { return };
        let (now, done) = (crate::host::now_ms(), crate::host::buried());
        if ended.front().is_none_or(|e| e.at_ms + REST_MS > now || e.submission > done) || MORE.load(SeqCst) != 0 {
            return;
        }
        let oldest = READING.iter().map(|r| r.load(SeqCst)).filter(|&e| e != 0).min().unwrap_or(u64::MAX);
        while gone.len() < most
            && ended.front().is_some_and(|e| e.at_ms + REST_MS <= now && e.submission <= done && e.epoch < oldest)
        {
            gone.extend(ended.pop_front().map(|e| e.record));
        }
    }
    drop(gone);
}
