//! Device-free reference for a bounded immutable snapshot transport.
//! This module is test-only until a real queue owner proves the capture boundary,
//! resource identity, barriers, fence observations and CPU join. It cannot establish
//! any of those facts itself. No title-visible publication or runtime switch here.
#![cfg(test)]

use std::collections::VecDeque;

const SLOTS: usize = 2;
const CAPACITY: usize = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    epoch: u64,
    slot: usize,
    generation: u64,
    serial: u64,
    bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    fence: u64,
    value: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Completion {
    point: Point,
    observed: u64,
}

/// Actual executed boundary, NOT a reservation count. The queue owner must
/// certify both values under its ordering gate and hold the source through P.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Watermark {
    boundary: u64,
    sent: u64,
}

/// This identifies the immutable raw slot incarnation, not the mutable source.
/// A real adapter must associate the exact raw resource and range map with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    ticket: Ticket,
    watermark: Watermark,
    producer: Point,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Payload {
    Encoded(Point),
    Raw(Point),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Reserved,
    Captured(Snapshot),
    Encoding(Snapshot, Point),
    Recovering(Snapshot, Point),
    Ready(Snapshot, Payload),
    Landing(Snapshot, Payload),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    ticket: Ticket,
    state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Error {
    Configuration,
    InvalidSize,
    Full,
    Exhausted,
    Stale,
    State,
    Order,
    Fence,
    Incomplete,
    Removed,
    Terminal,
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug)]
struct Timeline {
    id: u64,
    issued: u64,
}

impl Timeline {
    fn next(self, point: Point) -> Result<()> {
        if point.fence != self.id || point.value <= self.issued || point.value == u64::MAX {
            return Err(Error::Fence);
        }
        Ok(())
    }

    fn proves(self, expected: Point, proof: Completion) -> Result<()> {
        if proof.point != expected
            || expected.fence != self.id
            || expected.value == 0
            || expected.value > self.issued
        {
            return Err(Error::Fence);
        }
        if proof.observed == u64::MAX {
            return Err(Error::Removed);
        }
        if proof.observed > self.issued {
            return Err(Error::Fence);
        }
        if proof.observed < expected.value {
            return Err(Error::Incomplete);
        }
        Ok(())
    }
}

/// Single owner. Epoch and fence identities must be unique for the lifetime
/// of all external tickets; the adapter must never recycle a live identity.
/// A terminal ring is quarantined, not reset or made available for reuse.
struct Ring {
    epoch: u64,
    slots: [Option<Entry>; SLOTS],
    generation: [u64; SLOTS],
    fifo: VecDeque<Ticket>,
    serial: u64,
    producer: Timeline,
    encoder: Timeline,
    recovery: Timeline,
    captured: Option<Watermark>,
    retired: Option<Watermark>,
    terminal: bool,
}

impl Ring {
    fn new(epoch: u64, fences: [u64; 3]) -> Result<Self> {
        let valid = |id| id != 0 && id != u64::MAX;
        if !valid(epoch)
            || !fences.iter().copied().all(valid)
            || fences[0] == fences[1]
            || fences[0] == fences[2]
            || fences[1] == fences[2]
        {
            return Err(Error::Configuration);
        }
        let timeline = |id| Timeline { id, issued: 0 };
        Ok(Self {
            epoch,
            slots: [None; SLOTS],
            generation: [0; SLOTS],
            fifo: VecDeque::with_capacity(SLOTS),
            serial: 0,
            producer: timeline(fences[0]),
            encoder: timeline(fences[1]),
            recovery: timeline(fences[2]),
            captured: None,
            retired: None,
            terminal: false,
        })
    }

    fn live(&self) -> Result<()> {
        if self.terminal {
            Err(Error::Terminal)
        } else {
            Ok(())
        }
    }

    fn entry(&self, ticket: Ticket) -> Result<Entry> {
        self.live()?;
        self.slots
            .get(ticket.slot)
            .copied()
            .flatten()
            .filter(|entry| entry.ticket == ticket)
            .ok_or(Error::Stale)
    }

    fn set(&mut self, ticket: Ticket, state: State) {
        self.slots[ticket.slot] = Some(Entry { ticket, state });
    }

