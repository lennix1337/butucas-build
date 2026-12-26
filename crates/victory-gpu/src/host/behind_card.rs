//! A point of the drawing queue where the processor does something while the
//! card waits for it there: everything sent before has run, nothing sent
//! after has started. The caller does not stand: a thread of our own waits
//! for the card to get there, does the work and lets the queue go on.
//! For what must not be seen by the lists in the air and must be seen by
//! the lists after: a descriptor the card reads when it runs a list
//! ([`crate::descriptor::host::Shown`]).
//!
//! Nothing but the card's own progress stands before the work: no landing,
//! no lock of the host's. So the work may take no lock that is held while
//! somebody waits for the card, and it must end: the queue stands until it
//! does.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

use super::*;

type Task = Box<dyn FnOnce() + Send>;

struct Point {
    /// Signalled by the queue when it gets to the point.
    reached: ID3D12Fence,
    /// Signalled by the thread when the work is done; the queue waits on it.
    open: ID3D12Fence,
    /// The last value used, and the thread's work in the queue's order.
    next: Mutex<(u64, Sender<(u64, Task)>)>,
}

/// The thread's: waits for the card to get to each point, does the work and
/// opens the queue. (The queue is opened even if the work panicked: a queue
/// left shut is a card that never finishes.)
fn point(host: &Host) -> Option<&'static Point> {
    static POINT: OnceLock<Option<Point>> = OnceLock::new();
    POINT
        .get_or_init(|| {
            // SAFETY: plain creation.
            let fence = || unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) };
            let (reached, open) = (fence().ok()?, fence().ok()?);
            let (hand, work) = channel::<(u64, Task)>();
            let (there, go) = (FenceRef(reached.clone()), FenceRef(open.clone()));
            std::thread::Builder::new()
                .name("victory-behind-card".into())
                .spawn(move || {
                    let (there, go) = (there, go);
                    // The queue stands while this thread is waking.
                    // SAFETY: the pseudo handle of this thread.
                    unsafe {
                        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                    }
                    for (value, task) in work {
                        // SAFETY: our fence; without an event this waits.
                        if let Err(e) = unsafe { there.0.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default()) } {
                            // (Not there is not done: the lists in the air may
                            // still read what the work writes over.)
                            fail(format_args!("the card could not be waited for before a slot is written ({e})"));
                        }
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)).is_err() {
                            tracing::error!(id = "E-GPU-HOST-BEHIND-CARD-WORK", "work behind the card panicked: the queue goes on without it");
                        }
                        // SAFETY: our fence, its values rising with the queue's order.
                        if let Err(e) = unsafe { go.0.Signal(value) } {
                            fail(format_args!("the queue could not be let go behind a slot's writing ({e})"));
                        }
                    }
                })
                .ok()?;
            Some(Point { reached, open, next: Mutex::new((0, hand)) })
        })
        .as_ref()
}

impl Host {
    /// `task` runs when every list given to the drawing queue before this
    /// call has run, and every list given to it after this call starts when
    /// `task` has ended. Returns at once. Gives `task` back where that cannot
    /// be done (no thread): the caller waits and runs it itself.
    ///
    /// Not for the compute queue: its lists are not held.
    pub(crate) fn behind_the_card(&'static self, task: Task) -> Result<(), Task> {
        let Some(point) = point(self) else {
            return Err(task);
        };
        // Under the submission lock: a submission being prepared hands its
        // job over before the point, not around it.
        let _held = self.hold(HOLD_SUBMIT);
        let mut next = point.next.lock().unwrap_or_else(|e| e.into_inner());
        let value = next.0 + 1;
        next.1.send((value, task)).map_err(|e| e.0.1)?;
        next.0 = value;
        let put = || {
            let (reached, open) = (FenceRef(point.reached.clone()), FenceRef(point.open.clone()));
            move |host: &Host| {
                let (reached, open) = (reached, open);
                // SAFETY: our queue and fences.
                let put = unsafe { host.queue.Signal(&reached.0, value).and_then(|()| host.queue.Wait(&open.0, value)) };
                if let Err(e) = put {
                    fail(format_args!("the queue could not be told to wait before a slot is written ({e})"));
                }
            }
        };
        // Behind the jobs handed to the send thread, in their order; put by
        // this thread where there is none.
        if !send_thread::hand_call(put()) {
            put()(self);
        }
        Ok(())
    }
}
