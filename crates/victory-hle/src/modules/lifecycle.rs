//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first constrains it (its
//! constrained-change routines run), then suspends it (its suspend routines
//! run, and it has a second to save) and then ends the process. Closing the
//! title's window does the same here; a new launch then starts `victory`
//! again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use super::gameinput::mouse;
use crate::{HleModule, hle_export};

/// A suspend routine (`quiesced`) or a constrained-change routine
/// (`constrained`): both take a flag and the title's context.
type Routine = extern "system" fn(flag: u8, context: *mut c_void);

/// Registration id, routine and context.
type Registration = (usize, Routine, usize);

struct Subscribers {
    entries: Vec<Registration>,
    /// Callbacks in flight. Unregister waits for other threads to finish
    /// calling a removed entry before the caller may free its context.
    running: Vec<(usize, ThreadId)>,
    /// Only one notification pass can call the title's callbacks at a time.
    /// Otherwise two callbacks for the same token can each unregister itself
    /// and wait forever for the other. A reentrant pass on the same thread
    /// must not recursively deliver the same callback again.
    notifying: Option<ThreadId>,
}

struct Notifications {
    subscribers: Mutex<Subscribers>,
    done: Condvar,
}

impl Notifications {
    const fn new() -> Self {
        Self {
            subscribers: Mutex::new(Subscribers { entries: Vec::new(), running: Vec::new(), notifying: None }),
            done: Condvar::new(),
        }
    }

    fn count(&self) -> usize {
        self.subscribers.lock().unwrap_or_else(|e| e.into_inner()).entries.len()
    }

    fn register(&self, routine: Option<Routine>, context: *mut c_void, registration: *mut usize) -> u32 {
        let Some(routine) = routine else { return ERROR_INVALID_PARAMETER };
        if registration.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: checked non-null; publish the token before this callback
        // can become visible to another thread that delivers notifications.
        unsafe { registration.write(id) };
        subscribers.entries.push((id, routine, context as usize));
        0
    }

    fn unregister(&self, id: usize) {
        let me = std::thread::current().id();
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subscribers.entries.retain(|entry| entry.0 != id);
        // Never wait for our own callback: it is allowed to unregister
        // itself. Another thread must finish before its context is freed.
        while subscribers.running.iter().any(|&(running, thread)| running == id && thread != me) {
            subscribers = self.done.wait(subscribers).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn notify(&self) {
        let me = std::thread::current().id();
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(owner) = subscribers.notifying {
            if owner == me {
                return; // nested notification on this callback's own thread
            }
            subscribers = self.done.wait(subscribers).unwrap_or_else(|e| e.into_inner());
        }
        subscribers.notifying = Some(me);
        let ids: Vec<_> = subscribers.entries.iter().map(|entry| entry.0).collect();
        drop(subscribers);
        for id in ids {
            let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            let Some((_, routine, context)) = subscribers.entries.iter().find(|entry| entry.0 == id).copied() else {
                continue;
            };
            subscribers.running.push((id, me));
            drop(subscribers);
            routine(1, context as *mut c_void);
            let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(index) = subscribers.running.iter().rposition(|&entry| entry == (id, me)) {
                subscribers.running.swap_remove(index);
            }
            drop(subscribers);
            self.done.notify_all();
        }
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subscribers.notifying = None;
        drop(subscribers);
        self.done.notify_all();
    }
}

/// Title callbacks, notified in registration order.
static ROUTINES: Notifications = Notifications::new();
static CONSTRAINED: Notifications = Notifications::new();

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    ROUTINES.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    ROUTINES.unregister(registration);
}

/// The host's own version never calls the routine (a desktop app is never
/// constrained), so a title waiting for it would never suspend.
pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    CONSTRAINED.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    CONSTRAINED.unregister(registration);
}

/// The window procedure a title window had before ours.
const TITLE_PROC: PCWSTR = w!("victory.wndproc");

/// Fullscreen and the English keyboard are asked for
/// (`=1`, or the F1 menu): left unset, the window and input stay as before.
pub(super) fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

