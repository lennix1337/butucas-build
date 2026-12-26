//! DLSS multi frame generation on cards NVIDIA does not offer it on.
//!
//! - Ada (RTX 40): built in. Every DLSS-G module of the process, loaded or
//!   about to run, has the two places of [`gate`] opened in memory, only if
//!   both are found and checked. No file is written; NVIDIA's binaries are
//!   neither changed nor shipped.
//! - Ampere and Turing (RTX 30 and 20): NVIDIA's DLSS-G has no path for them.
//!   dashdogy's MFG Unlocker (MIT, github.com/dashdogy/MFG-Unlocker) does;
//!   `scripts/get-nvidia-sdks.ps1` downloads the pinned release from its
//!   author when the player asks for NVIDIA's files, and it is loaded here,
//!   into this process only, when frame generation is asked for.
//! - Blackwell and newer, and anything else: nothing is done.
//!
//! `VICTORY_MFG_UNLOCK` (read once): unset or `auto` as above; `0` neither;
//! `1` as `auto`, and on RTX 30/20 the unlocker is loaded even while frame
//! generation is off at the start, so that the F1 menu can switch it on.
//! `VICTORY_MFG_UNLOCKER_DLL=<full path>` (RTX 30/20): a copy of the unlocker
//! the player installed, loaded as it is, in place of the downloaded one.
//!
//! On Ada the two places are not opened at once. The count reported is opened
//! as the module is loaded (Streamline reads it at its start). The count check
//! also changes the path 2x takes, so it stays NVIDIA's until a factor above 2
//! is asked for ([`ask_more`]); from then on it stays open, also when the menu
//! goes back to 2x (frames in flight may still carry the higher count).
//!
//! A factor above 2 saved before the unlock existed is not taken for a choice:
//! [`kept`] brings it to 2 until the player picks one anew ([`chose`]).
//!
//! Every DLSS-G module of the process is noted, for its version in the log.
//!
//! Threads: [`install`] runs once at the start, before `slInit`. The loader's
//! notification runs on whatever thread loads a module, under the loader lock:
//! it reads and writes that module's image and takes [`PROVIDERS`] only; it
//! does not log and asks nothing of DXGI (the card is read before it is
//! registered). [`ask_more`] writes from the presenting thread, under
//! [`PROVIDERS`], one aligned two-byte store: a thread running that code sees
//! the old branch or the new one. [`report`] logs, from the threads that ask
//! frame generation its state.

mod gate;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Mutex, Once, OnceLock};

use victory_policy::gpu::{self, Arch, Unlock};

/// The release `scripts/get-nvidia-sdks.ps1` downloads: MFG Unlocker 1.7.3's
/// `MFGUnlocker.dll` (the script pins the same hash).
const UNLOCKER_SHA256: [u8; 32] = [
    0xae, 0x31, 0xd1, 0xd4, 0x0a, 0xd4, 0x7c, 0x01, 0x7e, 0x7a, 0x61, 0xc9, 0x4b, 0x40, 0xee, 0x82,
    0x84, 0x75, 0xeb, 0xc5, 0x44, 0xbf, 0x4a, 0x84, 0x71, 0x1c, 0x70, 0xb7, 0xfa, 0x46, 0xdb, 0x7c,
];

/// The card the title runs on.
#[derive(Clone, Debug)]
pub struct Card {
    pub name: String,
    pub device: u32,
    pub arch: Arch,
}

/// Whether DLSS-G modules are to be changed (an Ada card, the unlock not off):
/// set before the notification is registered, so that the callback reads no card.
static CHANGE: AtomicBool = AtomicBool::new(false);
/// A factor above 2 was asked for: the count check is opened too.
static MORE: AtomicBool = AtomicBool::new(false);
/// A page's protection could not be put back after a write.
static UNRESTORED: AtomicBool = AtomicBool::new(false);

