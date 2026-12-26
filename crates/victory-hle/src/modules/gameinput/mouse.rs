//! The mouse as part of the keyboard's stand-in pad (`gameinput`), on with
//! `VICTORY_MOUSE=1` (the launcher's default; unset or `0` leaves the mouse
//! as it is):
//!
//! - Motion is the right stick (the camera). It is read raw and relative
//!   (Raw Input, by a thread and message-only window of our own, so it does
//!   not depend on the title's message loop or on where the cursor is), added
//!   up between polls, and turned into a speed over the last few polls, so a
//!   title that reads once a frame still sees every move. The stick is back at
//!   0 a few polls after the mouse stops.
//!   `VICTORY_MOUSE_SENS` (default 1; 2 turns twice as fast; the F1 menu changes it
//!   and `VICTORY_MOUSE_INVERT_Y=1` at once), `VICTORY_MOUSE_DEADZONE` (default 0.2: the
//!   stick's smallest push, so the title's own dead zone does not swallow a
//!   slow move), `VICTORY_MOUSE_CURVE` (default 1.0; below 1 makes slow
//!   moves count more).
//! - Buttons: left is the right trigger (fire), right the left trigger
//!   (aim), middle the right stick's press. The wheel taps the d-pad's up and
//!   down (`VICTORY_MOUSE_WHEEL=bumpers`: the left and right bumpers). The side
//!   buttons do nothing but count as use of the keyboard and mouse for the
//!   button prompts.
//! - Capture: while our window has the foreground and the F1 menu is closed,
//!   the cursor is hidden and confined to the window. Alt (held), Alt+Tab,
//!   another window in front, a minimised window or the F1 menu let it go; it
//!   is taken again when they are over. Nothing of the mouse reaches the
//!   title while it is let go.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI32, Ordering};

use super::PadState;

// A setting of the controls: the player's choice (launcher or F1 menu), else the environment's.
use victory_gpu::keybinds::setting;

/// Mouse buttons as the input module reports them: a bit each (left, right,
/// middle, the two side buttons), then one for each wheel direction while a
/// tap of it is held.
pub(super) const LEFT_BUTTON: u8 = 1;
pub(super) const RIGHT_BUTTON: u8 = 2;
pub(super) const MIDDLE_BUTTON: u8 = 4;
pub(super) const WHEEL_UP: u8 = 0x20;
pub(super) const WHEEL_DOWN: u8 = 0x40;

/// Counts a second that push the stick all the way, at sensitivity 1.
const FULL_SPEED: f32 = 2500.0;
/// Polls (as many as this) the speed is taken over.
const WINDOW: usize = 4;
/// The least time (seconds) the speed is taken over, so polls close together
/// do not make a spike.
const WINDOW_MIN: f32 = 0.016;
/// A wheel tap is held this long, then let go this long before the next.
const TAP_MS: u64 = 80;
const GAP_MS: u64 = 40;
/// Taps waiting for their turn.
const TAPS_MAX: usize = 8;

/// Motion the host reported since the last poll.
#[derive(Default)]
pub(super) struct Motion {
    dx: AtomicI32,
    dy: AtomicI32,
    wheel: AtomicI32,
}

impl Motion {
    pub(super) const fn new() -> Motion {
        Motion {
            dx: AtomicI32::new(0),
            dy: AtomicI32::new(0),
            wheel: AtomicI32::new(0),
        }
    }

    /// Adds a move (counts, y down) and a wheel turn (120 a notch, up positive).
    pub(super) fn add(&self, dx: i32, dy: i32, wheel: i32) {
        self.dx.fetch_add(dx, Ordering::Relaxed);
        self.dy.fetch_add(dy, Ordering::Relaxed);
        self.wheel.fetch_add(wheel, Ordering::Relaxed);
    }

    /// Everything added since the last take.
    pub(super) fn take(&self) -> (i32, i32, i32) {
        (
            self.dx.swap(0, Ordering::Relaxed),
            self.dy.swap(0, Ordering::Relaxed),
            self.wheel.swap(0, Ordering::Relaxed),
        )
    }
}

/// How the mouse's motion becomes a stick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Tuning {
    pub sens: f32,
    pub invert_y: bool,
    pub dead_zone: f32,
    /// Exponent on the normalised speed: below 1 makes slow moves count
    /// more (a curve), 1 is linear. `VICTORY_MOUSE_CURVE`.
    pub curve: f32,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning { sens: 1.0, invert_y: false, dead_zone: 0.2, curve: 1.0 }
    }
}

impl Tuning {
    pub(super) fn from_env() -> Tuning {
        let number = |name: &str| {
            std::env::var(name).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite())
        };
        let default = Tuning::default();
        Tuning {
            sens: setting("VICTORY_MOUSE_SENS").and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(default.sens),
            invert_y: setting("VICTORY_MOUSE_INVERT_Y").is_some_and(|v| v == "1"),
            dead_zone: number("VICTORY_MOUSE_DEADZONE").map_or(default.dead_zone, |d| d.clamp(0.0, 0.9)),
            curve: number("VICTORY_MOUSE_CURVE").map_or(default.curve, |c| c.clamp(0.1, 4.0)),
        }
    }
}

