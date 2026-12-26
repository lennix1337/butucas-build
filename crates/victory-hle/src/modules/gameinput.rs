//! `gameinput.dll`: input devices from the host. Gamepads come from XInput
//! (host slots 0-3); while none is connected, the keyboard drives one
//! stand-in gamepad (`fallback`; its keys: `victory_gpu::keybinds`). The keyboard is a device of its own
//! too. A poll thread turns host state into readings (a new one per change)
//! and runs device callbacks on connect and disconnect.
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};
use victory_gpu::keybinds::control as bind;

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Devices: host pad slots, the keyboard's stand-in pad, the keyboard.
const PADS: usize = 4;
const FALLBACK: usize = PADS;
const KEYBOARD: usize = PADS + 1;
const DEVICES: usize = PADS + 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 256;
const POLL: Duration = Duration::from_millis(8);

/// The virtual key of a letter, a digit or a key's name as the F1 menu spells it
/// ([`victory_gpu::keybinds::name`], any case), for the scripted keys.
#[cfg_attr(not(windows), allow(dead_code))]
fn key_named(name: &str) -> Option<u8> {
    match name.as_bytes() {
        &[c] if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase()),
        _ => (0x08..=0xFE_u8).find(|&vk| victory_gpu::keybinds::usable(vk) && victory_gpu::keybinds::name(vk).eq_ignore_ascii_case(name)),
    }
}

/// The stand-in pad's buttons by control of `victory_gpu::keybinds`.
const BOUND_BUTTONS: [(usize, u32); 14] = [
    (bind::MENU, MENU),
    (bind::VIEW, VIEW),
    (bind::A, A),
    (bind::B, B),
    (bind::X, X),
    (bind::Y, Y),
    (bind::UP, UP),
    (bind::DOWN, DOWN),
    (bind::LEFT, LEFT),
    (bind::RIGHT, RIGHT),
    (bind::LEFT_SHOULDER, LEFT_SHOULDER),
    (bind::RIGHT_SHOULDER, RIGHT_SHOULDER),
    (bind::LEFT_STICK, LEFT_STICK),
    (bind::RIGHT_STICK, RIGHT_STICK),
];

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// Host input, or a fake in tests.
trait Source: Send {
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize) -> Option<PadState>;
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// Motor speeds: low frequency (left), high frequency (right).
    fn rumble(&mut self, slot: usize, low: u16, high: u16);
    /// The same with the impulse trigger levels (left, right) the title
    /// sends in the fourth and third words of its rumble call. A source with
    /// no trigger motors drops them.
    fn rumble_triggers(&mut self, slot: usize, low: u16, high: u16, _left: u16, _right: u16) {
        self.rumble(slot, low, high);
    }
    /// Zeroes every motor, on the pads by the time it returns (a bounded
    /// wait), and drops later rumble calls: the process is about to end.
    fn stop_rumble(&mut self) {}
    /// Whether the host can really move trigger motors (or stand in for
    /// them): only then are they reported to the title.
    fn supports_trigger_rumble(&self) -> bool {
        false
    }
    /// Whether the pad in host slot `slot` is a Sony pad (read as HID, not
    /// through XInput), as of the last look at it.
    fn sony(&self, _slot: usize) -> bool {
        false
    }
    /// The mouse buttons held down (a bit each: left, right, middle, the
    /// two side buttons); none while the title's window lacks focus.
    fn mouse(&mut self) -> u8 {
        0
    }
    /// What the mouse presses on the stand-in pad ([`mouse`], on with
    /// `VICTORY_MOUSE=1`): motion as the right stick, buttons and wheel.
    fn mouse_pad(&mut self) -> (PadState, bool) {
        (PadState::default(), false)
    }
    /// Whether input was taken from the title since the last look (the F1 menu
    /// opened, our window went out of front, the mouse was let go): a press the
    /// title has not read by then is no longer for it.
    fn interrupted(&mut self) -> bool {
        false
    }
    /// The explicit capture trigger has latched; force the published pad's right stick.
    fn capture_camera(&self) -> bool {
        false
    }
}

pub(crate) mod mouse;
mod taps;

/// The kind of device the player touched last: what the title's button
/// prompts follow (`VICTORY_PROMPTS=auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Used {
    Xbox,
    Sony,
    Keyboard,
}

impl Used {
    fn announce(self) {
        #[cfg(windows)]
        victory_gpu::set_prompt_device(match self {
            Used::Xbox => victory_gpu::PromptDevice::Xbox,
            Used::Sony => victory_gpu::PromptDevice::PlayStation,
            Used::Keyboard => victory_gpu::PromptDevice::Keyboard,
        });
    }
}

/// What the host showed at the last look, to tell which device was touched:
/// a press, a trigger or a stick pushed past a threshold, a key or a mouse
/// button that was not down before. Holding and drift touch nothing.
#[derive(Default)]
struct Touch {
    started: bool,
    pads: [Option<PadState>; PADS],
    keys: Vec<u8>,
    mouse: u8,
}

impl Touch {
    /// A pad read now where it read `was`: something pressed.
    fn pressed(was: &PadState, now: &PadState) -> bool {
        let past = |was: f32, now: f32, at: f32| now.abs() > at && was.abs() <= at;
        now.buttons & !was.buttons != 0
            || past(was.left_trigger, now.left_trigger, 0.3)
            || past(was.right_trigger, now.right_trigger, 0.3)
            || past(was.left_x, now.left_x, 0.5)
            || past(was.left_y, now.left_y, 0.5)
            || past(was.right_x, now.right_x, 0.5)
            || past(was.right_y, now.right_y, 0.5)
    }

    /// The device touched since the last look, if any (the keyboard if
    /// several); at the first look, the first pad there is, or the keyboard.
    fn update(
        &mut self,
        pads: &[Option<PadState>; PADS],
        sony: [bool; PADS],
        keys: &[KeyState],
        mouse: u8,
        mouse_motion: bool,
    ) -> Option<Used> {
        let held: Vec<u8> = keys.iter().map(|k| k.virtual_key).collect();
        let class = |slot: usize| if sony[slot] { Used::Sony } else { Used::Xbox };
        let mut used = None;
        if self.started {
            for (slot, now) in pads.iter().enumerate() {
                if let (Some(was), Some(now)) = (&self.pads[slot], now)
                    && Self::pressed(was, now)
                {
                    used = Some(class(slot));
                }
            }
            if held.iter().any(|k| !self.keys.contains(k)) || mouse & !self.mouse != 0 {
                used = Some(Used::Keyboard);
            }
        } else {
            used = Some(pads.iter().position(Option::is_some).map_or(Used::Keyboard, class));
        }
        if mouse_motion {
            used = Some(Used::Keyboard);
        }
        (self.started, self.pads, self.keys, self.mouse) = (true, *pads, held, mouse);
        used
    }
}

/// The keyboard's pad with `keys` held: each control's key as the F1 menu and the
/// launcher have it now (`victory_gpu::keybinds`, read at every poll, so a change shows at once).
fn fallback(keys: &[KeyState]) -> PadState {
    // 1 while the control's key is held
    let on = |control: usize| {
        let vk = victory_gpu::keybinds::key(control);
        if keys.iter().any(|k| k.virtual_key == vk) { 1.0 } else { 0.0 }
    };
    PadState {
        buttons: BOUND_BUTTONS.iter().filter(|(control, _)| on(*control) != 0.0).fold(0, |all, (_, bit)| all | bit),
        left_trigger: on(bind::LEFT_TRIGGER),
        right_trigger: on(bind::RIGHT_TRIGGER),
        left_x: on(bind::LEFT_STICK_RIGHT) - on(bind::LEFT_STICK_LEFT),
        left_y: on(bind::LEFT_STICK_UP) - on(bind::LEFT_STICK_DOWN),
        right_x: on(bind::RIGHT_STICK_RIGHT) - on(bind::RIGHT_STICK_LEFT),
        right_y: on(bind::RIGHT_STICK_UP) - on(bind::RIGHT_STICK_DOWN),
    }
}

