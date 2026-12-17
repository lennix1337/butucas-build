//! One native presenter session, at most one physically outstanding NGX
//! recording. The caller is the authority for list execution and its signal;
//! this layer never waits, resubmits, or invents a completion.
use super::*;

static SESSION: AtomicBool = AtomicBool::new(false);
static SESSION_FAILED: AtomicBool = AtomicBool::new(false);

enum State {
    Vacant,
    Idle(Feature),
    Recorded {
        list: ID3D12GraphicsCommandList,
        recording: Recording,
    },
    Submitted {
        _list: ID3D12GraphicsCommandList,
        recording: Recording,
        fence: ID3D12Fence,
        value: u64,
    },
    Failed(String),
}

/// Exclusive native warp session. Do not create a second feature while
/// this one's commands can still run, including on resize. No GPU wait or
/// production present is performed by this API.
pub struct Session {
    ready: &'static Ready,
    state: State,
    last_frame: Option<u32>,
}

impl Session {
    fn owner_conflict() -> bool {
        crate::streamline::native_ngx_owner_conflict()
            || crate::streamline::framegen_live()
            || crate::streamline::reflex_marking()
            || crate::fg::wanted()
            || crate::xess::asked()
    }

    fn quarantine(&mut self, why: String) {
        let old = std::mem::replace(&mut self.state, State::Failed(why.clone()));
        LOST_RECORDING.store(true, Ordering::Release);
        // Preserve the list/fence as well as the NGX recording. Their actual
        // ownership is unknown and no further native session may allocate.
        tracing::error!(id = "E-GPU-LATEWARP-SESSION-QUARANTINE", %why, "latewarp session quarantined");
        std::mem::forget(old);
    }