/// An NVIDIA card of this PC, or the one `adapter` names (`VICTORY_ADAPTER`'s
/// rule), for a caller that is not the layer's run: nothing is kept, and a
/// laptop whose first adapter is the processor's still gives the NVIDIA one.
pub fn nvidia_card(adapter: Option<&str>) -> Card {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let asked = adapter.map(|a| a.trim().to_lowercase()).filter(|a| !a.is_empty());
    // SAFETY: plain DXGI queries.
    let found = unsafe {
        CreateDXGIFactory1::<IDXGIFactory1>().ok().and_then(|factory| {
            (0..).map_while(|i| factory.EnumAdapters1(i).ok()).filter_map(|a| a.GetDesc1().ok()).find(|d| {
                asked.as_ref().map_or(d.VendorId == 0x10de, |name| {
                    String::from_utf16_lossy(&d.Description).to_lowercase().contains(name)
                })
            })
        })
    };
    found.map_or_else(unknown_card, |d| card_of(&d))
}

fn unknown_card() -> Card {
    Card { name: "unknown".into(), device: 0, arch: Arch::Other }
}

fn card_of(d: &windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1) -> Card {
    let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
    Card { name: String::from_utf16_lossy(&d.Description[..len]), device: d.DeviceId, arch: gpu::arch_of(d.VendorId, d.DeviceId) }
}

/// The card of `VICTORY_ADAPTER`, else the system's first. Read once.
pub fn card() -> &'static Card {
    static CARD: OnceLock<Card> = OnceLock::new();
    CARD.get_or_init(|| {
        // SAFETY: plain DXGI queries.
        let desc = unsafe {
            use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
            crate::host::chosen_adapter()
                .or_else(|| CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok())
                .and_then(|a| a.GetDesc1().ok())
        };
        desc.map_or_else(unknown_card, |d| card_of(&d))
    })
}

/// `VICTORY_MFG_UNLOCK`.
pub fn unlock() -> Unlock {
    static UNLOCK: OnceLock<Unlock> = OnceLock::new();
    *UNLOCK.get_or_init(|| Unlock::parse(std::env::var("VICTORY_MFG_UNLOCK").ok().as_deref()))
}

fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("victory"))
}

/// The factors above 2 the player chose since the unlock exists, one a line.
/// The launchers write it too.
const CHOSEN: &str = "mfg-chosen";

fn chosen_text() -> String {
    home().and_then(|h| std::fs::read_to_string(h.join(CHOSEN)).ok()).unwrap_or_default()
}

/// The player picked `factor` now (a launcher, the F1 menu, the command line).
pub fn chose(factor: u32) {
    let text = chosen_text();
    if factor > 2
        && !gpu::was_chosen(&text, factor)
        && let Some(home) = home()
        && let Err(e) = std::fs::create_dir_all(&home).and_then(|()| std::fs::write(home.join(CHOSEN), format!("{text}{factor}\r\n")))
    {
        tracing::debug!(error = %e, "mfg-chosen was not written");
    }
}

/// The factor to run for `factor`, asked at the start or shown by the menu.
/// Only the one the F1 menu's file held when this run began is a saved setting
/// that may be older than the unlock (`victory_policy::gpu::kept_factor`); any
/// other was given for this run (the environment, `local.cmd`, a script) and
/// stands, and the launchers bring their own saved ones down. When it is
/// brought down, the menu's file is brought down with it, and it is said.
pub(crate) fn kept(factor: u32) -> u32 {
    let menu = std::env::var_os("VICTORY_MENU_FILE").filter(|v| !v.is_empty());
    static SAVED: OnceLock<Option<u32>> = OnceLock::new();
    let saved = *SAVED.get_or_init(|| gpu::menu_factor(&std::fs::read_to_string(menu.as_ref()?).ok()?));
    if saved != Some(factor) {
        return factor;
    }
    let kept = gpu::kept_factor(card().arch, factor, gpu::was_chosen(&chosen_text(), factor));
    if kept != factor {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            tracing::warn!(asked = factor, given = kept, id = "E-GPU-MFG-SAVED", "a frame generation factor saved before the unlock existed was brought to 2x; choose 3x or more again to use it (unofficial)");
            if let Some(menu) = &menu
                && let Ok(text) = std::fs::read_to_string(menu)
                && let Err(e) = std::fs::write(menu, gpu::lower_menu_factor(&text))
            {
                tracing::debug!(error = %e, "the menu file was not rewritten");
            }
        });
    }
    kept
}

