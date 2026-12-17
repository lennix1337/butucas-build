//! `victory smooth-motion on|off|status`: NVIDIA Smooth Motion (the driver's own frame generation
//! for Direct3D 12 titles, RTX 40 and 50 series) for `victory.exe`, set through the driver's
//! settings API (NVAPI "DRS") in `nvapi64.dll`, which is loaded by hand so that nothing links to it.
//!
//! Two driver settings of the per-application profile that holds `victory.exe` are involved:
//! the enable flag and the mask of graphics APIs it applies to (Direct3D 12 only). `on` writes
//! both, making a profile of ours when the driver has none for the file name. `off` deletes both
//! again, so the driver goes back to its own default for the file (not "written as 0": a profile
//! without the settings is what it was before). The profile `on` made is left behind empty.
//!
//! Never run by the launcher or by a default: it changes the machine's driver settings, outside
//! this process, and stays until `off`. The driver then shows a generated picture between two of
//! the title's; our own frame counter counts the title's frames only.
//!
//! Where the numbers come from: the setting ids and the NVAPI call ids are the public ones that
//! NVIDIA Profile Inspector lists; the structure layouts are NVAPI's `NVDRS_*` (sizes asserted in
//! the tests, as the driver encodes them in each structure's version word). Not run against a
//! driver by the tests: the calls were only compiled. The delete call id (0xE4A4D570) is from
//! memory of the public table and is the least checked.
//!
//! Provenance: the sequence of calls (load, query, session, find or make the profile, add the
//! exe, write the two settings, save) and the fallback id pairs follow `smooth_motion.rs` of the
//! VIctoryUnified fork, itself ported from AnyXboxX (LooperSalty, GPL-3.0-or-later, the same
//! licence family as this tree). The text and the checks around the calls are written here.
//!
//! A measurement note: the profile goes by file name, so `capture.sh`'s copy at `runnerictory.exe`
//! gets the driver's frame generation too while the settings are on. Run `status` before a
//! measurement and `off` if it says on (see docs/findings.md, smooth motion).

use std::ffi::c_void;
use std::fmt;

use anyhow::{Result, bail};
use clap::ValueEnum;

/// What `victory smooth-motion` is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Action {
    /// Turn Smooth Motion on for victory.exe in the driver's settings (stays until `off`).
    On,
    /// Delete both settings again: the driver's own default for victory.exe.
    Off,
    /// Show what the driver holds for victory.exe.
    Status,
}

/// The basename used for explicit writes; a path-specific driver profile may take precedence.
const EXE: &str = "victory.exe";
/// The profile `on` makes when no profile holds the executable.
const PROFILE_NAME: &str = "VIctory (victory.exe)";

/// The enable setting: 0 off, 1 on.
const SETTING_ENABLE: u32 = 0xB0D3_84C0;
/// The graphics APIs Smooth Motion applies to, as a mask.
const SETTING_APIS: u32 = 0xB0CC_0875;
/// Bit 0 of the APIs mask: Direct3D 12 (the only one the title uses).
const API_D3D12: u32 = 1;

// NVAPI status codes this file tells apart (the rest are shown as the number).
const STATUS_OK: i32 = 0;
const STATUS_SETTING_NOT_FOUND: i32 = -160;
const STATUS_PROFILE_NOT_FOUND: i32 = -163;
const STATUS_EXECUTABLE_NOT_FOUND: i32 = -166;

/// NVAPI's `NVAPI_UNICODE_STRING_MAX`, in UTF-16 units.
const TEXT_UNITS: usize = 2048;
/// NVAPI's `NVAPI_BINARY_DATA_MAX` plus its length word: the size of the value union.
const VALUE_BYTES: usize = 4100;

/// `NVDRS_PROFILE`.
#[repr(C)]
struct DrsProfile {
    version: u32,
    name: [u16; TEXT_UNITS],
    gpu_support: u32,
    predefined: u32,
    apps: u32,
    settings: u32,
}

/// `NVDRS_APPLICATION` (version 4).
#[repr(C)]
struct DrsApplication {
    version: u32,
    predefined: u32,
    file_name: [u16; TEXT_UNITS],
    friendly_name: [u16; TEXT_UNITS],
    launcher: [u16; TEXT_UNITS],
    file_in_folder: [u16; TEXT_UNITS],
    bits: u32,
    command_line: [u16; TEXT_UNITS],
}