    /// Nonblocking admission; no queue command may be issued on failure.
    fn reserve(&mut self, bytes: usize) -> Result<Ticket> {
        self.live()?;
        if bytes == 0 || bytes > CAPACITY {
            return Err(Error::InvalidSize);
        }
        let slot = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or(Error::Full)?;
        let generation = self.generation[slot]
            .checked_add(1)
            .ok_or(Error::Exhausted)?;
        let serial = self.serial.checked_add(1).ok_or(Error::Exhausted)?;
        let ticket = Ticket {
            epoch: self.epoch,
            slot,
            generation,
            serial,
            bytes,
        };
        self.generation[slot] = generation;
        self.serial = serial;
        self.set(ticket, State::Reserved);
        self.fifo.push_back(ticket);
        Ok(ticket)
    }

    /// Only an unsubmitted tail may be cancelled. A submitted slot must
    /// land/retire or remain quarantined after terminal failure.
    fn cancel(&mut self, ticket: Ticket) -> Result<()> {
        if self.entry(ticket)?.state != State::Reserved {
            return Err(Error::State);
        }
        if self.fifo.back() != Some(&ticket) {
            return Err(Error::Order);
        }
        let _ = self.fifo.pop_back();
        self.slots[ticket.slot] = None;
        Ok(())
    }

    /// Commit admission at the actual ordered capture boundary. The adapter
    /// must validate admission before submitting and quarantine if submission
    /// becomes ambiguous; this model does not authorize a GPU call.
    fn capture(
        &mut self,
        ticket: Ticket,
        watermark: Watermark,
        producer: Point,
    ) -> Result<Snapshot> {
        if self.entry(ticket)?.state != State::Reserved {
            return Err(Error::State);
        }
        let first = self
            .fifo
            .iter()
            .find(|&&t| self.slots[t.slot].is_some_and(|e| e.state == State::Reserved));
        if first != Some(&ticket)
            || watermark.boundary == 0
            || self.captured.is_some_and(|last| {
                watermark.boundary <= last.boundary || watermark.sent < last.sent
            })
        {
            return Err(Error::Order);
        }
        self.producer.next(producer)?;
        let snapshot = Snapshot {
            ticket,
            watermark,
            producer,
        };
        self.producer.issued = producer.value;
        self.captured = Some(watermark);
        self.set(ticket, State::Captured(snapshot));
        Ok(snapshot)
    }

    /// Encoder submission may precede P completion, but must name the exact
    /// producer dependency. A GPU adapter must actually enqueue that wait.
    fn encode(&mut self, snapshot: Snapshot, waits_for: Point, encoder: Point) -> Result<()> {
        match self.entry(snapshot.ticket)?.state {
            State::Captured(s) if s == snapshot => {}
            State::Captured(_) => return Err(Error::Stale),
            _ => return Err(Error::State),
        }
        if waits_for != snapshot.producer {
            return Err(Error::Fence);
        }
        self.encoder.next(encoder)?;
        self.encoder.issued = encoder.value;
        self.set(snapshot.ticket, State::Encoding(snapshot, encoder));
        Ok(())
    }

    fn prove(&mut self, timeline: Timeline, point: Point, proof: Completion) -> Result<()> {
        let result = timeline.proves(point, proof);
        if result == Err(Error::Removed) {
            self.terminal = true;
        }
        result
    }

    fn encoded_ready(
        &mut self,
        snapshot: Snapshot,
        producer: Completion,
        encoder: Completion,
    ) -> Result<()> {
        let point = match self.entry(snapshot.ticket)?.state {
            State::Encoding(s, point) if s == snapshot => point,
            State::Encoding(..) => return Err(Error::Stale),
            _ => return Err(Error::State),
        };
        self.prove(self.producer, snapshot.producer, producer)?;
        self.prove(self.encoder, point, encoder)?;
        self.set(
            snapshot.ticket,
            State::Ready(snapshot, Payload::Encoded(point)),
        );
        Ok(())
    }