/// The unlocker to load: the player's own (`VICTORY_MFG_UNLOCKER_DLL`), else
/// the downloaded one. Whether a file is there, not whether it loads.
pub fn unlocker_path() -> Option<PathBuf> {
    let named = std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").filter(|v| !v.is_empty()).map(PathBuf::from);
    named.or_else(|| Some(home()?.join("mfg-unlocker").join("MFGUnlocker.dll"))).filter(|p| p.is_absolute() && p.is_file())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Not a card or a setting for which anything is changed.
    Untouched,
    /// Both places opened by us.
    Opened,
    /// Found already open: left alone.
    AlreadyOpen,
    Refused(&'static str),
}

/// One DLSS-G module now loaded.
struct Provider {
    base: usize,
    version: [u16; 4],
    verdict: Verdict,
    /// Where its count check is, while it is still NVIDIA's and is to be opened; else 0.
    check: usize,
}

static PROVIDERS: Mutex<Vec<Provider>> = Mutex::new(Vec::new());

/// What happened with the external unlocker: 0 not tried, 1 loaded, else why not ([`EXTERNAL_WHY`]).
static EXTERNAL: AtomicU8 = AtomicU8::new(0);
static EXTERNAL_WHY: OnceLock<String> = OnceLock::new();
/// The highest factor last reported (0: not asked yet).
static MOST: AtomicU32 = AtomicU32::new(0);

/// Before `slInit`, when frame generation may be asked for in this run.
/// `factor`: what is asked from the start (0: only ready for the menu).
pub(crate) fn install(factor: u32) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // The card and the switch first: what follows may run under the loader lock.
        let (arch, unlock) = (card().arch, unlock());
        CHANGE.store(arch == Arch::Ada && unlock != Unlock::Off, Ordering::Release);
        MORE.store(factor > 2, Ordering::Release);
        // Every card's DLSS-G is noted, for the log; only an Ada's is changed ([`inspect`]).
        watch();
        if unlock == Unlock::Off {
            return;
        }
        match arch {
            Arch::Ampere | Arch::Turing if factor != 0 || unlock == Unlock::On => {
                match load_unlocker() {
                    Ok(path) => {
                        EXTERNAL.store(1, Ordering::Release);
                        tracing::info!(path = %path.display(), "MFG Unlocker (dashdogy, unofficial) loaded into this process: DLSS frame generation on RTX 30/20; its own menu opens with F8");
                    }
                    Err(why) => {
                        EXTERNAL.store(2, Ordering::Release);
                        let _ = EXTERNAL_WHY.set(why.clone());
                        tracing::warn!(id = "E-GPU-MFG-UNLOCKER", "MFG Unlocker not loaded: {why}; no DLSS frame generation on this card");
                    }
                }
            }
            _ => {}
        }
    });
}

fn sha256(bytes: &[u8]) -> Option<[u8; 32]> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut hash = [0u8; 32];
    let len = u32::try_from(bytes.len()).ok()?;
    // SAFETY: the input and output live through the call and their lengths are theirs.
    let code = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, bytes.as_ptr(), len, hash.as_mut_ptr(), 32) };
    (code == 0).then_some(hash)
}

/// Whether `file` is the pinned release's `MFGUnlocker.dll`.
pub fn is_pinned_unlocker(file: &Path) -> bool {
    std::fs::read(file).is_ok_and(|bytes| sha256(&bytes) == Some(UNLOCKER_SHA256))
}

