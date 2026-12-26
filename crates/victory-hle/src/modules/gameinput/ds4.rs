//! A DualShock 4 or a DualSense on USB, read as a HID device: XInput does
//! not list Sony pads, so without this one only reached the title through
//! Steam or a remapping driver. Its input report 0x01 (64 bytes) is decoded
//! into the console pad ([`decode`], [`decode_dualsense`]); a thread of its
//! own reads the reports and looks for the pad again a second after it is
//! gone. The prompts show PlayStation buttons while a Sony pad was the
//! last device used (`Host::sony`).
//!
//! On Bluetooth the DualShock 4 sends report 0x11, its data two bytes
//! further on; until the pad is asked for its feature report 0x02 it sends
//! the short report 0x01 instead (no triggers' analog range worth trusting,
//! no rumble), so the feature report is read once at the open. The
//! title's vibration reaches the pad as output report 0x05 (USB) or 0x11
//! with a CRC-32 (Bluetooth); the DualSense uses 0x02 or 0x31,
//! see [`Reader::rumble`].
//!
//! shortcut: no light bar or adaptive triggers (the title's effects are
//! not available here). The DualSense is decoded from the layout Sony's
//! reports are documented with and has not been tried on a pad here: its Bluetooth
//! report 0x31 is read, and its short Bluetooth report 0x01 as the DualShock
//! 4's. None of this was tried on a pad: the layouts are Sony's, as the
//! open drivers for the pad document them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;

/// Sony's vendor number and the DualShock 4's products: first model, second
/// model, the wireless adapter.
const VENDOR: u16 = 0x054c;
const PRODUCTS: [u16; 3] = [0x05c4, 0x09cc, 0x0ba0];
/// The DualSense and the DualSense Edge.
const DUALSENSE: [u16; 2] = [0x0ce6, 0x0df2];
/// Input reports: the full one on USB, the one of Bluetooth (its data two
/// bytes on).
const REPORT_ID: u8 = 0x01;
const REPORT_ID_BLUETOOTH: u8 = 0x11;
const REPORT_LEN: usize = 64;
/// The bluetooth HID service in a device path.
const BLUETOOTH_HID: &str = "00001124-0000-1000-8000-00805f9b34fb";
/// How long to wait before looking for a pad again.
const RESCAN: Duration = Duration::from_secs(1);

/// Face buttons in the high nibble of byte 5, the rest in byte 6 and 7:
/// (byte, bit, console button). Cross, circle, square and triangle stand
/// where A, B, X and Y do on a console pad; the touchpad's click is View, as
/// Share is.
const BUTTONS: [(usize, u8, u32); 12] = [
    (5, 0x10, X), // square
    (5, 0x20, A), // cross
    (5, 0x40, B), // circle
    (5, 0x80, Y), // triangle
    (6, 0x01, LEFT_SHOULDER),
    (6, 0x02, RIGHT_SHOULDER),
    (6, 0x10, VIEW), // share
    (6, 0x20, MENU), // options
    (6, 0x40, LEFT_STICK),
    (6, 0x80, RIGHT_STICK),
    (7, 0x01, MENU), // PS button, as the DualSense's
    (7, 0x02, VIEW), // touchpad click
];

/// The d-pad, a hat in the low nibble of byte 5: 0 up, clockwise in eighths,
/// 8 and above released.
const HAT: [u32; 8] = [
    UP,
    UP | RIGHT,
    RIGHT,
    DOWN | RIGHT,
    DOWN,
    DOWN | LEFT,
    LEFT,
    UP | LEFT,
];

/// One input report as a console pad, `None` for another report: 0x01 (USB,
/// and the short one of Bluetooth: the same first ten bytes) or 0x11
/// (Bluetooth: the same layout from byte 2 on).
/// Sticks: 0 is left and up, 255 right and down, 128 the middle.
pub(super) fn decode(report: &[u8]) -> Option<PadState> {
    match *report.first()? {
        REPORT_ID => decode_body(report),
        REPORT_ID_BLUETOOTH => decode_body(report.get(2..)?),
        _ => None,
    }
}

/// A stick byte (0 to 255, the hardware's centre 128) as -1 to 1 with the
/// centre exactly 0: 128 steps below it, 127 above, so both ends reach 1 and
/// a stick at rest reads 0 on USB and Bluetooth alike. No calibration and no
/// dead zone: the gameplay response (`super::sticks`) is unchanged.
fn stick_axis(v: u8) -> f32 {
    let from_centre = f32::from(v) - 128.0;
    (from_centre / if v < 128 { 128.0 } else { 127.0 }).clamp(-1.0, 1.0)
}