    /// Available only following successful explicit application startup.
    /// One session at a time, not a global mutable feature cache.
    pub fn new() -> Option<Self> {
        let ready = STARTUP.get()?.as_ref().ok()?;
        if LOST_RECORDING.load(Ordering::Acquire)
            || SESSION_FAILED.load(Ordering::Acquire)
            || Self::owner_conflict()
            || SESSION
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return None;
        }
        Some(Self {
            ready,
            state: State::Vacant,
            last_frame: None,
        })
    }

    /// True if a new recording can be attempted. A physically outstanding
    /// recording is never waited for here. A failed GPU fence/SDK recording
    /// poisons the session instead of repeatedly allocating new features.
    pub fn poll(&mut self) -> Result<bool, String> {
        match &self.state {
            State::Vacant | State::Idle(_) => return Ok(true),
            State::Recorded { .. } => return Ok(false),
            State::Failed(why) => return Err(why.clone()),
            State::Submitted {
                recording,
                fence,
                value,
                ..
            } => {
                let device = &recording
                    .0
                    .as_ref()
                    .expect("live submitted recording")
                    .feature
                    .device;
                // SAFETY: live device and the exact completion fence
                // supplied by the ordered native submission caller.
                let (completed, removed) =
                    unsafe { (fence.GetCompletedValue(), device.GetDeviceRemovedReason()) };
                if removed.is_err() || completed == u64::MAX {
                    let why = "latewarp submission lost its physical completion proof".to_owned();
                    self.quarantine(why.clone());
                    return Err(why);
                }
                if completed < *value {
                    return Ok(false);
                }
            }
        }
        let State::Submitted { recording, .. } = std::mem::replace(&mut self.state, State::Vacant)
        else {
            unreachable!("submitted state was checked")
        };
        // SAFETY: exact caller-certified unique submission, physical fence
        // completed and no removed device. This is not a title fence.
        match unsafe { recording.completed() } {
            Ok(feature) => {
                self.state = State::Idle(feature);
                Ok(true)
            }
            Err(why) => {
                SESSION_FAILED.store(true, Ordering::Release);
                self.state = State::Failed(why.clone());
                Err(why)
            }
        }
    }

    /// Whether an idle feature of this extent is available now. A false
    /// result is not permission to wait for a future camera or to replay
    /// a list. Keep presenting the original scene until it becomes ready.
    pub fn ready_for(&self, size: [u32; 2]) -> bool {
        matches!(&self.state, State::Idle(feature) if feature.size == size)
    }

    /// True iff feature creation was recorded. False when an idle feature
    /// of the same size already exists. A busy session refuses creation.
    /// Once true, inspect recording_status and either submit or discard,
    /// including on a returned SDK failure.
    ///
    /// # Safety
    /// Caller owns the open direct list; no other thread may submit it
    /// until the caller has finished recording this session's work.
    pub unsafe fn record_create(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        size: [u32; 2],
    ) -> Result<bool, String> {
        if !self.poll()? {
            return Err("latewarp session is busy".into());
        }
        if Self::owner_conflict() {
            return Err("another presentation or latency owner is active".into());
        }
        if self.ready_for(size) {
            return Ok(false);
        }
        // Only an idle feature can be dropped on a resize.
        let old = std::mem::replace(&mut self.state, State::Vacant);
        drop(old);
        // SAFETY: the caller supplies the exact open native direct list.
        let recording = unsafe { self.ready.record_create(list, size) }?;
        self.state = State::Recorded {
            list: list.clone(),
            recording,
        };
        Ok(true)
    }

    /// Record one actual camera pair. Successful return means a Recording
    /// exists, not that NGX accepted it: consult recording_status before
    /// the caller uses the output or submits.
    ///
    /// # Safety
    /// Same contract as Feature::record: exact source/depth/camera lineage,
    /// states, nonaliasing backing, and immutable bytes through execution.
    /// The caller must restore its own descriptor heaps and bindings.
    pub unsafe fn record(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        input: &Inputs<'_>,
    ) -> Result<(), String> {
        // SAFETY: same recording contract.
        unsafe { self.record_mode(list, input, false) }
    }

    /// Record the independently exercised matrix-buffer route, with a real
    /// later view still required before submission. Only the verified
    /// 1440p/720p D32S8 reversed-Z format/extent and unchanged projection.
    /// This is an experimental native SDK path; qualify the Rust backend
    /// itself before enabling a production caller.
    ///
    /// # Safety
    /// Same contract as record; do not submit until latch has succeeded
    /// and recording_status is Ok. No guessed target or future queue wait.
    pub unsafe fn record_late(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        input: &Inputs<'_>,
    ) -> Result<(), String> {
        // SAFETY: same recording contract.
        unsafe { self.record_mode(list, input, true) }
    }

    unsafe fn record_mode(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        input: &Inputs<'_>,
        late: bool,
    ) -> Result<(), String> {
        if !self.poll()? {
            return Err("latewarp session is busy".into());
        }
        if Self::owner_conflict() {
            return Err("another presentation or latency owner is active".into());
        }
        let State::Idle(feature) = &mut self.state else {
            return Err("latewarp feature creation must complete first".into());
        };
        if self.last_frame.is_some_and(|last| input.frame_id <= last) {
            return Err("latewarp frame ID did not advance across feature incarnations".into());
        }
        // Refusing a mismatched input leaves the idle feature intact.
        let depth_size = feature.validate_record(list, input)?;
        if late {
            feature.prepare_late_buffer(input)?;
        }
        let State::Idle(feature) = std::mem::replace(&mut self.state, State::Vacant) else {
            unreachable!("idle state was checked")
        };
        // SAFETY: caller-certified direct-list and resource/camera contract.
        let recording = unsafe { feature.record_validated(list, input, depth_size, late) };
        self.last_frame = Some(input.frame_id);
        self.state = State::Recorded {
            list: list.clone(),
            recording,
        };
        Ok(())
    }

    /// # Safety
    /// The exact list has never been submitted, and the real target view
    /// is certified against the recorded render/unchanged projection.
    /// Must run before the caller's unique ordered queue submission.
    pub unsafe fn latch(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        target_view: Mat,
    ) -> Result<(), String> {
        let State::Recorded {
            list: expected,
            recording,
        } = &mut self.state
        else {
            return Err("latewarp has no pending latch".into());
        };
        if expected.as_raw() != list.as_raw() {
            return Err("latewarp latch does not identify its exact recording".into());
        }
        // SAFETY: caller certified this exact list has not executed.
        unsafe { recording.latch(target_view) }
    }

    /// SDK result for the exact unsubmitted recording, if present.
    pub fn recording_status(&self) -> Option<Result<(), String>> {
        match &self.state {
            State::Recorded { recording, .. } => Some(recording.status()),
            _ => None,
        }
    }

    /// Attach the physical fence receipt immediately after the one ordered
    /// ExecuteCommandLists and successful queue Signal. An invalid receipt
    /// quarantines the session instead of treating submitted work as discard.
    ///
    /// # Safety
    /// The exact recorded list was submitted once, directly before this
    /// queue's signal, with no future replay possible. The fence/value is
    /// unique to that execution and cannot be signaled early by CPU or any
    /// other queue. The caller must hold other list resources until done.
    pub unsafe fn submitted(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        fence: &ID3D12Fence,
        value: u64,
    ) -> Result<(), String> {
        let State::Recorded {
            list: expected,
            recording,
        } = &self.state
        else {
            return Err("latewarp has no unsubmitted recording".into());
        };
        let device = &recording.0.as_ref().expect("live recording").feature.device;
        if expected.as_raw() != list.as_raw()
            || value == 0
            || value == u64::MAX
            || check_device(fence, device).is_err()
        {
            let why =
                "latewarp submission receipt does not identify the recorded list/device".to_owned();
            self.quarantine(why.clone());
            return Err(why);
        }
        let State::Recorded { list, recording } = std::mem::replace(&mut self.state, State::Vacant)
        else {
            unreachable!("recorded state was checked")
        };
        self.state = State::Submitted {
            _list: list,
            recording,
            fence: fence.clone(),
            value,
        };
        Ok(())
    }

    /// Retire an exact *unsubmitted* recording. This destroys its feature;
    /// no partially recorded SDK state is reused on another list.
    ///
    /// # Safety
    /// The specified recording was never submitted and has been permanently
    /// discarded. No retained/repeated list occurrence can execute it.
    pub unsafe fn discarded(&mut self, list: &ID3D12GraphicsCommandList) -> Result<(), String> {
        let State::Recorded {
            list: expected,
            recording,
        } = &self.state
        else {
            return Err("latewarp has no discardable recording".into());
        };
        if expected.as_raw() != list.as_raw() {
            return Err("latewarp discard does not name its exact list".into());
        }
        // A missing late latch is an ordinary refusal, not an SDK failure.
        let status = recording.0.as_ref().expect("live recording").status.clone();
        let State::Recorded { recording, .. } = std::mem::replace(&mut self.state, State::Vacant)
        else {
            unreachable!("recorded state was checked")
        };
        // SAFETY: caller-certified permanent discard of this exact list.
        unsafe { recording.discarded() };
        if let Err(why) = status {
            SESSION_FAILED.store(true, Ordering::Release);
            self.state = State::Failed(why.clone());
            return Err(why);
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Try the nonblocking physical retirement once. If still outstanding
        // or never attached, Recording::drop quarantines instead of releasing.
        let _ = self.poll();
        if matches!(
            &self.state,
            State::Recorded { .. } | State::Submitted { .. }
        ) {
            self.quarantine("latewarp session dropped with unretired commands".into());
        }
        drop(std::mem::replace(&mut self.state, State::Vacant));
        SESSION.store(false, Ordering::Release);
    }
}