/// Two pads as one: buttons of both, and of each axis and trigger the one
/// pushed further.
fn merged(a: PadState, b: PadState) -> PadState {
    let further = |x: f32, y: f32| if y.abs() > x.abs() { y } else { x };
    PadState {
        buttons: a.buttons | b.buttons,
        left_trigger: further(a.left_trigger, b.left_trigger),
        right_trigger: further(a.right_trigger, b.right_trigger),
        left_x: further(a.left_x, b.left_x),
        left_y: further(a.left_y, b.left_y),
        right_x: further(a.right_x, b.right_x),
        right_y: further(a.right_y, b.right_y),
    }
}

/// Whether a press that falls between two of the title's reads is kept for the
/// next one (on by default; `VICTORY_PAD_TAPS=0` shows the host's state as it
/// is at each look).
fn pad_taps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PAD_TAPS").is_none_or(|v| v != "0"))
}

/// Whether the title sees one pad that is always there, fed by the keyboard
/// and by every host pad (on by default; `VICTORY_ONE_PAD=0` shows each host
/// pad as a device of its own, and the stand-in only while there is none).
/// The title keeps to the pad it started with: with the stand-in taken away
/// when a pad was switched on, it showed its controller-disconnected screen
/// until the pad was off again. It also keeps a pad the host lists twice (its
/// own slot and a remapper's) from being two players.
fn one_pad() -> bool {
    std::env::var_os("VICTORY_ONE_PAD").is_none_or(|v| v != "0")
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize, triggers: bool) -> Device {
        let mut id = [0; 32];
        id[..7].copy_from_slice(b"victory");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency, plus the two trigger motors only when
            // the host backend can drive them (`triggers`).
            rumble_motors: match (index <= FALLBACK, triggers) {
                (true, true) => 0xF,
                (true, false) => 0x3,
                _ => 0,
            },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    slots: [Slot; DEVICES],
    /// Per device, the pad presses the title has not taken ([`taps`]).
    taps: [taps::Taps; DEVICES],
    camera_acknowledged: bool,
    capture_move: Option<(Instant, u8)>,
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// The title sees one pad ([`one_pad`]).
    one_pad: bool,
    /// Which device was touched last, for the prompts.
    touch: Mutex<Touch>,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>, one_pad: bool) -> &'static Hub {
        let triggers = source.supports_trigger_rumble();
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(|index| Device::new(index, triggers)),
            source: Mutex::new(source),
            one_pad,
            touch: Mutex::new(Touch::default()),
            state: Mutex::new(State {
                slots: Default::default(),
                taps: Default::default(),
                camera_acknowledged: false,
                capture_move: None,
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source, one_pad());
        // The title's pad-button icons show the keys in use (read at each draw); the mouse's controls when it looks.
        #[cfg(windows)]
        victory_gpu::set_mouse_prompts(mouse::enabled());
        hub.poll();
        std::thread::spawn(move || {
            // (Its callbacks are the title's.)
            #[cfg(windows)]
            super::placement::title_thread();
            loop {
                std::thread::sleep(POLL);
                hub.poll();
            }
        });
        hub
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        let (pads, keys, sony, mouse, (stand_in, mouse_motion), capture_camera, interrupted) = {
            let mut source = lock(&self.source);
            let pads: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let sony: [bool; PADS] = std::array::from_fn(|slot| source.sony(slot));
            // (The interruption after the mouse's look, which is where it is let go.)
            (pads, source.keys(), sony, source.mouse(), source.mouse_pad(), source.capture_camera(), source.interrupted())
        };
        if let Some(used) = lock(&self.touch).update(&pads, sony, &keys, mouse, mouse_motion) {
            used.announce();
        }
        let (events, acknowledge_camera) = {
            let mut state = self.state();
            if interrupted {
                state.taps.iter_mut().for_each(taps::Taps::forget);
            }
            state.poll(&self.devices, self.one_pad, pads, keys, stand_in, capture_camera)
        };
        if acknowledge_camera {
            #[cfg(windows)]
            victory_gpu::fg::camera_motion_acknowledged();
            tracing::info!(target: "victory_hle::modules::gameinput::host", "capture camera trigger activated");
        }
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

// A distinct diagnostic, never a replacement for the rotating ladder.
// Times are relative to the first active input poll, not process launch.
// End with neutral sticks; never continue moving for the rest of the run.
fn capture_move_phase(elapsed: Duration) -> (u8, f32, f32) {
    match elapsed.as_millis() {
        0..=1999 => (0, 0.0, 0.0),
        2000..=7999 => (1, 0.0, 1.0),
        8000..=9999 => (2, 0.0, 0.0),
        10000..=15999 => (3, 1.0, 0.0),
        _ => (4, 0.0, 0.0),
    }
}

fn capture_move_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CAPTURE_MOVE_DIAG").is_some_and(|v| v == "1"))
}

impl State {
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        one_pad: bool,
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        mouse: PadState,
        capture_camera: bool,
    ) -> (Vec<Event>, bool) {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        let stand_in = merged(fallback(&keys), mouse);
        // Apply after merging, so a remapped key, opposing stick or mouse
        // cannot cancel the capture's horizontal rotation.
        let movement = if capture_camera && capture_move_enabled() {
            let (start, previous) = self.capture_move.get_or_insert_with(|| (Instant::now(), u8::MAX));
            let elapsed = start.elapsed();
            let (phase, x, y) = capture_move_phase(elapsed);
            let changed = *previous != phase;
            *previous = phase;
            Some((phase, x, y, changed, elapsed))
        } else {
            None
        };
        let pad_value = |mut pad: PadState| {
            if let Some((_, x, y, _, _)) = movement {
                pad.left_x = x;
                pad.left_y = y;
                pad.right_x = 0.0;
                pad.right_y = 0.0;
            } else if capture_camera {
                pad.right_x = 1.0;
                pad.right_y = 0.0;
            }
            Value::Pad(pad)
        };
        if one_pad {
            let pad = pads.into_iter().flatten().fold(stand_in, merged);
            self.update(devices, FALLBACK, Some(pad_value(pad)), now, &mut events);
        } else {
            let any_pad = pads.iter().any(Option::is_some);
            for (slot, pad) in pads.into_iter().enumerate() {
                self.update(devices, slot, pad.map(pad_value), now, &mut events);
            }
            let fallback = (!any_pad).then(|| pad_value(stand_in));
            self.update(devices, FALLBACK, fallback, now, &mut events);
        }
        self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
        // At least one pad is connected in either device mode. Acknowledge
        // only after the overridden pad value is in its reading history.
        let acknowledge = capture_camera && !self.camera_acknowledged;
        self.camera_acknowledged |= capture_camera;
        if let Some((phase, x, y, true, elapsed)) = movement {
            tracing::info!(target: "victory_hle::modules::gameinput::host", phase, left_x = x, left_y = y,
                elapsed_ms = elapsed.as_millis() as u64, "capture movement diagnostic pad phase published (not observed player movement)");
        }
        (events, acknowledge)
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let value = match value {
            Some(Value::Pad(pad)) if pad_taps() => Some(Value::Pad(self.taps[index].poll(pad, now))),
            None => {
                // (A pad that comes back brings no old press with it.)
                self.taps[index] = Default::default();
                None
            }
            value => value,
        };
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::info!(device = index, connected = !was, "input device");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

#[cfg(windows)]
fn host() -> Box<dyn Source> {
    Box::new(host::Host::new())
}

#[cfg(not(windows))]
fn host() -> Box<dyn Source> {
    struct Nothing;
    impl Source for Nothing {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            None
        }
        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumble(&mut self, _: usize, _: u16, _: u16) {}
    }
    Box::new(Nothing)
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| {
    let hub = Hub::start(host());
    let _ = STARTED.set(hub);
    hub
});