fn fullscreen(hwnd: HWND) {
    if !enabled("VICTORY_FULLSCREEN") {
        return;
    }
    // SAFETY: this thread owns the newly created top-level window.
    unsafe {
        let selected = victory_gpu::monitor::chosen();
        let (left, top) = selected.map_or((0, 0), |m| (m.area.left, m.area.top));
        let (width, height) = std::env::var("VICTORY_FULLSCREEN_RES")
            .ok().as_deref().and_then(parse_window_limit)
            .unwrap_or_else(|| selected.map_or_else(
                || (wm::GetSystemMetrics(wm::SM_CXSCREEN), wm::GetSystemMetrics(wm::SM_CYSCREEN)),
                |m| (m.area.right - m.area.left, m.area.bottom - m.area.top),
            ));
        let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
        let ex = wm::GetWindowLongW(hwnd, wm::GWL_EXSTYLE) as u32;
        wm::SetWindowLongW(hwnd, wm::GWL_STYLE, ((style & !wm::WS_OVERLAPPEDWINDOW) | wm::WS_POPUP) as i32);
        wm::SetWindowLongW(hwnd, wm::GWL_EXSTYLE, (ex & !(wm::WS_EX_CLIENTEDGE | wm::WS_EX_WINDOWEDGE | wm::WS_EX_DLGMODALFRAME | wm::WS_EX_STATICEDGE)) as i32);
        let wide = kept_width(width, height);
        let x = (width - wide) / 2;
        if x > 0 {
            backdrop(hwnd, left, top, width, height);
        }
        wm::SetWindowPos(hwnd, std::ptr::null_mut(), left + x, top, wide, height,
            wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE);
    }
}

/// The width of the full screen window: with `VICTORY_KEEP_ASPECT=1` the picture's shape (16:9, or
/// `VICTORY_DISPLAY_WIDE`'s) on a wider screen, which would stretch it; else the whole screen's.
fn kept_width(width: i32, height: i32) -> i32 {
    // (with `VICTORY_SCREEN_SWAP` the picture is put in the middle of a chain of the whole screen's size.)
    if !enabled("VICTORY_KEEP_ASPECT") || enabled("VICTORY_SCREEN_SWAP") {
        return width;
    }
    let (w, h) = std::env::var("VICTORY_DISPLAY_WIDE").ok().as_deref().and_then(parse_window_limit).unwrap_or((16, 9));
    width.min((i64::from(height) * i64::from(w) / i64::from(h.max(1))) as i32)
}

/// The black window behind a full screen picture narrower than the screen (0: none).
static BACKDROP: AtomicUsize = AtomicUsize::new(0);

/// Puts the black window right behind `hwnd`, or away with it when it is minimised. On the windows' thread.
fn backdrop_follows(hwnd: HWND) {
    let behind = BACKDROP.load(Ordering::Relaxed) as HWND;
    if behind.is_null() {
        return;
    }
    // SAFETY: both windows are of this thread.
    unsafe {
        let show = if wm::IsIconic(hwnd) != 0 { wm::SWP_HIDEWINDOW } else { wm::SWP_SHOWWINDOW };
        wm::SetWindowPos(behind, hwnd, 0, 0, 0, 0, wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOACTIVATE | show);
    }
}

/// Makes a black window over the whole screen, kept right behind `hwnd` ([`backdrop_follows`]).
unsafe fn backdrop(hwnd: HWND, left: i32, top: i32, width: i32, height: i32) {
    const CLASS: PCWSTR = w!("victory.backdrop");
    // SAFETY: the caller's thread owns `hwnd`; a window of a class of ours with the system's procedure.
    unsafe {
        let class = wm::WNDCLASSW {
            lpfnWndProc: Some(wm::DefWindowProcW),
            hbrBackground: windows_sys::Win32::Graphics::Gdi::GetStockObject(windows_sys::Win32::Graphics::Gdi::BLACK_BRUSH),
            lpszClassName: CLASS,
            ..std::mem::zeroed()
        };
        wm::RegisterClassW(&class);
        let behind = wm::CreateWindowExW(
            wm::WS_EX_NOACTIVATE | wm::WS_EX_TOOLWINDOW, CLASS, std::ptr::null(), wm::WS_POPUP,
            left, top, width, height, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(),
        );
        if behind.is_null() {
            return;
        }
        BACKDROP.store(behind as usize, Ordering::Relaxed);
        backdrop_follows(hwnd);
    }
}

/// The pictures of the title's icon, large and small, out of the user's own copy ([`set_icons`]).
static ICONS: std::sync::OnceLock<[Vec<u8>; 2]> = std::sync::OnceLock::new();