/// `NVDRS_SETTING`.
#[repr(C)]
struct DrsSetting {
    version: u32,
    name: [u16; TEXT_UNITS],
    id: u32,
    kind: u32,
    location: u32,
    current_is_predefined: u32,
    predefined_is_valid: u32,
    predefined_value: [u8; VALUE_BYTES],
    current_value: [u8; VALUE_BYTES],
}

/// NVAPI's structure version word: the structure's size below, its version number above 16 bits.
const fn version_word<T>(version: u32) -> u32 {
    size_of::<T>() as u32 | (version << 16)
}

type Session = *mut c_void;
type ProfileHandle = *mut c_void;

type FnQuery = unsafe extern "C" fn(u32) -> *mut c_void;
type FnPlain = unsafe extern "C" fn() -> i32;
type FnCreateSession = unsafe extern "C" fn(*mut Session) -> i32;
type FnSession = unsafe extern "C" fn(Session) -> i32;
type FnFindApplication = unsafe extern "C" fn(Session, *const u16, *mut ProfileHandle, *mut DrsApplication) -> i32;
type FnFindProfile = unsafe extern "C" fn(Session, *const u16, *mut ProfileHandle) -> i32;
type FnCreateProfile = unsafe extern "C" fn(Session, *mut DrsProfile, *mut ProfileHandle) -> i32;
type FnCreateApplication = unsafe extern "C" fn(Session, ProfileHandle, *mut DrsApplication) -> i32;
// The two trailing words of the write call are zero: the entry point's own signature has them
// (extra integer arguments cost nothing on x64 if a driver's build takes fewer).
type FnSetSetting = unsafe extern "C" fn(Session, ProfileHandle, *mut DrsSetting, u32, u32) -> i32;
type FnGetSetting = unsafe extern "C" fn(Session, ProfileHandle, u32, *mut DrsSetting, *mut u32) -> i32;
type FnDeleteSetting = unsafe extern "C" fn(Session, ProfileHandle, u32) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

/// `LOAD_LIBRARY_SEARCH_SYSTEM32`.
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

/// A zeroed NVAPI structure on the heap (they run to 20 KB).
fn zeroed<T>() -> Box<T> {
    // SAFETY: only used for the plain-data structures above, integers and integer arrays, for
    // which all-zero bytes are a valid value.
    unsafe { Box::new(std::mem::zeroed()) }
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_text(to: &mut [u16; TEXT_UNITS], text: &str) {
    for (slot, unit) in to.iter_mut().zip(text.encode_utf16().take(TEXT_UNITS - 1)) {
        *slot = unit;
    }
}

/// A DWORD setting as the write call takes it.
fn dword_setting(id: u32, value: u32) -> Box<DrsSetting> {
    let mut setting = zeroed::<DrsSetting>();
    setting.version = version_word::<DrsSetting>(1);
    setting.id = id;
    setting.kind = 0; // NVDRS_DWORD_TYPE
    setting.current_value[..4].copy_from_slice(&value.to_le_bytes());
    setting
}

/// An NVAPI call that did not return 0, with what it was doing.
#[derive(Debug)]
struct Refused {
    call: &'static str,
    status: i32,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the NVIDIA driver refused {} (NVAPI status {})", self.call, self.status)
    }
}

impl std::error::Error for Refused {}

fn expect_ok(status: i32, call: &'static str) -> Result<()> {
    if status == STATUS_OK { Ok(()) } else { Err(Refused { call, status }.into()) }
}

/// The driver's NVAPI, entered through its one exported lookup function.
struct Nvapi {
    lookup: FnQuery,
}