/// [`HUB`] once it exists, for [`stop_rumble`], which must not start it.
static STARTED: OnceLock<&'static Hub> = OnceLock::new();

/// Stops every pad's motors for good. Every way out of the process calls
/// this: a pad keeps its last levels after the process that set them is gone.
/// Gives up after 200 ms of another thread in the source, so that no way out
/// can hang here.
pub(crate) fn stop_rumble() {
    let Some(hub) = STARTED.get() else {
        return;
    };
    let until = Instant::now() + Duration::from_millis(200);
    loop {
        match hub.source.try_lock() {
            Ok(mut source) => return source.stop_rumble(),
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner().stop_rumble(),
            Err(TryLockError::WouldBlock) if Instant::now() < until => std::thread::yield_now(),
            Err(TryLockError::WouldBlock) => return,
        }
    }
}

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::info!("GameInputCreate");
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!(id = "E-HLE-GAMEINPUT-INPUT-QUERYINTERFACE-IMPLEMENTED", "input QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    // XeLL sleeps before picking the title's input, and before the hub lock.
    #[cfg(windows)]
    if kind & (GAMEPAD_KIND | KEYBOARD_KIND) != 0 {
        victory_gpu::frame::xess_input_sampling(kind, crate::runtime::main_image().unwrap_or(0));
    }
    #[cfg(windows)]
    let native_ticket = if kind == KEYBOARD_KIND && victory_gpu::native_reflex::admitted() {
        victory_gpu::frame::native_reflex_input_begin(kind, crate::runtime::main_image().unwrap_or(0))
    } else { None };
    // `VICTORY_REFLEX` by itself: a pad or keyboard reading with somewhere
    // to put it can open the frame's simulation, which is where Reflex
    // sleeps and sends the simulation's start and input sample. Before our
    // lock (our poll thread must not wait for the sleep) and before the
    // reading is picked (after a sleep it is fresher). Nothing without the
    // switch; with the title's tick hooked the tick opens it instead.
    #[cfg(windows)]
    if !out.is_null() && kind & (GAMEPAD_KIND | KEYBOARD_KIND) != 0 {
        victory_gpu::streamline::input_sampling();
    }
    let hub = hub(this);
    let mut state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => {
                drop(state);
                #[cfg(windows)]
                victory_gpu::frame::native_reflex_input_end(native_ticket, false);
                return fail(out, E_INVALIDARG);
            }
            Some(i) if !state.slots[i].connected => {
                drop(state);
                #[cfg(windows)]
                victory_gpu::frame::native_reflex_input_end(native_ticket, false);
                return fail(out, DEVICE_DISCONNECTED);
            }
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "current reading"
    );
    let result = hand(out, found);
    // The pad state the title now has: its presses are taken.
    let taken = found.and_then(|r| match &r.value {
        Value::Pad(pad) => hub.index(r.device).map(|i| (i, *pad)),
        Value::Keys(_) => None,
    });
    if result == S_OK && let Some((i, pad)) = taken {
        state.taps[i].read(&pad);
    }
    drop(state);
    #[cfg(windows)]
    victory_gpu::frame::native_reflex_input_end(native_ticket, result == S_OK);
    result
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    hand(out, history.iter().rev().find(|r| r.timestamp <= time))
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!(id = "E-HLE-GAMEINPUT-INPUT-READING-CALLBACKS-NEVER", "input reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::info!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input device callback"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!(id = "E-HLE-GAMEINPUT-INPUT-DISPATCHER-IMPLEMENTED", "input dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!(id = "E-HLE-GAMEINPUT-AGGREGATE-INPUT-DEVICE-IMPLEMENTED", "aggregate input device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// The four levels are the two body motors and the two impulse triggers; the
// triggers reach the host through `Source::rumble_triggers` (Windows.Gaming.
// Input for Xbox pads, folded onto the body motors for a DualShock 4).
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    let one_pad = device.hub().one_pad;
    if device.index >= PADS && !(one_pad && device.index == FALLBACK) {
        return;
    }
    let [low, high, left, right] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    let mut source = lock(&device.hub().source);
    if one_pad {
        // The one pad is every host pad.
        for slot in 0..PADS {
            if source.pad(slot).is_some() {
                source.rumble_triggers(slot, speed(low), speed(high), speed(left), speed(right));
            }
        }
    } else {
        source.rumble_triggers(
            device.index,
            speed(low),
            speed(high),
            speed(left),
            speed(right),
        );
    }
}
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        id = "E-OBJ-METHOD-UNIMPLEMENTED",
        "input device method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

#[cfg(windows)]
mod ds4;
#[cfg(windows)]
mod triggers;

/// Detect a PlayStation pad before the title loads its button-icon movie.
/// This also recognises a Sony pad when an XInput pad is attached beside it.
#[cfg(windows)]
pub fn playstation_pad_present() -> bool {
    ds4::present()
}

/// Host input: XInput pads, a DualShock 4 ([`ds4`]), the keyboard while our
/// process has focus.
#[cfg(windows)]
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow; look again this often.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// The host slot a DualShock 4 shows in while XInput leaves it empty
    /// (the last: XInput fills them from the first).
    const DS4_SLOT: usize = PADS - 1;

    /// VICTORY_CAPTURE_CAMERA_TRIGGER: a unique, initially absent absolute
    /// marker outside the source tree. the capture runner creates it after
    /// proving gameplay; from then on the published pad's right stick is
    /// held right directly, without relying on the player's key bindings.
    enum CaptureCamera {
        Disabled,
        Waiting { marker: std::path::PathBuf, next: Instant },
        Active,
    }

    impl Default for CaptureCamera {
        fn default() -> Self {
            let Some(marker) = std::env::var_os("VICTORY_CAPTURE_CAMERA_TRIGGER") else {
                return Self::Disabled;
            };
            let camera = Self::new(marker.into(), Instant::now());
            if matches!(camera, Self::Disabled) {
                tracing::info!("capture camera trigger rejected");
            }
            camera
        }
    }

    impl CaptureCamera {
        const RECHECK: Duration = Duration::from_millis(200);

        fn new(marker: std::path::PathBuf, now: Instant) -> Self {
            if marker.is_absolute()
                && marker.file_name().is_some()
                && victory_core::ensure_outside_repo(&marker).is_ok()
                && std::fs::symlink_metadata(&marker)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                Self::Waiting { marker, next: now }
            } else {
                Self::Disabled
            }
        }

        /// the input poll thread checks once per interval, never again
        /// after activation. true means the marker was accepted, not that a
        /// pad reading has been published yet.
        fn poll(&mut self, now: Instant) -> bool {
            if let Self::Waiting { marker, next } = self
                && now >= *next
            {
                *next = now + Self::RECHECK;
                if std::fs::symlink_metadata(&*marker).is_ok_and(|m| m.is_file())
                    && victory_core::ensure_outside_repo(marker).is_ok()
                {
                    *self = Self::Active;
                    return true;
                }
            }
            false
        }

        fn keys(&self, navigation: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
            match self {
                Self::Disabled => navigation(),
                Self::Waiting { .. } => {
                    let mut keys = navigation();
                    keys.retain(|&vk| vk == 0x0D);
                    keys
                }
                Self::Active => Vec::new(),
            }
        }
    }

    #[derive(Default)]
    pub(super) struct Host {
        /// The slots whose pad is a Sony pad now.
        sony: [bool; PADS],
        empty_until: [Option<Instant>; PADS],
        /// Started with the first look at its slot.
        ds4: Option<super::ds4::Reader>,
        /// Started at the first poll with `VICTORY_MOUSE=1`.
        mouse: Option<super::mouse::Mouse>,
        camera: CaptureCamera,
        /// Sets Xbox pads' motors, triggers included, off the title's
        /// thread; `None` with `VICTORY_TRIGGER_RUMBLE=0` or without WinRT.
        triggers: Option<super::triggers::Triggers>,
        /// A DualShock 4 was there at the start: its body motors stand in
        /// for the triggers it lacks.
        dualshock4: bool,
        /// The process is ending ([`Source::stop_rumble`]): the title's
        /// threads still run, and their rumble calls no longer reach a pad.
        quiet: bool,
        /// The F1 menu was open, and no window of ours in front, at the last look.
        away: [bool; 2],
    }

    impl Host {
        pub(super) fn new() -> Host {
            let mut host = Host::default();
            if super::triggers::enabled() {
                host.triggers = super::triggers::Triggers::start();
                host.dualshock4 = super::ds4::dualshock4_present();
            }
            host
        }

        /// What stands in an empty XInput slot.
        fn empty(&mut self, slot: usize) -> Option<PadState> {
            if slot != DS4_SLOT {
                return None;
            }
            self.sony[slot] = false;
            let mut pad = self.ds4.get_or_insert_with(super::ds4::Reader::start).pad()?;
            // The scripted keys press its buttons too, as the first XInput
            // pad's (`VICTORY_KEYS`): the title's start screen listens to
            // the pad that is there.
            pad.buttons |= self.scripted_buttons();
            self.sony[slot] = true;
            Some(pad)
        }

        /// The pad buttons of the navigation keys, by the stand-in pad's keys.
        fn scripted_buttons(&self) -> u32 {
            if matches!(self.camera, CaptureCamera::Active) {
                return 0;
            }
            let held: Vec<KeyState> = self.camera.keys(scripted)
                .into_iter()
                .map(|virtual_key| KeyState {
                    virtual_key,
                    ..Default::default()
                })
                .collect();
            fallback(&held).buttons
        }
    }

    impl Source for Host {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            // the hub polls slot zero first, before the other pads and keys.
            if slot == 0 && matches!(self.camera, CaptureCamera::Waiting { .. }) {
                self.camera.poll(Instant::now());
            }
            if self.empty_until[slot].is_some_and(|until| Instant::now() < until) {
                return self.empty(slot);
            }
            let mut state = XINPUT_STATE::default();
            // SAFETY: room for the state.
            if unsafe { XInputGetState(slot as u32, &mut state) } != 0 {
                self.empty_until[slot] = Some(Instant::now() + EMPTY_SLOT_RECHECK);
                return self.empty(slot);
            }
            self.empty_until[slot] = None;
            self.sony[slot] = false;
            #[allow(unused_mut)]
            let mut pad = convert(&state.Gamepad);
            // The scripted keys (`VICTORY_KEYS`) also press the first
            // pad's buttons, by the stand-in pad's table: with a real pad
            // connected the stand-in is not there, and a title that listens
            // to the pad (the title's start screen) saw nothing.
            if slot == 0 {
                pad.buttons |= self.scripted_buttons();
            }
            Some(pad)
        }

        fn keys(&mut self) -> Vec<KeyState> {
            // The F1 settings menu takes the keyboard while it is shown.
            if victory_gpu::SETTINGS_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
                return Vec::new();
            }
            let mut down = self.camera.keys(scripted);
            if focused() {
                // Left/right modifier keys only, as devices report them; no
                // mouse buttons (below 0x08).
                let held: Vec<u8> = (0x08..=0xFE_u8)
                    .filter(|vk| !(0x10..=0x12).contains(vk) && !down.contains(vk))
                    // SAFETY: plain queries.
                    .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
                    .collect();
                down.extend(held);
            }
            down.into_iter()
                .map(|vk| KeyState {
                    // SAFETY: plain query.
                    scan_code: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },
                    virtual_key: vk,
                    // shortcut: no characters (code point 0);
                    // the title reads scan codes and virtual keys only.
                    ..Default::default()
                })
                .collect()
        }

        fn sony(&self, slot: usize) -> bool {
            self.sony[slot]
        }

        fn capture_camera(&self) -> bool {
            matches!(self.camera, CaptureCamera::Active)
        }

        fn interrupted(&mut self) -> bool {
            // The moment it happens, not for as long as it lasts: a pad is
            // read without the focus too, and keeps its presses there.
            let away = [victory_gpu::SETTINGS_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed), !focused()];
            let was = std::mem::replace(&mut self.away, away);
            self.mouse.as_ref().is_some_and(super::mouse::Mouse::let_go) || away.iter().zip(was).any(|(&is, was)| is && !was)
        }

        fn mouse(&mut self) -> u8 {
            if !focused() {
                return 0;
            }
            buttons()
        }

        fn mouse_pad(&mut self) -> (PadState, bool) {
            if !super::mouse::enabled() {
                return (PadState::default(), false);
            }
            let held = buttons();
            self.mouse.get_or_insert_with(super::mouse::Mouse::new).pad(held)
        }

        fn supports_trigger_rumble(&self) -> bool {
            self.triggers.as_ref().is_some_and(|t| t.present()) || self.dualshock4
        }

        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            self.rumble_triggers(slot, low, high, 0, 0);
        }

        fn stop_rumble(&mut self) {
            self.quiet = true;
            // The two threads that write motors first, each waited for; then
            // XInput for every slot, from here.
            if let Some(triggers) = &self.triggers {
                triggers.stop();
            }
            if let Some(ds4) = &self.ds4 {
                ds4.stop();
            }
            let still = XINPUT_VIBRATION::default();
            for slot in 0..PADS {
                // SAFETY: a valid vibration; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &still) };
            }
        }

        fn rumble_triggers(&mut self, slot: usize, low: u16, high: u16, left: u16, right: u16) {
            if self.quiet {
                return;
            }
            // A Sony pad in its stand-in slot is not one of XInput's.
            if self.sony[slot] {
                if let Some(ds4) = &self.ds4 {
                    let (left, right) = if self.dualshock4 { (left, right) } else { (0, 0) };
                    ds4.rumble(low, high, left, right);
                }
                return;
            }
            if let Some(triggers) = &self.triggers {
                triggers.rumble(slot, [low, high, left, right]);
                return;
            }
            let speeds = XINPUT_VIBRATION {
                wLeftMotorSpeed: low,
                wRightMotorSpeed: high,
            };
            // SAFETY: a valid vibration; an empty slot just fails.
            unsafe { XInputSetState(slot as u32, &speeds) };
        }
    }

    /// The mouse buttons held: left, right, middle, the two side buttons.
    fn buttons() -> u8 {
        [0x01, 0x02, 0x04, 0x05, 0x06]
            .iter()
            .enumerate()
            // SAFETY: plain queries.
            .filter(|&(_, &vk)| unsafe { GetAsyncKeyState(vk) } < 0)
            .fold(0, |all, (bit, _)| all | 1 << bit)
    }

    /// Debugging aid: `VICTORY_KEYS=<seconds>:<key>,...` holds each key for
    /// 0.2 s that long after input starts (`<from>-<to>:<key>`: all that
    /// time), with or without focus. A key is a letter, a digit, or a name
    /// by name (`Enter`, `Space`, `Esc`, ...; [`key_named`]).
    fn scripted() -> Vec<u8> {
        static SCRIPT: LazyLock<(Instant, Vec<(Duration, Duration, u8)>)> = LazyLock::new(|| {
            let list = std::env::var("VICTORY_KEYS").unwrap_or_default();
            let keys = list.split(',').filter_map(|entry| {
                let (at, key) = entry.split_once(':')?;
                let vk = key_named(key.trim())?;
                let time = |t: &str| Duration::try_from_secs_f64(t.trim().parse().ok()?).ok();
                let (from, to) = match at.split_once('-') {
                    Some((from, to)) => (time(from)?, time(to)?),
                    None => (time(at)?, time(at)? + Duration::from_millis(200)),
                };
                Some((from, to, vk))
            });
            (Instant::now(), keys.collect())
        });
        let (start, keys) = &*SCRIPT;
        let now = start.elapsed();
        keys.iter()
            .filter(|&&(from, to, _)| (from..to).contains(&now))
            .map(|&(_, _, vk)| vk)
            .collect()
    }

    /// The foreground window is one of ours (the title's or our fallback).
    fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

    #[test]
    fn capture_camera_waits_for_marker_and_latches_without_scripted_keys() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("camera");
        let now = Instant::now();
        let mut camera = CaptureCamera::new(marker.clone(), now);
        let navigate = || vec![0x0D, b'L', b'W'];
        assert_eq!(camera.keys(navigate), [0x0D]);
        assert!(!camera.poll(now));
        std::fs::write(&marker, []).unwrap();
        assert!(!camera.poll(now + Duration::from_millis(199)));
        assert_eq!(camera.keys(navigate), [0x0D]);
        assert!(camera.poll(now + CaptureCamera::RECHECK));
        assert!(camera.keys(|| panic!("navigation must stop")).is_empty());
        std::fs::remove_file(marker).unwrap();
        assert!(!camera.poll(now + Duration::from_secs(2)));
        assert!(camera.keys(navigate).is_empty());
    }

    #[test]
    fn capture_camera_refuses_stale_relative_and_repo_markers() {
        let directory = tempfile::tempdir().unwrap();
        let stale = directory.path().join("camera");
        std::fs::write(&stale, []).unwrap();
        let now = Instant::now();
        let inside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("camera");
        for marker in [stale, "camera".into(), inside] {
            let mut camera = CaptureCamera::new(marker, now);
            assert!(matches!(camera, CaptureCamera::Disabled));
            assert!(!camera.poll(now));
            assert_eq!(camera.keys(|| vec![0x0D]), [0x0D]);
        }
    }

    #[test]
    fn host_pads_convert_to_console_pads() {
        let pad = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_START | XINPUT_GAMEPAD_DPAD_LEFT,
            bLeftTrigger: 255,
            sThumbLX: -32768,
            sThumbLY: 32767,
            ..Default::default()
        };
        let state = convert(&pad);
        assert_eq!(state.buttons, A | MENU | LEFT);
        assert_eq!(
            (
                state.left_trigger,
                state.left_x,
                state.left_y,
                state.right_x
            ),
            (1.0, -1.0, 1.0, 0.0)
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::HleResolver;
    use crate::HostPolicy;
    use victory_loader::Provenance;
    use victory_pe::ImportSymbol;

    #[derive(Default)]
    struct FakeHost {
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        rumble: Vec<(usize, u16, u16)>,
        mouse: PadState,
        capture_camera: bool,
    }

    struct Fake(Arc<Mutex<FakeHost>>);

    impl Source for Fake {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            self.0.lock().unwrap().pads[slot]
        }
        fn keys(&mut self) -> Vec<KeyState> {
            self.0.lock().unwrap().keys.clone()
        }
        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            self.0.lock().unwrap().rumble.push((slot, low, high));
        }
        fn mouse_pad(&mut self) -> (PadState, bool) {
            (self.0.lock().unwrap().mouse, false)
        }
        fn capture_camera(&self) -> bool {
            self.0.lock().unwrap().capture_camera
        }
    }

    fn pad_with(buttons: u32) -> Option<PadState> {
        Some(PadState { buttons, ..Default::default() })
    }

    /// The device each look at the host says was touched: the first look's
    /// device, then a change only for a press.
    #[test]
    fn the_prompts_follow_the_last_device_touched() {
        let none = [None; PADS];
        let sony_slot = |s: usize| std::array::from_fn(|i| i == s);
        let mut t = Touch::default();
        // First look: the first pad's kind, else the keyboard.
        assert_eq!(Touch::default().update(&none, [false; PADS], &[], 0, false), Some(Used::Keyboard));
        let mut pads = none;
        pads[1] = pad_with(0);
        assert_eq!(Touch::default().update(&pads, [false; PADS], &[], 0, false), Some(Used::Xbox));
        let mut sony_pads = none;
        sony_pads[3] = pad_with(0);
        assert_eq!(Touch::default().update(&sony_pads, sony_slot(3), &[], 0, false), Some(Used::Sony));
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), Some(Used::Xbox));
        // Nothing touched: nothing said.
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), None);
        // A key: the keyboard; held, nothing more.
        assert_eq!(t.update(&pads, [false; PADS], &[key(b'E')], 0, false), Some(Used::Keyboard));
        assert_eq!(t.update(&pads, [false; PADS], &[key(b'E')], 0, false), None);
        // The Xbox pad's button: the Xbox pad. Held: nothing.
        pads[1] = pad_with(A);
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), Some(Used::Xbox));
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), None);
        // The Sony pad's: a Sony pad.
        let mut both = pads;
        both[3] = pad_with(0);
        assert_eq!(t.update(&both, sony_slot(3), &[], 0, false), None, "a pad that came is not a press");
        both[3] = pad_with(B);
        assert_eq!(t.update(&both, sony_slot(3), &[], 0, false), Some(Used::Sony));
        // A mouse button is the keyboard's.
        assert_eq!(t.update(&both, sony_slot(3), &[], 1, false), Some(Used::Keyboard));
        assert_eq!(t.update(&both, sony_slot(3), &[], 1, false), None);
    }

    #[test]
    fn raw_mouse_motion_takes_prompt_priority_without_a_mouse_button() {
        let mut t = Touch::default();
        let mut pads = [None; PADS];
        pads[0] = pad_with(0);
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), Some(Used::Xbox));
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, true), Some(Used::Keyboard));
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), None);
        pads[0] = pad_with(A);
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, true), Some(Used::Keyboard));
        assert_eq!(t.update(&pads, [false; PADS], &[], 0, false), None);
    }

    #[test]
    fn drift_and_held_triggers_touch_nothing_but_a_push_does() {
        let mut t = Touch::default();
        let mut pads = [None; PADS];
        pads[0] = pad_with(0);
        t.update(&pads, [false; PADS], &[], 0, false);
        let mut at = |p: PadState| {
            pads[0] = Some(p);
            t.update(&pads, [false; PADS], &[], 0, false)
        };
        assert_eq!(at(PadState { left_x: 0.2, right_y: -0.3, ..Default::default() }), None);
        assert_eq!(at(PadState { left_trigger: 0.2, ..Default::default() }), None);
        assert_eq!(at(PadState { left_trigger: 0.9, ..Default::default() }), Some(Used::Xbox));
        assert_eq!(at(PadState { left_trigger: 1.0, ..Default::default() }), None);
        assert_eq!(at(PadState { left_x: 0.9, ..Default::default() }), Some(Used::Xbox));
    }

    fn fake() -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        fake_with(false)
    }

    fn fake_with(one_pad: bool) -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        let host = Arc::new(Mutex::new(FakeHost::default()));
        let hub = Hub::new(Box::new(Fake(Arc::clone(&host))), one_pad);
        hub.poll();
        (hub, host)
    }

    fn key(virtual_key: u8) -> KeyState {
        KeyState {
            scan_code: u32::from(virtual_key) + 0x100,
            virtual_key,
            ..Default::default()
        }
    }

    fn slot<F: Copy, T>(object: *const T, offset: usize) -> F {
        // SAFETY: our objects start with their table, which has the slot.
        let f = unsafe { *(*(object as *const *const *const ())).add(offset / 8) };
        // SAFETY: the caller names the slot's signature.
        unsafe { std::mem::transmute_copy(&f) }
    }

    /// Device callbacks seen: device index, current and previous status.
    type Log = Mutex<Vec<(usize, u32, u32)>>;

    extern "system" fn record(
        _token: u64,
        context: *mut c_void,
        device: *const Device,
        _timestamp: u64,
        current: u32,
        previous: u32,
    ) {
        // SAFETY: the test passes its log and one of the hub's devices.
        let (log, index) = unsafe { (&*(context as *const Log), (*device).index) };
        log.lock().unwrap().push((index, current, previous));
    }

    fn register(hub: &Hub, kind: u32, enumeration: u32, log: &Log) -> u64 {
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let mut token = 0;
        let context = log as *const Log as *mut c_void;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let hr = register(
            &hub.object,
            std::ptr::null(),
            kind,
            1,
            enumeration,
            context,
            Some(record),
            &mut token,
        );
        assert_eq!(hr, S_OK);
        assert_ne!(token, 0);
        token
    }

    fn result(hr: HRESULT, out: *const c_void) -> Result<*const Reading, HRESULT> {
        if hr == S_OK {
            Ok(out.cast())
        } else {
            assert!(out.is_null());
            Err(hr)
        }
    }

    fn current(hub: &Hub, kind: u32, device: usize) -> Result<*const Reading, HRESULT> {
        type Current = extern "system" fn(This, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let hr = slot::<Current, _>(&hub.object, 0x20)(
            &hub.object,
            kind,
            &hub.devices[device],
            &mut out,
        );
        result(hr, out)
    }

    fn walk(hub: &Hub, offset: usize, from: *const Reading) -> Result<*const Reading, HRESULT> {
        type Walk = extern "system" fn(This, *const Reading, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let device = reading(from).device;
        let hr =
            slot::<Walk, _>(&hub.object, offset)(&hub.object, from, GAMEPAD_KIND, device, &mut out);
        result(hr, out)
    }

    fn pad(reading: *const Reading) -> PadState {
        let mut state = PadState::default();
        let get =
            slot::<extern "system" fn(*const Reading, *mut PadState) -> bool, _>(reading, 0xb0);
        assert!(get(reading, &mut state));
        state
    }

    fn stamp(reading: *const Reading) -> (u64, u64) {
        let time = slot::<extern "system" fn(*const Reading) -> u64, _>(reading, 0x28);
        let sequence = slot::<extern "system" fn(*const Reading, u32) -> u64, _>(reading, 0x20);
        (time(reading), sequence(reading, GAMEPAD_KIND))
    }

    fn release(reading: *const Reading) {
        slot::<extern "system" fn(*const Reading) -> u32, _>(reading, 0x10)(reading);
    }

    #[test]
    fn ordinal_one_resolves_to_create() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("GameInput.dll", &ImportSymbol::Ordinal(1)),
            Some(Provenance::Hle)
        );
        assert_eq!(r.classify("GameInput.dll", &ImportSymbol::Ordinal(2)), None);
    }

    #[test]
    fn pads_connect_report_and_disconnect() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        // Blocking enumeration ran before registration returned: with no
        // host pad the keyboard's stand-in is the only one.
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            left_x: 0.5,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[1..],
            [(1, STATUS_CONNECTED, 0), (FALLBACK, 0, STATUS_CONNECTED)]
        );

        let first = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(first).buttons, A);
        assert_eq!(pad(first).left_x, 0.5);
        // No change, no new reading.
        hub.poll();
        let again = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(again, first);
        release(again);

        std::thread::sleep(Duration::from_millis(2));
        host.lock().unwrap().pads[1].as_mut().unwrap().buttons = B;
        hub.poll();
        let second = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(second).buttons, B);
        let (t1, s1) = stamp(first);
        let (t2, s2) = stamp(second);
        assert!(t2 > t1 && s2 == s1 + 1);
        assert!(t2 <= now());

        // The title's edge check: previous of current, and back again.
        assert_eq!(walk(hub, 0x30, second), Ok(first));
        assert_eq!(walk(hub, 0x28, first), Ok(second));
        assert_eq!(walk(hub, 0x28, second), Err(READING_NOT_FOUND));
        assert_eq!(walk(hub, 0x30, first), Err(READING_NOT_FOUND));
        for r in [first, first, second, second] {
            release(r);
        }

        host.lock().unwrap().pads[1] = None;
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[3..],
            [(1, 0, STATUS_CONNECTED), (FALLBACK, STATUS_CONNECTED, 0)]
        );
        assert_eq!(current(hub, GAMEPAD_KIND, 1), Err(DEVICE_DISCONNECTED));
        // The stand-in is back, at rest.
        let rest = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(rest), PadState::default());
        release(rest);
    }

    #[test]
    fn keys_feed_the_keyboard_and_the_stand_in_pad() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, KEYBOARD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(KEYBOARD, STATUS_CONNECTED, 0)]);

        use victory_gpu::keybinds::key as bound;
        let keys = vec![key(bound(bind::LEFT_STICK_UP)), key(bound(bind::A)), key(bound(bind::RIGHT_STICK_RIGHT)), key(bound(bind::RIGHT_TRIGGER))];
        host.lock().unwrap().keys = keys.clone();
        hub.poll();
        let r = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        let count = slot::<extern "system" fn(*const Reading) -> u32, _>(r, 0x70);
        let state =
            slot::<extern "system" fn(*const Reading, u32, *mut KeyState) -> u32, _>(r, 0x78);
        assert_eq!(count(r), 4);
        let mut got = [KeyState::default(); 8];
        assert_eq!(state(r, 8, got.as_mut_ptr()), 4);
        assert_eq!(got[..4], keys[..]);
        release(r);

        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(
            pad(r),
            PadState {
                buttons: A,
                left_y: 1.0,
                right_x: 1.0,
                right_trigger: 1.0,
                ..Default::default()
            }
        );
        release(r);
        // A keyboard reading is no gamepad reading.
        assert_eq!(current(hub, GAMEPAD_KIND, KEYBOARD), Err(READING_NOT_FOUND));
    }

    /// The mouse presses the stand-in pad with the keyboard, and its stick
    /// gives way to a real pad's when that is pushed further.
    #[test]
    fn the_mouse_joins_the_keyboard_and_the_pads() {
        let (hub, host) = fake_with(true);
        host.lock().unwrap().keys = vec![key(victory_gpu::keybinds::key(bind::RIGHT_TRIGGER)), key(victory_gpu::keybinds::key(bind::RIGHT_STICK_UP))];
        host.lock().unwrap().mouse =
            PadState { left_trigger: 1.0, right_x: 0.4, right_y: 0.3, buttons: RIGHT_STICK, ..Default::default() };
        hub.poll();
        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(
            pad(r),
            PadState {
                buttons: RIGHT_STICK,
                left_trigger: 1.0,
                right_trigger: 1.0,
                right_x: 0.4,
                right_y: 1.0,
                ..Default::default()
            }
        );
        release(r);
        // a real pad pushed further than the mouse wins the axis
        host.lock().unwrap().pads[0] = Some(PadState { right_x: -0.9, ..Default::default() });
        hub.poll();
        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(r).right_x, -0.9);
        release(r);
    }

    /// Every control of the pad has a key that works it and only it, and a key changed
    /// in the menu works its control at the next poll.
    #[test]
    fn every_pad_control_has_a_key_and_a_rebound_key_works() {
        use victory_gpu::keybinds::{BINDS, key as bound};
        let mut buttons = 0;
        for (control, _) in BINDS.iter().enumerate() {
            let pad = fallback(&[key(bound(control))]);
            assert_ne!(pad, PadState::default(), "{} does nothing", BINDS[control].var);
            buttons |= pad.buttons;
        }
        assert_eq!(buttons, 0x3FFF, "a button without a key");
        let all: Vec<KeyState> = (0..BINDS.len()).map(|c| key(bound(c))).collect();
        let all = fallback(&all);
        assert_eq!((all.left_trigger, all.right_trigger), (1.0, 1.0));
        // Opposite directions cancel out.
        assert_eq!((all.left_x, all.left_y, all.right_x, all.right_y), (0.0, 0.0, 0.0, 0.0));

        // a key that no control has does nothing; once it is the A button's, it presses A
        let spare = (b'0'..=b'9').find(|&vk| (0..BINDS.len()).all(|c| bound(c) != vk)).unwrap();
        assert_eq!(fallback(&[key(spare)]), PadState::default());
        let was = bound(victory_gpu::keybinds::control::A);
        victory_gpu::keybinds::set(victory_gpu::keybinds::control::A, spare);
        assert_eq!(fallback(&[key(spare)]).buttons, A);
        victory_gpu::keybinds::set(victory_gpu::keybinds::control::A, was);
    }

    #[test]
    fn scripted_keys_are_named_as_the_menu_spells_them() {
        assert_eq!(key_named("Enter"), Some(0x0D));
        assert_eq!(key_named("space"), Some(0x20));
        assert_eq!(key_named("x"), Some(b'X'));
        assert_eq!(key_named("7"), Some(b'7'));
        assert_eq!(key_named("Nothing"), None);
    }

    /// A press let go before the title read is in its next reading, two are
    /// two, and a held button and a release pass as they are.
    #[test]
    fn a_press_between_two_reads_reaches_the_title_once() {
        let (hub, host) = fake_with(true);
        let press = |buttons, right_trigger| {
            host.lock().unwrap().pads[0] = Some(PadState { buttons, right_trigger, ..Default::default() });
            hub.poll();
        };
        let read = || {
            let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
            let state = pad(r);
            release(r);
            (state.buttons, state.right_trigger)
        };
        assert_eq!(read(), (0, 0.0));
        press(A, 0.8);
        press(0, 0.0);
        assert_eq!(read(), (A, 0.8));
        press(0, 0.0);
        assert_eq!(read(), (0, 0.0));
        press(B, 0.0);
        press(0, 0.0);
        press(B, 0.0);
        press(0, 0.0);
        let seen: Vec<u32> = (0..4)
            .map(|_| {
                let (buttons, _) = read();
                hub.poll();
                buttons
            })
            .collect();
        assert_eq!(seen, [B, 0, B, 0]);
        press(A, 0.0);
        assert_eq!(read(), (A, 0.0));
        press(A, 0.0);
        assert_eq!(read(), (A, 0.0));
        press(0, 0.0);
        assert_eq!(read(), (0, 0.0));
    }

    #[test]
    fn a_host_pad_feeds_the_one_pad_which_never_goes() {
        let (hub, host) = fake_with(true);
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);
        let pad = |hub: &Hub| {
            let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
            let state = pad(r);
            release(r);
            state
        };
        host.lock().unwrap().keys = vec![key(b'D')];
        hub.poll();
        assert_eq!(pad(hub).left_x, 1.0);
        // A pad is switched on, in any slot: its input arrives, beside the
        // keyboard's, and no device comes or goes.
        host.lock().unwrap().pads[2] = Some(PadState { buttons: A, left_y: -0.5, ..Default::default() });
        hub.poll();
        let p = pad(hub);
        assert_eq!((p.buttons, p.left_x, p.left_y), (A, 1.0, -0.5));
        let device: *const Device = &hub.devices[FALLBACK];
        set_rumble(device, &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(host.lock().unwrap().rumble, [(2, u16::MAX, 0)]);
        // And off again.
        host.lock().unwrap().pads[2] = None;
        host.lock().unwrap().keys.clear();
        hub.poll();
        assert_eq!(pad(hub), PadState::default());
        assert_eq!(log.lock().unwrap().len(), 1);
        assert!(!hub.state().slots[2].connected);
    }

    #[test]
    fn capture_movement_diagnostic_phases_are_bounded() {
        let phase = |ms| capture_move_phase(Duration::from_millis(ms));
        assert_eq!(phase(0), (0, 0.0, 0.0));
        assert_eq!(phase(1999), (0, 0.0, 0.0));
        assert_eq!(phase(2000), (1, 0.0, 1.0));
        assert_eq!(phase(7999), (1, 0.0, 1.0));
        assert_eq!(phase(8000), (2, 0.0, 0.0));
        assert_eq!(phase(10000), (3, 1.0, 0.0));
        assert_eq!(phase(15999), (3, 1.0, 0.0));
        assert_eq!(phase(16000), (4, 0.0, 0.0));
        assert_eq!(phase(200000), (4, 0.0, 0.0));
    }

    #[test]
    fn capture_camera_is_published_on_every_connected_pad_in_both_modes() {
        for one_pad in [false, true] {
            let (hub, host) = fake_with(one_pad);
            let read = |slot| {
                let r = current(hub, GAMEPAD_KIND, slot).unwrap();
                let value = pad(r);
                release(r);
                value
            };
            assert_eq!(read(FALLBACK), PadState::default());
            assert!(!hub.state().camera_acknowledged);
            host.lock().unwrap().capture_camera = true;
            hub.poll();
            assert_eq!(read(FALLBACK).right_x, 1.0);
            assert!(hub.state().camera_acknowledged);

            // Opposing physical input cannot cancel rotation. No key
            // binding is involved, and connecting a pad does not stop it.
            let physical = PadState { right_x: -1.0, right_y: 0.5, ..Default::default() };
            host.lock().unwrap().pads = [None, Some(physical), None, Some(physical)];
            hub.poll();
            let slots: &[usize] = if one_pad { &[FALLBACK] } else { &[1, 3] };
            for &slot in slots {
                let p = read(slot);
                assert_eq!((p.right_x, p.right_y), (1.0, 0.0));
            }
            host.lock().unwrap().pads = [None; PADS];
            hub.poll();
            assert_eq!(read(FALLBACK).right_x, 1.0);
        }
    }

    #[test]
    fn camera_acknowledgement_is_emitted_once_after_publication() {
        let (hub, _) = fake();
        let mut state = hub.state();
        let pads = [None; PADS];
        let (_, ack) = state.poll(&hub.devices, false, pads, vec![], PadState::default(), false);
        assert!(!ack);
        let (_, ack) = state.poll(&hub.devices, false, pads, vec![], PadState::default(), true);
        assert!(ack);
        assert!(matches!(&state.slots[FALLBACK].history.back().unwrap().value,
            Value::Pad(p) if p.right_x == 1.0 && p.right_y == 0.0));
        let (_, ack) = state.poll(&hub.devices, false, pads, vec![], PadState::default(), true);
        assert!(!ack);
    }

    #[test]
    fn async_enumeration_waits_for_the_poll_and_unregistering_stops_callbacks() {
        let (hub, host) = fake();
        let log = Log::default();
        let token = register(hub, GAMEPAD_KIND, ASYNC_ENUMERATION, &log);
        assert!(log.lock().unwrap().is_empty());
        hub.poll();
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(unregister(&hub.object, token, 5000));
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn unregistering_waits_for_a_running_callback() {
        use std::sync::atomic::AtomicBool;
        static INSIDE: AtomicBool = AtomicBool::new(false);
        static LEAVE: AtomicBool = AtomicBool::new(false);
        static FROM_INSIDE: AtomicU32 = AtomicU32::new(0);
        extern "system" fn slow(
            token: u64,
            context: *mut c_void,
            _: *const Device,
            _: u64,
            _: u32,
            _: u32,
        ) {
            // From inside its own callback, unregistering fails at once.
            let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(context, 0x68);
            if !unregister(context.cast(), token, 0) {
                FROM_INSIDE.fetch_add(1, Ordering::SeqCst);
            }
            INSIDE.store(true, Ordering::SeqCst);
            while !LEAVE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let (hub, host) = fake();
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let mut token = 0;
        let context = (&raw const hub.object).cast_mut().cast();
        assert_eq!(
            register(&hub.object, std::ptr::null(), GAMEPAD_KIND, 1, 0, context, Some(slow), &mut token),
            S_OK
        );
        host.lock().unwrap().pads[1] = Some(PadState::default());
        let poller = std::thread::spawn(|| hub.poll());
        while !INSIDE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(!unregister(&hub.object, token, 5000), "times out while it runs");
        let leave = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            LEAVE.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        assert!(unregister(&hub.object, token, u64::MAX), "waits for it");
        assert!(start.elapsed() >= Duration::from_millis(40));
        assert_eq!(FROM_INSIDE.load(Ordering::SeqCst), 1);
        poller.join().unwrap();
        leave.join().unwrap();
    }

    #[test]
    fn devices_are_found_by_id_and_rumble_reaches_the_host() {
        let (hub, host) = fake();
        host.lock().unwrap().pads[2] = Some(PadState::default());
        hub.poll();
        let device = &hub.devices[2] as *const Device;
        let info = slot::<extern "system" fn(*const Device) -> *const u8, _>(device, 0x18);
        // SAFETY: the info has the id at +0x20.
        let id = unsafe { *(info(device).add(0x20) as *const [u8; 32]) };
        assert_ne!(id, [0; 32]);

        type Find = extern "system" fn(This, *const [u8; 32], Out) -> HRESULT;
        let find = slot::<Find, _>(&hub.object, 0x80);
        let mut out = std::ptr::null();
        assert_eq!(find(&hub.object, &id, &mut out), S_OK);
        assert_eq!(out, device.cast());
        assert_eq!(find(&hub.object, &[1; 32], &mut out), DEVICE_NOT_FOUND);
        assert!(out.is_null());

        type Rumble = extern "system" fn(*const Device, *const [f32; 4]);
        let rumble = slot::<Rumble, _>(device, 0x50);
        rumble(device, &[0.5, 1.0, 1.0, 1.0]);
        rumble(&hub.devices[FALLBACK], &[1.0; 4]);
        rumble(device, std::ptr::null());
        assert_eq!(host.lock().unwrap().rumble, [(2, 32767, 65535), (2, 0, 0)]);
    }

    /// `VICTORY_REFLEX` by itself sleeps and opens its simulation at the
    /// title's first pad or keyboard reading of a frame: `current_reading`
    /// offers each such reading to `streamline::input_sampling`. Without
    /// that call the sleep falls back to the origin wait. The test calls
    /// the reading through the object's table, as the title does, and
    /// counts what reaches Streamline.
    #[test]
    #[cfg(windows)]
    fn current_reading_opens_the_reflex_simulation() {
        type Reading = extern "system" fn(This, u32, *const Device, Out) -> HRESULT;
        victory_gpu::streamline::count_input_samplings();
        let (hub, host) = fake();
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        let read = slot::<Reading, _>(&hub.object, 0x20);
        let me = std::thread::current().id();
        let mut out = std::ptr::null();
        let offered = |kind: u32, out: Out| {
            let before = victory_gpu::streamline::input_samplings(me);
            read(&hub.object, kind, std::ptr::null(), out);
            victory_gpu::streamline::input_samplings(me) - before
        };
        assert_eq!(offered(GAMEPAD_KIND, &mut out), 1, "a pad reading opens the simulation");
        assert_eq!(offered(KEYBOARD_KIND, &mut out), 1, "a keyboard reading opens it too");
        assert_eq!(offered(0x2, &mut out), 0, "another kind of reading does not");
        assert_eq!(offered(GAMEPAD_KIND, std::ptr::null_mut()), 0, "a reading with nowhere to go does not");
    }

    /// The sleep must come before the hub's lock: our poll thread, which
    /// holds that lock, must not wait for the title's sleep. With the lock
    /// held here, a reading from another thread has to reach Streamline
    /// while it is still waiting for the lock; a call made after the lock
    /// would never arrive before this test lets go of it.
    #[test]
    #[cfg(windows)]
    fn current_reading_offers_the_reading_before_it_takes_the_hub_lock() {
        type Reading = extern "system" fn(This, u32, *const Device, Out) -> HRESULT;
        victory_gpu::streamline::count_input_samplings();
        let (hub, host) = fake();
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        let read = slot::<Reading, _>(&hub.object, 0x20);
        let object = &hub.object as *const Object as usize;
        let held = hub.state();
        let reader = std::thread::spawn(move || {
            let mut out = std::ptr::null();
            read(object as This, GAMEPAD_KIND, std::ptr::null(), &mut out);
        });
        let start = Instant::now();
        while victory_gpu::streamline::input_samplings(reader.thread().id()) == 0 && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let before_lock = victory_gpu::streamline::input_samplings(reader.thread().id()) == 1;
        drop(held);
        reader.join().unwrap();
        assert!(before_lock, "the reading must reach Streamline before the hub's lock is taken");
    }
}