/// A USB-layout report (its id, or the two bytes standing in its place).
fn decode_body(report: &[u8]) -> Option<PadState> {
    if report.len() < 10 {
        return None;
    }
    let axis = stick_axis;
    let hat = HAT.get(usize::from(report[5] & 0x0F)).copied().unwrap_or(0);
    let buttons = BUTTONS
        .iter()
        .filter(|&&(byte, bit, _)| report[byte] & bit != 0)
        .fold(hat, |all, &(_, _, button)| all | button);
    Some(PadState {
        buttons,
        left_trigger: f32::from(report[8]) / 255.0,
        right_trigger: f32::from(report[9]) / 255.0,
        left_x: axis(report[1]),
        left_y: -axis(report[2]),
        right_x: axis(report[3]),
        right_y: -axis(report[4]),
    })
}

/// The vendor and product of a HID interface path: `vid_054c&pid_09cc` on
/// USB, `vid&0002054c_pid&09cc` on Bluetooth (the vendor there carries its
/// source in the high half).
fn ids(path: &str) -> Option<(u16, u16)> {
    let path = path.to_ascii_lowercase();
    let field = |name: &str| {
        let at = path.find(&format!("{name}_")).or_else(|| path.find(&format!("{name}&")))?;
        let hex: String = path[at + 4..].chars().take_while(char::is_ascii_hexdigit).collect();
        u32::from_str_radix(&hex, 16).ok().map(|v| (v & 0xFFFF) as u16)
    };
    Some((field("vid")?, field("pid")?))
}

/// Whether a HID interface path names a DualShock 4.
fn is_ds4(path: &str) -> bool {
    ids(path).is_some_and(|(vid, pid)| vid == VENDOR && PRODUCTS.contains(&pid))
}

/// Whether a HID interface path names a DualSense.
fn is_dualsense(path: &str) -> bool {
    ids(path).is_some_and(|(vid, pid)| vid == VENDOR && DUALSENSE.contains(&pid))
}

/// Whether a HID interface path is a pad over Bluetooth.
fn is_bluetooth(path: &str) -> bool {
    path.to_ascii_lowercase().contains(BLUETOOTH_HID)
}

/// Whether a HID interface path names a Sony pad this module reads.
fn is_sony_pad(path: &str) -> bool {
    is_ds4(path) || is_dualsense(path)
}

/// Whether Windows has a connected DualShock 4 (not a DualSense): the pad
/// whose body motors stand in for the impulse triggers it lacks.
pub(super) fn dualshock4_present() -> bool {
    windows::find(is_ds4).is_some()
}

/// Impulse trigger levels folded onto a DualShock 4's two body motors, which
/// has no trigger actuators: 55% of the stronger trigger onto the small
/// (high frequency) motor and 20% onto the big one, saturating. A DualSense
/// is not blended (its triggers are its own).
fn blend_triggers((low, high): (u16, u16), (left, right): (u16, u16)) -> (u16, u16) {
    let peak = u32::from(left.max(right));
    (
        low.saturating_add((peak * 20 / 100) as u16),
        high.saturating_add((peak * 55 / 100) as u16),
    )
}

/// Whether Windows has a connected Sony gamepad. Only enumerates interfaces:
/// no pad is opened and no second input polling thread is started.
pub(super) fn present() -> bool {
    windows::find(is_sony_pad).is_some()
}

