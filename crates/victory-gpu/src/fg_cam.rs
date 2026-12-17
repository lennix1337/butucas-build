//! The camera's view of this frame and the last, found in the title's own memory, for frame generation.
//!
//! The title's upscale dispatch carries no matrices, but the title keeps its camera matrices in a window of
//! its memory (`camera.window.rva` and `camera.window.len` of `title.toml`: the global matrices and the
//! per-view arrays that its camera update writes and its scene passes copy into their constants). The
//! layout inside that window is not a fact this file relies on: it is looked for, and a match is only
//! taken when it proves itself.
//!
//! - The projection is the block that equals the one made from the dispatch's own field of view, aspect,
//!   planes and depth direction ([`super::fg::projection`]); that also says whether the title stores its
//!   matrices as rows (a point as a row) or as columns, and the block's own jitter terms are kept.
//!   The captured title window instead contains an ordinary-depth RH projection and RH view; the
//!   exact layout and depth complement are checked before converting to the SDK's reversed-depth LH view.
//! - A view-projection is a block `W` for which `W * P^-1` is a rigid transform (an orthonormal rotation
//!   and a translation): that is the view, and nothing else in the window passes (a block that is not a
//!   view-projection of this projection gives a skewed matrix).
//! - Which of those views is this frame's and which the last frame's is learned from time: the slot that
//!   holds this frame's view holds the next frame's previous view. Until that is seen (the camera has
//!   not moved, or it is the first frame) both are the same view, which is correct for a camera that
//!   has not moved and is no worse than the identity for the first frame, which is a cut.
//!
//! Thread: the title's thread that dispatches the upscale (state behind a lock, small work: a window of a
//! few hundred bytes).

use std::sync::Mutex;

/// A 4x4 matrix as 4 rows, a point as a row (what `sl::Constants` takes).
pub type Mat = [[f32; 4]; 4];

pub const IDENTITY: Mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// Identity of a certified camera publication, not a raw pointer, TLS
/// selector, history-slot index, or the updater's one-bit toggle. Each
/// value must name a non-reused incarnation in its respective domain.
/// The continuity epoch changes on cuts, camera-mode changes and rebases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // consumer prerequisite; not wired before independent producer identity proof
pub(crate) struct WarpCameraIdentity {
    pub stream: u64,
    pub camera: u64,
    pub world_epoch: u64,
    pub continuity_epoch: u64,
    pub clock_epoch: u64,
}

#[allow(dead_code)]
impl WarpCameraIdentity {
    fn valid(self) -> bool {
        [self.stream, self.camera, self.world_epoch, self.continuity_epoch, self.clock_epoch]
            .into_iter().all(|v| v != 0)
    }
}

/// Metadata for a complete, immutable producer publication. `generation`
/// must be a monotonic producer receipt, and `tick` must come from the same
/// monotonic clock as the dispatch and latch. Polling a matrix does not
/// create such a receipt. This type by itself certifies no producer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // future certified updater/consumer receipt
pub(crate) struct WarpCameraStamp {
    pub identity: WarpCameraIdentity,
    pub generation: u64,
    pub tick: u64,
}

/// Binding of the rendered camera publication to the actual submitted
/// upscale and ordered present. Not a substitute for a GPU input receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct WarpRenderedStamp {
    pub camera: WarpCameraStamp,
    pub dispatch: u64,
    pub dispatch_tick: u64,
    pub present: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum WarpTemporalReject {
    UnknownIdentity,
    DifferentIdentity,
    WrongRenderedFrame,
    RepeatedPresent,
    RegressedRendered,
    NonAdvancingProducer,
    BadClockOrder,
    StaleRendered,
    StaleTarget,
}

/// A pure gate for the future, independently certified camera producer.
/// It neither reads title memory nor predicts a pose. Only the serialized
/// presenting owner may commit a successful warp submission; refusals do
/// not mutate the watermark. A caller must still prove actual matrix,
/// color/depth, queue and UI ownership independently.
#[derive(Default)]
#[allow(dead_code)]
pub(crate) struct WarpTemporalGate {
    last: Option<(WarpRenderedStamp, WarpCameraStamp)>,
}

#[allow(dead_code)]
impl WarpTemporalGate {
    /// `expected` is the exact (dispatch, present) of the submitted
    /// rendered-frame receipt. Ages are explicit limits in the clock's
    /// units, not invented camera timing thresholds. No clock wraparound
    /// or generation wraparound is admitted within an incarnation.
    pub(crate) fn check(&self, rendered: WarpRenderedStamp, target: WarpCameraStamp,
        expected: (u64, u64), latch_tick: u64, max_render_age: u64, max_target_age: u64) -> Result<(), WarpTemporalReject> {
        use WarpTemporalReject::*;
        let source = rendered.camera;
        if !source.identity.valid() || !target.identity.valid() || source.generation == 0 || target.generation == 0 {
            return Err(UnknownIdentity);
        }
        if source.identity != target.identity { return Err(DifferentIdentity); }
        if rendered.dispatch == 0 || rendered.present == 0 || (rendered.dispatch, rendered.present) != expected {
            return Err(WrongRenderedFrame);
        }
        if self.last.is_some_and(|(last, _)| rendered.present <= last.present) { return Err(RepeatedPresent); }
        if self.last.is_some_and(|(last, _)| last.camera.identity == source.identity &&
            (rendered.dispatch <= last.dispatch || rendered.dispatch_tick <= last.dispatch_tick
                || source.generation < last.camera.generation || source.tick < last.camera.tick
                || (source.generation == last.camera.generation) != (source.tick == last.camera.tick))) {
            return Err(RegressedRendered);
        }
        if target.generation <= source.generation || self.last.is_some_and(|(_, last)|
            last.identity == target.identity && (target.generation <= last.generation || target.tick <= last.tick)) {
            return Err(NonAdvancingProducer);
        }
        if source.tick == 0 || !(source.tick <= rendered.dispatch_tick && rendered.dispatch_tick < target.tick && target.tick <= latch_tick) {
            return Err(BadClockOrder);
        }
        if max_render_age == 0 || latch_tick - source.tick > max_render_age { return Err(StaleRendered); }
        if max_target_age == 0 || latch_tick - target.tick > max_target_age { return Err(StaleTarget); }
        Ok(())
    }

    /// Revalidate the exact receipt after successful queue admission. Never
    /// commit a recording that was discarded or an unsuccessful submission.
    pub(crate) fn commit(&mut self, rendered: WarpRenderedStamp, target: WarpCameraStamp,
        expected: (u64, u64), latch_tick: u64, max_render_age: u64, max_target_age: u64) -> Result<(), WarpTemporalReject> {
        self.check(rendered, target, expected, latch_tick, max_render_age, max_target_age)?;
        self.last = Some((rendered, target));
        Ok(())
    }
}

/// The two HLE providers allocate context IDs independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarpDispatchProvider { NativeNgx, TitleFfx }

/// One real HLE observation's title-list admission, native recording and
/// physical submission. No ordinal is used to construct the origin token.
/// The Arc is shared by the thin recording and the actual native list;
/// repeated/untagged admission poisons it even after a physical receipt.
pub struct WarpRecordingClaim {
    serial: u64,
    origin: std::sync::atomic::AtomicU64,
    admitted_tick: std::sync::atomic::AtomicU64,
    execution: Mutex<WarpExecution>,
}

/// Unique camera admission per real title token. A repeated/regressed
/// token across distinct HLE recordings is ambiguous even if each list
/// itself was named once. Invalidate both retained claims conservatively.
#[derive(Default)]
struct WarpAdmissionOrder {
    last: u64,
    previous: Option<std::sync::Weak<WarpRecordingClaim>>,
    latest: Option<std::sync::Weak<WarpRecordingClaim>>,
}

impl WarpAdmissionOrder {
    fn admit(&mut self, claim: &std::sync::Arc<WarpRecordingClaim>, token: u64) {
        if token == 0 || token == u64::MAX || token <= self.last {
            for old in [&self.previous, &self.latest].into_iter().flatten().filter_map(|w| w.upgrade()) { old.poison(); }
            claim.poison();
            return;
        }
        self.last = token;
        self.previous = self.latest.take();
        self.latest = Some(std::sync::Arc::downgrade(claim));
        claim.admit(token);
    }
}

pub(crate) fn admit_warp_recording(claim: &std::sync::Arc<WarpRecordingClaim>, token: u64) {
    static ORDER: Mutex<WarpAdmissionOrder> = Mutex::new(WarpAdmissionOrder { last: 0, previous: None, latest: None });
    ORDER.lock().unwrap_or_else(|e| e.into_inner()).admit(claim, token);
}

#[derive(Default)]
struct WarpExecution {
    output_copy: u64,
    fence: u64,
    submitted_tick: u64,
    signalled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // consumer needs the output lineage separately
pub(crate) struct WarpPhysicalReceipt {
    pub serial: u64,
    pub origin_token: u64,
    pub output_copy: u64,
    pub fence: u64,
    pub submitted_tick: u64,
}

/// Actual immutable title-list admission of the next camera observation.
/// Unlike a physical SR receipt, this does not require future GPU work to
/// have run behind the rendered frame's ordered present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WarpTitleAdmission {
    pub serial: u64,
    pub origin_token: u64,
    pub tick: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WarpLateReject {
    Busy,
    MissingRenderedPresent,
    WrongRenderedPresent,
    MissingRenderedObservation,
    RenderedPhysicalUnavailable,
    NextObservationUnavailable,
    NextTitleAdmissionUnavailable,
    WrongNextOrigin,
    WrongNextPresent,
    DiscontinuousDispatch,
    WrongClockOrder,
}

/// Asymmetric camera input candidate: N has a real physical SR receipt;
/// N+1 is a real, immutable CPU camera observation attached to an admitted
/// title list. No prediction or dependency on future native queue work.
/// Color/depth lineage and camera continuity are still separate proof
/// obligations, and no caller may manufacture those identities.
#[allow(dead_code)] // used for boundary diagnostics; not an admitted warp
pub(crate) struct WarpLateInput {
    pub rendered: WarpDispatchPose,
    pub target: WarpDispatchPose,
    pub rendered_submission: WarpPhysicalReceipt,
    pub rendered_present: WarpTitlePresent,
    pub target_admission: WarpTitleAdmission,
    pub target_present: Option<WarpTitlePresent>,
    rendered_claim: std::sync::Arc<WarpRecordingClaim>,
    target_claim: std::sync::Arc<WarpRecordingClaim>,
}

/// Actual title PresentX first plane. The ordinal identifies this call;
/// the origin token is the independent key joining its physical SR list.
/// Allocation identity is deliberately not a content-lineage certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WarpTitlePresent {
    pub frame: u64,
    pub origin_token: u64,
    pub base_copy: u64,
}

#[derive(Default)]
struct WarpTitlePresents {
    entries: [Option<WarpTitlePresent>; 8],
    latest: u64,
}

impl WarpTitlePresents {
    fn note(&mut self, present: WarpTitlePresent) {
        if present.frame == 0 || present.frame <= self.latest {
            self.entries = [None; 8];
            return;
        }
        self.latest = present.frame;
        let slot = (present.frame % self.entries.len() as u64) as usize;
        let duplicate = self.entries.iter().flatten().any(|p| p.origin_token == present.origin_token);
        if duplicate {
            self.entries = [None; 8];
            return;
        }
        self.entries[slot] = (present.origin_token != 0 && present.base_copy != 0).then_some(present);
    }

    fn get(&self, frame: u64) -> Option<WarpTitlePresent> {
        self.entries[(frame % self.entries.len() as u64) as usize].filter(|p| p.frame == frame)
    }
}

static WARP_TITLE_PRESENTS: Mutex<WarpTitlePresents> = Mutex::new(WarpTitlePresents { entries: [None; 8], latest: 0 });

pub(crate) fn note_warp_title_present(frame: u64, origin_token: u64, base_copy: u64) {
    if !warp_dispatch_receipts_enabled() { return; }
    WARP_TITLE_PRESENTS.lock().unwrap_or_else(|e| e.into_inner()).note(WarpTitlePresent { frame, origin_token, base_copy });
}

/// Independent physical/present binding of the two poses. This is not an
/// accepted warp input: the output-to-base content lineage and the actual
/// camera/world/continuity incarnation remain separately mandatory.
#[allow(dead_code)] // native presenter consumer must qualify content and camera identity first
pub(crate) struct WarpPhysicalPair {
    pub rendered: WarpDispatchPose,
    pub target: WarpDispatchPose,
    pub rendered_submission: WarpPhysicalReceipt,
    pub target_submission: WarpPhysicalReceipt,
    pub rendered_present: WarpTitlePresent,
    pub target_present: WarpTitlePresent,
    rendered_claim: std::sync::Arc<WarpRecordingClaim>,
    target_claim: std::sync::Arc<WarpRecordingClaim>,
}

impl WarpPhysicalPair {
    #[allow(dead_code)] // pure final gate, no invented binding
    pub(crate) fn camera_eligible(&self, rendered: WarpDispatchBinding, target: WarpDispatchBinding,
        latch: u64, max_render_age: u64, max_target_age: u64) -> bool {
        let matches = |b: WarpDispatchBinding, s: WarpPhysicalReceipt, p: WarpTitlePresent| {
            b.publication_serial == s.serial && b.origin_token == s.origin_token
                && b.origin_token == p.origin_token && b.present == p.frame
        };
        // Re-read the live receipts and bounded ledger at the latch. An
        // old copy cannot resurrect an invalidated/duplicated observation.
        let Some(current) = warp_physical_pair(self.rendered_present.frame, self.rendered_present.origin_token, self.rendered_present.base_copy) else { return false; };
        std::sync::Arc::ptr_eq(&self.rendered_claim, &current.rendered_claim)
            && std::sync::Arc::ptr_eq(&self.target_claim, &current.target_claim)
            && self.rendered_submission == current.rendered_submission && self.target_submission == current.target_submission
            && self.rendered_present == current.rendered_present && self.target_present == current.target_present
            && matches(rendered, self.rendered_submission, self.rendered_present)
            && matches(target, self.target_submission, self.target_present)
            && self.target_submission.submitted_tick <= latch
            && self.rendered.adjacent(self.target, rendered, target, latch, max_render_age, max_target_age)
    }
}