    /// Recover from the SAME immutable raw slot, before any CPU land begins.
    /// No source reread is represented. If encoding was submitted, its exact
    /// fence must complete before recovery may overwrite the L0 destination.
    fn recover_raw(
        &mut self,
        snapshot: Snapshot,
        producer: Completion,
        encoder: Option<Completion>,
        recovery: Point,
    ) -> Result<()> {
        let expected = match self.entry(snapshot.ticket)?.state {
            State::Captured(s) if s == snapshot => None,
            State::Encoding(s, point) | State::Ready(s, Payload::Encoded(point))
                if s == snapshot =>
            {
                Some(point)
            }
            State::Captured(_) | State::Encoding(..) | State::Ready(_, Payload::Encoded(_)) => {
                return Err(Error::Stale);
            }
            _ => return Err(Error::State),
        };
        self.prove(self.producer, snapshot.producer, producer)?;
        match (expected, encoder) {
            (Some(point), Some(proof)) => self.prove(self.encoder, point, proof)?,
            (None, None) => {}
            _ => return Err(Error::Fence),
        }
        self.recovery.next(recovery)?;
        self.recovery.issued = recovery.value;
        self.set(snapshot.ticket, State::Recovering(snapshot, recovery));
        Ok(())
    }

    fn raw_ready(&mut self, snapshot: Snapshot, recovery: Completion) -> Result<()> {
        let point = match self.entry(snapshot.ticket)?.state {
            State::Recovering(s, point) if s == snapshot => point,
            State::Recovering(..) => return Err(Error::Stale),
            _ => return Err(Error::State),
        };
        self.prove(self.recovery, point, recovery)?;
        self.set(snapshot.ticket, State::Ready(snapshot, Payload::Raw(point)));
        Ok(())
    }

    /// Only the FIFO head may expose CPU-ready bytes to the landing code.
    /// The adapter must validate the payload before this call. Once landing
    /// starts, recovery/retry is forbidden: the title may be partly modified.
    fn begin_land(&mut self, snapshot: Snapshot) -> Result<Payload> {
        let payload = match self.entry(snapshot.ticket)?.state {
            State::Ready(s, payload) if s == snapshot => payload,
            State::Ready(..) => return Err(Error::Stale),
            _ => return Err(Error::State),
        };
        if self.fifo.front() != Some(&snapshot.ticket) {
            return Err(Error::Order);
        }
        self.set(snapshot.ticket, State::Landing(snapshot, payload));
        Ok(payload)
    }

    /// The sole retirement boundary; caller certifies all CPU materialization
    /// and merge readers joined, no retry possible. GPU completion was proved
    /// on the ready transition. Returns only the now-contiguous watermark.
    fn retire_after_joined_land(&mut self, snapshot: Snapshot) -> Result<Watermark> {
        match self.entry(snapshot.ticket)?.state {
            State::Landing(s, _) if s == snapshot => {}
            State::Landing(..) => return Err(Error::Stale),
            _ => return Err(Error::State),
        }
        if self.fifo.front() != Some(&snapshot.ticket) {
            return Err(Error::Order);
        }
        let _ = self.fifo.pop_front();
        self.slots[snapshot.ticket.slot] = None;
        self.retired = Some(snapshot.watermark);
        Ok(snapshot.watermark)
    }