/// Reads the icon the title's manifest names, beside it. A copy without one keeps the system's icon.
pub fn set_icons(manifest: &str, folder: &std::path::Path) {
    let read = |name: &str| manifest_attribute(manifest, name).and_then(|file| std::fs::read(folder.join(file)).ok()).unwrap_or_default();
    let _ = ICONS.set([read("Square150x150Logo"), read("Square44x44Logo")]);
}

/// The value of an attribute of the manifest (the first of that name).
pub fn manifest_attribute<'a>(manifest: &'a str, name: &str) -> Option<&'a str> {
    let at = manifest.find(&format!("{name}=\""))? + name.len() + 2;
    let value = &manifest[at..];
    Some(&value[..value.find('"')?])
}

/// Gives a window of the title its icon: the taskbar's and the title bar's.
unsafe fn icons(hwnd: HWND) {
    let Some(icons) = ICONS.get() else { return };
    for (which, png) in [(wm::ICON_BIG, &icons[0]), (wm::ICON_SMALL, &icons[1])] {
        // SAFETY: the bytes live as long as the process; a picture the system cannot read gives no icon.
        unsafe {
            let icon = wm::CreateIconFromResourceEx(png.as_ptr(), png.len() as u32, 1, 0x0003_0000, 0, 0, wm::LR_DEFAULTCOLOR);
            if !icon.is_null() {
                wm::SendMessageW(hwnd, wm::WM_SETICON, which as usize, icon as isize);
            }
        }
    }
}

fn english_input() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
    if !enabled("VICTORY_IME_ENGLISH") {
        return;
    }
    // SAFETY: enumerate loaded layouts; activate only on the window's thread.
    unsafe {
        static ENGLISH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let layout = *ENGLISH.get_or_init(|| {
            let mut layouts = vec![std::ptr::null_mut(); kb::GetKeyboardLayoutList(0, std::ptr::null_mut()).max(0) as usize];
            let count = kb::GetKeyboardLayoutList(layouts.len() as i32, layouts.as_mut_ptr()).max(0) as usize;
            let found = layouts.iter().take(count).find(|&&h| h as usize & 0xffff_ffff == 0x0409_0409).copied();
            if found.is_none() { tracing::warn!(id = "E-HLE-LIFECYCLE-EN-US-KEYBOARD-LAYOUT", "en-US keyboard layout unavailable; keeping current input language"); }
            found.unwrap_or(std::ptr::null_mut()) as usize
        });
        if layout != 0 { kb::ActivateKeyboardLayout(layout as kb::HKL, 0); }
    }
}

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its proportions, and centred; what it shows is scaled to it (the swap
/// chain stretches). `VICTORY_WINDOW_MAX=WIDTHxHEIGHT` applies a smaller
/// limit without changing the title's render targets.
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    let selected = if parent.is_null() { victory_gpu::monitor::chosen() } else { None };
    let known = if let Some(m) = selected {
        area = RECT { left: m.work.left, top: m.work.top, right: m.work.right, bottom: m.work.bottom };
        1
    } else {
        // SAFETY: `area` receives the primary monitor's work area.
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) }
    };
    let limit = window_limit();
    let fitted = fit_with_limit(&area, width, height, limit);
    if !parent.is_null() || known == 0 || width <= 0 || height <= 0 || (fitted == (width, height) && selected.is_none()) {
        return (x, y, width, height);
    }
    tracing::info!(width, height, to = ?fitted, ?limit, "title window fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

fn parse_window_limit(value: &str) -> Option<(i32, i32)> {
    let (width, height) = value.trim().split_once(['x', 'X'])?;
    let (width, height) = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn window_limit() -> Option<(i32, i32)> {
    static LIMIT: std::sync::OnceLock<Option<(i32, i32)>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let value = std::env::var_os("VICTORY_WINDOW_MAX")?;
        let parsed = value.to_str().and_then(parse_window_limit);
        if parsed.is_none() {
            tracing::warn!(
                ?value,
                id = "E-HLE-LIFECYCLE-IGNORING-INVALID-VICTORY-WINDOW",
                "ignoring invalid VICTORY_WINDOW_MAX; expected positive WIDTHxHEIGHT"
            );
        }
        parsed
    })
}