impl WarpRecordingClaim {
    fn new(serial: u64) -> Self {
        Self { serial, origin: std::sync::atomic::AtomicU64::new(0),
            admitted_tick: std::sync::atomic::AtomicU64::new(0), execution: Mutex::default() }
    }

    pub(crate) fn poison(&self) {
        self.origin.store(u64::MAX, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn admit(&self, token: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        if token == 0 || token == u64::MAX || self.origin.compare_exchange(0, token, AcqRel, Acquire).is_err() {
            self.poison();
        } else {
            self.admitted_tick.store(warp_dispatch_tick(), Release);
        }
    }

    fn admission(&self) -> Option<WarpTitleAdmission> {
        use std::sync::atomic::Ordering::Acquire;
        let origin_token = self.origin.load(Acquire);
        let tick = self.admitted_tick.load(Acquire);
        if origin_token == 0 || origin_token == u64::MAX || tick == 0 || self.origin.load(Acquire) != origin_token { return None; }
        Some(WarpTitleAdmission { serial: self.serial, origin_token, tick })
    }

    fn stage(&self) -> &'static str {
        use std::sync::atomic::Ordering::Acquire;
        match self.origin.load(Acquire) {
            0 => return "not-admitted",
            u64::MAX => return "poisoned",
            _ => {}
        }
        let Ok(e) = self.execution.try_lock() else { return "busy"; };
        if e.output_copy == 0 { "admitted" }
        else if e.fence == 0 { "recorded" }
        else if !e.signalled { "executed" }
        else { "signalled" }
    }

    pub(crate) fn recorded(&self, serial: u64, output_copy: u64) {
        let mut e = self.execution.lock().unwrap_or_else(|e| e.into_inner());
        if serial != self.serial || output_copy == 0 || e.output_copy != 0 { self.poison(); return; }
        e.output_copy = output_copy;
    }

    pub(crate) fn executed(&self, fence: u64) {
        use std::sync::atomic::Ordering::Acquire;
        let mut e = self.execution.lock().unwrap_or_else(|e| e.into_inner());
        let origin = self.origin.load(Acquire);
        if origin == 0 || origin == u64::MAX || e.output_copy == 0 || e.fence != 0 || fence == 0 || fence == u64::MAX {
            self.poison(); return;
        }
        e.fence = fence;
        e.submitted_tick = warp_dispatch_tick();
    }

    pub(crate) fn signalled(&self, fence: u64, success: bool) {
        let mut e = self.execution.lock().unwrap_or_else(|e| e.into_inner());
        if !success || fence == 0 || e.fence != fence || e.signalled { self.poison(); return; }
        e.signalled = true;
    }

    /// This certifies the native Execute+Signal call, not completion or
    /// unchanged texture contents. A consumer must independently order GPU
    /// reads and validate the actual resource lineage.
    fn receipt(&self) -> Option<WarpPhysicalReceipt> {
        use std::sync::atomic::Ordering::Acquire;
        let e = self.execution.try_lock().ok()?;
        let origin_token = self.origin.load(Acquire);
        if origin_token == 0 || origin_token == u64::MAX || !e.signalled || e.submitted_tick == 0 { return None; }
        Some(WarpPhysicalReceipt { serial: self.serial, origin_token, output_copy: e.output_copy,
            fence: e.fence, submitted_tick: e.submitted_tick })
    }
}

/// Immutable observation on the actual postFX dispatch thread. The ordinal
/// is a candidate from presents_asked()+1, NOT a certified frame binding.
/// No updater generation, camera incarnation or future present is inferred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WarpDispatchPose {
    pub provider: WarpDispatchProvider,
    pub stream: u64,
    pub dispatch: u64,
    pub candidate_present: u64,
    pub publication_serial: u64,
    pub capture_tick: u64,
    pub tick: u64,
    pub render: [u32; 2],
    pub output: [u32; 2],
    pub rh_view: Mat,
    pub rh_projection: Mat,
    pub lh_view: Mat,
    pub lh_reversed_projection: Mat,
    // Compare locally, never log the title's raw origin bytes.
    origin: [u8; 16],
}

/// Binding from an independent exact frame/submission ledger. Both the
/// rendered and target origin tokens must be proven, not inferred from
/// the candidate ordinal or from this observation's dispatch counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // no authenticated frame-binding producer yet
pub(crate) struct WarpDispatchBinding {
    pub provider: WarpDispatchProvider,
    pub stream: u64,
    pub dispatch: u64,
    pub present: u64,
    pub publication_serial: u64,
    pub origin_token: u64,
    pub identity: WarpCameraIdentity,
}

#[allow(dead_code)] // consumer not admitted yet
impl WarpDispatchPose {
    fn matches_binding(self, bound: WarpDispatchBinding) -> bool {
        self.provider == bound.provider && self.stream == bound.stream && self.dispatch == bound.dispatch
            && self.publication_serial != 0 && self.publication_serial == bound.publication_serial
            && self.candidate_present == bound.present && self.stream == bound.identity.stream
            && bound.origin_token != 0 && bound.identity.valid()
    }

    /// Strict N -> N+1 only. Same postFX role and exact origin bytes are
    /// necessary but not sufficient to identify the same active camera;
    /// the independent bindings carry that proof. No waiting or fallback
    /// to the most recent non-adjacent observation.
    pub(crate) fn adjacent(self, next: Self, rendered: WarpDispatchBinding, target: WarpDispatchBinding,
        latch: u64, max_render_age: u64, max_target_age: u64) -> bool {
        self.matches_binding(rendered) && next.matches_binding(target)
            && rendered.identity == target.identity && target.origin_token > rendered.origin_token
            && self.provider == next.provider && self.stream == next.stream
            && self.dispatch.checked_add(1) == Some(next.dispatch)
            && self.candidate_present.checked_add(1) == Some(next.candidate_present)
            && self.origin == next.origin && self.render == next.render && self.output == next.output
            // Until zoom/projection changes have their own continuity proof,
            // restrict this route to the exact same unjittered projection.
            && self.rh_projection == next.rh_projection
            && self.capture_tick != 0 && self.capture_tick <= self.tick && self.tick < next.capture_tick
            && next.capture_tick <= next.tick && next.tick <= latch
            && max_render_age != 0 && max_target_age != 0
            && latch - self.tick <= max_render_age && latch - next.tick <= max_target_age
    }
}

#[derive(Default)]
struct WarpDispatchNotes {
    frame: u64,
    serial: u64,
    previous: Option<WarpDispatchPose>,
    latest: Option<WarpDispatchPose>,
    previous_claim: Option<std::sync::Arc<WarpRecordingClaim>>,
    latest_claim: Option<std::sync::Arc<WarpRecordingClaim>>,
}

impl WarpDispatchNotes {
    fn begin(&mut self, frame: u64) -> Option<u64> {
        // A duplicate, regressed, rejected or out-of-order completion
        // invalidates this interval instead of selecting a lucky pose.
        self.serial = match self.serial.checked_add(1) {
            Some(serial) => serial,
            None => { self.invalidate(); return None; }
        };
        if frame == 0 || frame <= self.frame {
            self.invalidate();
            return None;
        }
        self.previous = if self.frame.checked_add(1) == Some(frame) { self.latest.take() } else { None };
        self.previous_claim = if self.frame.checked_add(1) == Some(frame) { self.latest_claim.take() } else { None };
        self.frame = frame;
        self.latest = None;
        self.latest_claim = None;
        Some(self.serial)
    }

    fn finish(&mut self, frame: u64, serial: u64, pose: Option<WarpDispatchPose>) {
        if frame != self.frame || serial != self.serial { return; }
        self.latest = pose.filter(|p| p.candidate_present == frame);
        if self.latest.is_none() { self.previous = None; self.previous_claim = None; }
    }

    #[allow(dead_code)] // consumer not admitted yet
    fn pair(&self, frame: u64) -> Option<(WarpDispatchPose, WarpDispatchPose)> {
        let (a, b) = (self.previous?, self.latest?);
        (a.candidate_present == frame && frame.checked_add(1) == Some(b.candidate_present)).then_some((a, b))
    }

    fn invalidate(&mut self) {
        self.previous = None;
        self.latest = None;
        self.previous_claim = None;
        self.latest_claim = None;
        // Refuse delayed completion of a pending publication.
        self.serial = self.serial.saturating_add(1);
    }
}

static WARP_DISPATCH_NOTES: Mutex<WarpDispatchNotes> = Mutex::new(WarpDispatchNotes { frame: 0, serial: 0, previous: None, latest: None, previous_claim: None, latest_claim: None });

/// Reservation owned by one HLE dispatch; an uncompleted call has no pose.
/// It is not an origin-token or GPU submission receipt.
pub struct WarpDispatchPublication { frame: u64, serial: u64, pose: Option<WarpDispatchPose>, claim: Option<std::sync::Arc<WarpRecordingClaim>> }

pub(crate) fn warp_dispatch_receipts_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRAME_WARP_CAMERA_RECEIPTS").is_some_and(|v| v == "1"))
}

/// Explicitly bounded supplemental join to the existing physical V2 receipt.
pub(crate) fn warp_provenance_enabled() -> bool {
    warp_dispatch_receipts_enabled() && crate::host::workload_receipt::enabled()
}

pub(crate) fn warp_provenance_row() -> bool {
    if !warp_provenance_enabled() { return false; }
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ROWS: AtomicU64 = AtomicU64::new(0);
    ROWS.fetch_add(1, Relaxed) < 8192
}

pub(crate) fn warp_dispatch_tick() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(std::time::Instant::now).elapsed().as_nanos()).ok()
        .and_then(|v| v.checked_add(1)).unwrap_or(0)
}

pub(crate) fn begin_warp_dispatch(frame: u64) -> Option<WarpDispatchPublication> {
    let serial = WARP_DISPATCH_NOTES.lock().unwrap_or_else(|e| e.into_inner()).begin(frame)?;
    Some(WarpDispatchPublication { frame, serial, pose: None, claim: None })
}

impl WarpDispatchPublication {
    pub(crate) fn frame(&self) -> u64 { self.frame }

    pub(crate) fn captured(&mut self, pose: Option<WarpDispatchPose>) {
        self.pose = pose.map(|mut pose| { pose.publication_serial = self.serial; pose });
        self.claim = self.pose.filter(|p| p.provider == WarpDispatchProvider::NativeNgx)
            .map(|_| std::sync::Arc::new(WarpRecordingClaim::new(self.serial)));
    }

    pub fn recording_claim(&self) -> Option<std::sync::Arc<WarpRecordingClaim>> { self.claim.clone() }

    /// Immutable observation identity to carry with the exact GPU recording
    /// and later submission receipt. This alone proves neither acceptance
    /// nor which origin token the title will submit.
    pub fn serial(&self) -> u64 { self.serial }

    /// Only a captured observation can name a camera recording. Publication
    /// may still be refused; require its separate publication row.
    pub fn observed_serial(&self) -> Option<u64> { self.pose.map(|_| self.serial) }

    /// Publish only a successful HLE recording/call, not a refused one.
    /// A later GPU evaluation or submission still needs its own receipt.
    pub fn finish(self, accepted: bool) {
        let mut notes = WARP_DISPATCH_NOTES.lock().unwrap_or_else(|e| e.into_inner());
        let pose = self.pose.filter(|_| accepted && crate::queue::presents_asked().checked_add(1) == Some(self.frame)).map(|mut pose| {
            pose.tick = warp_dispatch_tick();
            pose
        });
        notes.finish(self.frame, self.serial, pose);
        let published = notes.latest.filter(|p| p.publication_serial == self.serial);
        if published.is_some() { notes.latest_claim = self.claim; }
        drop(notes);
        if let Some(p) = published.filter(|_| warp_provenance_row()) {
            tracing::info!(serial = p.publication_serial, provider = ?p.provider, stream = p.stream, dispatch = p.dispatch,
                tick = p.tick, "warp diagnostic camera observation published");
        }
    }
}

/// Nonblocking read: a busy producer or absent exact adjacent pair skips.
#[allow(dead_code)] // consumer not admitted yet
pub(crate) fn warp_dispatch_pair(frame: u64) -> Option<(WarpDispatchPose, WarpDispatchPose)> {
    WARP_DISPATCH_NOTES.try_lock().ok()?.pair(frame)
}

/// A ready pair tied by actual nonzero title submission tokens and actual
/// first-plane PresentX calls, not by presents_asked()+1. No waiting. The
/// caller must also prove N's color/depth content and continuity identity;
/// matching output/base allocation is not sufficient.
#[allow(dead_code)] // consumer not admitted until content proof exists
pub(crate) fn warp_physical_pair(frame: u64, origin_token: u64, base_copy: u64) -> Option<WarpPhysicalPair> {
    let notes = WARP_DISPATCH_NOTES.try_lock().ok()?;
    let presents = WARP_TITLE_PRESENTS.try_lock().ok()?;
    physical_pair(&notes, &presents, frame, origin_token, base_copy, warp_dispatch_tick())
}

/// Nonblocking asymmetric route at the presenter. The next title token is
/// counted by `frame::wait` itself, and was explicitly supplied to
/// ExecuteCommandListsX for the exact immutable thin recording. It is not
/// derived from a present ordinal. The pose may already be available even
/// when that future recording cannot physically run yet.
pub(crate) fn warp_late_input(frame: u64, origin_token: u64, base_copy: u64) -> Result<WarpLateInput, WarpLateReject> {
    let notes = WARP_DISPATCH_NOTES.try_lock().map_err(|_| WarpLateReject::Busy)?;
    let presents = WARP_TITLE_PRESENTS.try_lock().map_err(|_| WarpLateReject::Busy)?;
    late_input(&notes, &presents, frame, origin_token, base_copy, crate::frame::current(), warp_dispatch_tick())
}