    /// Ambiguous submission or unrecoverable failure: quarantine ALL slots.
    /// No fake completion, reuse, cancellation or advancement is permitted.
    fn terminal_failure(&mut self, ticket: Ticket) -> Result<()> {
        self.entry(ticket)?;
        self.terminal = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring() -> Ring {
        Ring::new(1, [11, 22, 33]).unwrap()
    }

    fn p(fence: u64, value: u64) -> Point {
        Point { fence, value }
    }

    fn c(point: Point, observed: u64) -> Completion {
        Completion { point, observed }
    }

    fn w(boundary: u64, sent: u64) -> Watermark {
        Watermark { boundary, sent }
    }

    fn captured(r: &mut Ring, n: u64) -> Snapshot {
        let t = r.reserve(64).unwrap();
        r.capture(t, w(n, n), p(11, n)).unwrap()
    }

    fn ready(r: &mut Ring, s: Snapshot, n: u64) {
        r.encode(s, s.producer, p(22, n)).unwrap();
        r.encoded_ready(s, c(s.producer, s.producer.value), c(p(22, n), n))
            .unwrap();
    }

    #[test]
    fn bounded_admission_cancel_and_generation() {
        assert!(Ring::new(0, [11, 22, 33]).is_err());
        assert!(Ring::new(1, [11, 11, 33]).is_err());
        assert!(Ring::new(1, [11, 22, u64::MAX]).is_err());
        let mut r = ring();
        assert_eq!(r.reserve(0), Err(Error::InvalidSize));
        assert_eq!(r.reserve(CAPACITY + 1), Err(Error::InvalidSize));
        let a = r.reserve(CAPACITY).unwrap();
        let b = r.reserve(1).unwrap();
        assert_eq!(r.reserve(1), Err(Error::Full));
        assert_eq!(r.cancel(a), Err(Error::Order));
        r.cancel(b).unwrap();
        let next = r.reserve(1).unwrap();
        assert_eq!(b.slot, next.slot);
        assert!(next.generation > b.generation && next.serial > b.serial);
        assert_eq!(r.cancel(b), Err(Error::Stale));
        assert_eq!(r.cancel(Ticket { bytes: 2, ..next }), Err(Error::Stale));
        assert_eq!(r.cancel(Ticket { epoch: 2, ..next }), Err(Error::Stale));
        assert_eq!(
            r.cancel(Ticket {
                slot: SLOTS,
                ..next
            }),
            Err(Error::Stale)
        );
        r.cancel(next).unwrap();
        r.cancel(a).unwrap();
        r.serial = u64::MAX;
        assert_eq!(r.reserve(1), Err(Error::Exhausted));
        assert!(r.fifo.is_empty());
        r.serial = 3;
        r.generation[0] = u64::MAX;
        assert_eq!(r.reserve(1), Err(Error::Exhausted));
        assert!(r.fifo.is_empty());
    }

    #[test]
    fn capture_order_and_fence_identity_are_exact() {
        let mut r = ring();
        let a = r.reserve(1).unwrap();
        let b = r.reserve(1).unwrap();
        assert_eq!(r.capture(b, w(1, 2), p(11, 1)), Err(Error::Order));
        assert_eq!(r.capture(a, w(0, 2), p(11, 1)), Err(Error::Order));
        for bad in [p(22, 1), p(11, 0), p(11, u64::MAX)] {
            assert_eq!(r.capture(a, w(1, 2), bad), Err(Error::Fence));
        }
        let s = r.capture(a, w(1, 2), p(11, 1)).unwrap();
        assert_eq!(r.cancel(a), Err(Error::State));
        assert_eq!(r.capture(a, w(2, 2), p(11, 2)), Err(Error::State));
        assert_eq!(r.capture(b, w(1, 2), p(11, 2)), Err(Error::Order));
        assert_eq!(r.capture(b, w(2, 1), p(11, 2)), Err(Error::Order));
        assert_eq!(r.capture(b, w(2, 2), p(11, 1)), Err(Error::Fence));
        r.capture(b, w(2, 2), p(11, 2)).unwrap();
        assert_eq!(r.encode(s, p(11, 2), p(22, 1)), Err(Error::Fence));
        assert_eq!(r.encode(s, p(22, 1), p(22, 1)), Err(Error::Fence));
        assert_eq!(
            r.encode(
                Snapshot {
                    watermark: w(1, 3),
                    ..s
                },
                s.producer,
                p(22, 1)
            ),
            Err(Error::Stale)
        );
        assert_eq!(r.encode(s, s.producer, p(11, 1)), Err(Error::Fence));
        r.encode(s, s.producer, p(22, 1)).unwrap();
    }

    #[test]
    fn no_duplicate_or_decreasing_queue_signals_and_no_submitted_cancel() {
        let mut r = ring();
        let a = captured(&mut r, 1);
        let b = captured(&mut r, 2);
        assert_eq!(r.cancel(a.ticket), Err(Error::State));
        assert_eq!(r.raw_ready(a, c(p(33, 1), 1)), Err(Error::State));
        assert_eq!(
            r.encoded_ready(a, c(a.producer, 1), c(p(22, 1), 1)),
            Err(Error::State)
        );
        r.encode(a, a.producer, p(22, 9)).unwrap();
        assert_eq!(r.cancel(a.ticket), Err(Error::State));
        assert_eq!(r.encode(a, a.producer, p(22, 10)), Err(Error::State));
        for bad in [p(22, 0), p(22, 8), p(22, 9), p(22, u64::MAX)] {
            assert_eq!(r.encode(b, b.producer, bad), Err(Error::Fence));
        }
        r.recover_raw(b, c(b.producer, 2), None, p(33, 7)).unwrap();
        assert_eq!(r.cancel(b.ticket), Err(Error::State));
        for bad in [p(33, 0), p(33, 6), p(33, 7), p(33, u64::MAX)] {
            assert_eq!(
                r.recover_raw(a, c(a.producer, 2), Some(c(p(22, 9), 9)), bad),
                Err(Error::Fence)
            );
        }
        assert_eq!(r.retire_after_joined_land(a), Err(Error::State));
        assert_eq!(r.retired, None);
        r.recover_raw(a, c(a.producer, 2), Some(c(p(22, 9), 9)), p(33, 8))
            .unwrap();
        r.raw_ready(a, c(p(33, 8), 8)).unwrap();
        assert_eq!(r.cancel(a.ticket), Err(Error::State));
        r.begin_land(a).unwrap();
        r.retire_after_joined_land(a).unwrap();
        r.raw_ready(b, c(p(33, 7), 8)).unwrap();
        r.begin_land(b).unwrap();
        r.retire_after_joined_land(b).unwrap();
    }

    #[test]
    fn both_fences_required_and_fifo_even_if_later_payload_ready() {
        let mut r = ring();
        let a = captured(&mut r, 1);
        let b = captured(&mut r, 2);
        ready(&mut r, b, 1);
        assert_eq!(r.begin_land(b), Err(Error::Order));
        assert_eq!(r.retire_after_joined_land(b), Err(Error::State));
        r.encode(a, a.producer, p(22, 2)).unwrap();
        assert_eq!(r.begin_land(a), Err(Error::State));
        let good_p = c(a.producer, 2);
        let good_e = c(p(22, 2), 2);
        for bad in [c(p(11, 2), 2), c(p(22, 1), 2), c(a.producer, 3)] {
            assert_eq!(r.encoded_ready(a, bad, good_e), Err(Error::Fence));
        }
        assert_eq!(
            r.encoded_ready(a, c(a.producer, 0), good_e),
            Err(Error::Incomplete)
        );
        assert_eq!(
            r.encoded_ready(a, good_p, c(p(22, 2), 1)),
            Err(Error::Incomplete)
        );
        assert_eq!(
            r.encoded_ready(a, good_p, c(p(22, 1), 2)),
            Err(Error::Fence)
        );
        assert_eq!(
            r.encoded_ready(a, good_p, c(p(11, 2), 2)),
            Err(Error::Fence)
        );
        r.encoded_ready(a, good_p, good_e).unwrap();
        assert_eq!(r.retire_after_joined_land(a), Err(Error::State));
        assert_eq!(r.begin_land(a), Ok(Payload::Encoded(p(22, 2))));
        assert_eq!(r.begin_land(b), Err(Error::Order));
        assert_eq!(r.reserve(1), Err(Error::Full));
        assert_eq!(r.retired, None);
        assert_eq!(r.retire_after_joined_land(a), Ok(w(1, 1)));
        assert_eq!(r.retired, Some(w(1, 1)));
        assert_eq!(r.retire_after_joined_land(a), Err(Error::Stale));
        let reused = r.reserve(1).unwrap();
        assert_eq!(reused.slot, a.ticket.slot);
        assert_ne!(reused.generation, a.ticket.generation);
        assert_eq!(r.begin_land(a), Err(Error::Stale));
        r.begin_land(b).unwrap();
        assert_eq!(r.retire_after_joined_land(b), Ok(w(2, 2)));
        assert_eq!(r.capture(reused, w(3, 2), p(11, 3)).unwrap().ticket, reused);
    }

    #[test]
    fn recovery_must_use_same_snapshot_and_all_dependencies() {
        let mut r = ring();
        let a = captured(&mut r, 1);
        let b = captured(&mut r, 2);
        r.encode(a, a.producer, p(22, 1)).unwrap();
        let ep = c(p(22, 1), 1);
        let pp = c(a.producer, 1);
        let rp = p(33, 1);
        assert_eq!(
            r.recover_raw(
                Snapshot {
                    producer: b.producer,
                    ..a
                },
                pp,
                Some(ep),
                rp
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            r.recover_raw(a, c(b.producer, 2), Some(ep), rp),
            Err(Error::Fence)
        );
        assert_eq!(r.recover_raw(a, pp, None, rp), Err(Error::Fence));
        assert_eq!(
            r.recover_raw(a, pp, Some(c(ep.point, 0)), rp),
            Err(Error::Incomplete)
        );
        assert_eq!(r.recover_raw(a, pp, Some(ep), p(22, 2)), Err(Error::Fence));
        r.encoded_ready(a, pp, ep).unwrap();
        r.recover_raw(a, pp, Some(ep), rp).unwrap();
        assert_eq!(r.begin_land(a), Err(Error::State));
        assert_eq!(r.raw_ready(a, c(rp, 0)), Err(Error::Incomplete));
        assert_eq!(r.raw_ready(a, ep), Err(Error::Fence));
        assert_eq!(r.raw_ready(a, c(rp, 2)), Err(Error::Fence));
        assert_eq!(
            r.recover_raw(b, c(b.producer, 2), Some(ep), p(33, 2)),
            Err(Error::Fence)
        );
        r.recover_raw(b, c(b.producer, 2), None, p(33, 2)).unwrap();
        assert_eq!(
            r.raw_ready(
                Snapshot {
                    ticket: b.ticket,
                    ..a
                },
                c(rp, 2)
            ),
            Err(Error::Stale)
        );
        r.raw_ready(a, c(rp, 2)).unwrap();
        assert_eq!(r.begin_land(a), Ok(Payload::Raw(rp)));
        assert_eq!(r.recover_raw(a, pp, Some(ep), p(33, 3)), Err(Error::State));
        assert_eq!(r.cancel(a.ticket), Err(Error::State));
        r.retire_after_joined_land(a).unwrap();
        r.raw_ready(b, c(p(33, 2), 2)).unwrap();
        assert_eq!(r.begin_land(b), Ok(Payload::Raw(p(33, 2))));
        r.retire_after_joined_land(b).unwrap();
    }

    #[test]
    fn device_removal_on_each_timeline_quarantines_without_retire() {
        for which in 0..3 {
            let mut r = ring();
            let s = captured(&mut r, 1);
            let pp = c(s.producer, 1);
            let e = p(22, 1);
            let result = match which {
                0 => {
                    r.encode(s, s.producer, e).unwrap();
                    r.encoded_ready(s, c(s.producer, u64::MAX), c(e, 1))
                }
                1 => {
                    r.encode(s, s.producer, e).unwrap();
                    r.encoded_ready(s, pp, c(e, u64::MAX))
                }
                _ => {
                    let raw = p(33, 1);
                    r.recover_raw(s, pp, None, raw).unwrap();
                    r.raw_ready(s, c(raw, u64::MAX))
                }
            };
            assert_eq!(result, Err(Error::Removed));
            assert_eq!(r.reserve(1), Err(Error::Terminal));
            assert_eq!(r.cancel(s.ticket), Err(Error::Terminal));
            assert_eq!(r.begin_land(s), Err(Error::Terminal));
            assert_eq!(r.retire_after_joined_land(s), Err(Error::Terminal));
            assert!(r.slots[s.ticket.slot].is_some());
            assert_eq!(r.retired, None);
        }
    }

    #[test]
    fn ambiguous_submit_or_partial_cpu_failure_never_reuses_slots() {
        for phase in 0..4 {
            let mut r = ring();
            let t = r.reserve(1).unwrap();
            let mut snapshot = None;
            if phase > 0 {
                let s = r.capture(t, w(1, 1), p(11, 1)).unwrap();
                snapshot = Some(s);
                if phase > 1 {
                    ready(&mut r, s, 1);
                }
                if phase > 2 {
                    r.begin_land(s).unwrap();
                }
            }
            assert_eq!(
                r.terminal_failure(Ticket { generation: 0, ..t }),
                Err(Error::Stale)
            );
            r.terminal_failure(t).unwrap();
            assert_eq!(r.reserve(1), Err(Error::Terminal));
            assert_eq!(r.cancel(t), Err(Error::Terminal));
            if let Some(s) = snapshot {
                assert_eq!(r.retire_after_joined_land(s), Err(Error::Terminal));
            }
            assert_eq!(r.retired, None);
            assert_eq!(r.fifo.front(), Some(&t));
        }
    }
}