impl Nvapi {
    fn load() -> Result<Self> {
        let name = to_wide("nvapi64.dll");
        // SAFETY: a NUL-terminated wide name; a missing DLL gives null. The driver keeps nvapi64.dll
        // in System32, so only there is searched: a copy next to the exe or in the current folder
        // would run in this process, which then writes driver settings.
        let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            bail!("nvapi64.dll could not be loaded: no NVIDIA driver on this PC");
        }
        // SAFETY: a loaded module and a NUL-terminated name.
        let entry = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) };
        if entry.is_null() {
            bail!("nvapi64.dll has no nvapi_QueryInterface: not a usable NVIDIA driver");
        }
        // SAFETY: nvapi_QueryInterface takes one u32 and returns a pointer (cdecl).
        let lookup = unsafe { std::mem::transmute::<*mut c_void, FnQuery>(entry) };
        Ok(Nvapi { lookup })
    }

    /// The entry point `id` as `F`; `older` (0 for none) is the id the same call had in older drivers.
    fn entry<F: Copy>(&self, id: u32, older: u32) -> Result<F> {
        const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
        // SAFETY: the lookup only reads its table.
        let mut found = unsafe { (self.lookup)(id) };
        if found.is_null() && older != 0 {
            // SAFETY: as above.
            found = unsafe { (self.lookup)(older) };
        }
        if found.is_null() {
            bail!("this NVIDIA driver has no NVAPI function 0x{id:08X}");
        }
        // SAFETY: `F` is the function pointer type NVAPI has for that id, and the size is checked above.
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&found) })
    }

    /// A settings session with the driver's settings loaded; closed when the value is dropped.
    fn session(&self) -> Result<Drs<'_>> {
        let initialize = self.entry::<FnPlain>(0x0150_E828, 0)?;
        let create = self.entry::<FnCreateSession>(0x0694_D52E, 0)?;
        let load = self.entry::<FnSession>(0x375D_BD6B, 0)?;
        // SAFETY: the calls' documented signatures; `handle` is ours.
        unsafe {
            expect_ok(initialize(), "initialisation")?;
            let mut handle: Session = std::ptr::null_mut();
            expect_ok(create(&mut handle), "making a settings session")?;
            let session = Drs { api: self, handle };
            // (on error `session` is dropped, which destroys the handle)
            expect_ok(load(handle), "loading the driver settings")?;
            Ok(session)
        }
    }
}

/// An open DRS session.
struct Drs<'a> {
    api: &'a Nvapi,
    handle: Session,
}

impl Drop for Drs<'_> {
    fn drop(&mut self) {
        if let Ok(destroy) = self.api.entry::<FnSession>(0xDAD9_CFF8, 0) {
            // SAFETY: the session this value made, destroyed once.
            unsafe { destroy(self.handle) };
        }
    }
}