/// A DualSense's input report as a console pad, `None` for another report:
/// 0x01 on USB (64 bytes: sticks and triggers from byte 1, the hat and face
/// buttons in byte 8, the shoulders and sticks in byte 9, the PlayStation and
/// touchpad buttons in byte 10), 0x31 on Bluetooth (the same one byte on),
/// and the short 0x01 of Bluetooth as a DualShock 4's.
/// Windows may pad a short Bluetooth 0x01 report to 64 bytes, so its
/// transport, not the length, distinguishes it from the USB 0x01 layout.
pub(super) fn decode_dualsense(report: &[u8], bluetooth: bool) -> Option<PadState> {
    const BUTTONS: [(usize, u8, u32); 12] = [
        (0, 0x10, X), // square
        (0, 0x20, A), // cross
        (0, 0x40, B), // circle
        (0, 0x80, Y), // triangle
        (1, 0x01, LEFT_SHOULDER),
        (1, 0x02, RIGHT_SHOULDER),
        (1, 0x10, VIEW), // create
        (1, 0x20, MENU), // options
        (1, 0x40, LEFT_STICK),
        (1, 0x80, RIGHT_STICK),
        (2, 0x02, VIEW), // touchpad click
        (2, 0x01, MENU), // PS button
    ];
    let body = match (report.first()?, bluetooth, report.len()) {
        (0x01, false, 64..) => &report[1..],
        (0x31, true, 12..) => &report[2..],
        (0x01, true, 10..) => return decode(report),
        _ => return None,
    };
    if body.len() < 10 {
        return None;
    }
    let axis = stick_axis;
    let hat = HAT.get(usize::from(body[7] & 0x0F)).copied().unwrap_or(0);
    let buttons = BUTTONS
        .iter()
        .filter(|&&(byte, bit, _)| body[7 + byte] & bit != 0)
        .fold(hat, |all, &(_, _, button)| all | button);
    Some(PadState {
        buttons,
        left_trigger: f32::from(body[4]) / 255.0,
        right_trigger: f32::from(body[5]) / 255.0,
        left_x: axis(body[0]),
        left_y: -axis(body[1]),
        right_x: axis(body[2]),
        right_y: -axis(body[3]),
    })
}

/// A Sony pad's report as a console pad: the DualSense by its path.
fn decode_for(dualsense: bool, bluetooth: bool, report: &[u8]) -> Option<PadState> {
    if dualsense { decode_dualsense(report, bluetooth) } else { decode(report) }
}

/// CRC-32 (the zip one) of `parts` one after another: what the DualShock 4
/// checks its Bluetooth output reports with.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for &byte in parts.iter().copied().flatten() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// An output report for either Sony pad. A DualSense uses 0x02 on USB and
/// 0x31 on Bluetooth; the DualShock 4 uses 0x05 or 0x11. The HID driver's
/// declared output length may exceed the 78-byte Bluetooth packet: its CRC
/// stays at byte 74, followed by the padding Windows expects.
fn output_report(dualsense: bool, bluetooth: bool, length: usize, low: u16, high: u16) -> Vec<u8> {
    let (low, high) = ((low >> 8) as u8, (high >> 8) as u8);
    let mut report = vec![0u8; if bluetooth { length.max(78) } else { length.max(32) }];
    let common = match (dualsense, bluetooth) {
        (true, false) => {
            report[0] = 0x02;
            1
        }
        (true, true) => {
            report[0] = 0x31;
            report[2] = 0x10;
            3
        }
        (false, false) => {
            report[0] = 0x05;
            1
        }
        (false, true) => {
            report[0] = 0x11;
            report[1] = 0xC0;
            // Audio control is unrelated to the motors; leave it unset.
            3
        }
    };
    report[common] = if dualsense { 0x03 } else { 0x01 };
    let motors = common + if dualsense { 2 } else { 3 };
    report[motors] = high;
    report[motors + 1] = low;
    if bluetooth {
        let crc = crc32(&[&[0xA2], &report[..74]]);
        report[74..78].copy_from_slice(&crc.to_le_bytes());
    }
    report
}

/// Where to write the pad's output reports, set while it is connected.
#[derive(Clone)]
struct Output {
    path: String,
    bluetooth: bool,
    dualsense: bool,
    length: usize,
}

/// The latest state of a connected DualShock 4, kept by its thread.
pub(super) struct Reader {
    latest: Arc<Mutex<Option<PadState>>>,
    /// The last motor levels sent to the writer thread (8 bits each; low,
    /// high, left trigger, right trigger).
    last: Mutex<(u8, u8, u8, u8)>,
    motors: std::sync::mpsc::Sender<Motors>,
}

/// Levels for the writer thread (low, high, left trigger, right trigger), and
/// whom to tell once they are written.
type Motors = ((u16, u16, u16, u16), Option<std::sync::mpsc::Sender<()>>);