fn fit_with_limit(
    area: &RECT,
    width: i32,
    height: i32,
    limit: Option<(i32, i32)>,
) -> (i32, i32) {
    let Some((max_width, max_height)) = limit else {
        return fit_into(area, width, height);
    };
    let bounded = RECT {
        left: 0,
        top: 0,
        right: (area.right - area.left).min(max_width),
        bottom: (area.bottom - area.top).min(max_height),
    };
    fit_into(&bounded, width, height)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: a window this thread just created. The title's procedure is
    // stored before ours can run.
    unsafe {
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
        if wm::GetParent(hwnd).is_null() {
            fullscreen(hwnd);
            icons(hwnd);
            english_input();
            // the mouse (`VICTORY_MOUSE=1`): look, buttons, capture
            mouse::attach(hwnd);
        }
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == wm::WM_SETFOCUS {
        english_input();
    }
    match message {
        wm::WM_KILLFOCUS => mouse::detach(hwnd, false),
        wm::WM_NCDESTROY => mouse::detach(hwnd, true),
        wm::WM_ACTIVATE | wm::WM_SETFOCUS | wm::WM_MOVE | wm::WM_SIZE => {
            mouse::tick();
            if message == wm::WM_ACTIVATE || message == wm::WM_SIZE {
                backdrop_follows(hwnd);
            }
        }
        // the cursor is ours while the mouse is captured: none shown
        wm::WM_SETCURSOR if lparam & 0xffff == wm::HTCLIENT as isize && mouse::cursor_hidden() => {
            // SAFETY: no cursor, on the window's own thread.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return 1;
        }
        _ => {}
    }
    // A user close (close button, Alt+F4, window or taskbar menu) or a direct
    // WM_CLOSE must suspend and end the title instead of destroying just its window.
    if (message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize) || message == wm::WM_CLOSE {
        end_title("window closed", Box::new(|| {}));
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    // SAFETY: the procedure `hook` stored, called the way the system would.
    unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            wm::RemovePropW(hwnd, TITLE_PROC);
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        wm::CallWindowProcW(title, hwnd, message, wparam, lparam)
    }
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!(
        constrained = CONSTRAINED.count(),
        routines = ROUTINES.count(),
        "{why}: suspending the title"
    );
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("{how}; ending the title");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        #[cfg(windows)]
        super::placement::title_thread();
        // Before the routines: they may take as long as the deadline allows.
        super::gameinput::stop_rumble();
        constrain_then_suspend(&CONSTRAINED, &ROUTINES);
        finish("title suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("title did not finish suspending in time");
    });
}

/// Runs the constrained-change routines (constrained), then the suspend
/// routines (quiesced), as the console does when it suspends a title.
/// The title's suspend routine waits for a state that only its
/// constrained routine brings about; called alone it never returns.
fn constrain_then_suspend(constrain: &Notifications, suspend: &Notifications) {
    constrain.notify();
    suspend.notify();
}

/// Set in the environment of a relaunched `victory`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "VICTORY_RELAUNCHED_FROM";

/// Starts `victory` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    if duplicated && !me.is_null() {
        // The child has its own inherited copy now, or spawn failed.
        // SAFETY: DuplicateHandle made this process's copy above.
        unsafe { CloseHandle(me) };
    }
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunched"),
        Err(e) => tracing::warn!(%e, id = "E-HLE-LIFECYCLE-RELAUNCH-FAILED-TITLE-JUST", "relaunch failed; the title just ends"),
    }
}

