//! Opt-in normal async proof, using actual queue calls, never the numerical
//! aggregate Host fence alone. Does not add waits, signals, or GPU commands.
use super::*;
use crate::host::async_compute::F;
use crate::host::two_queues::Engine;

pub(in crate::host) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::enabled() && std::env::var_os("VICTORY_WORKLOAD_ASYNC_PROOF").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::host) struct Bracket { pub(super) lo: u64, pub(super) hi: u64 }
impl Bracket {
    pub(in crate::host) fn start(armed: bool) -> u64 { if armed { qpc() } else { 0 } }
    pub(in crate::host) fn end(lo: u64) -> Self { Self { lo, hi: if lo != 0 { qpc() } else { 0 } } }
    fn valid(self) -> bool { self.lo != 0 && self.hi >= self.lo }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::host) struct Link {
    pub(super) value: u64,
    pub(super) bracket: Bracket,
    pub(super) previous: u64,
    pub(super) previous_hi: u64,
}

#[derive(Default)]
struct Order { busy: bool, poisoned: bool, value: u64, hi: u64 }
impl Order {
    const fn new() -> Self { Self { busy: false, poisoned: false, value: 0, hi: 0 } }
    fn begin(&mut self, value: u64, lo: u64) -> bool {
        if self.busy || self.poisoned || value == u64::MAX || value <= self.value || lo == 0 || lo < self.hi {
            self.poisoned = true;
            return false;
        }
        self.busy = true;
        true
    }
    fn finish(&mut self, value: u64, bracket: Bracket, success: bool) -> Option<Link> {
        self.busy = false;
        if self.poisoned || !success || !bracket.valid() || bracket.lo < self.hi || value <= self.value {
            self.poisoned = true;
            return None;
        }
        let link = Link { value, bracket, previous: self.value, previous_hi: self.hi };
        self.value = value;
        self.hi = bracket.hi;
        Some(link)
    }
}
static ORDER: [Mutex<Order>; 2] = [const { Mutex::new(Order::new()) }; 2];
struct Attempt { engine: Engine, own: bool, finished: bool }
impl Drop for Attempt {
    fn drop(&mut self) {
        if self.own && !self.finished {
            let mut order = ORDER[self.engine as usize].lock().unwrap_or_else(|e| e.into_inner());
            order.busy = false;
            order.poisoned = true;
        }
    }
}

/// All actual Ld/Lc writers, including signal_after and rescue's calls.
/// Never hold a diagnostic lock across a driver call. An overlap poisons
/// the domain rather than guessing the driver's enqueue order.
pub(in crate::host) fn signal(host: &Host, engine: Engine, value: u64, job_fence: u64, normal_witness: bool,
    call: impl FnOnce() -> windows::core::Result<()>) -> (windows::core::Result<()>, Option<Link>) {
    if !enabled() { return (call(), None); }
    let lo = qpc();
    let own = ORDER[engine as usize].lock().unwrap_or_else(|e| e.into_inner()).begin(value, lo);
    let mut attempt = Attempt { engine, own, finished: false };
    if !own { gap("async-link-order-ambiguous", job_fence); }
    let result = call();
    let bracket = Bracket::end(lo);
    let token = if own {
        ORDER[engine as usize].lock().unwrap_or_else(|e| e.into_inner()).finish(value, bracket, result.is_ok())
    } else { None };
    attempt.finished = true;
    if result.is_err() { gap("async-link-signal-failed", job_fence); }
    else if token.is_none() { gap("async-link-order-ambiguous", job_fence); }
    if normal_witness && engine == Engine::Direct
        && let Some(link) = token
    { link_direct(host, link); }
    (result, token)
}