fn load_unlocker() -> Result<PathBuf, String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32};
    let path = unlocker_path().ok_or("it is not on this PC (\"Download NVIDIA files\" in the launcher, or `victory get-dlss`, fetches it)")?;
    // Held, shared for reading only, from the check to the load.
    let mut held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let ours = std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").is_none_or(|v| v.is_empty());
    if ours {
        let mut bytes = Vec::new();
        held.read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if sha256(&bytes) != Some(UNLOCKER_SHA256) {
            return Err(format!("{} is not the release this build expects (SHA-256 differs)", path.display()));
        }
        move_menu_key();
    }
    // SAFETY: the pinned release, or the file the player named; its start code runs.
    let library = unsafe {
        crate::streamline::runtime::Library::load(&path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32, false)
    };
    library.map_err(|e| format!("{} did not load ({e})", path.display()))?;
    Ok(path)
}

/// The unlocker's menu opens with Backspace, which is our B button. It reads
/// its key from `RTX40MFG-UI.ini` beside the executable (`[Overlay]
/// ToggleKey`, a virtual-key code): where there is no such file yet, ours says
/// F8 (119). A file that is there is the player's and is left.
fn move_menu_key() {
    let Some(ini) = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("RTX40MFG-UI.ini"))) else { return };
    if ini.exists() {
        return;
    }
    if let Err(e) = std::fs::write(&ini, "[Overlay]\r\nToggleKey=119\r\n") {
        tracing::debug!(error = %e, "the unlocker's menu key stays Backspace: its ini was not written");
    }
}

/// `nvngx_dlssg*.dll`, or the driver's downloaded one (`models\dlssg\...\*.bin`).
fn is_dlssg(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let name = path.rsplit(['\\', '/']).next().unwrap_or("");
    (name.starts_with("nvngx_dlssg") && name.ends_with(".dll"))
        || (path.contains("\\models\\dlssg\\") && name.ends_with(".bin"))
}

/// `UNICODE_STRING`.
#[repr(C)]
struct Name {
    bytes: u16,
    room: u16,
    text: *const u16,
}

/// `LDR_DLL_LOADED_NOTIFICATION_DATA`.
#[repr(C)]
struct Loaded {
    flags: u32,
    full: *const Name,
    base_name: *const Name,
    base: *const u8,
    size: u32,
}
const _: () = assert!(size_of::<Loaded>() == 40);

unsafe extern "system" fn notified(reason: u32, data: *const Loaded, _context: *mut c_void) {
    // 1: loaded (mapped, its start code not yet run); 2: unloaded. Both give the same structure.
    if reason != 1 && reason != 2 {
        return;
    }
    // SAFETY: the loader's structures, valid for this call.
    let (path, base) = unsafe {
        let Some(data) = data.as_ref() else { return };
        let Some(name) = data.full.as_ref() else { return };
        (String::from_utf16_lossy(std::slice::from_raw_parts(name.text, usize::from(name.bytes) / 2)), data.base)
    };
    if !is_dlssg(&path) {
        return;
    }
    if reason == 1 {
        inspect(base);
    } else {
        // NGX loads a DLSS-G to look at it, lets it go and loads it again, often at the same
        // address: what is gone is forgotten, so that the next copy is looked at anew.
        PROVIDERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.base != base as usize);
    }
}