/// The stick the mouse's recent motion makes.
pub(super) struct Look {
    tuning: Tuning,
    /// The last polls: counts across, counts down, seconds.
    samples: VecDeque<(i32, i32, f32)>,
}

impl Look {
    pub(super) fn new(tuning: Tuning) -> Look {
        Look { tuning, samples: VecDeque::with_capacity(WINDOW) }
    }

    /// Takes a poll's motion (`dt` seconds since the one before) and gives the
    /// stick (x right, y up). Exactly 0 once the motion has left the window.
    pub(super) fn feed(&mut self, dx: i32, dy: i32, dt: f32) -> (f32, f32) {
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back((dx, dy, dt.max(0.0)));
        let (sx, sy, time) = self
            .samples
            .iter()
            .fold((0_i64, 0_i64, 0.0_f32), |a, s| (a.0 + i64::from(s.0), a.1 + i64::from(s.1), a.2 + s.2));
        if sx == 0 && sy == 0 {
            return (0.0, 0.0);
        }
        let seconds = time.max(WINDOW_MIN);
        let t = self.tuning;
        let scale = t.sens / (FULL_SPEED * seconds);
        let (x, y) = (sx as f32 * scale, -(sy as f32) * scale * if t.invert_y { -1.0 } else { 1.0 });
        let length = x.hypot(y);
        // pushed past the title's dead zone, in the direction of the motion,
        // never past the stick's rim
        // A curve below 1 makes slow moves count more (mandy's LookTune).
        let shaped = length.min(1.0).powf(t.curve);
        let out = t.dead_zone + (1.0 - t.dead_zone) * shaped;
        (x / length * out, y / length * out)
    }
}

/// Which pad buttons the wheel taps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WheelTo {
    DPad,
    Bumpers,
}

impl WheelTo {
    pub(super) fn from_env() -> WheelTo {
        match std::env::var("VICTORY_MOUSE_WHEEL") {
            Ok(v) if v.trim().eq_ignore_ascii_case("bumpers") => WheelTo::Bumpers,
            _ => WheelTo::DPad,
        }
    }
}

/// Whether the wheel answers at once: a turn back drops what still waits the
/// other way, and nothing turned before the mouse was let go plays afterwards
/// (on by default; `VICTORY_WHEEL_TURN=0` plays every notch in its order).
fn wheel_turn() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WHEEL_TURN").is_none_or(|v| v != "0"))
}

/// Wheel notches as taps of a button: each held long enough for a title that
/// reads once a frame, with a gap between two.
#[derive(Default)]
pub(super) struct Wheel {
    waiting: VecDeque<bool>,
    /// Up or down, and when it lets go.
    held: Option<(bool, u64)>,
    quiet_until: u64,
}

impl Wheel {
    /// Adds turns (`delta` in 120ths of a notch, up positive; the part of a
    /// notch not yet whole stays in `rest`) and gives the wheel bit held at
    /// `now` (milliseconds).
    pub(super) fn step(&mut self, delta: i32, rest: &mut i32, now: u64) -> u8 {
        // A turn back drops the taps still waiting the other way and its part
        // of a notch: the wheel answers at once, not after them.
        if delta != 0 && wheel_turn() {
            if rest.signum() == -delta.signum() {
                *rest = 0;
            }
            self.waiting.retain(|&up| up == (delta > 0));
        }
        *rest += delta;
        while rest.abs() >= 120 {
            if self.waiting.len() < TAPS_MAX {
                self.waiting.push_back(*rest > 0);
            }
            *rest -= 120 * rest.signum();
        }
        let bit = |up: bool| if up { WHEEL_UP } else { WHEEL_DOWN };
        if let Some((up, until)) = self.held {
            if now < until {
                return bit(up);
            }
            self.held = None;
            self.quiet_until = now + GAP_MS;
        }
        if now >= self.quiet_until
            && let Some(up) = self.waiting.pop_front()
        {
            self.held = Some((up, now + TAP_MS));
            return bit(up);
        }
        0
    }
}