impl Reader {
    /// Starts the thread that looks for a pad and reads it, and the one that
    /// writes its motors (a write can wait on Bluetooth: not on the title's
    /// thread).
    pub(super) fn start() -> Reader {
        let latest = Arc::new(Mutex::new(None));
        let shared = Arc::clone(&latest);
        let output: Arc<Mutex<Option<Output>>> = Arc::default();
        let current = Arc::clone(&output);
        let spawned = std::thread::Builder::new()
            .name("victory dualshock 4".into())
            .spawn(move || {
                let mut failed = String::new();
                loop {
                    if let Some(path) = windows::find(is_sony_pad) {
                        let dualsense = is_dualsense(&path);
                        let bluetooth = is_bluetooth(&path);
                        tracing::info!(%path, dualsense, bluetooth, "Sony pad connected");
                        *lock(&current) = Some(Output {
                            length: windows::output_length(&path).unwrap_or(if bluetooth { 78 } else { 32 }),
                            path: path.clone(),
                            bluetooth,
                            dualsense,
                        });
                        let opened = windows::read(&path, bluetooth && !dualsense, failed != path, |report| {
                            if let Some(pad) = decode_for(dualsense, bluetooth, report) {
                                *lock(&shared) = Some(pad);
                            }
                            true
                        });
                        // A pad another program keeps to itself (a remapper
                        // hiding it) fails the same way each second: said once.
                        failed = if opened { String::new() } else { path };
                        *lock(&current) = None;
                        *lock(&shared) = None;
                        if opened {
                            tracing::info!("Sony pad disconnected");
                        }
                    }
                    std::thread::sleep(RESCAN);
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, id = "E-HLE-GAMEINPUT-DS4-DUALSHOCK-4-THREAD", "no DualShock 4 thread");
        }
        let (motors, levels) = std::sync::mpsc::channel::<Motors>();
        let writer = std::thread::Builder::new()
            .name("victory dualshock 4 motors".into())
            .spawn(move || {
                while let Ok((mut levels_now, mut done)) = levels.recv() {
                    // Only the latest level matters.
                    while let Ok((newer, waiting)) = levels.try_recv() {
                        levels_now = newer;
                        done = done.or(waiting);
                    }
                    let out = lock(&output).clone();
                    if let Some(out) = out {
                        let (low, high) = if out.dualsense {
                            (levels_now.0, levels_now.1)
                        } else {
                            blend_triggers((levels_now.0, levels_now.1), (levels_now.2, levels_now.3))
                        };
                        windows::write(
                            &out.path,
                            &output_report(out.dualsense, out.bluetooth, out.length, low, high),
                        );
                    }
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    // At most about a hundred reports a second to the pad.
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
        if let Err(error) = writer {
            tracing::warn!(%error, id = "E-HLE-GAMEINPUT-DS4-DUALSHOCK-4-THREAD", "no DualShock 4 thread");
        }
        Reader { latest, last: Mutex::new((0, 0, 0, 0)), motors }
    }

    /// The pad as it was last read; `None` while none is connected.
    pub(super) fn pad(&self) -> Option<PadState> {
        *lock(&self.latest)
    }

    /// Sets the motors of a connected DualShock 4 or DualSense:
    /// `low` the big one, `high` the small one. Sent only when a level
    /// changed at the pad's 8 bits; the pad keeps it until the next report.
    /// A DualShock 4 also gets the trigger levels, blended in by the writer.
    pub(super) fn rumble(&self, low: u16, high: u16, left: u16, right: u16) {
        let now = ((low >> 8) as u8, (high >> 8) as u8, (left >> 8) as u8, (right >> 8) as u8);
        let mut last = lock(&self.last);
        if *last != now {
            *last = now;
            // A closed channel means the writer thread never started.
            let _ = self.motors.send(((low, high, left, right), None));
        }
    }

    /// Stops the motors and waits, for 200 ms at most (a write can wait on
    /// Bluetooth), until the report is written.
    pub(super) fn stop(&self) {
        let (done, answer) = std::sync::mpsc::channel();
        *lock(&self.last) = (0, 0, 0, 0);
        if self.motors.send(((0, 0, 0, 0), Some(done))).is_ok() {
            let _ = answer.recv_timeout(Duration::from_millis(200));
        }
    }
}

/// The host's side: finding the pad among HID interfaces, reading it.
mod windows {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
        CM_Get_Device_Interface_ListW, CR_SUCCESS,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetFeature,
        HidD_GetPreparsedData, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows_sys::core::GUID;

    use super::REPORT_LEN;

    /// `GUID_DEVINTERFACE_HID`.
    const HID: GUID = GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030);

    /// The first present HID interface whose path `wanted` takes.
    pub(super) fn find(wanted: impl Fn(&str) -> bool) -> Option<String> {
        let mut len = 0u32;
        // SAFETY: plain queries into a buffer of the length asked for.
        let list = unsafe {
            if CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &HID,
                std::ptr::null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            ) != CR_SUCCESS
            {
                return None;
            }
            let mut list = vec![0u16; len as usize];
            if CM_Get_Device_Interface_ListW(
                &HID,
                std::ptr::null(),
                list.as_mut_ptr(),
                len,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            ) != CR_SUCCESS
            {
                return None;
            }
            list
        };
        // Paths one after another, each ended by a 0, the list by another.
        list.split(|&c| c == 0)
            .filter(|p| !p.is_empty())
            .map(String::from_utf16_lossy)
            .find(|p| wanted(p))
    }

    /// Opens the interface at `path`; its handle is closed by the caller.
    fn open(path: &str, access: u32) -> Option<HANDLE> {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: a 0-ended path.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then_some(handle)
    }

    /// The input and feature report sizes the device declares (a read must
    /// be at least as long as its input report: 78 or more over Bluetooth).
    fn sizes(handle: HANDLE) -> Option<(usize, usize, usize)> {
        let mut preparsed = 0isize;
        // SAFETY: an open HID handle and room for the preparsed data, freed below.
        if !unsafe { HidD_GetPreparsedData(handle, &mut preparsed) } {
            return None;
        }
        let mut caps = HIDP_CAPS::default();
        // SAFETY: the preparsed data got above; room for the capabilities.
        let ok = unsafe { HidP_GetCaps(preparsed, &mut caps) } == HIDP_STATUS_SUCCESS;
        // SAFETY: ours, got above.
        unsafe { HidD_FreePreparsedData(preparsed) };
        ok.then_some((
            usize::from(caps.InputReportByteLength),
            usize::from(caps.FeatureReportByteLength),
            usize::from(caps.OutputReportByteLength),
        ))
    }

    /// Windows expects a full HID output report even when the Bluetooth CRC
    /// ends at byte 78. This is consulted only on connecting a pad.
    pub(super) fn output_length(path: &str) -> Option<usize> {
        let handle = open(path, 0)?;
        let length = sizes(handle).map(|(_, _, output)| output.clamp(32, 1024));
        // SAFETY: opened by us.
        unsafe { CloseHandle(handle) };
        length
    }

    /// Reads input reports from the interface at `path` while `each` says
    /// so and the reads work (they fail once the pad is unplugged). With
    /// `wake` the pad's feature report 0x02 is read first: a DualShock 4 on
    /// Bluetooth sends its short report until then. Whether the pad opened
    /// (`warn` says a failure to open); false: it did not.
    pub(super) fn read(path: &str, wake: bool, warn: bool, mut each: impl FnMut(&[u8]) -> bool) -> bool {
        let Some(handle) = open(path, GENERIC_READ) else {
            if warn {
                tracing::warn!(error = %std::io::Error::last_os_error(), id = "E-HLE-GAMEINPUT-DS4-SONY-PAD-OPENED", "Sony pad not opened");
            }
            return false;
        };
        let (input, feature, _) = sizes(handle).unwrap_or((REPORT_LEN, 0, 0));
        if wake {
            // The report is 37 bytes; a stack may ask for the longest feature report.
            let mut report = vec![0u8; feature.clamp(37, 1024)];
            report[0] = 0x02;
            // SAFETY: a buffer of the length given, an open HID handle.
            let ok = unsafe { HidD_GetFeature(handle, report.as_mut_ptr().cast(), report.len() as u32) };
            tracing::debug!(ok, "DualShock 4 feature report 0x02");
        }
        // Reports are never longer than a few hundred bytes (547 at most).
        let mut report = vec![0u8; input.clamp(REPORT_LEN, 1024)];
        loop {
            let mut got = 0u32;
            // SAFETY: room for `report.len()` bytes; a synchronous handle.
            let ok = unsafe {
                ReadFile(
                    handle,
                    report.as_mut_ptr(),
                    report.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || !each(&report[..(got as usize).min(report.len())]) {
                break;
            }
        }
        // SAFETY: ours, opened above.
        unsafe { CloseHandle(handle) };
        true
    }

    /// Writes one output report to the interface at `path`, on a handle of
    /// its own (a synchronous read on the reading handle would hold the write).
    pub(super) fn write(path: &str, report: &[u8]) {
        let Some(handle) = open(path, GENERIC_READ | GENERIC_WRITE) else {
            tracing::debug!(error = %std::io::Error::last_os_error(), "Sony pad not opened for writing");
            return;
        };
        let mut put = 0u32;
        // SAFETY: `report.len()` bytes to read; a synchronous handle.
        let ok = unsafe {
            WriteFile(handle, report.as_ptr(), report.len() as u32, &mut put, std::ptr::null_mut())
        };
        if ok == 0 {
            tracing::debug!(error = %std::io::Error::last_os_error(), "Sony pad output report not written");
        }
        // SAFETY: ours, opened above.
        unsafe { CloseHandle(handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report with everything released: sticks in the middle, hat 8.
    fn idle() -> [u8; REPORT_LEN] {
        let mut r = [0u8; REPORT_LEN];
        r[0] = REPORT_ID;
        r[1..5].copy_from_slice(&[128; 4]);
        r[5] = 0x08;
        r
    }

    #[test]
    fn a_released_pad_reads_as_nothing_pressed() {
        assert_eq!(decode(&idle()), Some(PadState::default()));
    }

    #[test]
    fn buttons_hat_triggers_and_sticks_map_to_the_console_pad() {
        let mut r = idle();
        r[5] = 0x20 | 0x80 | 0x01; // cross, triangle, hat up-right
        r[6] = 0x01 | 0x20 | 0x80; // L1, options, R3
        r[7] = 0x02; // touchpad click
        r[8] = 255;
        r[9] = 51;
        r[1] = 255; // left stick right
        r[2] = 0; // left stick up
        r[3] = 0; // right stick left
        r[4] = 255; // right stick down
        let pad = decode(&r).unwrap();
        assert_eq!(
            pad.buttons,
            A | Y | UP | RIGHT | LEFT_SHOULDER | MENU | RIGHT_STICK | VIEW
        );
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.2));
        assert_eq!((pad.left_x, pad.left_y), (1.0, 1.0));
        assert_eq!((pad.right_x, pad.right_y), (-1.0, -1.0));
    }

    /// A DualSense report with everything released.
    fn idle_dualsense() -> [u8; 64] {
        let mut r = [0u8; 64];
        r[0] = REPORT_ID;
        r[1..5].copy_from_slice(&[128; 4]);
        r[8] = 0x08;
        r
    }

    #[test]
    fn a_dualsense_reads_as_the_console_pad() {
        assert_eq!(decode_dualsense(&idle_dualsense(), false), Some(PadState::default()));
        let mut r = idle_dualsense();
        r[5] = 255; // L2
        r[6] = 102; // R2
        r[8] = 0x20 | 0x40 | 0x02; // cross, circle, hat right
        r[9] = 0x01 | 0x02 | 0x20 | 0x40; // L1, R1, options, L3
        r[10] = 0x02; // touchpad
        r[1] = 0; // left stick left
        r[2] = 0; // left stick up
        let pad = decode_dualsense(&r, false).unwrap();
        assert_eq!(pad.buttons, A | B | RIGHT | LEFT_SHOULDER | RIGHT_SHOULDER | MENU | LEFT_STICK | VIEW);
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.4));
        assert_eq!((pad.left_x, pad.left_y), (-1.0, 1.0));
    }

    #[test]
    fn a_dualsense_over_bluetooth_reads_the_same() {
        let usb = idle_dualsense();
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[2..2 + 63].copy_from_slice(&usb[1..]);
        bt[2 + 7] = 0x08 | 0x80; // triangle
        let pad = decode_dualsense(&bt, true).unwrap();
        assert_eq!(pad.buttons, Y);
        // The short report is a DualShock 4's.
        let mut short = [0u8; 10];
        short[0] = 0x01;
        short[1..5].copy_from_slice(&[128; 4]);
        short[5] = 0x08 | 0x10;
        assert_eq!(decode_dualsense(&short, true).unwrap().buttons, X);
        assert_eq!(decode_dualsense(&[0x05, 0, 0], true), None);
        assert_eq!(decode_dualsense(&bt, false), None, "Bluetooth full report is not USB");
    }

    #[test]
    fn padded_short_dualsense_bluetooth_report_is_not_mistaken_for_usb() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        report[1..5].fill(128); // centered sticks
        report[5] = 0x20 | 0x08; // short-BT Cross and neutral hat
        report[8] = 0; // long-USB version would wrongly report D-pad up
        assert_eq!(decode_dualsense(&report, true).unwrap().buttons, A);
        assert_ne!(decode_dualsense(&report, false).unwrap().buttons, A);
    }

    #[test]
    fn other_reports_and_short_ones_are_not_read() {
        let mut r = idle();
        r[0] = 0x31;
        assert_eq!(decode(&r), None);
        assert_eq!(decode(&idle()[..9]), None);
        assert_eq!(decode(&[0x11; 11]), None);
    }

    #[test]
    fn a_dualshock_4_over_bluetooth_reads_the_same() {
        let usb = idle();
        let mut bt = [0u8; 78];
        bt[0] = 0x11;
        bt[2..2 + 63].copy_from_slice(&usb[..63]);
        bt[2 + 5] = 0x80 | 0x04; // triangle, hat down
        bt[2 + 7] = 0x01; // PS button
        bt[2 + 8] = 255;
        let pad = decode(&bt).unwrap();
        assert_eq!(pad.buttons, Y | DOWN | MENU);
        assert_eq!(pad.left_trigger, 1.0);
        assert_eq!((pad.left_x, pad.left_y), (0.0, 0.0));
    }

    #[test]
    fn output_reports_carry_the_motors_and_a_valid_crc() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
        let usb = output_report(false, false, 32, 0xFF00, 0x4000);
        assert_eq!((usb.len(), usb[0], usb[4], usb[5]), (32, 0x05, 0x40, 0xFF));
        let bt = output_report(false, true, 78, 0xFF00, 0x4000);
        assert_eq!((bt.len(), bt[0], bt[6], bt[7]), (78, 0x11, 0x40, 0xFF));
        assert_eq!((bt[1], bt[2], bt[3]), (0xC0, 0, 0x01), "do not alter DS4 audio controls");
        assert_eq!(bt[74..78], crc32(&[&[0xA2], &bt[..74]]).to_le_bytes());
    }

    #[test]
    fn dualsense_usb_and_bluetooth_rumble_reports_match_the_hid_layout() {
        let usb = output_report(true, false, 48, 0xE000, 0x4000);
        assert_eq!((usb.len(), usb[0], usb[1], usb[3], usb[4]), (48, 0x02, 0x03, 0x40, 0xE0));
        assert!(usb[5..].iter().all(|&v| v == 0));
        let bt = output_report(true, true, 547, 0xFF00, 0x8000);
        assert_eq!((bt.len(), bt[0], bt[2], bt[3], bt[5], bt[6]), (547, 0x31, 0x10, 0x03, 0x80, 0xFF));
        assert_eq!(bt[74..78], crc32(&[&[0xA2], &bt[..74]]).to_le_bytes());
        assert!(bt[78..].iter().all(|&v| v == 0));
    }

    #[test]
    fn paths_name_the_pad_on_usb_and_bluetooth() {
        let bt = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&09cc#9&2&0&0#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert!(is_ds4(bt) && is_bluetooth(bt) && !is_dualsense(bt));
        assert!(!is_bluetooth(r"\\?\HID#VID_054C&PID_09CC&MI_03#x#{4d1e55b2-f16f-11cf-88cb-001111000030}"));
    }

    /// With a DualShock 4 on USB: `cargo test -p victory-hle --lib ds4::tests::a_connected -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_connected_pad_is_found_and_read() {
        let path = windows::find(is_ds4).expect("no DualShock 4 on USB");
        let mut n = 0;
        let mut last = None;
        let started = std::time::Instant::now();
        windows::read(&path, is_bluetooth(&path), true, |report| {
            n += 1;
            last = decode(report);
            n < 250 && started.elapsed() < Duration::from_secs(3)
        });
        eprintln!("{path}: {n} reports, last {last:?}");
    }

    #[test]
    fn only_dualshock_4_paths_are_taken() {
        assert!(is_ds4(
            r"\\?\HID#VID_054C&PID_09CC&MI_03#a&31b579ab&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(is_ds4(
            r"\\?\hid#vid_054c&pid_05c4#7&1&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(!is_ds4(
            r"\\?\HID#VID_054C&PID_0CE6&MI_03#x#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(is_dualsense(
            r"\\?\HID#VID_054C&PID_0CE6&MI_03#x#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(is_sony_pad(
            r"\\?\HID#VID_054C&PID_0DF2#x#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(!is_sony_pad(
            r"\\?\HID#VID_054C&PID_0000#x#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(!is_ds4(
            r"\\?\HID#VID_046D&PID_C545&MI_02#x#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
    }
}