pub(super) fn healthy(mask: u8) -> bool {
    (0..2).all(|e| mask & (1 << e) == 0 || !ORDER[e].lock().unwrap_or_else(|e| e.into_inner()).poisoned)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Retirement {
    pub(super) mask: u8,
    pub(super) links: [Link; 2],
    pub(super) waits: [Bracket; 2],
    pub(super) host_wait: (u64, Bracket),
    pub(super) signal: Bracket,
}
impl Retirement {
    pub(super) fn valid(&self, fence: u64, required: u8, engine_end: [u64;2], last_end: u64) -> bool {
        if self.mask == 0 || self.mask & !3 != 0 || self.mask & required != required
            || !self.signal.valid() || self.signal.lo < last_end { return false; }
        for e in 0..2 {
            let link = self.links[e]; let wait = self.waits[e];
            if self.mask & (1 << e) != 0 {
                if link.value == u64::MAX || link.value <= link.previous || !link.bracket.valid()
                    || (link.previous == 0) != (link.previous_hi == 0)
                    || link.bracket.lo < link.previous_hi || link.bracket.lo < engine_end[e]
                    || !wait.valid() || wait.lo < link.bracket.hi || self.signal.lo < wait.hi { return false; }
            } else if link != Link::default() || wait != Bracket::default() { return false; }
        }
        let (v, w) = self.host_wait;
        if v == 0 { w == Bracket::default() }
        else { v < fence && w.valid() && self.signal.lo >= w.hi }
    }
}

/// A normal Job's actual operation outcomes, not its planned Op vector.
/// It is private to the send call. Rescue never constructs one.
pub(in crate::host) struct Job<'a> {
    batch: &'a mut Batch,
    fence: u64,
    last: [u64;2],
    proof: Retirement,
    failed: bool,
    retiring: bool,
    direct: bool,
}
impl<'a> Job<'a> {
    pub(in crate::host) fn new(batch: &'a mut Batch, fence: u64, at: usize) -> Self {
        let mut s = Self { batch, fence, last: [0;2], proof: Retirement::default(), failed: false, retiring: false, direct: false };
        if at != 0 || fence == 0 || fence == u64::MAX { s.fail("async-plan-invalid"); }
        s
    }
    pub(in crate::host) fn fence(&self) -> u64 { self.fence }
    pub(in crate::host) fn fail(&mut self, reason: &'static str) {
        self.failed = true;
        gap(reason, self.fence);
    }
    pub(in crate::host) fn executed(&mut self, host: &Host, e: Engine,
        group: &[Option<ID3D12CommandList>], start: u64) {
        let end = qpc();
        let i = e as usize;
        let kind = if e == Engine::Direct { D3D12_COMMAND_LIST_TYPE_DIRECT } else { D3D12_COMMAND_LIST_TYPE_COMPUTE };
        // SAFETY: plain GetType on the exact submitted COM list.
        if group.is_empty() || group.iter().any(|l| l.as_ref().is_none_or(|l| unsafe { l.GetType() } != kind)) {
            self.fail("async-engine-mismatch");
        }
        if self.retiring || self.direct || start == 0 || end < start {
            self.fail("async-plan-invalid");
        }
        self.proof.mask |= 1 << i;
        self.proof.links[i] = Link::default();
        self.last[i] = end;
        submitted_at(self.batch, group, start, end, self.fence, host, (i + 1) as u8);
    }
    pub(in crate::host) fn linked(&mut self, e: Engine, token: Option<Link>) {
        let i = e as usize;
        let Some(token) = token else { self.fail("async-link-signal-failed"); return; };
        if self.retiring || self.direct || self.proof.mask & (1 << i) == 0 || token.bracket.lo < self.last[i] {
            self.fail("async-plan-invalid");
        }
        self.proof.links[i] = token;
    }
    pub(in crate::host) fn waited(&mut self, success: bool) {
        if !success { self.fail("async-wait-failed"); }
        if self.retiring || self.direct { self.fail("async-plan-invalid"); }
    }
    pub(in crate::host) fn direct_signal(&mut self, e: Engine, f: &F, value: u64, b: Bracket, success: bool) {
        if !success || e != Engine::Direct || !matches!(f, F::Host) || value != self.fence
            || self.proof.mask != 1 || self.retiring || self.direct || !b.valid() || b.lo < self.last[0] {
            self.fail("async-plan-invalid");
        }
        self.direct = true;
    }
    pub(in crate::host) fn retire_wait(&mut self, f: &F, value: u64, b: Bracket, success: bool) {
        self.retiring = true;
        if !success { self.fail("async-retire-wait-failed"); return; }
        if !b.valid() || self.direct || self.proof.signal != Bracket::default() {
            self.fail("async-plan-invalid"); return;
        }
        let i = match f { F::Ld => 0, F::Lc => 1, F::Host => {
            if value == 0 || value >= self.fence || self.proof.host_wait.0 != 0 {
                self.fail("async-plan-invalid");
            } else { self.proof.host_wait = (value, b); }
            return;
        }, _ => { self.fail("async-plan-invalid"); return; } };
        let link = self.proof.links[i];
        if self.proof.mask & (1 << i) == 0 || value == 0 || link.value != value
            || b.lo < link.bracket.hi || self.proof.waits[i] != Bracket::default() {
            self.fail("async-plan-invalid"); return;
        }
        self.proof.waits[i] = b;
    }
    pub(in crate::host) fn retire_signal(&mut self, f: &F, value: u64, b: Bracket, success: bool) {
        if !success { self.fail("async-retire-signal-failed"); return; }
        if !matches!(f, F::Host) || value != self.fence || self.direct || self.proof.signal != Bracket::default() {
            self.fail("async-plan-invalid"); return;
        }
        self.retiring = true;
        self.proof.signal = b;
        if !self.proof.valid(self.fence, self.proof.mask, self.last, *self.last.iter().max().unwrap_or(&0)) {
            self.fail("async-plan-invalid");
        }
    }
    pub(in crate::host) fn finish(mut self, host: &Host) {
        if self.batch.remaining() { self.fail("unmatched-title-list"); }
        if self.failed { return; }
        if self.direct {
            // A direct-only plan signals the shared Host fence, not a
            // dedicated link. Other normal/rescue/retire writers prevent
            // certifying it here. Submission metadata is still recorded.
            record_direct_end(host, self.fence);
            gap("async-host-fence-ambiguous", self.fence);
        } else if self.proof.valid(self.fence, self.proof.mask, self.last, *self.last.iter().max().unwrap_or(&0))
            && healthy(self.proof.mask) {
            record_retirement(host, self.fence, self.proof);
        } else { self.fail("async-plan-invalid"); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn b(lo: u64, hi: u64) -> Bracket { Bracket { lo, hi } }
    #[test]
    fn actual_signal_order_includes_prior_helper_and_overlap_poisons() {
        let mut o = Order::new();
        assert!(o.begin(3, 10));
        assert!(o.finish(3, b(10,11), true).is_some());
        assert!(o.begin(5,12));
        let t = o.finish(5,b(12,13),true).unwrap();
        assert_eq!((t.previous,t.previous_hi),(3,11));
        assert!(o.begin(6,14));
        assert!(!o.begin(7,15));
        assert!(o.finish(6,b(14,16),true).is_none());
        assert!(!o.begin(8,17));
        let mut o = Order::new();
        assert!(o.begin(3,10));
        assert!(o.finish(3,b(10,11),false).is_none());
        assert!(!o.begin(4,12));
    }
    #[test]
    fn retirement_requires_every_engine_and_actual_wait_after_signal() {
        let mut p = Retirement { mask:3,
            links:[Link { value:7,bracket:b(10,11),previous:6,previous_hi:9 },Link { value:9,bracket:b(20,21),previous:8,previous_hi:19 }],
            waits:[b(22,23),b(24,25)],host_wait:(0,Bracket::default()),signal:b(26,27) };
        assert!(p.valid(42,3,[9,19],19));
        assert!(!p.valid(42,3,[12,19],19));
        p.waits[1]=Bracket::default();
        assert!(!p.valid(42,3,[9,19],19));
        p.waits[1]=b(20,25);
        assert!(!p.valid(42,3,[9,19],19));
    }
}