/// The part of the stand-in pad the mouse presses: its buttons (see
/// [`LEFT_BUTTON`] and the others), the stick.
pub(super) fn pad(buttons: u8, stick: (f32, f32), wheel: WheelTo) -> PadState {
    let mut pad = PadState { right_x: stick.0, right_y: stick.1, ..Default::default() };
    if buttons & LEFT_BUTTON != 0 {
        pad.right_trigger = 1.0;
    }
    if buttons & RIGHT_BUTTON != 0 {
        pad.left_trigger = 1.0;
    }
    if buttons & MIDDLE_BUTTON != 0 {
        pad.buttons |= super::RIGHT_STICK;
    }
    use super::{DOWN, LEFT_SHOULDER, RIGHT_SHOULDER, UP};
    let (up, down) = match wheel {
        WheelTo::DPad => (UP, DOWN),
        WheelTo::Bumpers => (LEFT_SHOULDER, RIGHT_SHOULDER),
    };
    if buttons & WHEEL_UP != 0 {
        pad.buttons |= up;
    }
    if buttons & WHEEL_DOWN != 0 {
        pad.buttons |= down;
    }
    pad
}

/// What decides whether the mouse is ours.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Surroundings {
    pub enabled: bool,
    /// Our window is in front and not minimised.
    pub in_front: bool,
    /// The F1 menu is open.
    pub menu: bool,
    /// Alt is down.
    pub alt: bool,
    /// The window's client area on the screen: left, top, right, bottom.
    pub area: (i32, i32, i32, i32),
}

/// What to do with the cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Change {
    Nothing,
    /// Hide it and confine it to the area.
    Take(i32, i32, i32, i32),
    Let,
}

/// Whether the cursor is taken, and when that changes.
#[derive(Default)]
pub(super) struct Capture {
    taken: Option<(i32, i32, i32, i32)>,
    prompt_motion: bool,
}

impl Capture {
    pub(super) fn taken(&self) -> bool {
        self.taken.is_some()
    }

    /// Latch a deliberate relative packet, independently of net poll motion.
    fn note_motion(&mut self, dx: i32, dy: i32) {
        if self.taken() && dx.unsigned_abs().saturating_add(dy.unsigned_abs()) >= 4 {
            self.prompt_motion = true;
        }
    }

    fn take_prompt_motion(&mut self) -> bool {
        let motion = std::mem::take(&mut self.prompt_motion);
        self.taken() && motion
    }

    pub(super) fn step(&mut self, now: Surroundings) -> Change {
        let want = now.enabled && now.in_front && !now.menu && !now.alt && now.area.2 > now.area.0 && now.area.3 > now.area.1;
        match (want, self.taken) {
            (true, held) if held != Some(now.area) => {
                self.taken = Some(now.area);
                Change::Take(now.area.0, now.area.1, now.area.2, now.area.3)
            }
            (false, Some(_)) => {
                self.taken = None;
                self.prompt_motion = false;
                Change::Let
            }
            _ => Change::Nothing,
        }
    }
}

#[cfg(windows)]
pub(crate) use host::{Mouse, attach, cursor_hidden, detach, enabled, tick};