/// Asks the loader to tell of every module from here on, and looks at those
/// already there.
fn watch() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    type Register = unsafe extern "system" fn(
        u32,
        unsafe extern "system" fn(u32, *const Loaded, *mut c_void),
        *mut c_void,
        *mut *mut c_void,
    ) -> i32;
    let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: a NUL-terminated name; ntdll is always loaded.
    let found = unsafe { GetProcAddress(GetModuleHandleW(ntdll.as_ptr()), c"LdrRegisterDllNotification".as_ptr().cast()) };
    let mut cookie = std::ptr::null_mut();
    // SAFETY: the export has this signature (documented); the callback is for the life of the process.
    let code = found.map(|f| unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, Register>(f)(0, notified, std::ptr::null_mut(), &mut cookie)
    });
    if code != Some(0) {
        tracing::warn!(id = "E-GPU-MFG-WATCH", ?code, "DLSS frame generation: the loader gives no notification; a DLSS-G loaded later stays at 2x");
    }
    let mut modules = vec![std::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    let room = (modules.len() * size_of::<usize>()) as u32;
    // SAFETY: `modules` has `room` bytes; the pseudo-handle is ours.
    if unsafe { EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), room, &mut needed) } == 0 {
        return;
    }
    modules.truncate(needed as usize / size_of::<usize>());
    let mut path = [0u16; 1024];
    for module in modules {
        // SAFETY: a module of this process and a buffer of the length given.
        let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
        if is_dlssg(&String::from_utf16_lossy(&path[..len as usize])) {
            inspect(module.cast());
        }
    }
}

/// Whether every page of the range is committed and may be read; `protect`
/// (if given) is what each must be exactly.
fn pages(start: *const u8, len: usize, protect: Option<u32>) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    let (mut at, end) = (start as usize, start as usize + len);
    while at < end {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a structure to fill; the address is only asked about.
        if unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) } == 0
            || info.State != MEM_COMMIT
            || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || protect.is_some_and(|p| info.Protect != p)
        {
            return false;
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

/// Looks at one DLSS-G module and opens what is to be opened if all is as
/// expected.
fn inspect(base: *const u8) {
    let mut providers = PROVIDERS.lock().unwrap_or_else(|e| e.into_inner());
    if base.is_null() || providers.iter().any(|p| p.base == base as usize) {
        return;
    }
    let mut provider = open(base, CHANGE.load(Ordering::Acquire));
    if MORE.load(Ordering::Acquire) {
        open_check(&mut provider);
    }
    providers.push(provider);
}

/// Reads the module and, where it is to be changed, opens the count reported.
fn open(base: *const u8, change: bool) -> Provider {
    let mut provider = Provider { base: base as usize, version: [0; 4], verdict: Verdict::Refused("its image could not be read"), check: 0 };
    if !pages(base, 0x1000, None) {
        return provider;
    }
    // SAFETY: the first page, readable: the headers' `SizeOfImage`.
    let head = unsafe { std::slice::from_raw_parts(base, 0x1000) };
    let at = |o: usize| head.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let size = at(0x3c).and_then(|nt| at(nt + 24 + 56)).unwrap_or(0);
    if !(0x1000..0x4000_0000).contains(&size) || !pages(base, size, None) {
        return provider;
    }
    let (version, found) = {
        // SAFETY: every page of the image is committed and readable; the slice
        // is gone before anything is written.
        let image = unsafe { std::slice::from_raw_parts(base, size) };
        (gate::version(image).unwrap_or([0; 4]), change.then(|| gate::find(image)))
    };
    provider.version = version;
    provider.verdict = match found {
        None => Verdict::Untouched,
        Some(Ok(gate::Gates::Open)) => Verdict::AlreadyOpen,
        Some(Err(why)) => Verdict::Refused(why),
        Some(Ok(gate::Gates::Closed(sites))) => {
            // SAFETY: `find` gave offsets inside the image, checked as described there.
            let (check, reported) = unsafe { (base.add(sites.check), base.add(sites.reported)) };
            // Both places must be writable as expected before the first is changed.
            if !pages(check, 2, Some(EXECUTE_READ)) || !pages(reported, 1, Some(EXECUTE_READ)) {
                Verdict::Refused("its code pages are not protected as a loaded module's are")
            } else {
                // SAFETY: one byte of a validated place, in a page just checked.
                match unsafe { write(reported, &[gate::ADA]) } {
                    Ok(()) => {
                        provider.check = check as usize;
                        Verdict::Opened
                    }
                    Err(why) => Verdict::Refused(why),
                }
            }
        }
    };
    provider
}

/// Opens the count check of a module whose reported count is open.
fn open_check(provider: &mut Provider) {
    if provider.check == 0 {
        return;
    }
    // SAFETY: the place [`open`] found in this module, which is still loaded (an
    // unload takes `PROVIDERS`, held here); even, so the store is one write.
    match unsafe { write(provider.check as *const u8, &gate::CHECK_OPENED) } {
        Ok(()) => provider.check = 0,
        Err(why) => provider.verdict = Verdict::Refused(why),
    }
}

/// Whether a factor above 2 still needs a write into a loaded DLSS-G.
pub(crate) fn check_closed() -> bool {
    !MORE.load(Ordering::Acquire) && PROVIDERS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|p| p.check != 0)
}