impl Drs<'_> {
    /// The profile that holds `victory.exe`, if one does.
    fn profile_of_exe(&self) -> Result<Option<ProfileHandle>> {
        Ok(self.find_application(&to_wide(EXE))?.map(|(profile, _)| profile))
    }

    /// Resolve the exact executable for status. Keep the driver's matched application name.
    fn find_application(&self, name: &[u16]) -> Result<Option<(ProfileHandle, String)>> {
        let find = self.api.entry::<FnFindApplication>(0xEEE5_66B2, 0)?;
        let mut profile: ProfileHandle = std::ptr::null_mut();
        let mut found = zeroed::<DrsApplication>();
        found.version = version_word::<DrsApplication>(4);
        // SAFETY: an open session, a NUL-terminated name, out pointers ours.
        let status = unsafe { find(self.handle, name.as_ptr(), &mut profile, &mut *found) };
        match status {
            STATUS_OK => {
                let end = found.file_name.iter().position(|&c| c == 0).unwrap_or(TEXT_UNITS);
                Ok(Some((profile, String::from_utf16_lossy(&found.file_name[..end]))))
            }
            STATUS_EXECUTABLE_NOT_FOUND => Ok(None),
            other => expect_ok(other, "looking up victory.exe").map(|()| None),
        }
    }

    /// The profile for `victory.exe`: the one that holds it, or ours, made (and given the file) now.
    fn profile_for_exe(&self, notes: &mut Vec<String>) -> Result<ProfileHandle> {
        if let Some(profile) = self.profile_of_exe()? {
            return Ok(profile);
        }
        let find = self.api.entry::<FnFindProfile>(0x7E4A_9A0B, 0)?;
        let name = to_wide(PROFILE_NAME);
        let mut profile: ProfileHandle = std::ptr::null_mut();
        // SAFETY: an open session, a NUL-terminated name, an out pointer ours.
        let status = unsafe { find(self.handle, name.as_ptr(), &mut profile) };
        if status == STATUS_PROFILE_NOT_FOUND {
            let create = self.api.entry::<FnCreateProfile>(0xCC17_6068, 0)?;
            let mut description = zeroed::<DrsProfile>();
            description.version = version_word::<DrsProfile>(1);
            copy_text(&mut description.name, PROFILE_NAME);
            description.gpu_support = 1; // GeForce
            // SAFETY: as above, with a filled description.
            expect_ok(unsafe { create(self.handle, &mut *description, &mut profile) }, "making the profile")?;
            notes.push(format!("made the driver profile \"{PROFILE_NAME}\""));
        } else {
            expect_ok(status, "looking up the profile")?;
        }
        let add = self.api.entry::<FnCreateApplication>(0x4347_A9DE, 0)?;
        let mut app = zeroed::<DrsApplication>();
        app.version = version_word::<DrsApplication>(4);
        copy_text(&mut app.file_name, EXE);
        // SAFETY: an open session, a profile of it, a filled application description.
        expect_ok(unsafe { add(self.handle, profile, &mut *app) }, "adding victory.exe to the profile")?;
        notes.push(format!("added {EXE} to it"));
        Ok(profile)
    }

    /// The DWORD the profile holds for `id`; `None` when it does not set it.
    fn read(&self, profile: ProfileHandle, id: u32) -> Result<Option<u32>> {
        let get = self.api.entry::<FnGetSetting>(0xEA99_498D, 0x73BF_8338)?;
        let mut setting = dword_setting(id, 0);
        let mut size = size_of::<DrsSetting>() as u32; // in/out: offer the full structure
        // SAFETY: an open session, a profile of it, out pointers ours.
        let status = unsafe { get(self.handle, profile, id, &mut *setting, &mut size) };
        if status == STATUS_SETTING_NOT_FOUND {
            return Ok(None);
        }
        expect_ok(status, "reading a setting")?;
        let bytes = [
            setting.current_value[0],
            setting.current_value[1],
            setting.current_value[2],
            setting.current_value[3],
        ];
        Ok(Some(u32::from_le_bytes(bytes)))
    }

    fn write(&self, profile: ProfileHandle, id: u32, value: u32) -> Result<()> {
        let set = self.api.entry::<FnSetSetting>(0x8A2C_F5F5, 0x577D_D202)?;
        let mut setting = dword_setting(id, value);
        // SAFETY: an open session, a profile of it, a filled setting.
        expect_ok(unsafe { set(self.handle, profile, &mut *setting, 0, 0) }, "writing a setting")
    }

    /// Removes the setting from the profile, so the driver's default applies; not being set is fine.
    fn delete(&self, profile: ProfileHandle, id: u32) -> Result<()> {
        let delete = self.api.entry::<FnDeleteSetting>(0xE4A4_D570, 0)?;
        // SAFETY: an open session and a profile of it.
        let status = unsafe { delete(self.handle, profile, id) };
        if status == STATUS_SETTING_NOT_FOUND {
            return Ok(());
        }
        expect_ok(status, "deleting a setting")
    }

    fn save(&self) -> Result<()> {
        let save = self.api.entry::<FnSession>(0xFCBC_7E14, 0)?;
        // SAFETY: an open session.
        expect_ok(unsafe { save(self.handle) }, "saving the driver settings")
    }
}

/// What the settings of the executable's profile say, as one line.
fn describe(enable: Option<u32>, apis: Option<u32>) -> String {
    let state = match enable {
        None => "not set (inherits the driver's base profile; off unless turned on globally)".to_string(),
        Some(0) => "off (written as 0)".to_string(),
        Some(_) => "on".to_string(),
    };
    match apis {
        None => format!("Smooth Motion for {EXE}: {state}; APIs: not set"),
        Some(mask) => format!("Smooth Motion for {EXE}: {state}; APIs mask {mask} (Direct3D 12 is bit 0)"),
    }
}

fn status(nvapi: &Nvapi) -> Result<String> {
    use std::os::windows::ffi::OsStrExt;
    let drs = nvapi.session()?;
    let path = std::env::current_exe()?;
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let effective = drs.find_application(&name)?;
    let same_profile = drs.profile_of_exe().is_ok_and(|bare| bare == effective.as_ref().map(|(p, _)| *p));
    let mut line = match effective {
        Some((profile, matched)) => format!("{}; matched application: {matched}", describe(drs.read(profile, SETTING_ENABLE)?, drs.read(profile, SETTING_APIS)?)),
        None => format!("{}; no application matched the running executable", describe(None, None)),
    };
    if !same_profile {
        line.push_str("; basename writes do not reliably target this effective profile");
    }
    Ok(line)
}

