//! Impulse trigger motors of Xbox pads. XInput has no call for them; the
//! host API that drives them without a redistributable is
//! Windows.Gaming.Input (`Gamepad.Vibration`: left and right body motors and
//! left and right trigger motors, each 0 to 1).
//!
//! Limits, from the API's documentation: the triggers move only on pads that
//! have them (the Xbox One family and later; others ignore those two fields);
//! like its readings, the vibration of a Win32 program reaches the pad only
//! while the program's window is in the foreground; and a WGI gamepad has no
//! XInput user index. The match used here is the order: the n-th connected
//! XInput pad is taken for the n-th WGI gamepad, and only when both lists
//! have the same length. Any doubt, or any error of a call, and the speeds go
//! to XInput exactly as without this module (the two body motors only).
//!
//! The title's rumble call arrives under the source's lock, and a WinRT call
//! may block: everything here runs on one thread of its own, fed by a
//! channel, and the title's side only sends.
//!
//! `VICTORY_TRIGGER_RUMBLE=0` leaves all of it off: the title is told the pad
//! has two motors and XInput is called from the title's thread as before.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use windows::Gaming::Input::{Gamepad, GamepadVibration};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_STATE, XINPUT_VIBRATION, XInputGetState, XInputSetState,
};

use super::PADS;

/// One XInput slot's four levels, 0 to `u16::MAX`: low and high frequency
/// body motors, left and right triggers.
pub(super) type Levels = [u16; 4];

/// Whether `VICTORY_TRIGGER_RUMBLE` leaves the feature on (default on).
pub(super) fn enabled() -> bool {
    std::env::var("VICTORY_TRIGGER_RUMBLE").map_or(true, |v| v.trim() != "0")
}

enum Request {
    /// The levels of an XInput slot.
    Set(usize, Levels),
    /// Zero every slot and answer.
    Stop(Sender<()>),
}

/// The thread that sets an Xbox pad's four motors.
pub(super) struct Triggers {
    requests: Sender<Request>,
    /// A WGI gamepad existed when the thread started.
    present: bool,
}

impl Triggers {
    /// Starts the thread and waits briefly for the gamepad list, which
    /// Windows fills in a moment after the first look. `None` when the thread
    /// or WinRT is not there.
    pub(super) fn start() -> Option<Triggers> {
        let (requests, queue) = channel();
        let (ready, answer) = channel();
        std::thread::Builder::new()
            .name("victory trigger rumble".into())
            .spawn(move || run(queue, ready))
            .ok()?;
        let present = answer.recv_timeout(Duration::from_millis(1500)).ok()?;
        tracing::info!(present, "trigger rumble through Windows.Gaming.Input");
        Some(Triggers { requests, present })
    }

    /// Whether a pad that can move its triggers was there at the start.
    pub(super) fn present(&self) -> bool {
        self.present
    }

    /// Queues the levels of XInput slot `slot`; never blocks.
    pub(super) fn rumble(&self, slot: usize, levels: Levels) {
        // A closed channel means the thread is gone: nothing more to do.
        let _ = self.requests.send(Request::Set(slot, levels));
    }

    /// Stops every motor and waits, for 200 ms at most (a WinRT call may
    /// block), until the thread has done it.
    pub(super) fn stop(&self) {
        let (done, answer) = channel();
        if self.requests.send(Request::Stop(done)).is_ok() {
            let _ = answer.recv_timeout(Duration::from_millis(200));
        }
    }
}

fn run(queue: Receiver<Request>, ready: Sender<bool>) {
    // SAFETY: plain call; a thread that already has an apartment answers with
    // an error, which is the apartment we then use.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let started = Instant::now();
    let mut present = false;
    while started.elapsed() < Duration::from_millis(1000) {
        present = gamepads().is_some_and(|pads| !pads.is_empty());
        if present {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if ready.send(present).is_err() {
        return;
    }
    let mut warned = false;
    while let Ok(first) = queue.recv() {
        // Only the latest levels of each slot matter.
        let mut latest: [Option<Levels>; PADS] = [None; PADS];
        let mut stopped = None;
        for request in std::iter::once(first).chain(queue.try_iter()) {
            match request {
                Request::Set(slot, levels) => {
                    if let Some(entry) = latest.get_mut(slot) {
                        *entry = Some(levels);
                    }
                }
                Request::Stop(done) => {
                    latest = [Some(Levels::default()); PADS];
                    stopped = Some(done);
                }
            }
        }
        for (slot, levels) in latest.iter().enumerate() {
            let Some(levels) = *levels else { continue };
            if !set_wgi(slot, levels) {
                if !std::mem::replace(&mut warned, true) {
                    tracing::debug!(slot, "trigger rumble: no matching gamepad, XInput speeds only");
                }
                set_xinput(slot, levels);
            }
        }
        if let Some(done) = stopped {
            let _ = done.send(());
        }
    }
}

fn gamepads() -> Option<Vec<Gamepad>> {
    let list = Gamepad::Gamepads().ok()?;
    Some(list.into_iter().collect())
}

fn set_xinput(slot: usize, [low, high, ..]: Levels) {
    let speeds = XINPUT_VIBRATION {
        wLeftMotorSpeed: low,
        wRightMotorSpeed: high,
    };
    // SAFETY: a valid vibration; an empty slot just fails.
    unsafe { XInputSetState(slot as u32, &speeds) };
}

/// Sets the slot's pad through WGI; false when it cannot be matched or the
/// call fails, and nothing was set.
fn set_wgi(slot: usize, levels: Levels) -> bool {
    let Some(pads) = gamepads() else { return false };
    // The connected XInput slots, in order; this slot's rank among them.
    // SAFETY: zeroed plain data, filled by the call.
    let connected: Vec<usize> = (0..PADS)
        .filter(|&s| unsafe {
            let mut state: XINPUT_STATE = std::mem::zeroed();
            XInputGetState(s as u32, &mut state) == 0
        })
        .collect();
    let Some(rank) = connected.iter().position(|&s| s == slot) else {
        return false;
    };
    if pads.len() != connected.len() {
        return false;
    }
    let level = |v: u16| f64::from(v) / f64::from(u16::MAX);
    let vibration = GamepadVibration {
        LeftMotor: level(levels[0]),
        RightMotor: level(levels[1]),
        LeftTrigger: level(levels[2]),
        RightTrigger: level(levels[3]),
    };
    pads[rank].SetVibration(vibration).is_ok()
}