fn late_input(notes: &WarpDispatchNotes, presents: &WarpTitlePresents, frame: u64, origin_token: u64, base_copy: u64,
    issued: u64, latch: u64) -> Result<WarpLateInput, WarpLateReject> {
    use WarpLateReject::*;
    let rendered_present = presents.get(frame).ok_or(MissingRenderedPresent)?;
    if origin_token == 0 || base_copy == 0 || rendered_present.origin_token != origin_token || rendered_present.base_copy != base_copy {
        return Err(WrongRenderedPresent);
    }
    let previous_origin = notes.previous_claim.as_ref().and_then(|c| c.admission()).map(|a| a.origin_token);
    let latest_origin = notes.latest_claim.as_ref().and_then(|c| c.admission()).map(|a| a.origin_token);
    // Do not select a rendered pose by the candidate ordinal. If the latest
    // is N, the next has not arrived. If both claim N, there is ambiguity.
    if latest_origin == Some(origin_token) {
        return Err(if previous_origin == latest_origin { MissingRenderedObservation } else { NextObservationUnavailable });
    }
    if previous_origin != Some(origin_token) { return Err(MissingRenderedObservation); }
    let rendered = notes.previous.ok_or(MissingRenderedObservation)?;
    let rendered_claim = notes.previous_claim.as_ref().ok_or(MissingRenderedObservation)?;
    let rendered_submission = rendered_claim.receipt().ok_or(RenderedPhysicalUnavailable)?;
    if rendered_submission.serial != rendered.publication_serial || rendered_submission.origin_token != origin_token {
        return Err(MissingRenderedObservation);
    }
    let target = notes.latest.ok_or(NextObservationUnavailable)?;
    let target_claim = notes.latest_claim.as_ref().ok_or(NextTitleAdmissionUnavailable)?;
    let target_admission = target_claim.admission().ok_or(NextTitleAdmissionUnavailable)?;
    if target_admission.serial != target.publication_serial || origin_token.checked_add(1) != Some(target_admission.origin_token)
        || target_admission.origin_token > issued { return Err(WrongNextOrigin); }
    // A future PresentX is not necessary for a camera-only target. If it
    // was already issued, its exact token must agree (never invent one).
    let next_frame = frame.checked_add(1).ok_or(WrongNextPresent)?;
    let target_present = presents.get(next_frame);
    if target_present.is_some_and(|p| p.origin_token != target_admission.origin_token)
        || (target_present.is_none() && presents.latest >= next_frame) { return Err(WrongNextPresent); }
    if rendered.provider != target.provider || rendered.stream != target.stream
        || target.publication_serial <= rendered.publication_serial
        || rendered.dispatch.checked_add(1) != Some(target.dispatch)
        || rendered.origin != target.origin || rendered.render != target.render || rendered.output != target.output
        || rendered.rh_projection != target.rh_projection { return Err(DiscontinuousDispatch); }
    if rendered.capture_tick == 0 || rendered.capture_tick > rendered.tick || rendered.tick >= target.capture_tick
        || rendered.capture_tick > rendered_submission.submitted_tick
        || target.capture_tick > target.tick || target.tick > latch || target.capture_tick > target_admission.tick
        || target_admission.tick > latch || rendered_submission.submitted_tick > latch { return Err(WrongClockOrder); }
    Ok(WarpLateInput { rendered, target, rendered_submission, rendered_present, target_admission, target_present,
        rendered_claim: rendered_claim.clone(), target_claim: target_claim.clone() })
}

impl WarpLateInput {
    /// Camera eligibility alone, never a content-lineage receipt. The caller
    /// must independently prove non-reused camera/world/continuity identity
    /// for these exact publication serials; no production proof exists yet.
    #[allow(dead_code)]
    pub(crate) fn camera_eligible(&self, rendered: (u64, WarpCameraIdentity), target: (u64, WarpCameraIdentity),
        latch: u64, max_render_age: u64, max_target_age: u64) -> bool {
        let Ok(current) = warp_late_input(self.rendered_present.frame, self.rendered_present.origin_token, self.rendered_present.base_copy) else { return false; };
        rendered.0 == self.rendered.publication_serial && target.0 == self.target.publication_serial
            && rendered.1.valid() && rendered.1 == target.1 && rendered.1.stream == self.rendered.stream
            && std::sync::Arc::ptr_eq(&self.rendered_claim, &current.rendered_claim)
            && std::sync::Arc::ptr_eq(&self.target_claim, &current.target_claim)
            && self.rendered_submission == current.rendered_submission && self.target_admission == current.target_admission
            && self.rendered_present == current.rendered_present
            && max_render_age != 0 && max_target_age != 0 && self.target.tick <= latch
            && self.target_admission.tick <= latch && self.rendered_submission.submitted_tick <= latch
            && latch - self.rendered.tick <= max_render_age && latch - self.target.tick <= max_target_age
    }
}

/// Observe at the actual host-present boundary, independently of the V2
/// sidecar. No matrix/addresses are logged and no producer wait is added.
pub(crate) fn warp_physical_present_diagnostic(frame: u64, origin_token: u64, base_copy: u64) {
    if !warp_dispatch_receipts_enabled() { return; }
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ROWS: AtomicU64 = AtomicU64::new(0);
    if ROWS.fetch_add(1, Relaxed) >= 8192 { return; }
    if let Some(pair) = warp_physical_pair(frame, origin_token, base_copy) {
        tracing::info!(frame, origin_token, base_copy, rendered_serial = pair.rendered_submission.serial,
            rendered_output = pair.rendered_submission.output_copy, rendered_fence = pair.rendered_submission.fence,
            next_serial = pair.target_submission.serial, next_origin = pair.target_submission.origin_token,
            next_fence = pair.target_submission.fence, "warp physical N+1 pair (content and continuity unqualified)");
    } else {
        tracing::info!(frame, origin_token, base_copy, "warp physical N+1 pair unavailable; original present");
    }
    match warp_late_input(frame, origin_token, base_copy) {
        Ok(pair) => tracing::info!(frame, origin_token, base_copy, rendered_serial = pair.rendered_submission.serial,
            rendered_output = pair.rendered_submission.output_copy, rendered_fence = pair.rendered_submission.fence,
            next_serial = pair.target_admission.serial, next_origin = pair.target_admission.origin_token,
            next_title_present = pair.target_present.is_some(), next_physical_stage = pair.target_claim.stage(),
            "warp late CPU N+1 input (content and continuity unqualified)"),
        Err(reason) => {
            // Bounded, nonblocking stage snapshots identify which prerequisite
            // was unavailable without treating candidate ordinals as tokens.
            if let Ok(notes) = WARP_DISPATCH_NOTES.try_lock() {
                tracing::info!(frame, origin_token, ?reason,
                    previous_serial = notes.previous.map_or(0, |p| p.publication_serial),
                    previous_candidate = notes.previous.map_or(0, |p| p.candidate_present),
                    previous_origin = notes.previous_claim.as_ref().and_then(|c| c.admission()).map_or(0, |a| a.origin_token),
                    previous_stage = notes.previous_claim.as_ref().map_or("none", |c| c.stage()),
                    latest_serial = notes.latest.map_or(0, |p| p.publication_serial),
                    latest_candidate = notes.latest.map_or(0, |p| p.candidate_present),
                    latest_origin = notes.latest_claim.as_ref().and_then(|c| c.admission()).map_or(0, |a| a.origin_token),
                    latest_stage = notes.latest_claim.as_ref().map_or("none", |c| c.stage()),
                    "warp late CPU N+1 input refused");
            } else { tracing::info!(frame, origin_token, ?reason, "warp late CPU N+1 input refused"); }
        }
    }
}

fn physical_pair(notes: &WarpDispatchNotes, presents: &WarpTitlePresents, frame: u64, origin_token: u64, base_copy: u64, latch: u64) -> Option<WarpPhysicalPair> {
    let rendered = notes.previous?;
    let target = notes.latest?;
    let rendered_claim = notes.previous_claim.as_ref()?;
    let target_claim = notes.latest_claim.as_ref()?;
    let rendered_submission = rendered_claim.receipt()?;
    let target_submission = target_claim.receipt()?;
    let rendered_present = presents.get(frame)?;
    let target_present = presents.get(frame.checked_add(1)?)?;
    if origin_token == 0 || base_copy == 0 || rendered_present.origin_token != origin_token || rendered_present.base_copy != base_copy
        || rendered.publication_serial != rendered_submission.serial || target.publication_serial != target_submission.serial
        || rendered_present.origin_token != rendered_submission.origin_token || target_present.origin_token != target_submission.origin_token
        || target_submission.origin_token <= rendered_submission.origin_token || target_submission.fence <= rendered_submission.fence
        || target_submission.submitted_tick <= rendered_submission.submitted_tick
        || rendered.provider != target.provider || rendered.stream != target.stream || rendered.dispatch.checked_add(1) != Some(target.dispatch)
        || rendered.capture_tick == 0 || rendered.tick >= target.capture_tick || target.tick < target.capture_tick
        || target.tick > latch || target_submission.submitted_tick > latch { return None; }
    Some(WarpPhysicalPair { rendered, target, rendered_submission, target_submission, rendered_present, target_present,
        rendered_claim: rendered_claim.clone(), target_claim: target_claim.clone() })
}

pub(crate) fn invalidate_warp_dispatch() {
    if warp_dispatch_receipts_enabled() {
        WARP_DISPATCH_NOTES.lock().unwrap_or_else(|e| e.into_inner()).invalidate();
    }
}

pub fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut r = [[0.0f32; 4]; 4];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..4).map(|k| f64::from(a[i][k]) * f64::from(b[k][j])).sum::<f64>() as f32;
        }
    }
    r
}

fn transpose(m: &Mat) -> Mat {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}

/// The inverse (Gauss-Jordan with pivoting, in double precision); `None` for a singular matrix.
pub fn invert(m: &Mat) -> Option<Mat> {
    let mut a = [[0.0f64; 8]; 4];
    for i in 0..4 {
        for j in 0..4 {
            a[i][j] = f64::from(m[i][j]);
        }
        a[i][4 + i] = 1.0;
    }
    for c in 0..4 {
        let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-12 || !a[p][c].is_finite() {
            return None;
        }
        a.swap(c, p);
        let d = a[c][c];
        a[c].iter_mut().for_each(|v| *v /= d);
        for r in 0..4 {
            if r != c {
                let f = a[r][c];
                let pivot = a[c];
                a[r].iter_mut().zip(pivot).for_each(|(v, s)| *v -= f * s);
            }
        }
    }
    Some(std::array::from_fn(|i| std::array::from_fn(|j| a[i][4 + j] as f32)))
}

fn close(a: f32, b: f32, rel: f32) -> bool {
    (a - b).abs() <= rel * a.abs().max(b.abs()).max(1e-3)
}

pub(crate) fn same(a: &Mat, b: &Mat) -> bool {
    a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() <= 1e-4 * x.abs().max(y.abs()).max(1.0))
}

/// Whether `m` is the projection `want` (made from the dispatch's numbers), apart from jitter: the scales,
/// the depth terms and the divide by depth.
fn is_projection(m: &Mat, want: &Mat) -> bool {
    close(m[0][0], want[0][0], 0.01)
        && close(m[1][1], want[1][1], 0.01)
        && close(m[2][2], want[2][2], 0.02)
        && close(m[3][2], want[3][2], 0.02)
        && (m[2][3] - 1.0).abs() < 0.01
        && m[3][3].abs() < 1e-3
        && m[0][1].abs() < 1e-3
        && m[1][0].abs() < 1e-3
        && m[0][3].abs() < 1e-3
        && m[1][3].abs() < 1e-3
}

/// Whether `v` is a rigid transform of a point as a row: three orthonormal axes in the rows, the
/// translation in the last, nothing in the last column.
fn is_view(v: &Mat) -> bool {
    let dot = |a: usize, b: usize| (0..3).map(|k| v[a][k] * v[b][k]).sum::<f32>();
    (0..3).all(|i| (dot(i, i) - 1.0).abs() < 2e-3 && v[i][3].abs() < 1e-3 && (0..i).all(|j| dot(i, j).abs() < 2e-3))
        && (v[3][3] - 1.0).abs() < 1e-3
        && v[3].iter().all(|t| t.is_finite())
}

/// The window's 4x4 blocks (a block every 16 bytes: the arrays are of 16-byte rows), by byte offset.
fn blocks(window: &[u8]) -> impl Iterator<Item = (usize, Mat)> + '_ {
    (0..window.len().saturating_sub(63)).step_by(16).filter_map(move |at| {
        let f = |i: usize| f32::from_le_bytes(window[at + 4 * i..at + 4 * i + 4].try_into().unwrap());
        let m: Mat = std::array::from_fn(|r| std::array::from_fn(|c| f(4 * r + c)));
        (m.iter().flatten().all(|v| v.is_finite() && v.abs() < 1e7) && m.iter().flatten().any(|&v| v != 0.0)).then_some((at, m))
    })
}

/// Read the window with one matrix row of lookbehind. A window beginning at
/// the second projection row otherwise cannot contain a complete projection.
/// The extra row is optional; if it is unreadable, the certified window still
/// works. Slot offsets remain relative to that window for the history tracker.
#[derive(Debug, PartialEq)]
pub enum Matches {
    Verified(Views),
    Candidates(Vec<(usize, Mat)>),
}

pub(crate) struct DispatchEvidence {
    pub image_base: usize,
    pub dispatch: u64,
    pub presents: u64,
    pub flags: u32,
    pub tls_index: Option<u32>,
    pub parameters: [f32; 3],
    pub reset: bool,
}

pub(crate) fn read_views(address: usize, len: usize, want: &Mat, varying_history_projection: bool, evidence: Option<&DispatchEvidence>, mut read: impl FnMut(usize, &mut [u8]) -> bool) -> Option<Matches> {
    const ROW: usize = std::mem::size_of::<[f32; 4]>();
    let mut window = vec![0; len.checked_add(ROW)?];
    if address.checked_sub(ROW).is_some_and(|start| read(start, &mut window)) {
        let verified = title_views(&window, want, varying_history_projection);
        if varying_history_projection { verified_evidence(&window, want, verified, evidence, address - ROW); }
        if let Some(verified) = verified { return Some(Matches::Verified(verified)); }
        let found = views(&window[ROW..], want);
        if !found.is_empty() { return Some(Matches::Candidates(found)); }
        let found: Vec<_> = views(&window, want).into_iter().filter_map(|(at, v)| at.checked_sub(ROW).map(|at| (at, v))).collect();
        if found.is_empty() { missing_evidence(&window, -(ROW as i32), want, evidence, address - ROW); }
        return Some(Matches::Candidates(found));
    }
    if varying_history_projection { verified_evidence(&[], want, None, evidence, address); }
    window.truncate(len);
    read(address, &mut window).then(|| {
        let found = views(&window, want);
        if found.is_empty() { missing_evidence(&window, 0, want, evidence, address); }
        Matches::Candidates(found)
    })
}