/// Before a factor above 2 is asked of DLSS-G: the count checks are opened.
pub(crate) fn ask_more() {
    let mut providers = PROVIDERS.lock().unwrap_or_else(|e| e.into_inner());
    MORE.store(true, Ordering::Release);
    providers.iter_mut().for_each(open_check);
}

const EXECUTE_READ: u32 = windows_sys::Win32::System::Memory::PAGE_EXECUTE_READ;

/// Writes one byte, or two at an even address, into a loaded module's code and
/// puts the page's protection back. `Ok` once the bytes are written, also when
/// the protection could not be restored ([`UNRESTORED`], warned by [`report`]).
///
/// # Safety
/// `at` is a validated place of `bytes.len()` bytes in a module that stays loaded.
unsafe fn write(at: *const u8, bytes: &[u8]) -> Result<(), &'static str> {
    use std::sync::atomic::{AtomicU8, AtomicU16};
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_WRITECOPY, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let protect = |to: u32| {
        let mut was = 0;
        // SAFETY: committed pages of a loaded module; `was` is writable.
        unsafe { VirtualProtect(at.cast(), bytes.len(), to, &mut was) != 0 }
    };
    if !pages(at, bytes.len(), Some(EXECUTE_READ)) || !protect(PAGE_EXECUTE_WRITECOPY) {
        return Err("its code pages could not be made writable");
    }
    // SAFETY: writable now; a two-byte place is even (gate::find), so each store is one write.
    unsafe {
        match *bytes {
            [a] => (*at.cast::<AtomicU8>()).store(a, Ordering::SeqCst),
            [a, b] => (*at.cast::<AtomicU16>()).store(u16::from_le_bytes([a, b]), Ordering::SeqCst),
            _ => {}
        }
        FlushInstructionCache(GetCurrentProcess(), at.cast(), bytes.len());
    }
    if !protect(EXECUTE_READ) {
        UNRESTORED.store(true, Ordering::Release);
    }
    Ok(())
}

/// Of the DLSS-G modules seen, those of the newest version decide (NGX runs
/// the newest): its version, what became of it.
fn newest() -> Option<([u16; 4], Verdict)> {
    let providers = PROVIDERS.lock().unwrap_or_else(|e| e.into_inner());
    let version = providers.iter().map(|p| p.version).max()?;
    let of_it = || providers.iter().filter(|p| p.version == version);
    let verdict = of_it()
        .map(|p| p.verdict)
        .find(|v| matches!(v, Verdict::Refused(_)))
        .or_else(|| of_it().map(|p| p.verdict).next())?;
    Some((version, verdict))
}

/// The highest factor to ask for, when the card's state says it generates
/// `reported` frames for each one rendered. A DLSS-G that could not be opened
/// on Ada holds it at 2x: such a one stands still above that.
pub(crate) fn highest(reported: u32) -> u32 {
    let held = card().arch == Arch::Ada
        && unlock() != Unlock::Off
        && matches!(newest(), Some((_, Verdict::Refused(_))));
    if held { 2 } else { reported.saturating_add(1).clamp(2, 6) }
}

/// The highest factor known for this run, for the menu (`None`: not asked yet).
pub(crate) fn most() -> Option<u32> {
    Some(MOST.load(Ordering::Relaxed)).filter(|&m| m != 0)
}