#[cfg(windows)]
mod host {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, Once};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK,
        GetRegisteredRawInputDevices, RID_INPUT, RIM_TYPEMOUSE, RegisterRawInputDevices,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        self as wm, ClipCursor, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect,
        GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, IsIconic, IsWindow,
        MSG, PostMessageW, RegisterClassW, SetCursorPos, SetForegroundWindow, SetTimer, WNDCLASSW,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::core::w;

    use super::*;

    /// The title's top-level window, 0 before there is one.
    static WINDOW: AtomicUsize = AtomicUsize::new(0);
    /// The cursor is ours now (read by the window's `WM_SETCURSOR`).
    static TAKEN: AtomicBool = AtomicBool::new(false);
    static CAPTURE: Mutex<Capture> = Mutex::new(Capture { taken: None, prompt_motion: false });
    static MOTION: Motion = Motion::new();

    pub(crate) fn enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| setting("VICTORY_MOUSE").is_some_and(|v| v == "1"))
    }

    /// The cursor is taken: the window shows no cursor.
    pub(crate) fn cursor_hidden() -> bool {
        TAKEN.load(Ordering::Relaxed)
    }

    /// Our top-level window `hwnd` exists: the mouse is ours while it is in
    /// front. Only the first top-level window counts.
    pub(crate) fn attach(hwnd: HWND) {
        if !enabled() {
            return;
        }
        if WINDOW.compare_exchange(0, hwnd as usize, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            raw_input();
            // The launcher's console keeps the focus otherwise, and the
            // cursor is only taken once the player clicks the window.
            // SAFETY: asks for our own new window to come to the front.
            unsafe { SetForegroundWindow(hwnd) };
        }
        tick();
    }

    /// The window is gone or has lost the focus: the cursor is let go at once
    /// (`gone`: and the window forgotten).
    pub(crate) fn detach(hwnd: HWND, gone: bool) {
        if WINDOW.load(Ordering::SeqCst) != hwnd as usize {
            return;
        }
        let mut capture = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
        capture.prompt_motion = false;
        if capture.taken() {
            capture.taken = None;
            apply(Change::Let, hwnd);
        }
        if gone {
            WINDOW.store(0, Ordering::SeqCst);
        }
    }

    /// Looks at the window and the keys again, and takes or lets go of the
    /// cursor: from the poll, and when the window moves, resizes or changes
    /// focus.
    pub(crate) fn tick() {
        let ours = WINDOW.load(Ordering::SeqCst) as HWND;
        if ours.is_null() {
            return;
        }
        // The window in front counts when it is any window of this process:
        // the one the title made may not be the one the picture is shown in
        // (a swap chain's own window, a borderless full screen one).
        // SAFETY: plain queries about the window in front.
        let hwnd = unsafe {
            let front = GetForegroundWindow();
            let mut pid = 0u32;
            if !front.is_null() && GetWindowThreadProcessId(front, &mut pid) != 0 && pid == GetCurrentProcessId() {
                front
            } else {
                ours
            }
        };
        let mut area = RECT::default();
        let mut origin = POINT::default();
        // SAFETY: plain queries about our window; `area` and `origin` have room.
        let (in_front, alt) = unsafe {
            if GetClientRect(hwnd, &mut area) != 0 && ClientToScreen(hwnd, &mut origin) != 0 && area.right > 0 && area.bottom > 0 {
                (
                    GetForegroundWindow() == hwnd && IsIconic(hwnd) == 0,
                    GetAsyncKeyState(0x12) < 0,
                )
            } else {
                (false, false)
            }
        };
        let now = Surroundings {
            enabled: true,
            in_front,
            menu: victory_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed),
            alt,
            area: (origin.x, origin.y, origin.x + area.right, origin.y + area.bottom),
        };
        let mut capture = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
        let change = capture.step(now);
        if change != Change::Nothing {
            apply(change, hwnd);
        }
        if capture.taken() {
            // Windows drops a confinement on its own (a focus change, another
            // program, a moved window): it is put back at every look, and the
            // cursor kept in the middle (the look reads raw motion, not it).
            let (left, top, right, bottom) = now.area;
            // SAFETY: confines the cursor to our window's client area and puts it at its centre.
            unsafe {
                ClipCursor(&RECT { left, top, right, bottom });
                SetCursorPos((left + right) / 2, (top + bottom) / 2);
            }
        }
        TAKEN.store(capture.taken(), Ordering::Relaxed);
    }

    fn apply(change: Change, hwnd: HWND) {
        // SAFETY: confines the cursor to a rectangle or frees it; the window
        // is asked (on its own thread) to show or hide the cursor.
        unsafe {
            match change {
                Change::Take(left, top, right, bottom) => {
                    ClipCursor(&RECT { left, top, right, bottom });
                    TAKEN.store(true, Ordering::Relaxed);
                }
                Change::Let => {
                    ClipCursor(std::ptr::null());
                    TAKEN.store(false, Ordering::Relaxed);
                }
                Change::Nothing => return,
            }
            // HTCLIENT, WM_MOUSEMOVE
            PostMessageW(hwnd, wm::WM_SETCURSOR, hwnd as WPARAM, (1 | (wm::WM_MOUSEMOVE << 16)) as LPARAM);
        }
    }

    /// Starts the thread that reads raw mouse input, once.
    fn raw_input() {
        static START: Once = Once::new();
        START.call_once(|| {
            let spawned = std::thread::Builder::new().name("victory-mouse".into()).spawn(|| {
                // SAFETY: a message-only window of this thread, and its loop.
                unsafe {
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(raw_proc),
                        lpszClassName: w!("VIctoryMouse"),
                        ..Default::default()
                    };
                    RegisterClassW(&class);
                    let window = CreateWindowExW(
                        0,
                        w!("VIctoryMouse"),
                        w!("VIctoryMouse"),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                    );
                    if window.is_null() || !register_raw(window) {
                        tracing::warn!(id = "E-HLE-GAMEINPUT-MOUSE-RAW-MOUSE-INPUT-UNAVAILABLE", "raw mouse input unavailable; the mouse does not look");
                        return;
                    }
                    SetTimer(window, RAW_CHECK_TIMER, RAW_CHECK_MS, None);
                    let mut hold = RawHold::default();
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                        if message.message == wm::WM_TIMER && message.hwnd == window && message.wParam == RAW_CHECK_TIMER {
                            let game = WINDOW.load(Ordering::SeqCst) as HWND;
                            let front = !game.is_null() && GetForegroundWindow() == game && IsIconic(game) == 0;
                            keep_raw(window, game, front, &mut hold);
                            continue;
                        }
                        DispatchMessageW(&message);
                    }
                }
            });
            if spawned.is_err() {
                tracing::warn!(id = "E-HLE-GAMEINPUT-MOUSE-RAW-MOUSE-INPUT-THREAD", "raw mouse input thread not started; the mouse does not look");
            }
        });
    }

    /// The timer of the raw input window, and how often it looks at who holds the mouse.
    const RAW_CHECK_TIMER: usize = 1;
    const RAW_CHECK_MS: u32 = 1000;
    /// How often the mouse is taken from a place that is alive before it is left there, and at how many looks in a row
    /// it has to be ours for that count to start over.
    const RAW_TAKES: u8 = 3;
    const RAW_HELD_AGAIN: u8 = 2;

    /// What [`keep_raw`] remembers from one look to the next.
    #[derive(Clone, Copy, Default)]
    struct RawHold {
        takes: u8,
        held: u8,
    }

    /// Makes `window` the process's target of raw mouse input.
    ///
    /// # Safety
    /// `window` is a window of this process.
    unsafe fn register_raw(window: HWND) -> bool {
        let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_INPUTSINK, hwndTarget: window };
        // SAFETY: one device, of the size we say.
        unsafe { RegisterRawInputDevices(&mouse, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
    }

    /// The window the process's raw mouse input goes to (null: it follows the keyboard focus), none if no one is
    /// registered for the mouse. `Err` when Windows did not say.
    fn raw_target() -> Result<Option<HWND>, ()> {
        let mut devices = [RAWINPUTDEVICE { usUsagePage: 0, usUsage: 0, dwFlags: 0, hwndTarget: std::ptr::null_mut() }; 16];
        let mut count = devices.len() as u32;
        // SAFETY: room for `count` devices of the size we say.
        let got = unsafe { GetRegisteredRawInputDevices(devices.as_mut_ptr(), &mut count, size_of::<RAWINPUTDEVICE>() as u32) };
        if got == u32::MAX {
            return Err(());
        }
        Ok(devices.iter().take(got as usize).find(|d| d.usUsagePage == 1 && d.usUsage == 2).map(|d| d.hwndTarget))
    }

    /// Takes the raw mouse back when nobody reads it. Windows keeps one target a process, and an overlay that takes the
    /// mouse for itself does not always put it back: it may leave no one registered, close the window it named, or hand
    /// the mouse to the title's window `game` (or to whatever has the keyboard focus), none of which reads it, and the
    /// camera stops for the rest of the run. No one registered and a closed window are taken back at once. The title's
    /// window and the focus are taken back while that window is in front (`front`), [`RAW_TAKES`] times at most, so
    /// that whoever keeps putting it there is not fought for ever. Another live window is another's and is left to it.
    /// Called on the raw input thread, about once a second. From the fork VODKA (ff08ad609, GPL-3.0-or-later), written
    /// anew.
    ///
    /// # Safety
    /// `window` is the raw input thread's window.
    unsafe fn keep_raw(window: HWND, game: HWND, front: bool, hold: &mut RawHold) {
        let Ok(target) = raw_target() else { return };
        if target == Some(window) {
            hold.held = hold.held.saturating_add(1);
            if hold.held >= RAW_HELD_AGAIN {
                hold.takes = 0;
            }
            return;
        }
        hold.held = 0;
        // SAFETY: a plain handle check; a stale handle answers no.
        let nobody = target.is_none_or(|t| !t.is_null() && unsafe { IsWindow(t) } == 0);
        if !nobody {
            let unread = target.is_some_and(|t| t.is_null() || t == game);
            if !unread || !front || hold.takes >= RAW_TAKES {
                return;
            }
            hold.takes += 1;
        }
        // SAFETY: forwarded.
        if unsafe { register_raw(window) } {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::info!("raw mouse input was read by nobody and is ours again (an overlay moved it)"));
        }
    }

    extern "system" fn raw_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if message == wm::WM_INPUT {
            // SAFETY: the system's handle for this message, read into a
            // buffer of the size we say.
            unsafe {
                let mut input: RAWINPUT = std::mem::zeroed();
                let mut size = size_of::<RAWINPUT>() as u32;
                let read = GetRawInputData(
                    lparam as HRAWINPUT,
                    RID_INPUT,
                    (&raw mut input).cast(),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                );
                if read != u32::MAX && input.header.dwType == RIM_TYPEMOUSE {
                    let mouse = input.data.mouse;
                    // relative moves only (a pen or remote desktop reports absolute)
                    let relative = mouse.usFlags & 1 == 0;
                    let buttons = mouse.Anonymous.Anonymous;
                    let wheel = if buttons.usButtonFlags & 0x0400 != 0 { i32::from(buttons.usButtonData as i16) } else { 0 };
                    let (dx, dy) = if relative { (mouse.lLastX, mouse.lLastY) } else { (0, 0) };
                    MOTION.add(dx, dy, wheel);
                    // INPUTSINK also receives background packets. Only a live
                    // foreground capture can change the prompt device.
                    if relative && dx.unsigned_abs().saturating_add(dy.unsigned_abs()) >= 4 {
                        let mut capture = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
                        let front = GetForegroundWindow();
                        let mut pid = 0u32;
                        if capture.taken()
                            && !front.is_null()
                            && GetWindowThreadProcessId(front, &mut pid) != 0
                            && pid == GetCurrentProcessId()
                            && IsIconic(front) == 0
                            && GetAsyncKeyState(0x12) >= 0
                            && !victory_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
                        {
                            capture.note_motion(dx, dy);
                        }
                    }
                }
            }
        }
        // SAFETY: the default handling.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    /// The host's mouse, read by the input module's poll.
    pub(crate) struct Mouse {
        look: Look,
        /// The settings' generation `look` was tuned at: sensitivity and Y inversion follow the F1 menu live.
        tuned: u32,
        wheel: Wheel,
        wheel_to: WheelTo,
        rest: i32,
        /// The mouse was ours at the last look, and was let go at this one.
        ours: bool,
        let_go: bool,
        last: Option<Instant>,
        start: Instant,
    }

    impl Mouse {
        pub(crate) fn new() -> Mouse {
            Mouse {
                look: Look::new(Tuning::from_env()),
                tuned: victory_gpu::keybinds::generation(),
                wheel: Wheel::default(),
                wheel_to: WheelTo::from_env(),
                rest: 0,
                ours: false,
                let_go: false,
                last: None,
                start: Instant::now(),
            }
        }

        /// Whether the last look ([`Mouse::pad`]) let the mouse go.
        pub(in crate::modules::gameinput) fn let_go(&self) -> bool {
            self.let_go
        }

        /// The mouse's part of the stand-in pad at this poll, given the
        /// buttons held (zero while the mouse is not ours).
        pub(in crate::modules::gameinput) fn pad(&mut self, held: u8) -> (PadState, bool) {
            tick();
            let generation = victory_gpu::keybinds::generation();
            if generation != self.tuned {
                self.tuned = generation;
                self.look.tuning = Tuning::from_env();
            }
            let now = Instant::now();
            let dt = self.last.replace(now).map_or(0.0, |was| (now - was).as_secs_f32());
            let (dx, dy, turn) = MOTION.take();
            let (ours, prompt_motion) = {
                let mut capture = CAPTURE.lock().unwrap_or_else(|e| e.into_inner());
                (capture.taken(), capture.take_prompt_motion())
            };
            self.let_go = std::mem::replace(&mut self.ours, ours) && !ours;
            if !ours && wheel_turn() {
                // Nothing turned before the mouse was let go plays afterwards.
                (self.wheel, self.rest) = (Wheel::default(), 0);
            }
            let taps = self.wheel.step(if ours { turn } else { 0 }, &mut self.rest, (now - self.start).as_millis() as u64);
            let stick = self.look.feed(if ours { dx } else { 0 }, if ours { dy } else { 0 }, dt);
            (pad(if ours { held | taps } else { 0 }, stick, self.wheel_to), prompt_motion)
        }
    }

    #[cfg(test)]
    mod raw_tests {
        use super::*;
        use windows_sys::Win32::UI::Input::RIDEV_REMOVE;
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        use windows_sys::w;

        #[test]
        fn a_raw_mouse_nobody_reads_is_taken_back_and_a_held_one_is_left() {
            // SAFETY: message-only windows of a system class, made and destroyed on this thread.
            unsafe {
                let make = || {
                    let null = std::ptr::null_mut();
                    let w = CreateWindowExW(0, w!("STATIC"), w!("raw"), 0, 0, 0, 0, 0, HWND_MESSAGE, null, null, std::ptr::null());
                    assert!(!w.is_null());
                    w
                };
                // `game` stands for the title's window
                let (ours, overlay, game) = (make(), make(), make());
                let mut hold = RawHold::default();
                let look = |front: bool, hold: &mut RawHold| {
                    keep_raw(ours, game, front, hold);
                    raw_target()
                };
                let by_focus = |flags| {
                    let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: flags, hwndTarget: std::ptr::null_mut() };
                    assert_ne!(RegisterRawInputDevices(&mouse, 1, size_of::<RAWINPUTDEVICE>() as u32), 0);
                };
                assert!(register_raw(ours));
                // the overlay takes it and stays: it is left to it
                assert!(register_raw(overlay));
                assert_eq!(look(true, &mut hold), Ok(Some(overlay)));
                // moved to the title's window, or to follow the focus: ours while that window is in front
                assert!(register_raw(game));
                assert_eq!(look(false, &mut hold), Ok(Some(game)));
                assert_eq!(look(true, &mut hold), Ok(Some(ours)));
                by_focus(0);
                assert_eq!(look(false, &mut hold), Ok(Some(std::ptr::null_mut())));
                assert_eq!(look(true, &mut hold), Ok(Some(ours)));
                // put there again every time: left there after a few takes
                hold = RawHold::default();
                for _ in 0..RAW_TAKES {
                    assert!(register_raw(game));
                    assert_eq!(look(true, &mut hold), Ok(Some(ours)));
                }
                assert!(register_raw(game));
                assert_eq!(look(true, &mut hold), Ok(Some(game)));
                // ours for long enough: the count starts over
                assert!(register_raw(ours));
                for _ in 0..RAW_HELD_AGAIN {
                    assert_eq!(look(true, &mut hold), Ok(Some(ours)));
                }
                assert!(register_raw(game));
                assert_eq!(look(true, &mut hold), Ok(Some(ours)));
                // nobody's is taken back whatever is in front and however often it was taken before
                hold.takes = RAW_TAKES;
                by_focus(RIDEV_REMOVE);
                assert_eq!(raw_target(), Ok(None));
                assert_eq!(look(false, &mut hold), Ok(Some(ours)));
                assert!(register_raw(overlay));
                assert_ne!(DestroyWindow(overlay), 0);
                assert_eq!(look(false, &mut hold), Ok(Some(ours)));
                by_focus(RIDEV_REMOVE);
                DestroyWindow(ours);
                DestroyWindow(game);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLL: f32 = 0.008;

    fn look(tuning: Tuning) -> Look {
        Look::new(tuning)
    }

    /// Steady motion of `counts` a poll, for `polls` polls: the last stick.
    fn steady(look: &mut Look, dx: i32, dy: i32, polls: usize) -> (f32, f32) {
        (0..polls).map(|_| look.feed(dx, dy, POLL)).last().unwrap()
    }

    #[test]
    fn idle_is_zero_and_motion_that_stops_ends_at_zero() {
        let mut l = look(Tuning::default());
        assert_eq!(l.feed(0, 0, POLL), (0.0, 0.0));
        assert!(steady(&mut l, 10, 0, 6).0 > 0.0);
        // no drift: the window empties after WINDOW polls
        assert_eq!(steady(&mut l, 0, 0, WINDOW), (0.0, 0.0));
    }

    #[test]
    fn right_and_up_push_the_stick_right_and_up() {
        let mut l = look(Tuning::default());
        let (x, y) = steady(&mut l, 5, -5, 6);
        assert!(x > 0.0 && y > 0.0 && (x - y).abs() < 1e-6, "{x} {y}");
        let mut l = look(Tuning::default());
        let (x, y) = steady(&mut l, -5, 5, 6);
        assert!(x < 0.0 && y < 0.0);
    }

    #[test]
    fn invert_y_flips_only_the_vertical_axis() {
        let mut a = look(Tuning::default());
        let mut b = look(Tuning { invert_y: true, ..Tuning::default() });
        let (ax, ay) = steady(&mut a, 7, 4, 6);
        let (bx, by) = steady(&mut b, 7, 4, 6);
        assert_eq!((ax, ay), (bx, -by));
    }

    #[test]
    fn stick_never_leaves_the_rim_and_sensitivity_scales_it() {
        let mut l = look(Tuning::default());
        let (x, y) = steady(&mut l, 5000, -5000, 6);
        assert!((x.hypot(y) - 1.0).abs() < 1e-5, "{x} {y}");
        let slow = steady(&mut look(Tuning { dead_zone: 0.0, ..Tuning::default() }), 3, 0, 6).0;
        let fast = steady(&mut look(Tuning { sens: 2.0, dead_zone: 0.0, ..Tuning::default() }), 3, 0, 6).0;
        assert!((fast - 2.0 * slow).abs() < 1e-5 && slow > 0.0, "{slow} {fast}");
        // the dead zone is the smallest push of any motion
        assert!(steady(&mut look(Tuning::default()), 1, 0, 6).0 >= 0.2);
    }

    /// The title reads once in two polls: the polls it misses still count.
    #[test]
    fn a_move_split_across_polls_is_seen_by_a_later_look() {
        let mut l = look(Tuning::default());
        l.feed(30, 0, POLL);
        let seen = l.feed(0, 0, POLL);
        assert!(seen.0 > 0.2, "{seen:?}");
    }

    #[test]
    fn motion_adds_up_between_takes() {
        let m = Motion::new();
        m.add(3, -2, 120);
        m.add(4, 5, 0);
        assert_eq!(m.take(), (7, 3, 120));
        assert_eq!(m.take(), (0, 0, 0));
    }

    #[test]
    fn buttons_press_the_pad_controls() {
        use super::super::{DOWN, LEFT_SHOULDER, RIGHT_SHOULDER, RIGHT_STICK, UP};
        let p = pad(LEFT_BUTTON, (0.0, 0.0), WheelTo::DPad);
        assert_eq!((p.right_trigger, p.left_trigger, p.buttons), (1.0, 0.0, 0));
        let p = pad(RIGHT_BUTTON | MIDDLE_BUTTON, (0.5, -0.5), WheelTo::DPad);
        assert_eq!((p.left_trigger, p.right_trigger, p.buttons), (1.0, 0.0, RIGHT_STICK));
        assert_eq!((p.right_x, p.right_y), (0.5, -0.5));
        assert_eq!(pad(WHEEL_UP, (0.0, 0.0), WheelTo::DPad).buttons, UP);
        assert_eq!(pad(WHEEL_DOWN, (0.0, 0.0), WheelTo::DPad).buttons, DOWN);
        assert_eq!(pad(WHEEL_UP, (0.0, 0.0), WheelTo::Bumpers).buttons, LEFT_SHOULDER);
        assert_eq!(pad(WHEEL_DOWN, (0.0, 0.0), WheelTo::Bumpers).buttons, RIGHT_SHOULDER);
        assert_eq!(pad(0, (0.0, 0.0), WheelTo::DPad), PadState::default());
    }

    #[test]
    fn each_wheel_notch_is_a_tap_with_a_gap() {
        let mut w = Wheel::default();
        let mut rest = 0;
        // two notches up, then one down, in one go
        assert_eq!(w.step(240, &mut rest, 0), WHEEL_UP);
        assert_eq!(w.step(-120, &mut rest, 40), WHEEL_UP, "held");
        assert_eq!(w.step(0, &mut rest, 80), 0, "gap");
        assert_eq!(w.step(0, &mut rest, 119), 0);
        assert_eq!(w.step(0, &mut rest, 120), WHEEL_DOWN, "the turn back dropped the second up");
        assert_eq!(w.step(0, &mut rest, 200), 0);
        assert_eq!(w.step(0, &mut rest, 1000), 0, "nothing more");
    }

    #[test]
    fn small_wheel_turns_add_up_to_a_notch() {
        let mut w = Wheel::default();
        let mut rest = 0;
        assert_eq!(w.step(60, &mut rest, 0), 0);
        assert_eq!(w.step(60, &mut rest, 8), WHEEL_UP);
    }

    fn surroundings() -> Surroundings {
        Surroundings { enabled: true, in_front: true, menu: false, alt: false, area: (0, 0, 1920, 1080) }
    }

    #[test]
    fn the_cursor_is_taken_in_front_and_let_go_for_focus_menu_and_alt() {
        let mut c = Capture::default();
        let area = (0, 0, 1920, 1080);
        assert_eq!(c.step(surroundings()), Change::Take(0, 0, 1920, 1080));
        assert!(c.taken());
        assert_eq!(c.step(surroundings()), Change::Nothing, "taken once");
        // the F1 menu
        assert_eq!(c.step(Surroundings { menu: true, ..surroundings() }), Change::Let);
        assert!(!c.taken());
        assert_eq!(c.step(Surroundings { menu: true, ..surroundings() }), Change::Nothing);
        assert_eq!(c.step(surroundings()), Change::Take(area.0, area.1, area.2, area.3));
        // Alt held, and Alt+Tab to another window
        assert_eq!(c.step(Surroundings { alt: true, ..surroundings() }), Change::Let);
        assert_eq!(c.step(Surroundings { alt: true, in_front: false, ..surroundings() }), Change::Nothing);
        assert_eq!(c.step(Surroundings { in_front: false, ..surroundings() }), Change::Nothing);
        // back in front: taken again
        assert_eq!(c.step(surroundings()), Change::Take(area.0, area.1, area.2, area.3));
        // the window moves: the area follows
        assert_eq!(
            c.step(Surroundings { area: (10, 20, 1930, 1100), ..surroundings() }),
            Change::Take(10, 20, 1930, 1100)
        );
        // focus lost
        assert_eq!(c.step(Surroundings { in_front: false, ..surroundings() }), Change::Let);
    }

    #[test]
    fn prompt_motion_is_deliberate_latched_and_cleared_on_release() {
        let mut c = Capture::default();
        c.note_motion(10, 0);
        assert!(!c.take_prompt_motion());
        c.step(surroundings());
        c.note_motion(1, 1);
        c.note_motion(1, 1);
        assert!(!c.take_prompt_motion(), "small packets do not accumulate");
        c.note_motion(2, -2);
        c.note_motion(-2, 2);
        assert!(c.take_prompt_motion(), "opposite packets do not cancel the latch");
        assert!(!c.take_prompt_motion(), "each latch is consumed once");
        c.note_motion(i32::MIN, i32::MIN);
        assert!(c.take_prompt_motion(), "extreme values do not overflow");
        c.note_motion(5, 0);
        c.step(Surroundings { in_front: false, ..surroundings() });
        c.step(surroundings());
        assert!(!c.take_prompt_motion(), "old capture motion cannot leak");
    }

    #[test]
    fn off_or_an_empty_window_never_takes_the_cursor() {
        let mut c = Capture::default();
        assert_eq!(c.step(Surroundings { enabled: false, ..surroundings() }), Change::Nothing);
        assert_eq!(c.step(Surroundings { area: (5, 5, 5, 5), ..surroundings() }), Change::Nothing);
        assert!(!c.taken());
    }
}