fn turn_on(nvapi: &Nvapi) -> Result<String> {
    let drs = nvapi.session()?;
    let mut notes = Vec::new();
    // nothing is kept unless the final save succeeds, so say so when a step fails
    let applied = (|| -> Result<()> {
        let profile = drs.profile_for_exe(&mut notes)?;
        drs.write(profile, SETTING_APIS, API_D3D12)?;
        drs.write(profile, SETTING_ENABLE, 1)?;
        drs.save()
    })();
    if let Err(error) = applied {
        let tried = if notes.is_empty() { String::new() } else { format!(" (tried: {})", notes.join("; ")) };
        return Err(error.context(format!("nothing was applied{tried}")));
    }
    notes.push(format!("Smooth Motion on for {EXE} (stays until `victory smooth-motion off`)"));
    Ok(notes.join("; "))
}

fn turn_off(nvapi: &Nvapi) -> Result<String> {
    let drs = nvapi.session()?;
    let Some(profile) = drs.profile_of_exe()? else {
        return Ok(format!("no driver profile holds {EXE}: nothing to undo"));
    };
    drs.delete(profile, SETTING_ENABLE)?;
    drs.delete(profile, SETTING_APIS)?;
    drs.save()?;
    Ok(format!("Smooth Motion settings deleted for {EXE}: the exe's own profile no longer sets it (a global Smooth Motion setting would still apply)"))
}

/// `victory smooth-motion <action>`. An error (so exit code 1) when NVAPI or the driver is missing
/// or refuses a call.
pub fn run(action: Action) -> Result<()> {
    let nvapi = Nvapi::load()?;
    let line = match action {
        Action::Status => status(&nvapi)?,
        Action::On => turn_on(&nvapi)?,
        Action::Off => turn_off(&nvapi)?,
    };
    println!("{line}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sizes NVAPI encodes in the structures' version words (`NVDRS_PROFILE_VER1`,
    /// `NVDRS_APPLICATION_VER_V4`, `NVDRS_SETTING_VER1`).
    #[test]
    fn structures_have_the_drivers_sizes() {
        assert_eq!(size_of::<DrsProfile>(), 4116);
        assert_eq!(size_of::<DrsApplication>(), 20492);
        assert_eq!(size_of::<DrsSetting>(), 12320);
        assert_eq!(version_word::<DrsSetting>(1), 12320 | (1 << 16));
        assert_eq!(version_word::<DrsApplication>(4), 20492 | (4 << 16));
    }

    #[test]
    fn dword_setting_holds_its_value_little_endian() {
        let setting = dword_setting(SETTING_ENABLE, 0x0102_0304);
        assert_eq!(setting.id, SETTING_ENABLE);
        assert_eq!(setting.kind, 0);
        assert_eq!(&setting.current_value[..5], &[4, 3, 2, 1, 0]);
    }

    #[test]
    fn text_is_cut_to_leave_the_terminator() {
        let mut to = [0xFFFFu16; TEXT_UNITS];
        copy_text(&mut to, "ab");
        assert_eq!(&to[..3], &[b'a' as u16, b'b' as u16, 0xFFFF]);
        // (the fill is only over the text; a zeroed structure supplies the terminator)
        let long = "x".repeat(TEXT_UNITS + 10);
        let mut zero = [0u16; TEXT_UNITS];
        copy_text(&mut zero, &long);
        assert_eq!(zero[TEXT_UNITS - 1], 0);
        assert_eq!(zero[TEXT_UNITS - 2], b'x' as u16);
    }

    #[test]
    fn status_text_tells_the_cases_apart() {
        assert!(describe(None, None).contains("not set"));
        assert!(describe(Some(0), None).contains("off (written as 0)"));
        assert!(describe(Some(1), Some(1)).contains("APIs mask 1"));
    }

    #[test]
    fn error_names_the_call_and_the_status() {
        let text = expect_ok(-5, "saving").unwrap_err().to_string();
        assert!(text.contains("saving") && text.contains("-5"));
    }

    #[test]
    fn the_action_is_parsed_from_its_word() {
        assert_eq!(Action::from_str("on", true), Ok(Action::On));
        assert_eq!(Action::from_str("OFF", true), Ok(Action::Off));
        assert_eq!(Action::from_str("status", true), Ok(Action::Status));
        assert!(Action::from_str("maybe", true).is_err());
    }
}