/// Captured 2026-12-09: P is RH, ordinary depth, whereas the SDK projection
/// is LH, reversed depth. For row vectors, V_lh = V_rh * diag(1,1,-1,1).
/// With P_lh_rev the clip coordinates become (x,y,w-z,w) of V_rh*P_rh.
/// Recover x/y/z from the independent x/y/w VP columns, not from z-w:
/// the latter loses precision at the observed world translations (~6700).
fn title_view(vp: &Mat, p: &Mat) -> Option<Mat> {
    let v: Mat = std::array::from_fn(|r| [vp[r][0] / p[0][0], vp[r][1] / p[1][1], vp[r][3], if r == 3 { 1.0 } else { 0.0 }]);
    if !is_view(&v) { return None; }
    for r in 0..4 {
        let z = -f64::from(v[r][2]) * f64::from(p[2][2]);
        let d = f64::from(v[r][3]) * f64::from(p[3][2]);
        let tolerance = 4.0 * f64::from(f32::EPSILON) * (z.abs() + d.abs()).max(1.0);
        if (f64::from(vp[r][2]) - (z + d)).abs() > tolerance { return None; }
    }
    Some(v)
}

/// The historical rotation-only VP retains its own projection, not this
/// dispatch's projection. For an orthonormal rotation the lengths of its
/// first two columns are exactly the positive horizontal and vertical scales.
/// Keep the certified depth convention and aspect; both independent copies
/// must still decode to the same rotation. No previous-frame guess is needed.
fn historical_projection(rotation_vp: &Mat, p: &Mat) -> Option<Mat> {
    let scale = |c: usize| (0..3).map(|r| f64::from(rotation_vp[r][c]).powi(2)).sum::<f64>().sqrt() as f32;
    let (x, y) = (scale(0), scale(1));
    if !(x.is_finite() && y.is_finite() && x > 0.0 && y > 0.0 && close(x / y, p[0][0] / p[1][1], 1e-4)) {
        return None;
    }
    if !rotation_vp[3].iter().zip(p[3]).all(|(a, b)| close(*a, b, 1e-4)) { return None; }
    let mut previous_p = *p;
    previous_p[0][0] = x;
    previous_p[1][1] = y;
    Some(previous_p)
}

/// Layout relative to the complete projection, verified against all eight
/// capture samples and the updater: current VP, rotation-only duplicate,
/// two previous VP slots, and the old/new toggle words. Each update stores
/// the old global VP and old toggle in its selected slot before flipping the
/// global toggle. Accept only the unique matching previous slot.
fn title_views(window: &[u8], want: &Mat, varying_history_projection: bool) -> Option<Views> {
    let mat = |at: usize| blocks(window.get(at..at + 64)?).next().map(|(_, m)| m);
    let p = mat(0)?;
    let expected = [[want[0][0], 0.0, 0.0, 0.0], [0.0, want[1][1], 0.0, 0.0], [0.0, 0.0, want[2][2] - 1.0, -1.0], [0.0, 0.0, -want[3][2], 0.0]];
    if !(want[3][2] > 0.0 && want[2][2] <= 0.0 && same(&p, &expected)) { return None; }
    let current = title_view(&mat(0x80)?, &p)?;
    // Independently stored RH rotation, and the translation-free VP duplicate.
    let rotation = mat(0x40)?;
    let mut expected_rotation = current;
    expected_rotation[3] = IDENTITY[3];
    let mut rh_rotation = expected_rotation;
    for row in &mut rh_rotation { row[2] = -row[2]; }
    if !same(&rotation, &rh_rotation) || !same(&title_view(&mat(0xc0)?, &p)?, &expected_rotation) { return None; }
    let word = |at: usize| Some(u32::from_le_bytes(window.get(at..at + 4)?.try_into().ok()?));
    let toggle = word(0x358)?;
    let flags = [word(0x350)?, word(0x354)?];
    if toggle > 1 || flags.iter().any(|&f| f > 1) || flags[0] == flags[1] { return None; }
    let slot = flags.iter().position(|&f| f == 1 - toggle)?;
    let previous_vp = mat(0x100 + 64 * slot)?;
    let rotation_vp = mat(0x200 + 64 * slot)?;
    // The updater copies both old VPs before replacing them. XeFG receives
    // one view/projection per frame and keeps its own historical projection;
    // callers using clip_matrices still require one shared projection.
    let decode_previous = |previous_p: &Mat| {
        let previous = title_view(&previous_vp, previous_p)?;
        let mut previous_rotation = previous;
        previous_rotation[3] = IDENTITY[3];
        same(&title_view(&rotation_vp, previous_p)?, &previous_rotation).then_some(previous)
    };
    // A small zoom can pass the rigidity test even when decoded using the
    // wrong scale, yet fail the stricter frame-to-frame view comparison.
    // Always use the historical copy's own scale for XeFG. Keep the original
    // shared-projection contract for the clip-matrix consumer.
    let previous = if varying_history_projection {
        decode_previous(&historical_projection(&rotation_vp, &p)?)?
    } else {
        decode_previous(&p)?
    };
    Some(Views { current, previous, told_apart: true })
}

/// VICTORY_FG_CAMERA_EVIDENCE=1: sample up to sixteen windows per failure
/// class (at most 1 KiB each), four immediately and then spaced apart to
/// cover settled gameplay as well as the first transition.
/// The evidence is for the local run log only; it cannot change a match.
fn evidence_enabled() -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_FG_CAMERA_EVIDENCE").is_some_and(|v| v == "1"))
}

fn missing_evidence(window: &[u8], relative_start: i32, want: &Mat, evidence: Option<&DispatchEvidence>, address: usize) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static EVENTS: AtomicU32 = AtomicU32::new(0);
    if !evidence_enabled() { return; }
    let Ok(event) = EVENTS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < 4 + 32 * 12).then_some(n + 1)) else { return };
    let Some(sample) = evidence_sample(event) else { return; };
    let rows = evidence_rows(window);
    tracing::warn!(sample, relative_start, window_bytes = window.len(), expected_projection = ?want, ?rows, "FG camera evidence: unmatched matrix rows (16 bytes per row)");
    if let Some(evidence) = evidence { record_evidence(evidence, "unmatched", sample, address, window); }
}

/// Separately sample verified windows whose historical view differs from the
/// last verified dispatch. This is diagnostic only: dispatches need not be
/// consecutive presents, and matching is not changed. Drop across misses.
fn verified_evidence(window: &[u8], want: &Mat, verified: Option<Views>, evidence: Option<&DispatchEvidence>, address: usize) {
    static STATE: Mutex<(u32, Option<Mat>)> = Mutex::new((0, None));
    if !evidence_enabled() { return; }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.0 >= 4 + 32 * 12 { return; }
    let last = std::mem::replace(&mut state.1, verified.map(|v| v.current));
    let (Some(last), Some(v)) = (last, verified) else { return; };
    if same(&last, &v.previous) { return; }
    let event = state.0;
    state.0 += 1;
    drop(state);
    let Some(sample) = evidence_sample(event) else { return; };
    let rows = evidence_rows(window);
    tracing::warn!(sample, relative_start = -16, window_bytes = window.len(), expected_projection = ?want, last_dispatch_view = ?last, current = ?v.current, previous = ?v.previous, ?rows, "FG camera evidence: verified dispatch history differs from last verified dispatch");
    if let Some(evidence) = evidence { record_evidence(evidence, "discontinuous", sample, address, window); }
}

fn evidence_sample(event: u32) -> Option<u32> {
    if event < 4 { Some(event) }
    else if event < 4 + 32 * 12 && (event - 4 + 1).is_multiple_of(32) { Some(4 + (event - 4) / 32) }
    else { None }
}

// Optional local-only certificate: all addresses and instruction signatures
// are outside the repo. The certified dispatch route is enabled only with
// this certificate and independently matching projection, jitter and geometry.
struct RecordFacts {
    range: (usize, usize),
    selectors: usize,
    records: usize,
    stride: usize,
    offsets: [usize; 4],
    origin: usize,
    tls_flags_offset: usize,
    selector_mask: u32,
}

fn image_address(range: (usize, usize), rva: usize, len: usize) -> Option<usize> {
    let at = range.0.checked_add(rva)?;
    (len != 0 && at.checked_add(len)? <= range.1).then_some(at)
}

fn trace_read<const N: usize>(at: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    crate::cores::read_title_bytes(at as *const u8, &mut bytes).then_some(bytes)
}

fn trace_range(base: usize) -> Option<(usize, usize)> {
    let dos = trace_read::<64>(base)?;
    if &dos[..2] != b"MZ" { return None; }
    let off = u32::from_le_bytes(dos[60..64].try_into().ok()?) as usize;
    if !(64..=1 << 20).contains(&off) { return None; }
    let nt = trace_read::<84>(base.checked_add(off)?)?;
    if &nt[..4] != b"PE\0\0" || u16::from_le_bytes(nt[24..26].try_into().ok()?) != 0x20b
        || u16::from_le_bytes(nt[20..22].try_into().ok()?) < 60 { return None; }
    let size = u32::from_le_bytes(nt[80..84].try_into().ok()?) as usize;
    if size < off + nt.len() { return None; }
    Some((base, base.checked_add(size)?))
}