/// In a relaunched `victory`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us.
    unsafe {
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    // The cursor is not left confined to a window that is gone.
    if mouse::cursor_hidden() {
        // SAFETY: frees the cursor.
        unsafe { wm::ClipCursor(std::ptr::null()) };
    }
    // A save still being written is finished first (it is the player's progress).
    super::xgamesave::drain(std::time::Duration::from_secs(10));
    // Compiled host pipelines kept for the next run.
    #[cfg(windows)]
    victory_gpu::pipeline::save_pipeline_cache();
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn noop(_: u8, _: *mut c_void) {}

    #[test]
    fn registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        UnregisterAppStateChangeNotification(a);
        let left: Vec<_> = ROUTINES
            .subscribers.lock().unwrap().entries.iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    #[test]
    fn constrained_registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(None, std::ptr::null_mut(), &mut a),
            ERROR_INVALID_PARAMETER
        );
        UnregisterAppConstrainedChangeNotification(a);
        let left: Vec<_> = CONSTRAINED
            .subscribers.lock().unwrap().entries.iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    /// What `recording_routine` saw: (context, flag) per call, in order.
    static CALLS: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());

    extern "system" fn recording_routine(flag: u8, context: *mut c_void) {
        CALLS.lock().unwrap().push((context as usize, flag));
    }

    #[test]
    fn constrained_routines_run_before_suspend_routines() {
        let r: Routine = recording_routine;
        let constrain = Notifications::new();
        let suspend = Notifications::new();
        let mut id = 0;
        for context in [10, 11] {
            constrain.register(Some(r), context as *mut c_void, &mut id);
        }
        for context in [20, 21] {
            suspend.register(Some(r), context as *mut c_void, &mut id);
        }
        constrain_then_suspend(&constrain, &suspend);
        assert_eq!(*CALLS.lock().unwrap(), [(10, 1), (11, 1), (20, 1), (21, 1)]);
    }

    #[test]
    fn constrained_callback_can_cancel_a_later_suspend_callback() {
        struct State {
            suspend: Notifications,
            cancelled: usize,
            calls: Mutex<Vec<u8>>,
        }
        extern "system" fn prepare(_: u8, context: *mut c_void) {
            // SAFETY: the local test owns this state until notifications finish.
            let state = unsafe { &*context.cast::<State>() };
            state.calls.lock().unwrap().push(1);
            state.suspend.unregister(state.cancelled);
        }
        extern "system" fn suspended(_: u8, context: *mut c_void) {
            // SAFETY: the same caller-owned test state remains alive.
            unsafe { &*context.cast::<State>() }.calls.lock().unwrap().push(2);
        }
        let mut state = State { suspend: Notifications::new(), cancelled: 0, calls: Mutex::new(Vec::new()) };
        let context = std::ptr::from_mut(&mut state).cast();
        assert_eq!(state.suspend.register(Some(suspended), context, &mut state.cancelled), 0);
        let mut kept = 0;
        assert_eq!(state.suspend.register(Some(suspended), context, &mut kept), 0);
        let constrained = Notifications::new();
        let mut prepare_id = 0;
        assert_eq!(constrained.register(Some(prepare), context, &mut prepare_id), 0);
        constrain_then_suspend(&constrained, &state.suspend);
        assert_eq!(*state.calls.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn self_unregister_and_nested_notification_do_not_reenter_a_callback() {
        struct State {
            notifications: Notifications,
            id: usize,
            calls: std::sync::atomic::AtomicUsize,
        }
        extern "system" fn on_notify(_: u8, context: *mut c_void) {
            // SAFETY: the caller's local state lives for the full notification.
            let state = unsafe { &*context.cast::<State>() };
            state.calls.fetch_add(1, Ordering::SeqCst);
            state.notifications.notify(); // the same thread must not recurse
            state.notifications.unregister(state.id);
        }
        let mut state = State { notifications: Notifications::new(), id: 0, calls: AtomicUsize::new(0) };
        let context = std::ptr::from_mut(&mut state).cast();
        assert_eq!(state.notifications.register(Some(on_notify), context, &mut state.id), 0);
        state.notifications.notify();
        state.notifications.notify();
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn two_simultaneous_notifiers_do_not_deadlock_on_self_unregister() {
        use std::sync::mpsc;

        struct State {
            notifications: Notifications,
            id: usize,
            calls: AtomicUsize,
            entered: mpsc::Sender<()>,
            allow_return: Mutex<mpsc::Receiver<()>>,
        }
        extern "system" fn on_notify(_: u8, context: *mut c_void) {
            // SAFETY: the scoped threads finish before their local state ends.
            let state = unsafe { &*context.cast::<State>() };
            state.calls.fetch_add(1, Ordering::SeqCst);
            let _ = state.entered.send(());
            // Allow another notification to contend while this callback runs.
            let _ = state.allow_return.lock().unwrap()
                .recv_timeout(Duration::from_secs(2));
            state.notifications.unregister(state.id);
        }
        let (entered_tx, entered_rx) = mpsc::channel();
        let (allow_tx, allow_rx) = mpsc::channel();
        let mut state = State {
            notifications: Notifications::new(),
            id: 0,
            calls: AtomicUsize::new(0),
            entered: entered_tx,
            allow_return: Mutex::new(allow_rx),
        };
        let context = std::ptr::from_mut(&mut state).cast();
        assert_eq!(state.notifications.register(Some(on_notify), context, &mut state.id), 0);
        std::thread::scope(|scope| {
            let note = &state.notifications;
            let first = scope.spawn(|| note.notify());
            assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());
            let second = scope.spawn(|| note.notify());
            let _ = allow_tx.send(());
            first.join().unwrap();
            second.join().unwrap();
        });
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn oversized_windows_shrink_to_the_screen() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_into(&area, 3840, 2160), (1848, 1040));
        assert_eq!(fit_into(&area, 1280, 720), (1280, 720));
        assert_eq!(
            fit_into(&area, wm::CW_USEDEFAULT, 0),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_fits_4k_into_1080p() {
        let area = RECT {
            left: 100,
            top: 50,
            right: 2660,
            bottom: 1490,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((1920, 1080))), (1920, 1080));
        assert_eq!(fit_with_limit(&area, 640, 480, Some((1920, 1080))), (640, 480));
        assert_eq!(fit_with_limit(&area, 3840, 2160, None), (2560, 1440));
    }

    #[test]
    fn configured_window_limit_still_respects_the_work_area() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((2560, 1440))), (1848, 1040));
        assert_eq!(
            fit_with_limit(&area, wm::CW_USEDEFAULT, 0, Some((1920, 1080))),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_preserves_non_widescreen_proportions() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        assert_eq!(fit_with_limit(&area, 1600, 1200, Some((1920, 1080))), (1440, 1080));
    }

    #[test]
    fn window_limit_requires_two_positive_dimensions() {
        assert_eq!(parse_window_limit("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_window_limit(" 1920 X 1080 "), Some((1920, 1080)));
        for bad in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "-1x1080",
            "1920x-1",
            "1920x1080x2",
            "2147483648x1080",
        ] {
            assert_eq!(parse_window_limit(bad), None, "{bad}");
        }
    }

    #[test]
    fn hooked_windows_still_reach_the_title_procedure() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("before"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        let mut text = [0u16; 16];
        // SAFETY: our window; the buffer holds 16 characters.
        unsafe {
            assert_eq!(wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32 & wm::WS_POPUP != 0, enabled("VICTORY_FULLSCREEN"));
            wm::SetWindowTextW(hwnd, w!("after"));
            let n = wm::GetWindowTextW(hwnd, text.as_mut_ptr(), 16);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), "after");
            assert!(!wm::GetPropW(hwnd, TITLE_PROC).is_null());
            wm::DestroyWindow(hwnd);
        }
    }

    thread_local! {
        /// The system commands `recording` received, low four bits cleared.
        static COMMANDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Stands in for a title's procedure: notes system commands and acts
    /// on none of them (no menu loop, no minimising).
    extern "system" fn recording(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == wm::WM_SYSCOMMAND {
            COMMANDS.with(|c| c.borrow_mut().push(wparam & 0xFFF0));
            return 0;
        }
        // SAFETY: the system's default procedure, called as the system would.
        unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn the_keyboard_menu_never_reaches_the_title() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("menu"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        // SAFETY: our window, owned by this thread, so each message is
        // handled before SendMessageW returns. `recording` stands in for the
        // title's procedure and the original is put back before the window
        // is destroyed.
        unsafe {
            let title = wm::GetPropW(hwnd, TITLE_PROC);
            wm::SetPropW(hwnd, TITLE_PROC, recording as *const () as *mut c_void);
            let command = |c: u32, key: u8| {
                wm::SendMessageW(hwnd, wm::WM_SYSCOMMAND, c as usize, LPARAM::from(key))
            };
            command(wm::SC_KEYMENU, 0); // Alt or F10
            command(wm::SC_KEYMENU, b' '); // Alt+Space
            command(wm::SC_KEYMENU | 1, 0); // the low bits are the system's
            command(wm::SC_MINIMIZE, 0);
            wm::SetPropW(hwnd, TITLE_PROC, title);
            wm::DestroyWindow(hwnd);
        }
        let seen = COMMANDS.with(|c| c.borrow().clone());
        assert_eq!(seen, [wm::SC_MINIMIZE as usize]);
    }
}