/// Why frame generation is held at 2x in this run, for the menu.
pub(crate) fn held() -> Option<String> {
    let card = card();
    let held = most() == Some(2) && matches!(card.arch, Arch::Ada);
    held.then(why)
}

fn why() -> String {
    let card = card();
    if unlock() == Unlock::Off {
        return "off (VICTORY_MFG_UNLOCK=0)".into();
    }
    match card.arch {
        Arch::Blackwell => "not needed on this card".into(),
        Arch::Other => "not for this card".into(),
        Arch::Turing | Arch::Ampere => match EXTERNAL.load(Ordering::Acquire) {
            1 => "external MFG Unlocker loaded (unofficial)".into(),
            2 => format!("external MFG Unlocker not loaded: {}", EXTERNAL_WHY.get().map_or("?", String::as_str)),
            _ => "external MFG Unlocker not asked for: frame generation is off at the start".into(),
        },
        Arch::Ada => match newest() {
            Some((_, Verdict::Opened)) if MORE.load(Ordering::Acquire) => "built in, unlocked in memory (unofficial)".into(),
            Some((_, Verdict::Opened)) => "built in (unofficial): 3x and above unlock when chosen; 2x runs NVIDIA's own path".into(),
            Some((_, Verdict::AlreadyOpen)) => "left alone: this DLSS-G already allows more".into(),
            Some((_, Verdict::Refused(why))) => format!("not unlocked, 2x only: {why}"),
            Some((_, Verdict::Untouched)) | None => "no DLSS-G was loaded to unlock".into(),
        },
    }
}

/// The log line and `%LOCALAPPDATA%\victory\mfg.txt` (the launchers offer no
/// more than it says), each time either changes. `factor`: the highest
/// ([`highest`]'s), or 0 where frame generation is not supported.
pub(crate) fn report(factor: u32) {
    if factor != 0 {
        MOST.store(factor, Ordering::Relaxed);
    }
    let card = card();
    let version = newest().map_or_else(|| "not loaded".to_owned(), |(v, _)| format!("{}.{}.{}", v[0], v[1], v[2]));
    let why = why();
    let text = format!(
        "device={:04x}\nmode={}\ncard={}\narch={}\ndlssg={version}\nunlock={why}\nmost={factor}\n",
        card.device,
        unlock().name(),
        card.name,
        card.arch.name()
    );
    if UNRESTORED.swap(false, Ordering::AcqRel) {
        tracing::warn!(id = "E-GPU-MFG-PROTECT", "DLSS Frame Generation was unlocked, but its code page's protection could not be put back");
    }
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == text {
        return;
    }
    tracing::info!(
        card = %card.name,
        arch = card.arch.name(),
        dlssg = %version,
        unlock = %why,
        highest = factor,
        "DLSS Frame Generation: card and highest factor (0: no frame generation)"
    );
    if let Some(home) = home() {
        write_report(&home, &text);
    }
    *last = text;
}

fn write_report(home: &Path, text: &str) {
    if let Err(e) = std::fs::create_dir_all(home).and_then(|()| std::fs::write(home.join("mfg.txt"), text)) {
        tracing::debug!(error = %e, "mfg.txt was not written");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dlssg_modules_are_looked_at() {
        assert!(is_dlssg(r"C:\sdk\bin\x64\nvngx_dlssg.dll"));
        assert!(is_dlssg(r"C:\ProgramData\NVIDIA\NGX\models\dlssg\versions\1\files\160_E658700.bin"));
        assert!(!is_dlssg(r"C:\sdk\bin\x64\nvngx_dlss.dll"));
        assert!(!is_dlssg(r"C:\sdk\bin\x64\sl.dlss_g.dll"));
        assert!(!is_dlssg(r"C:\ProgramData\NVIDIA\NGX\models\dlss\versions\1\files\160_E658700.bin"));
    }
}