fn record_facts(base: usize) -> Option<RecordFacts> {
    let range = trace_range(base)?;
    let bytes = victory_core::title::file("xess-camera-trace.txt")?;
    let mut fields = std::str::from_utf8(&bytes).ok()?.split_whitespace();
    if fields.next()? != "1" { return None; }
    let next = |fields: &mut std::str::SplitWhitespace<'_>| usize::from_str_radix(fields.next()?, 16).ok();
    let selectors = image_address(range, next(&mut fields)?, 8)?;
    let records_rva = next(&mut fields)?;
    let stride = next(&mut fields)?;
    if !(128..=4096).contains(&stride) { return None; }
    // Both indices must be in the existing two-view history array. Out of
    // range observations are logged, not dereferenced as camera records.
    let records = image_address(range, records_rva, stride.checked_mul(2)?)?;
    let offsets = [next(&mut fields)?, next(&mut fields)?, next(&mut fields)?, next(&mut fields)?];
    for (offset, len) in offsets.into_iter().zip([64, 64, 16, 12]) {
        if offset.checked_add(len)? > stride { return None; }
    }
    let origin = image_address(range, next(&mut fields)?, 16)?;
    let tls_flags_offset = next(&mut fields)?;
    if tls_flags_offset >= 0x10000 { return None; }
    let selector_mask = u32::try_from(next(&mut fields)?).ok()?;
    if selector_mask == 0 { return None; }
    // Require the updater selector/record/position and postfx selector/record
    // sites to match the local disassembly. Reject incomplete certificates.
    for _ in 0..8 {
        let rva = next(&mut fields)?;
        let signature = victory_core::title::hex(fields.next()?)?;
        if !(7..=32).contains(&signature.len()) { return None; }
        let at = image_address(range, rva, signature.len())?;
        let mut actual = [0; 32];
        if !crate::cores::read_title_bytes(at as *const u8, &mut actual[..signature.len()]) || actual[..signature.len()] != signature { return None; }
    }
    if fields.next().is_some() { return None; }
    Some(RecordFacts { range, selectors, records, stride, offsets, origin, tls_flags_offset, selector_mask })
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn title_tls_flags(index: u32, offset: usize) -> Option<u32> {
    if index >= 4096 { return None; }
    let array: usize;
    // SAFETY: Windows x64 TEB.ThreadLocalStoragePointer on this thread;
    // the loader supplies the title's actual redirected static TLS index.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 { return None; }
    let block = usize::from_le_bytes(trace_read::<8>(array.checked_add((index as usize).checked_mul(8)?)?)?);
    if block == 0 { return None; }
    Some(u32::from_le_bytes(trace_read::<4>(block.checked_add(offset)?)?))
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
fn title_tls_flags(_: u32, _: usize) -> Option<u32> { None }

fn selected_record(flags: u32, mask: u32, selectors: [i32; 2]) -> i32 {
    selectors[usize::from(flags & mask != 0)]
}

fn cached_record_facts(base: usize) -> Option<&'static RecordFacts> {
    use std::sync::OnceLock;
    static FACTS: OnceLock<Option<RecordFacts>> = OnceLock::new();
    FACTS.get_or_init(|| record_facts(base)).as_ref().filter(|f| f.range.0 == base)
}

fn record_selectors(facts: &RecordFacts) -> Option<[i32; 2]> {
    trace_read::<8>(facts.selectors).map(|b| [i32::from_le_bytes(b[..4].try_into().unwrap()), i32::from_le_bytes(b[4..].try_into().unwrap())])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawRecord {
    view: [u8; 64],
    projection: [u8; 64],
    position: [u8; 16],
    parameters: [u8; 12],
}

fn read_record(facts: &RecordFacts, index: i32) -> Option<RawRecord> {
    if !(0..2).contains(&index) { return None; }
    let at = facts.records.checked_add((index as usize).checked_mul(facts.stride)?)?;
    let [v, p, pos, params] = facts.offsets.map(|offset| at + offset);
    Some(RawRecord { view: trace_read(v)?, projection: trace_read(p)?, position: trace_read(pos)?, parameters: trace_read(params)? })
}

fn floats<const N: usize>(bytes: &[u8]) -> [f32; N] {
    std::array::from_fn(|i| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
}

/// The dispatch's independent near/far/FOV and jitter must identify the
/// selected camera record. The latter is the projection's two RH clip-offset
/// terms converted into render pixels (Y inverted from NDC to screen).
/// Only float arithmetic roundoff is allowed for these scalar comparisons.
fn scalar_match(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 4.0 * f32::EPSILON * a.abs().max(b.abs()).max(1.0)
}

fn verified_record_pose(raw: &RawRecord, want: &Mat, parameters: [f32; 3], jitter: [f32; 2], render: [u32; 2], window: &[u8]) -> Option<(Mat, Mat, Mat)> {
    if render.contains(&0) || !(want[3][2] > 0.0 && want[2][2] <= 0.0) { return None; }
    let rh = blocks(&raw.view).next()?.1;
    let mut p = blocks(&raw.projection).next()?.1;
    let [near, far, fov_degrees] = floats::<3>(&raw.parameters);
    let [a, b, fov] = parameters;
    if !parameters.iter().all(|v| v.is_finite()) || !(near > 0.0 && far > near && scalar_match(a.min(b), near) && scalar_match(a.max(b), far)
        && scalar_match(fov, fov_degrees.to_radians())) { return None; }
    let predicted_jitter = [-p[2][0] * render[0] as f32 * 0.5, p[2][1] * render[1] as f32 * 0.5];
    if !predicted_jitter.into_iter().zip(jitter).all(|(a, b)| scalar_match(a, b) && b.abs() <= 0.5) { return None; }
    p[2][0] = 0.0;
    p[2][1] = 0.0;
    let expected = [[want[0][0], 0.0, 0.0, 0.0], [0.0, want[1][1], 0.0, 0.0], [0.0, 0.0, want[2][2] - 1.0, -1.0], [0.0, 0.0, -want[3][2], 0.0]];
    if !same(&p, &expected) || !is_view(&rh) { return None; }
    // The independently stored world position must transform to the origin.
    // Bound cancellation by the rounding error of the four products and sum,
    // not by an arbitrary positional/rotational threshold.
    let position = floats::<4>(&raw.position);
    if position[3] != 1.0 || !position.iter().all(|v| v.is_finite()) { return None; }
    for c in 0..4 {
        let terms = std::array::from_fn::<_, 4, _>(|i| f64::from(position[i]) * f64::from(rh[i][c]));
        let expected = if c == 3 { 1.0 } else { 0.0 };
        let magnitude = terms.iter().map(|v| v.abs()).sum::<f64>().max(1.0);
        if (terms.iter().sum::<f64>() - expected).abs() > 8.0 * f64::from(f32::EPSILON) * magnitude { return None; }
    }
    // Live evidence and the title's updater establish that R*P (without
    // jitter) is the global full VP or its latest copied history. Verify
    // against both full and rotation-only copies, never against a stale slot.
    let word = |at: usize| Some(u32::from_le_bytes(window.get(at..at + 4)?.try_into().ok()?));
    let mat = |at: usize| blocks(window.get(at..at + 64)?).next().map(|(_, m)| m);
    let toggle = word(0x358)?;
    let flags = [word(0x350)?, word(0x354)?];
    if toggle > 1 || flags.iter().any(|&f| f > 1) || flags[0] == flags[1] { return None; }
    let latest = flags.iter().position(|&f| f == 1 - toggle)?;
    let vp = mul(&rh, &p);
    let mut rotation = rh;
    rotation[3] = IDENTITY[3];
    let rotation_vp = mul(&rotation, &p);
    let matches = |full: usize, rot: usize| mat(full).zip(mat(rot)).is_some_and(|(a, b)| same(&vp, &a) && same(&rotation_vp, &b));
    if !(matches(0x80, 0xc0) || matches(0x100 + 64 * latest, 0x200 + 64 * latest)) { return None; }
    let mut lh = rh;
    for row in &mut lh { row[2] = -row[2]; }
    Some((rh, p, lh))
}

fn verified_record_view(raw: &RawRecord, want: &Mat, parameters: [f32; 3], jitter: [f32; 2], render: [u32; 2], window: &[u8]) -> Option<Mat> {
    verified_record_pose(raw, want, parameters, jitter, render, window).map(|(_, _, lh)| lh)
}

/// VICTORY_XESS_DISPATCH_CAMERA=1 opts into the certified dispatch route.
/// The exact record is read twice, together with the selectors, thread-local
/// selection flags and the independently stored VP window. A concurrent
/// update or ambiguous observation fails closed; no history is synthesized.
pub(crate) fn certified_dispatch_view(context: &DispatchEvidence, want: &Mat, jitter: [f32; 2], render: [u32; 2], address: usize, len: usize) -> Option<Mat> {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("VICTORY_XESS_DISPATCH_CAMERA").is_some_and(|v| v == "1")) { return None; }
    verify_dispatch_with_facts(cached_record_facts(context.image_base)?, context, want, jitter, render, address, len)
}

/// VICTORY_SLFG_DISPATCH_CAMERA=1 uses the same certified record for DLSS-G.
pub(crate) fn has_certified_dispatch_facts(image_base: usize) -> bool {
    cached_record_facts(image_base).is_some()
}

pub(crate) fn sl_certified_dispatch_view(context: &DispatchEvidence, want: &Mat, jitter: [f32; 2], render: [u32; 2], address: usize, len: usize) -> Option<Mat> {
    verify_dispatch_with_facts(cached_record_facts(context.image_base)?, context, want, jitter, render, address, len)
}

pub(crate) fn verified_dispatch_view(context: &DispatchEvidence, want: &Mat, jitter: [f32; 2], render: [u32; 2], address: usize, len: usize) -> Option<Mat> {
    // An early diagnostic refusal must not initialize the renderer's cache.
    static FACTS: std::sync::OnceLock<Option<RecordFacts>> = std::sync::OnceLock::new();
    let facts = FACTS.get_or_init(|| record_facts(context.image_base)).as_ref().filter(|f| f.range.0 == context.image_base)?;
    verify_dispatch_with_facts(facts, context, want, jitter, render, address, len)
}

fn verify_dispatch_with_facts(facts: &RecordFacts, context: &DispatchEvidence, want: &Mat, jitter: [f32; 2], render: [u32; 2], address: usize, len: usize) -> Option<Mat> {
    let (record, window, _) = read_dispatch_record(facts, context, address, len, false)?;
    verified_record_view(&record, want, context.parameters, jitter, render, &window)
}

fn read_dispatch_record(facts: &RecordFacts, context: &DispatchEvidence, address: usize, len: usize, postfx_only: bool) -> Option<(RawRecord, Vec<u8>, Option<[u8; 16]>)> {
    let tls = context.tls_index?;
    let selectors = record_selectors(facts)?;
    let flags = title_tls_flags(tls, facts.tls_flags_offset)?;
    if postfx_only && flags & facts.selector_mask == 0 { return None; }
    let index = selected_record(flags, facts.selector_mask, selectors);
    let start = address.checked_sub(16)?;
    let bytes = len.checked_add(16)?;
    if start < facts.range.0 || start.checked_add(bytes)? > facts.range.1 || !(0x35c..=0x4010).contains(&bytes) { return None; }
    let read_window = || {
        let mut window = vec![0; bytes];
        crate::cores::read_title_bytes(start as *const u8, &mut window).then_some(window)
    };
    let origin = if postfx_only { Some(trace_read::<16>(facts.origin)?) } else { None };
    let record = read_record(facts, index)?;
    let window = read_window()?;
    let repeated = read_record(facts, index)?;
    if record != repeated || window != read_window()? || selectors != record_selectors(facts)? || flags != title_tls_flags(tls, facts.tls_flags_offset)? { return None; }
    if let Some(origin) = origin
        && (origin != trace_read::<16>(facts.origin)? || !floats::<4>(&origin).iter().all(|v| v.is_finite())) { return None; }
    Some((record, window, origin))
}

/// Capture the exact postFX observation without using any FG setting or
/// history fallback. The caller still owns the HLE publication reservation.
#[allow(clippy::too_many_arguments)] // one observation's own facts
pub(crate) fn capture_warp_dispatch(provider: WarpDispatchProvider, stream: u64, context: &DispatchEvidence,
    want: &Mat, jitter: [f32; 2], render: [u32; 2], output: [u32; 2], address: usize, len: usize, candidate: u64) -> Option<WarpDispatchPose> {
    if stream == 0 || context.dispatch == 0 || context.reset || render.contains(&0) || output.contains(&0) || candidate == 0 { return None; }
    let facts = cached_record_facts(context.image_base)?;
    let (raw, window, origin) = read_dispatch_record(facts, context, address, len, true)?;
    let (rh_view, rh_projection, lh_view) = verified_record_pose(&raw, want, context.parameters, jitter, render, &window)?;
    // Convert the verified raw RH ordinary-depth projection to LH reversed
    // depth by exact clip convention conversion (x,y,w-z,w), not by a
    // guessed FOV or fallback projection. Preserve both conventions.
    let mut lh_reversed_projection = rh_projection;
    lh_reversed_projection[2][2] += 1.0;
    lh_reversed_projection[2][3] = -rh_projection[2][3];
    lh_reversed_projection[3][2] = -rh_projection[3][2];
    if !same(&lh_reversed_projection, want) || invert(&lh_reversed_projection).is_none() { return None; }
    Some(WarpDispatchPose { provider, stream, dispatch: context.dispatch, candidate_present: candidate,
        publication_serial: 0, capture_tick: warp_dispatch_tick(), tick: 0, render, output, rh_view, rh_projection, lh_view, lh_reversed_projection, origin: origin? })
}

// VICTORY_CAMERA_MOTION_DIAG=1: independent, bounded observation of the
// certified dispatch camera around the actual input-history publication.
// No matrices, addresses or certificate contents are emitted by this path.
use std::time::{Duration, Instant};
static MOTION_ACK: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub(crate) fn motion_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CAMERA_MOTION_DIAG").is_some_and(|v| v == "1"))
}

pub(crate) fn motion_ack() {
    if motion_enabled() { let _ = MOTION_ACK.set(Instant::now()); }
}

#[derive(Clone, Copy)]
struct MotionSample {
    at: Instant,
    stream: u64,
    dispatch: u64,
    presents: u64,
    reset_epoch: u64,
    view: Mat,
}

impl MotionSample {
    fn precedes(&self, other: &Self) -> bool {
        self.at < other.at && self.stream == other.stream && self.dispatch < other.dispatch && self.presents < other.presents && self.reset_epoch == other.reset_epoch
    }
}

// Frobenius distance of the rotation matrices: 8*sin(angle/2)^2.
// Both views have the same handedness; translation and projection jitter
// are deliberately excluded. Reject non-rigid or reflected-relative inputs.
fn rotation_degrees(a: &Mat, b: &Mat) -> Option<f64> {
    if !is_view(a) || !is_view(b) { return None; }
    let det = |v: &Mat| {
        let [x, y, z] = [v[0].map(f64::from), v[1].map(f64::from), v[2].map(f64::from)];
        x[0] * (y[1] * z[2] - y[2] * z[1]) - x[1] * (y[0] * z[2] - y[2] * z[0]) + x[2] * (y[0] * z[1] - y[1] * z[0])
    };
    if det(a) * det(b) <= 0.0 { return None; }
    let squared = (0..3).flat_map(|r| (0..3).map(move |c| (f64::from(a[r][c]) - f64::from(b[r][c])).powi(2))).sum::<f64>();
    Some(2.0 * (squared / 8.0).clamp(0.0, 1.0).sqrt().asin().to_degrees())
}

// Unlike orientation, this measures the actual rigid view's world-space
// camera-center displacement. A camera orbit may also translate its center:
// never call this player locomotion without separate scene/landmark evidence.
fn translation_distance(a: &Mat, b: &Mat) -> Option<f64> {
    rotation_degrees(a, b)?; // same rigid/handedness validation
    let (pa, ..) = pose(a)?;
    let (pb, ..) = pose(b)?;
    let distance = pa.into_iter().zip(pb).map(|(a, b)| (f64::from(a) - f64::from(b)).powi(2)).sum::<f64>().sqrt();
    distance.is_finite().then_some(distance)
}

#[derive(Default)]
struct MotionState {
    pre: Option<MotionSample>,
    last: Option<MotionSample>,
    next: Option<Instant>,
    pre_attempts: u16,
    post_attempts: u8,
}

impl MotionState {
    fn before(&mut self, sample: Option<MotionSample>) { self.pre = sample; }

    fn after(&mut self, sample: MotionSample, ack: Instant) -> (Option<f64>, Option<f64>) {
        if sample.at <= ack { return (None, None); }
        let baseline = self.pre.filter(|p| p.at < ack && ack.duration_since(p.at) <= Duration::from_secs(2) && p.precedes(&sample));
        let from_pre = baseline.and_then(|p| rotation_degrees(&p.view, &sample.view));
        let adjacent = self.last.filter(|p| p.precedes(&sample)).and_then(|p| rotation_degrees(&p.view, &sample.view));
        self.last = Some(sample);
        (from_pre, adjacent)
    }
}

pub(crate) fn observe_motion(stream: u64, context: &DispatchEvidence, read: impl FnOnce() -> Option<Mat>) {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    static STATE: Mutex<MotionState> = Mutex::new(MotionState { pre: None, last: None, next: None, pre_attempts: 0, post_attempts: 0 });
    static RESET_EPOCH: AtomicU64 = AtomicU64::new(0);
    if !motion_enabled() { return; }
    // A reset must invalidate samples even when another thread is sampling.
    if context.reset { RESET_EPOCH.fetch_add(1, SeqCst); return; }
    let Ok(mut state) = STATE.try_lock() else { return };
    let now = Instant::now();
    let ack = MOTION_ACK.get().copied();
    if ack.is_some_and(|a| a >= now) { return; }
    if state.next.is_some_and(|next| now < next) { return; }
    static MOVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let movement = *MOVE.get_or_init(|| std::env::var_os("VICTORY_CAPTURE_MOVE_DIAG").is_some_and(|v| v == "1"));
    let post_limit = if movement { 20 } else { 8 };
    if (ack.is_none() && state.pre_attempts >= 200) || (ack.is_some() && state.post_attempts >= post_limit) { return; }
    state.next = Some(now + Duration::from_secs(1));
    if ack.is_none() { state.pre_attempts += 1; } else { state.post_attempts += 1; }
    let reset_epoch = RESET_EPOCH.load(SeqCst);
    let sample = read().filter(|_| RESET_EPOCH.load(SeqCst) == reset_epoch).map(|view| MotionSample { at: now, stream, dispatch: context.dispatch, presents: context.presents, reset_epoch, view });
    // A read straddling publication cannot be classified as pre or post.
    if ack != MOTION_ACK.get().copied() { state.pre = None; return; }
    let Some(ack) = ack else { state.before(sample); return };
    let elapsed_ms = now.saturating_duration_since(ack).as_millis() as u64;
    let Some(sample) = sample else {
        state.last = None;
        tracing::info!(sample = state.post_attempts, elapsed_ms, "camera motion diagnostic: no certified dispatch observation");
        return;
    };
    let pre_age_ms = state.pre.filter(|p| p.at < ack).map(|p| ack.duration_since(p.at).as_millis() as u64);
    let pre_dispatch = state.pre.map(|p| p.dispatch);
    let pre_presents = state.pre.map(|p| p.presents);
    if movement {
        let baseline = state.pre.filter(|p| p.at < ack && ack.duration_since(p.at) <= Duration::from_secs(2) && p.precedes(&sample));
        let from_pre_distance = baseline.and_then(|p| translation_distance(&p.view, &sample.view));
        let adjacent_distance = state.last.filter(|p| p.precedes(&sample)).and_then(|p| translation_distance(&p.view, &sample.view));
        tracing::info!(sample = state.post_attempts, elapsed_ms, stream, reset_epoch,
            dispatch = sample.dispatch, presents = sample.presents, ?from_pre_distance, ?adjacent_distance,
            "capture movement diagnostic certified camera displacement (title units, not player position)");
    }
    let (from_pre_deg, adjacent_deg) = state.after(sample, ack);
    tracing::info!(sample = state.post_attempts, elapsed_ms, ?pre_age_ms, ?pre_dispatch, ?pre_presents, dispatch = sample.dispatch, presents = sample.presents, ?from_pre_deg, ?adjacent_deg, "camera motion diagnostic: certified orientation (observed motion only, not causal control)");
}

fn record_evidence(context: &DispatchEvidence, reason: &str, sample: u32, address: usize, window: &[u8]) {
    let Some(facts) = cached_record_facts(context.image_base) else {
        tracing::warn!(reason, sample, "FG camera record evidence unavailable: local certificate absent or invalid");
        return;
    };
    let selectors = || record_selectors(facts);
    let Some(before) = selectors() else { return; };
    let flags_before = context.tls_index.and_then(|i| title_tls_flags(i, facts.tls_flags_offset));
    let selected = flags_before.map(|flags| selected_record(flags, facts.selector_mask, before));
    let record = |index: i32| {
        let raw = read_record(facts, index)?;
        Some((index, evidence_rows(&raw.view), evidence_rows(&raw.projection), evidence_rows(&raw.position), floats::<3>(&raw.parameters)))
    };
    let updater_record = record(before[0]);
    let postfx_record = record(before[1]);
    let origin = trace_read::<16>(facts.origin).map(|b| evidence_rows(&b));
    let after = selectors();
    let flags_after = context.tls_index.and_then(|i| title_tls_flags(i, facts.tls_flags_offset));
    let mut repeated = vec![0; window.len()];
    let same_window = !window.is_empty() && address >= facts.range.0
        && address.checked_add(window.len()).is_some_and(|end| end <= facts.range.1)
        && crate::cores::read_title_bytes(address as *const u8, &mut repeated) && repeated == window;
    tracing::warn!(reason, sample, dispatch = context.dispatch, presents = context.presents, dispatch_flags = context.flags,
        dispatch_parameters = ?context.parameters, dispatch_reset = context.reset, selectors_before = ?before, selectors_after = ?after, ?flags_before, ?flags_after, ?selected, same_window,
        ?updater_record, ?postfx_record, ?origin, "FG camera record evidence: sampled selector candidates (not an atomic snapshot)");
}

fn evidence_rows(window: &[u8]) -> Vec<[f32; 4]> {
    window.chunks_exact(16).take(64).map(|row| {
        std::array::from_fn(|i| f32::from_le_bytes(row[4 * i..4 * i + 4].try_into().unwrap()))
    }).collect()
}

/// The views in `window` that go with the projection `want`: (byte offset of the view-projection, view).
/// Empty when no block is that projection.
pub fn views(window: &[u8], want: &Mat) -> Vec<(usize, Mat)> {
    for transposed in [false, true] {
        let read = |m: Mat| if transposed { transpose(&m) } else { m };
        let Some(p) = blocks(window).map(|(at, m)| (at, read(m))).find(|(_, m)| is_projection(m, want)) else { continue };
        let Some(p_inv) = invert(&p.1) else { continue };
        let found: Vec<_> = blocks(window)
            .map(|(at, m)| (at, read(m)))
            .filter(|(at, m)| *at != p.0 && !same(m, &p.1))
            .map(|(at, m)| (at, mul(&m, &p_inv)))
            .filter(|(_, v)| is_view(v) && !same(v, &IDENTITY))
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// This frame's view and the last frame's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Views {
    pub current: Mat,
    pub previous: Mat,
    /// Whether the two slots were told apart (otherwise they are the same view: the camera has not moved
    /// since the slots were seen, or this is the first frame).
    pub told_apart: bool,
}

/// What was seen last frame and which slot is which.
#[derive(Default)]
pub struct Tracker {
    last: Vec<(usize, Mat)>,
    roles: Option<(usize, usize)>,
    /// Frames in a row in which a slot changed against the last frame and no pair of slots was told
    /// apart (the camera moves, but which slot is the last frame's was not learned).
    untold: u32,
}

impl Tracker {
    /// The views of this frame from the views `found` in the window.
    pub fn resolve(&mut self, found: &[(usize, Mat)]) -> Option<Views> {
        let at = |list: &[(usize, Mat)], slot: usize| list.iter().find(|(a, _)| *a == slot).map(|(_, m)| *m);
        if let Some((cur, prev)) = self.roles {
            // The slot that is "previous" now must hold what the "current" one held a frame ago, or the
            // same (a camera that stands still); if not, what was learned does not hold.
            let held = match (at(found, cur), at(found, prev)) {
                (Some(c), Some(p)) if self.last.is_empty() || at(&self.last, cur).is_some_and(|l| same(&p, &l) || same(&p, &c)) => Some((c, p)),
                _ => None,
            };
            if let Some((current, previous)) = held {
                self.last = found.to_vec();
                return Some(Views { current, previous, told_apart: true });
            }
            self.roles = None;
        }
        // Learn: a slot that now holds what another held a frame ago, while that other changed.
        for (i, mi) in found {
            for (j, mj) in &self.last {
                if i != j && same(mi, mj) && at(found, *j).is_some_and(|now| !same(&now, mj)) {
                    self.roles = Some((*j, *i));
                }
            }
        }
        let moved = self.last.iter().any(|(a, old)| at(found, *a).is_some_and(|now| !same(&now, old)));
        self.untold = if self.roles.is_none() && moved { self.untold + 1 } else { 0 };
        let first = found.first().map(|(_, m)| *m);
        let views = match self.roles {
            Some((cur, prev)) => at(found, cur).zip(at(found, prev)).map(|(current, previous)| Views { current, previous, told_apart: true }),
            None => first.map(|m| Views { current: m, previous: m, told_apart: false }),
        };
        self.last = found.to_vec();
        views
    }

    /// The last frame has no connection to this one (a cut, a load): what was seen is let go.
    pub fn forget(&mut self) {
        self.last.clear();
        self.untold = 0;
    }

    /// Frames in a row in which the views moved and the last frame's slot was not learned.
    pub fn untold_frames(&self) -> u32 {
        self.untold
    }
}

pub static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);

/// `clipToPrevClip` and `prevClipToClip` of `Views`, for the projection `p` (and its inverse `p_inv`) that
/// is the one `sl::Constants` carries, without jitter: a point of this clip space goes back to the world by
/// the inverse of the current view and the projection, then to the last frame's clip space.
pub fn clip_matrices(v: &Views, p: &Mat, p_inv: &Mat) -> Option<(Mat, Mat)> {
    let (vc_inv, vp_inv) = (invert(&v.current)?, invert(&v.previous)?);
    let to_prev = mul(&mul(p_inv, &mul(&vc_inv, &v.previous)), p);
    let from_prev = mul(&mul(p_inv, &mul(&vp_inv, &v.current)), p);
    Some((to_prev, from_prev))
}

/// The camera's world position and axes (right, up, forward) from the current view.
pub fn pose(view: &Mat) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    let w = invert(view)?;
    let row = |i: usize| [w[i][0], w[i][1], w[i][2]];
    Some((row(3), row(0), row(1), row(2)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_late_cpu_input_does_not_require_next_gpu_work_or_a_future_present() {
        use std::sync::{Arc, atomic::Ordering::Release};
        let mut notes = WarpDispatchNotes::default();
        let a = warp_dispatch_pose(30, 20, 100);
        let b = warp_dispatch_pose(31, 21, 120);
        let source = Arc::new(WarpRecordingClaim::new(a.publication_serial));
        source.admit(800);
        source.admitted_tick.store(101, Release);
        *source.execution.lock().unwrap() = WarpExecution { output_copy: 9, fence: 10, submitted_tick: 105, signalled: true };
        let target = Arc::new(WarpRecordingClaim::new(b.publication_serial));
        target.admit(801);
        target.admitted_tick.store(122, Release);
        notes.previous = Some(a);
        notes.latest = Some(b);
        notes.previous_claim = Some(source);
        notes.latest_claim = Some(target.clone());
        let mut presents = WarpTitlePresents::default();
        presents.note(WarpTitlePresent { frame: 90, origin_token: 800, base_copy: 17 });
        assert!(physical_pair(&notes, &presents, 90, 800, 17, 130).is_none());
        let input = late_input(&notes, &presents, 90, 800, 17, 801, 130).unwrap();
        assert_eq!(input.target_admission.origin_token, 801);
        assert!(input.target_present.is_none());
        assert!(target.receipt().is_none());
        assert!(matches!(late_input(&notes, &presents, 90, 800, 17, 800, 130), Err(WarpLateReject::WrongNextOrigin)));
        assert!(matches!(late_input(&notes, &presents, 90, 800, 17, 801, 121), Err(WarpLateReject::WrongClockOrder)));
        presents.note(WarpTitlePresent { frame: 91, origin_token: 802, base_copy: 18 });
        assert!(matches!(late_input(&notes, &presents, 90, 800, 17, 802, 130), Err(WarpLateReject::WrongNextPresent)));
        target.poison();
        assert!(matches!(late_input(&notes, &presents, 90, 800, 17, 802, 130), Err(WarpLateReject::NextTitleAdmissionUnavailable)));
    }

    #[test]
    fn warp_admission_rejects_duplicate_tokens_across_distinct_recordings() {
        use std::sync::Arc;
        let mut order = WarpAdmissionOrder::default();
        let a = Arc::new(WarpRecordingClaim::new(1));
        let b = Arc::new(WarpRecordingClaim::new(2));
        let c = Arc::new(WarpRecordingClaim::new(3));
        order.admit(&a, 100);
        order.admit(&b, 101);
        assert!(a.admission().is_some() && b.admission().is_some());
        order.admit(&c, 100);
        assert!(a.admission().is_none() && b.admission().is_none() && c.admission().is_none());
        let d = Arc::new(WarpRecordingClaim::new(4));
        order.admit(&d, 102);
        assert_eq!(d.admission().unwrap().origin_token, 102);
    }

    #[test]
    fn warp_claim_requires_exact_admission_recording_execute_and_normal_signal() {
        let claim = WarpRecordingClaim::new(7);
        claim.recorded(7, 19);
        assert!(claim.receipt().is_none());
        claim.admit(100);
        claim.executed(23);
        assert!(claim.receipt().is_none());
        claim.signalled(23, true);
        let receipt = claim.receipt().unwrap();
        assert_eq!((receipt.serial, receipt.origin_token, receipt.output_copy, receipt.fence), (7, 100, 19, 23));
        claim.admit(100); // same-token re-submission is still ambiguous
        assert!(claim.receipt().is_none());
        for (token, serial, success) in [(0, 7, true), (100, 8, true), (100, 7, false)] {
            let bad = WarpRecordingClaim::new(7);
            bad.admit(token);
            bad.recorded(serial, 19);
            bad.executed(23);
            bad.signalled(23, success);
            assert!(bad.receipt().is_none());
        }
        let early = WarpRecordingClaim::new(7);
        early.recorded(7, 19);
        early.executed(23);
        early.admit(100);
        early.signalled(23, true);
        assert!(early.receipt().is_none());
    }

    #[test]
    fn warp_physical_pair_joins_actual_tokens_not_the_candidate_present_number() {
        use std::sync::Arc;
        let mut notes = WarpDispatchNotes::default();
        let a = warp_dispatch_pose(30, 20, 100);
        let b = warp_dispatch_pose(31, 21, 120);
        let make = |serial, origin, fence, tick| {
            let c = Arc::new(WarpRecordingClaim::new(serial));
            c.admit(origin);
            *c.execution.lock().unwrap() = WarpExecution { output_copy: 9, fence, submitted_tick: tick, signalled: true };
            c
        };
        notes.previous = Some(a);
        notes.latest = Some(b);
        notes.previous_claim = Some(make(a.publication_serial, 800, 10, 105));
        notes.latest_claim = Some(make(b.publication_serial, 801, 11, 125));
        let mut presents = WarpTitlePresents::default();
        // Actual presents need not use the provisional camera ordinal.
        presents.note(WarpTitlePresent { frame: 90, origin_token: 800, base_copy: 17 });
        assert!(physical_pair(&notes, &presents, 90, 800, 17, 130).is_none());
        presents.note(WarpTitlePresent { frame: 91, origin_token: 801, base_copy: 18 });
        let p = physical_pair(&notes, &presents, 90, 800, 17, 130).unwrap();
        assert_eq!(p.rendered_submission.output_copy, 9); // allocation identity is not content proof
        assert!(physical_pair(&notes, &presents, 90, 801, 17, 130).is_none());
        assert!(physical_pair(&notes, &presents, 90, 800, 18, 130).is_none());
        assert!(physical_pair(&notes, &presents, 90, 800, 17, 124).is_none());
        notes.latest_claim.as_ref().unwrap().poison();
        assert!(physical_pair(&notes, &presents, 90, 800, 17, 130).is_none());
        presents.note(WarpTitlePresent { frame: 92, origin_token: 801, base_copy: 18 });
        assert!(presents.get(90).is_none());
    }

    fn warp_dispatch_pose(frame: u64, dispatch: u64, tick: u64) -> WarpDispatchPose {
        WarpDispatchPose { provider: WarpDispatchProvider::NativeNgx, stream: 1, dispatch,
            candidate_present: frame, publication_serial: dispatch, capture_tick: tick - 1, tick, render: [1280, 720], output: [2560, 1440],
            rh_view: IDENTITY, rh_projection: IDENTITY, lh_view: IDENTITY, lh_reversed_projection: IDENTITY, origin: [0; 16] }
    }

    #[test]
    fn warp_dispatch_publication_never_returns_an_unfinished_duplicate_or_stale_pair() {
        let mut notes = WarpDispatchNotes::default();
        let a = warp_dispatch_pose(30, 20, 100);
        let b = warp_dispatch_pose(31, 21, 120);
        let serial = notes.begin(30).unwrap();
        notes.finish(30, serial, Some(a));
        assert!(notes.pair(30).is_none());
        let serial = notes.begin(31).unwrap();
        assert!(notes.pair(30).is_none());
        notes.finish(31, serial, Some(b));
        assert_eq!(notes.pair(30), Some((a, b)));
        assert!(notes.pair(31).is_none());
        assert!(notes.begin(31).is_none());
        notes.finish(31, serial, Some(b)); // out-of-order completion cannot resurrect it
        assert!(notes.pair(30).is_none());
        let serial = notes.begin(32).unwrap();
        notes.finish(32, serial, None); // cut, missing camera, or refused HLE call
        let serial = notes.begin(33).unwrap();
        notes.finish(33, serial, Some(warp_dispatch_pose(33, 23, 150)));
        assert!(notes.pair(32).is_none());
        let serial = notes.begin(35).unwrap(); // missing frame 34
        notes.finish(35, serial, Some(warp_dispatch_pose(35, 25, 170)));
        assert!(notes.pair(33).is_none());
        assert!(notes.pair(34).is_none());
    }

    #[test]
    fn warp_dispatch_adjacency_requires_independent_exact_bindings() {
        let a = warp_dispatch_pose(30, 20, 100);
        let b = warp_dispatch_pose(31, 21, 120);
        let identity = WarpCameraIdentity { stream: 1, camera: 2, world_epoch: 3, continuity_epoch: 4, clock_epoch: 5 };
        let source = WarpDispatchBinding { provider: a.provider, stream: 1, dispatch: 20, present: 30, publication_serial: 20, origin_token: 1000, identity };
        let target = WarpDispatchBinding { dispatch: 21, present: 31, publication_serial: 21, origin_token: 1002, ..source };
        let check = |b: WarpDispatchPose, target: WarpDispatchBinding, latch| a.adjacent(b, source, target, latch, 30, 10);
        assert!(check(b, target, 125));
        assert!(!check(b, target, 119));
        assert!(!check(b, target, 131));
        assert!(!check(b, WarpDispatchBinding { origin_token: 0, ..target }, 125));
        assert!(!check(b, WarpDispatchBinding { publication_serial: 20, ..target }, 125));
        assert!(!check(b, WarpDispatchBinding { origin_token: 1000, ..target }, 125));
        assert!(!check(b, WarpDispatchBinding { present: 32, ..target }, 125));
        assert!(!check(b, WarpDispatchBinding { identity: WarpCameraIdentity { continuity_epoch: 9, ..identity }, ..target }, 125));
        assert!(!check(WarpDispatchPose { origin: [1; 16], ..b }, target, 125));
        assert!(!check(WarpDispatchPose { capture_tick: 100, ..b }, target, 125));
        assert!(!check(WarpDispatchPose { render: [1920, 1080], ..b }, target, 125));
        assert!(!check(WarpDispatchPose { dispatch: 22, ..b }, WarpDispatchBinding { dispatch: 22, ..target }, 125));
    }

    fn warp_stamps() -> (WarpRenderedStamp, WarpCameraStamp) {
        let identity = WarpCameraIdentity { stream: 1, camera: 2, world_epoch: 3, continuity_epoch: 4, clock_epoch: 5 };
        let rendered = WarpRenderedStamp {
            camera: WarpCameraStamp { identity, generation: 10, tick: 100 },
            dispatch: 20, dispatch_tick: 110, present: 30,
        };
        (rendered, WarpCameraStamp { identity, generation: 11, tick: 120 })
    }

    #[test]
    fn warp_rejects_unknown_or_different_camera_incarnations() {
        let (rendered, target) = warp_stamps();
        let gate = WarpTemporalGate::default();
        let check = |target| gate.check(rendered, target, (20, 30), 125, 30, 10);
        assert_eq!(check(target), Ok(()));
        let mut other = target;
        other.identity.camera = 0;
        assert_eq!(check(other), Err(WarpTemporalReject::UnknownIdentity));
        for identity in [
            WarpCameraIdentity { stream: 9, ..target.identity },
            WarpCameraIdentity { camera: 9, ..target.identity },
            WarpCameraIdentity { world_epoch: 9, ..target.identity },
            WarpCameraIdentity { continuity_epoch: 9, ..target.identity },
            WarpCameraIdentity { clock_epoch: 9, ..target.identity },
        ] {
            assert_eq!(check(WarpCameraStamp { identity, ..target }), Err(WarpTemporalReject::DifferentIdentity));
        }
        assert_eq!(check(WarpCameraStamp { generation: 0, ..target }), Err(WarpTemporalReject::UnknownIdentity));
    }

    #[test]
    fn warp_requires_later_publication_before_latch_and_explicit_age_budgets() {
        let (rendered, target) = warp_stamps();
        let gate = WarpTemporalGate::default();
        let check = |target, latch| gate.check(rendered, target, (20, 30), latch, 30, 10);
        assert_eq!(check(WarpCameraStamp { generation: 10, ..target }, 125), Err(WarpTemporalReject::NonAdvancingProducer));
        assert_eq!(check(WarpCameraStamp { tick: 110, ..target }, 125), Err(WarpTemporalReject::BadClockOrder));
        assert_eq!(check(target, 119), Err(WarpTemporalReject::BadClockOrder));
        assert_eq!(check(target, 120), Ok(()));
        assert_eq!(check(target, 130), Ok(()));
        assert_eq!(check(target, 131), Err(WarpTemporalReject::StaleRendered));
        assert_eq!(gate.check(rendered, target, (20, 30), 131, 40, 10), Err(WarpTemporalReject::StaleTarget));
        assert_eq!(gate.check(rendered, target, (20, 30), 125, 0, 10), Err(WarpTemporalReject::StaleRendered));
        assert_eq!(gate.check(rendered, target, (20, 30), 125, 30, 0), Err(WarpTemporalReject::StaleTarget));
        assert_eq!(gate.check(rendered, target, (20, 31), 125, 30, 10), Err(WarpTemporalReject::WrongRenderedFrame));
        assert_eq!(gate.check(rendered, target, (21, 30), 125, 30, 10), Err(WarpTemporalReject::WrongRenderedFrame));
    }

    #[test]
    fn warp_watermark_advances_only_on_committed_admission() {
        let (rendered, target) = warp_stamps();
        let mut gate = WarpTemporalGate::default();
        for _ in 0..2 {
            assert_eq!(gate.check(rendered, target, (20, 30), 125, 30, 10), Ok(()));
        }
        assert_eq!(gate.commit(rendered, target, (20, 31), 125, 30, 10), Err(WarpTemporalReject::WrongRenderedFrame));
        assert_eq!(gate.commit(rendered, target, (20, 30), 125, 30, 10), Ok(()));
        assert_eq!(gate.check(rendered, target, (20, 30), 125, 30, 10), Err(WarpTemporalReject::RepeatedPresent));
        let next = WarpRenderedStamp { dispatch: 21, dispatch_tick: 115, present: 31, ..rendered };
        assert_eq!(gate.check(next, target, (21, 31), 125, 30, 10), Err(WarpTemporalReject::NonAdvancingProducer));
        let later = WarpCameraStamp { generation: 12, tick: 121, ..target };
        assert_eq!(gate.check(next, later, (21, 31), 125, 30, 10), Ok(()));
        // A rejected candidate never consumes the later valid publication.
        assert_eq!(gate.check(WarpRenderedStamp { dispatch: 20, ..next }, later, (20, 31), 125, 30, 10), Err(WarpTemporalReject::RegressedRendered));
        assert_eq!(gate.commit(next, later, (21, 31), 125, 30, 10), Ok(()));
    }

    #[test]
    fn evidence_is_bounded_and_spaced() {
        let samples: Vec<_> = (0..10000).filter_map(evidence_sample).collect();
        assert_eq!(samples, (0..16).collect::<Vec<_>>());
        assert_eq!(evidence_sample(4), None);
        assert_eq!(evidence_sample(35), Some(4));
        assert_eq!(selected_record(0, 0b1010, [7, 9]), 7);
        assert_eq!(selected_record(2, 0b1010, [7, 9]), 9);
        assert_eq!(selected_record(4, 0b1010, [7, 9]), 7);
        assert_eq!(selected_record(8, 0b1010, [7, 9]), 9);
    }

    fn rotation_y(a: f32, t: [f32; 3]) -> Mat {
        let (s, c) = a.sin_cos();
        [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [t[0], t[1], t[2], 1.0]]
    }

    #[test]
    fn camera_motion_ignores_translation_and_rejects_nonrigid_views() {
        assert_eq!(rotation_degrees(&IDENTITY, &rotation_y(0.0, [10.0, -20.0, 30.0])), Some(0.0));
        let ninety = rotation_y(std::f32::consts::FRAC_PI_2, [100.0, 0.0, 0.0]);
        assert!((rotation_degrees(&IDENTITY, &ninety).unwrap() - 90.0).abs() < 0.001);
        let mut reflected = IDENTITY;
        reflected[2][2] = -1.0;
        assert_eq!(rotation_degrees(&IDENTITY, &reflected), None);
        let mut invalid = IDENTITY;
        invalid[0][0] = f32::NAN;
        assert_eq!(rotation_degrees(&IDENTITY, &invalid), None);
    }

    #[test]
    fn camera_displacement_is_not_rotation_or_invalid_pose() {
        assert_eq!(translation_distance(&IDENTITY, &rotation_y(0.5, [0.0; 3])), Some(0.0));
        assert!((translation_distance(&IDENTITY, &rotation_y(0.0, [3.0, 4.0, 0.0])).unwrap() - 5.0).abs() < 0.001);
        let mut invalid = IDENTITY;
        invalid[0][0] = f32::NAN;
        assert_eq!(translation_distance(&IDENTITY, &invalid), None);
    }

    #[test]
    fn camera_motion_requires_recent_pre_ack_same_stream_order_and_reset_epoch() {
        let at = Instant::now();
        let ack = at + Duration::from_secs(1);
        let pre = MotionSample { at, stream: 1, dispatch: 10, presents: 8, reset_epoch: 0, view: IDENTITY };
        let post = MotionSample { at: ack + Duration::from_secs(1), dispatch: 12, presents: 10, view: rotation_y(0.5, [0.0; 3]), ..pre };
        let mut state = MotionState::default();
        state.before(Some(pre));
        let (angle, adjacent) = state.after(post, ack);
        assert!((angle.unwrap() - 0.5f64.to_degrees()).abs() < 0.001);
        assert_eq!(adjacent, None);
        let next = MotionSample { at: post.at + Duration::from_secs(1), dispatch: 13, presents: 11, view: rotation_y(1.0, [0.0; 3]), ..post };
        assert!(state.after(next, ack).1.is_some());
        for refused in [MotionSample { stream: 2, ..post }, MotionSample { dispatch: 10, ..post }, MotionSample { presents: 8, ..post }, MotionSample { reset_epoch: 1, ..post }] {
            assert_eq!(state.after(refused, ack).0, None);
        }
        assert_eq!(state.after(next, at + Duration::from_secs(3)).0, None);
        assert_eq!(state.after(MotionSample { at: ack, ..post }, ack), (None, None));
        state.before(None);
        assert_eq!(state.after(next, ack).0, None);
    }

    fn put(window: &mut [u8], at: usize, m: &Mat, transposed: bool) {
        let m = if transposed { transpose(m) } else { *m };
        for (i, v) in m.iter().flatten().enumerate() {
            window[at + 4 * i..at + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    #[test]
    fn exact_dispatch_record_accepts_latest_not_stale_and_rejects_wrong_jitter() {
        let fov = 0.8f32;
        let render = [1280, 720];
        let (want, _) = crate::fg::projection(fov, 16.0 / 9.0, 0.2, 12000.0, true, false);
        let p = [[want[0][0], 0.0, 0.0, 0.0], [0.0, want[1][1], 0.0, 0.0], [0.0, 0.0, want[2][2] - 1.0, -1.0], [0.0, 0.0, -want[3][2], 0.0]];
        let current = rotation_y(0.2, [100.0, 500.0, 8000.0]);
        let mut rh = current;
        for row in &mut rh { row[2] = -row[2]; }
        let mut rotation = rh;
        rotation[3] = IDENTITY[3];
        let mut jittered = p;
        let jitter = [0.25, -0.375];
        jittered[2][0] = -2.0 * jitter[0] / render[0] as f32;
        jittered[2][1] = 2.0 * jitter[1] / render[1] as f32;
        let mut raw = RawRecord { view: [0; 64], projection: [0; 64], position: [0; 16], parameters: [0; 12] };
        put(&mut raw.view, 0, &rh, false);
        put(&mut raw.projection, 0, &jittered, false);
        for (i, value) in invert(&rh).unwrap()[3].into_iter().enumerate() { raw.position[4*i..4*i+4].copy_from_slice(&value.to_le_bytes()); }
        for (i, value) in [0.2, 12000.0, fov.to_degrees()].into_iter().enumerate() { raw.parameters[4*i..4*i+4].copy_from_slice(&value.to_le_bytes()); }
        let params = [12000.0, 0.2, fov];
        let mut window = vec![0; 0x360];
        window[0x350..0x354].copy_from_slice(&1u32.to_le_bytes());
        // The dispatched view is the latest historical VP, not the newer global.
        put(&mut window, 0x100, &mul(&rh, &p), false);
        put(&mut window, 0x200, &mul(&rotation, &p), false);
        assert_eq!(verified_record_view(&raw, &want, params, jitter, render, &window), Some(current));
        assert!(verified_record_view(&raw, &want, params, [0.3, jitter[1]], render, &window).is_none());
        assert!(verified_record_view(&raw, &want, [11000.0, 0.2, fov], jitter, render, &window).is_none());
        let mut bad = raw;
        bad.position[..4].copy_from_slice(&0f32.to_le_bytes());
        assert!(verified_record_view(&bad, &want, params, jitter, render, &window).is_none());
        // Identical matrices in the other (older) slot do not qualify.
        window[0x358..0x35c].copy_from_slice(&1u32.to_le_bytes());
        assert!(verified_record_view(&raw, &want, params, jitter, render, &window).is_none());
        // The same record also qualifies when the updater's global is current.
        put(&mut window, 0x80, &mul(&rh, &p), false);
        put(&mut window, 0xc0, &mul(&rotation, &p), false);
        assert_eq!(verified_record_view(&raw, &want, params, jitter, render, &window), Some(current));
    }

    fn window(transposed: bool, now: &Mat, before: &Mat, p: &Mat, cur_at: usize, prev_at: usize) -> Vec<u8> {
        let mut w = vec![0u8; 0x300];
        // other things of the window: a few floats that are not matrices
        for (i, b) in w.iter_mut().enumerate() {
            *b = (i * 7 % 13) as u8;
        }
        put(&mut w, 0x40, p, transposed);
        put(&mut w, cur_at, &mul(now, p), transposed);
        put(&mut w, prev_at, &mul(before, p), transposed);
        w
    }

    #[test]
    fn the_views_are_found_whichever_way_the_title_stores_its_matrices() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let (a, b) = (rotation_y(0.30, [1.0, 2.0, 3.0]), rotation_y(0.28, [1.0, 2.0, 2.9]));
        for transposed in [false, true] {
            let w = window(transposed, &a, &b, &p, 0x100, 0x180);
            let found = views(&w, &p);
            assert!(found.iter().any(|(at, v)| *at == 0x100 && same(v, &a)), "{found:?}");
            assert!(found.iter().any(|(at, v)| *at == 0x180 && same(v, &b)));
        }
    }

    #[test]
    fn a_window_without_the_projection_gives_no_views() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let (other, _) = crate::fg::projection(0.5, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let w = window(false, &rotation_y(0.3, [0.0; 3]), &rotation_y(0.2, [0.0; 3]), &other, 0x100, 0x180);
        assert!(views(&w, &p).is_empty());
    }

    #[test]
    fn a_window_beginning_at_the_second_projection_row_can_recover_the_views() {
        let (p, _) = crate::fg::projection(0.65, 16.0 / 9.0, 12000.0, 0.2, true, false);
        let (a, b) = (rotation_y(0.30, [1.0, 2.0, 3.0]), rotation_y(0.28, [1.0, 2.0, 2.9]));
        for transposed in [false, true] {
            let mut w = vec![0; 0x360];
            put(&mut w, 0, &p, transposed);
            put(&mut w, 0x80, &mul(&a, &p), transposed);
            put(&mut w, 0x100, &mul(&b, &p), transposed);
            assert!(views(&w[16..], &p).is_empty());
            let Matches::Candidates(found) = read_views(0x1010, w.len() - 16, &p, false, None, |address, bytes| {
                assert_eq!((address, bytes.len()), (0x1000, w.len()));
                bytes.copy_from_slice(&w);
                true
            }).unwrap() else { panic!("expected generic candidates") };
            assert!(found.iter().any(|(at, v)| *at == 0x70 && same(v, &a)), "{found:?}");
            assert!(found.iter().any(|(at, v)| *at == 0xf0 && same(v, &b)));
        }
    }

    #[test]
    fn an_unreadable_lookbehind_does_not_discard_a_readable_window() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let a = rotation_y(0.3, [1.0, 2.0, 3.0]);
        let w = window(false, &a, &a, &p, 0x100, 0x180);
        let found = read_views(0x1010, w.len(), &p, false, None, |address, bytes| {
            if address == 0x1000 { return false; }
            assert_eq!((address, bytes.len()), (0x1010, w.len()));
            bytes.copy_from_slice(&w);
            true
        });
        assert_eq!(found, Some(Matches::Candidates(views(&w, &p))));
        assert!(read_views(0x1010, w.len(), &p, false, None, |_, _| false).is_none());
    }

    #[test]
    fn camera_evidence_preserves_row_order_and_bounds_the_dump() {
        let mut w = vec![0u8; 16 * 70 + 3];
        for (i, row) in w.chunks_exact_mut(16).enumerate() {
            for (j, f) in row.chunks_exact_mut(4).enumerate() {
                f.copy_from_slice(&((i * 4 + j) as f32).to_le_bytes());
            }
        }
        let rows = evidence_rows(&w);
        assert_eq!(rows.len(), 64);
        assert_eq!(rows[0], [0.0, 1.0, 2.0, 3.0]);
        assert_eq!(rows[63], [252.0, 253.0, 254.0, 255.0]);
        assert_eq!(evidence_rows(&w[..17]).len(), 1);
    }

    #[test]
    fn synthetic_rh_normal_depth_vp_converts_to_reversed_lh_with_exact_history() {
        let (want, _) = crate::fg::projection(0.6, 16.0 / 9.0, 0.2, 12000.0, true, false);
        let p = [[want[0][0], 0.0, 0.0, 0.0], [0.0, want[1][1], 0.0, 0.0], [0.0, 0.0, want[2][2] - 1.0, -1.0], [0.0, 0.0, -want[3][2], 0.0]];
        // Synthetic rotations and large translations stress cancellation in z-w.
        let old = rotation_y(0.4, [-256.0, 384.0, 8192.0]);
        let now = rotation_y(0.41, [-255.5, 383.75, 8191.5]);
        let rh = |mut v: Mat| { for row in &mut v { row[2] = -row[2]; } v };
        let (a, b) = (mul(&rh(old), &p), mul(&rh(now), &p));
        let mut r = rh(now);
        r[3] = IDENTITY[3];
        let rotation_only = |mut m: Mat| { m[3] = p[3]; m };
        for toggle in [0u32, 1] {
            let mut w = vec![0; 0x360];
            put(&mut w, 0, &p, false);
            put(&mut w, 0x40, &r, false);
            put(&mut w, 0x80, &b, false);
            put(&mut w, 0xc0, &rotation_only(b), false);
            let slot = toggle as usize;
            put(&mut w, 0x100 + 64 * slot, &a, false);
            put(&mut w, 0x200 + 64 * slot, &rotation_only(a), false);
            w[0x350..0x354].copy_from_slice(&1u32.to_le_bytes());
            w[0x354..0x358].copy_from_slice(&0u32.to_le_bytes());
            w[0x358..0x35c].copy_from_slice(&toggle.to_le_bytes());
            let Some(Matches::Verified(v)) = read_views(0x1010, w.len() - 16, &want, false, None, |_, buf| { buf.copy_from_slice(&w); true }) else { panic!("synthetic layout not recognized") };
            assert!(v.told_apart);
            assert_eq!(v.current[3][2], b[3][3]);
            assert_eq!(v.previous[3][2], a[3][3]);
            assert!(same(&v.previous, &old) && same(&v.current, &now));
            assert!((v.current[3][0] - b[3][0] / p[0][0]).abs() < 1e-4);
            // Reversed SDK clip is (x,y,w-z,w) in every matrix row.
            let sdk_vp = mul(&v.current, &want);
            for i in 0..4 {
                for j in [0, 1, 3] { assert!((sdk_vp[i][j] - b[i][j]).abs() < 0.001); }
                assert!((sdk_vp[i][2] - (b[i][3] - b[i][2])).abs() < 0.001);
            }
            // Unknown toggle or corrupt redundant VP depth must fail closed.
            w[0x358..0x35c].copy_from_slice(&2u32.to_le_bytes());
            assert!(title_views(&w, &want, true).is_none());
            w[0x358..0x35c].copy_from_slice(&toggle.to_le_bytes());
            let mut corrupt = b;
            corrupt[0][2] += 0.01;
            put(&mut w, 0x80, &corrupt, false);
            assert!(title_views(&w, &want, true).is_none());
        }
    }

    #[test]
    fn zoom_uses_the_previous_projection_only_for_its_own_view() {
        let (want, _) = crate::fg::projection(0.75, 16.0 / 9.0, 0.15, 1e4, true, false);
        let (old, _) = crate::fg::projection(0.50, 16.0 / 9.0, 0.15, 1e4, true, false);
        let rh_projection = |p: Mat| [[p[0][0], 0.0, 0.0, 0.0], [0.0, p[1][1], 0.0, 0.0], [0.0, 0.0, p[2][2] - 1.0, -1.0], [0.0, 0.0, -p[3][2], 0.0]];
        let (p, previous_p) = (rh_projection(want), rh_projection(old));
        let (current, previous) = (rotation_y(0.3, [100.0, 250.0, 600.0]), rotation_y(0.2, [99.0, 249.0, 590.0]));
        let rh = |mut m: Mat| { for row in &mut m { row[2] = -row[2]; } m };
        let rotation = |mut m: Mat| { m[3] = IDENTITY[3]; rh(m) };
        let mut w = vec![0; 0x360];
        put(&mut w, 0, &p, false);
        put(&mut w, 0x40, &rotation(current), false);
        put(&mut w, 0x80, &mul(&rh(current), &p), false);
        put(&mut w, 0xc0, &mul(&rotation(current), &p), false);
        put(&mut w, 0x100, &mul(&rh(previous), &previous_p), false);
        put(&mut w, 0x200, &mul(&rotation(previous), &previous_p), false);
        w[0x350..0x354].copy_from_slice(&1u32.to_le_bytes());
        assert!(title_views(&w, &want, false).is_none());
        let v = title_views(&w, &want, true).expect("both historical copies must agree despite zoom");
        assert!(v.told_apart && same(&v.current, &current) && same(&v.previous, &previous));
        // An unrelated rotation-only matrix must not authorize the history.
        put(&mut w, 0x200, &mul(&rotation(current), &previous_p), false);
        assert!(title_views(&w, &want, true).is_none());

        // A subtle zoom can pass the old rigidity check but produce a view
        // that is measurably scaled compared with the true prior view.
        let (subtle, _) = crate::fg::projection(0.7504, 16.0 / 9.0, 0.15, 1e4, true, false);
        let subtle_p = rh_projection(subtle);
        put(&mut w, 0x100, &mul(&rh(previous), &subtle_p), false);
        put(&mut w, 0x200, &mul(&rotation(previous), &subtle_p), false);
        let legacy = title_views(&w, &want, false).expect("small zoom passes rigidity");
        assert!(!same(&legacy.previous, &previous));
        let v = title_views(&w, &want, true).expect("history must use its own scale even for small zoom");
        assert!(same(&v.current, &current) && same(&v.previous, &previous));
    }

    #[test]
    fn current_and_previous_are_told_apart_by_time_and_the_matrices_follow() {
        let (p, p_inv) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let cams: Vec<Mat> = (0..5).map(|i| rotation_y(0.1 * i as f32, [0.0, 0.0, 0.2 * i as f32])).collect();
        let mut tracker = Tracker::default();
        let mut last = None;
        for t in 1..cams.len() {
            // the slot at 0x100 holds this frame's view-projection, the one at 0x180 the last frame's
            let w = window(false, &cams[t], &cams[t - 1], &p, 0x100, 0x180);
            last = tracker.resolve(&views(&w, &p));
        }
        let v = last.unwrap();
        assert!(v.told_apart);
        assert!(same(&v.current, &cams[4]) && same(&v.previous, &cams[3]));
        // a point seen by both frames: its clip position this frame maps to its clip position before
        let (to_prev, from_prev) = clip_matrices(&v, &p, &p_inv).unwrap();
        let world = [0.5f32, -0.2, 6.0, 1.0];
        let clip = |view: &Mat| -> [f32; 4] {
            let m = mul(view, &p);
            std::array::from_fn(|j| (0..4).map(|k| world[k] * m[k][j]).sum())
        };
        let (now, before) = (clip(&cams[4]), clip(&cams[3]));
        let mapped: [f32; 4] = std::array::from_fn(|j| (0..4).map(|k| now[k] * to_prev[k][j]).sum());
        for j in 0..4 {
            assert!((mapped[j] - before[j]).abs() < 1e-3 * before[j].abs().max(1.0), "{mapped:?} {before:?}");
        }
        assert!(same(&mul(&to_prev, &from_prev), &IDENTITY));
    }

    /// The layout the title's camera update writes (read from its code: the global matrix at +0x70 is
    /// rewritten by each view's update, after its old value was copied to the per-view slot at
    /// +0xf0 + 64 a view, and the new one to +0x170 + 64 a view): the slot learned is a copy of the
    /// global one a frame ago, whatever the number of views updated in a frame.
    #[test]
    fn the_title_layout_of_a_global_matrix_and_per_view_copies_of_its_old_value_is_told_apart() {
        let (p, p_inv) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        for count in [1usize, 2] {
            let mut w = vec![0u8; 0x350];
            put(&mut w, 0x300, &p, false);
            let mut global = IDENTITY;
            let mut tracker = Tracker::default();
            let mut last = None;
            for t in 0..6 {
                for v in 0..count {
                    // the update of view v: old global to the view's slot, then the new global
                    put(&mut w, 0xf0 + 64 * v, &global, false);
                    global = mul(&rotation_y(0.1 * t as f32 + 0.01 * v as f32, [0.0, 0.0, 0.2 * t as f32]), &p);
                    put(&mut w, 0x70, &global, false);
                    put(&mut w, 0x170 + 64 * v, &global, false);
                }
                last = tracker.resolve(&views(&w, &p));
            }
            let v = last.unwrap();
            assert!(v.told_apart, "{count} views a frame");
            assert!(!same(&v.current, &v.previous));
            let (to_prev, _) = clip_matrices(&v, &p, &p_inv).unwrap();
            assert!(!same(&to_prev, &IDENTITY));
        }
    }

    #[test]
    fn a_camera_that_stands_still_needs_no_roles() {
        let (p, _) = crate::fg::projection(0.9, 16.0 / 9.0, 0.15, 1.0e4, true, true);
        let a = rotation_y(0.3, [1.0, 2.0, 3.0]);
        let mut tracker = Tracker::default();
        let w = window(false, &a, &a, &p, 0x100, 0x180);
        let v = tracker.resolve(&views(&w, &p)).unwrap();
        assert!(!v.told_apart && same(&v.current, &v.previous));
    }
}
