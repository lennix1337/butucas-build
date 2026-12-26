use crate::config::{self, Choice, OptionDef, Settings};
use crate::i18n::{self, Lang};
use crate::theme;
use crate::update::{self, ReleaseInfo, UpdateCheckResult};
use std::{
    cell::RefCell,
    fs,
    io::{Read, Seek, SeekFrom},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    ptr::{null, null_mut},
    time::{Instant, SystemTime},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Diagnostics::ToolHelp::*,
        LibraryLoader::GetModuleHandleW,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Registry::*,
        SystemInformation::{GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO},
        Threading::{CREATE_NO_WINDOW, CreateMutexW},
    },
    UI::{
        Controls::*,
        Input::KeyboardAndMouse::EnableWindow,
        Shell::{
            BFFM_INITIALIZED, BFFM_SETSELECTIONW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
            BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW,
        },
        WindowsAndMessaging::*,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const PLAY: u16 = 100;
const LEGACY: u16 = 101;
const SAVE: u16 = 102;
const PRESET: u16 = 300;
const HELP: u16 = 104;
const EDIT_LOCAL: u16 = 105;
const OPEN_LOG: u16 = 106;
const EDIT_KEYS: u16 = 107;
const RESTORE_DEFAULTS: u16 = 108;
const COPY_DIAG: u16 = 109;
const DOWNLOAD_NVIDIA: u16 = 110;
const OPEN_LOGS_DIR: u16 = 111;
const REFRESH_FOLDERS: u16 = 112;
const CHECK_UPDATES: u16 = 113;
const UPDATE_APPLY: u16 = 114;
const CLOSE: u16 = 115;
const FOLDER_CHANGE_BASE: u16 = 400;
const FOLDER_OPEN_BASE: u16 = 410;
const FOLDER_RESET_BASE: u16 = 420;
const TAB: u16 = 200;
const FIELD: u16 = 1000;
const WM_UPDATE_CHECK_DONE: u32 = WM_APP + 1;
// Win32 clipboard format for UTF-16 text.
const CF_UNICODETEXT: u32 = 13;
// Win32 static-control left-aligned text is style zero.
const SS_LEFT: u32 = 0;
const TAB_COUNT: usize = 6;
fn tab_names(lang: Lang) -> [&'static str; TAB_COUNT] {
    match lang {
        Lang::Pt => [
            "Imagem",
            "Desempenho",
            "Controles",
            "Experimental",
            "Diagnóstico",
            "Pastas",
        ],
        Lang::En => [
            "Picture",
            "Performance",
            "Controls",
            "Experimental",
            "Diagnostics",
            "Folders",
        ],
    }
}
fn preset_captions(lang: Lang) -> [&'static str; 4] {
    match lang {
        Lang::Pt => [
            "Padrão\nSeries S · DLSS Performance",
            "Qualidade\nDLSS Quality · efeitos experimentais",
            "Desempenho\nGeração de quadros 2×",
            "Ultrawide\nSeries X · 3440 × 1440",
        ],
        Lang::En => [
            "Default\nSeries S · DLSS Performance",
            "Quality\nDLSS Quality · experimental effects",
            "Performance\nFrame generation 2×",
            "Ultrawide\nSeries X · 3440 × 1440",
        ],
    }
}
const LOG_LIMIT: u64 = 96 * 1024;
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    // Borrow ordering: acquire STATE before PENDING_UPDATE_CHECK, never the reverse.
    static PENDING_UPDATE_CHECK: RefCell<Option<(bool, UpdateCheckResult)>> = const { RefCell::new(None) };
}

fn drain_pending_update_check() {
    STATE.with(|cell| {
        if let Ok(mut b) = cell.try_borrow_mut()
            && let Some(s) = b.as_mut()
            && let Some((manual, result)) =
                PENDING_UPDATE_CHECK.with(|slot| slot.borrow_mut().take())
        {
            s.finish_update_check(manual, result);
        }
    });
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn decode(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}
pub fn error(s: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            w(s).as_ptr(),
            w("VIctory | Launcher").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}
fn message(hwnd: HWND, s: &str) {
    unsafe {
        MessageBoxW(
            hwnd,
            w(s).as_ptr(),
            w("VIctory | Launcher").as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}
fn confirm(hwnd: HWND, title: &str, s: &str, flags: u32) -> bool {
    unsafe {
        MessageBoxW(hwnd, w(s).as_ptr(), w(title).as_ptr(), MB_YESNO | flags) == IDYES
    }
}
fn copy_to_clipboard(hwnd: HWND, content: &str) -> Result<()> {
    let wide = w(content);
    let bytes = wide.len() * size_of::<u16>();
    // SAFETY: Win32 clipboard ownership protocol; GlobalFree is called if
    // SetClipboardData fails, otherwise the OS owns the handle.
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if EmptyClipboard() == 0 {
            let err = std::io::Error::last_os_error();
            CloseClipboard();
            return Err(err.into());
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            let err = std::io::Error::last_os_error();
            CloseClipboard();
            return Err(err.into());
        }
        let dst = GlobalLock(hmem).cast::<u16>();
        if dst.is_null() {
            let err = std::io::Error::last_os_error();
            GlobalFree(hmem);
            CloseClipboard();
            return Err(err.into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            let err = std::io::Error::last_os_error();
            GlobalFree(hmem);
            CloseClipboard();
            return Err(err.into());
        }
        CloseClipboard();
    }
    Ok(())
}
unsafe extern "system" fn browse_callback(
    hwnd: HWND,
    msg: u32,
    _lp: LPARAM,
    data: LPARAM,
) -> i32 {
    if msg == BFFM_INITIALIZED && data != 0 {
        unsafe {
            SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, data);
        }
    }
    0
}
fn pick_folder(hwnd: HWND, title: &str, initial: Option<&Path>) -> Option<PathBuf> {
    let title_w = w(title);
    let init_w = initial
        .filter(|p| p.is_dir())
        .map(|p| w(&p.to_string_lossy()));
    // SAFETY: COM apartment is initialized and balanced on this UI thread;
    // buffers stay live for the modal SHBrowseForFolderW call.
    unsafe {
        let co = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.hwndOwner = hwnd;
        bi.lpszTitle = title_w.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        if let Some(ref init) = init_w {
            bi.lpfn = Some(browse_callback);
            bi.lParam = init.as_ptr() as LPARAM;
        }
        let pidl = SHBrowseForFolderW(&bi);
        let result = if !pidl.is_null() {
            let mut buf = [0u16; MAX_PATH as usize];
            let ok = SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0;
            CoTaskMemFree(pidl.cast());
            ok.then(|| PathBuf::from(decode(&buf)))
        } else {
            None
        };
        if co >= 0 {
            CoUninitialize();
        }
        result
    }
}
fn text(hwnd: HWND, s: &str) {
    unsafe {
        SetWindowTextW(hwnd, w(s).as_ptr());
    }
}
fn send(hwnd: HWND, msg: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    unsafe { SendMessageW(hwnd, msg, a, b) }
}
fn current(combo: HWND) -> Option<usize> {
    let n = send(combo, CB_GETCURSEL, 0, 0);
    (n >= 0).then_some(n as usize)
}
fn add(combo: HWND, s: &str) {
    send(combo, CB_ADDSTRING, 0, w(s).as_ptr() as isize);
}

/// The choices a combo lists: of frame generation, no DLSS factor above what
/// the chosen card can do.
fn listed_choices<'a>(o: &'a OptionDef, root: &std::path::Path, home: &std::path::Path, settings: &Settings) -> Vec<&'a Choice> {
    let card = (o.id == "fg").then(|| config::fg_card(root, home, config::get(settings, "card")));
    o.values
        .iter()
        .filter(|c| card.as_ref().is_none_or(|card| config::framegen_listed(card, &c.key)))
        .collect()
}

pub fn add_devices(defs: &mut [OptionDef]) {
    let lang = i18n::current();
    let mut i = 0;
    loop {
        let mut d: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(null(), i, &mut d, 0) } == 0 {
            break;
        }
        i += 1;
        if d.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0 {
            continue;
        }
        let name = decode(&d.DeviceString);
        let monitor = decode(&d.DeviceName);
        if !name.is_empty()
            && let Some(o) = defs.iter_mut().find(|o| o.id == "card")
            && !o.values.iter().any(|c| c.key == name)
        {
            o.values.push(Choice {
                key: name.clone(),
                label: name.clone(),
                note: lang
                    .t(
                        "Adaptador enumerado pelo Windows.",
                        "Adapter enumerated by Windows.",
                    )
                    .into(),
            });
        }
        if d.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0
            && !monitor.is_empty()
            && let Some(o) = defs.iter_mut().find(|o| o.id == "monitor")
        {
            o.values.push(Choice {
                key: monitor.clone(),
                label: monitor,
                note: lang.t("Monitor ativo.", "Active monitor.").into(),
            });
        }
    }
}

/// The machine's shared data folder: the one place the elevated recorder may write (see `config::measure_launch`).
fn common_data() -> PathBuf {
    std::env::var_os("ProgramData").map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from)
}
pub(crate) fn game_running() -> Result<bool> {
    // SAFETY: snapshot and handle lifetime are confined to this call.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        if ok == 0 {
            CloseHandle(snap);
            return Err(std::io::Error::last_os_error().into());
        }
        let mut found = false;
        while ok != 0 {
            let name = decode(&e.szExeFile).to_ascii_lowercase();
            if name == "victory.exe"
                || name == "larp.exe"
                || name == "victory-3d-rtx-pareto-residency.exe"
            {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
        Ok(found)
    }
}
fn hags() -> bool {
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    let key = w("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers");
    let name = w("HwSchMode");
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    rc != 0 || data != 1
}
struct State {
    lang: Lang,
    root: PathBuf,
    home: PathBuf,
    defs: Vec<OptionDef>,
    settings: Settings,
    changed_controls: Vec<String>,
    changed_settings: Vec<String>,
    dirty: bool,
    hwnd: HWND,
    tab: usize,
    permanent: Vec<HWND>,
    fields: Vec<(usize, HWND, HWND)>,
    other: Vec<HWND>,
    status: HWND,
    summary: HWND,
    note: HWND,
    update_btn: HWND,
    available_update: Option<ReleaseInfo>,
    checking_updates: bool,
    child: Option<Child>,
    log_edit: HWND,
    log_status: HWND,
    log_path: PathBuf,
    log_bytes: Vec<u8>,
    finished: Option<Instant>,
    exit_code: Option<Option<i32>>,
    crash_mode: bool,
    crash_zip_name: Option<String>,
    /// The folder of a recording asked at Play, and the last line shown about it.
    measure: Option<(PathBuf, String)>,
    launch_time: Option<SystemTime>,
    probe: bool,
}

impl State {
    fn control(
        &self,
        class: &str,
        caption: &str,
        style: u32,
        id: u16,
        rect: (i32, i32, i32, i32),
    ) -> HWND {
        let (x, y, cx, cy) = rect;
        // SAFETY: all handles are owned by the UI thread; input strings live
        // for the synchronous CreateWindowExW call.
        unsafe {
            let style = if class == "BUTTON" {
                (style & !BS_TYPEMASK as u32) | BS_OWNERDRAW as u32
            } else if class == "COMBOBOX" {
                style | CBS_OWNERDRAWFIXED as u32 | CBS_HASSTRINGS as u32
            } else {
                style
            };
            let hwnd = CreateWindowExW(
                0,
                w(class).as_ptr(),
                w(caption).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                theme::px(x),
                theme::px(y),
                theme::px(cx),
                theme::px(cy),
                self.hwnd,
                id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            if !hwnd.is_null() {
                theme::control_style(hwnd, class, id);
            }
            hwnd
        }
    }
    fn build(&mut self) {
        for (i, name) in preset_captions(self.lang).iter().enumerate() {
            self.permanent.push(self.control(
                "BUTTON",
                name,
                WS_TABSTOP,
                PRESET + i as u16,
                (22, 286 + i as i32 * 51, 244, 45),
            ));
        }
        self.summary = self.control("STATIC", "", SS_LEFT, 0, (22, 526, 244, 55));
        self.permanent.push(self.summary);
        for (i, name) in tab_names(self.lang).iter().enumerate() {
            self.permanent.push(self.control(
                "BUTTON",
                name,
                WS_TABSTOP | BS_PUSHBUTTON as u32,
                TAB + i as u16,
                (312 + i as i32 * 128, 87, 121, 34),
            ));
        }
        self.permanent.push(self.control(
            "BUTTON",
            self.lang.t("Launcher clássico", "Classic launcher"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            LEGACY,
            (906, 16, 170, 28),
        ));
        self.permanent.push(self.control(
            "BUTTON",
            update::check_updates_label(self.lang),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            CHECK_UPDATES,
            (906, 48, update::CHECK_UPDATES_W, 28),
        ));
        self.update_btn = self.control(
            "BUTTON",
            "",
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            UPDATE_APPLY,
            (558, 16, 338, 60),
        );
        unsafe {
            ShowWindow(self.update_btn, SW_HIDE);
        }
        self.permanent.push(self.update_btn);
        self.note = self.control("STATIC", "", SS_LEFT, 0, (312, 657, 476, 54));
        self.permanent.push(self.note);
        self.status = self.control(
            "STATIC",
            self.lang.t(
                "Pronto. Configurações preservadas.",
                "Ready. Settings preserved.",
            ),
            SS_LEFT,
            0,
            (22, 589, 244, 35),
        );
        self.permanent.push(self.status);
        self.permanent.push(self.control(
            "BUTTON",
            self.lang.t("Restaurar padrão", "Restore defaults"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            RESTORE_DEFAULTS,
            (796, 654, 152, 42),
        ));
        self.permanent.push(self.control(
            "BUTTON",
            self.lang.t("Salvar", "Save"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            SAVE,
            (956, 654, 120, 42),
        ));
        self.permanent.push(self.control(
            "BUTTON",
            self.lang.t("▶   JOGAR", "▶   PLAY"),
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            PLAY,
            (22, 632, 244, 60),
        ));
        self.page(0);
        self.refresh_summary();
    }
    fn refresh_summary(&self) {
        let v = |id: &str| {
            self.defs
                .iter()
                .find(|o| o.id == id)
                .and_then(|o| {
                    o.values
                        .iter()
                        .find(|c| c.key == config::get(&self.settings, id))
                })
                .map(|c| c.label.as_str())
                .unwrap_or("")
        };
        let fg = if config::warp_requested(&self.settings) {
            self.lang.t("Warp: diagnóstico", "Warp: diagnostic")
        } else if config::get(&self.settings, "fg") == "0" {
            self.lang.t("FG desligado", "FG off")
        } else {
            v("fg")
        };
        let fps_line = match self.lang {
            Lang::Pt => format!("{} FPS de base (limite)", v("cap")),
            Lang::En => format!("{} base FPS (cap)", v("cap")),
        };
        text(
            self.summary,
            &format!(
                "{}  ·  {}\r\n{}  ·  {}\r\n{fps_line}",
                v("console"),
                v("res"),
                v("dlss"),
                fg,
            ),
        );
        let selected = (0..4).find(|&i| {
            let mut candidate = self.settings.clone();
            config::preset(&mut candidate, &self.defs, i);
            candidate == self.settings
        });
        theme::set_preset(self.hwnd, selected);
    }
    fn page(&mut self, tab: usize) {
        unsafe {
            for (_, label, combo) in self.fields.drain(..) {
                DestroyWindow(label);
                DestroyWindow(combo);
            }
            for hwnd in self.other.drain(..) {
                DestroyWindow(hwnd);
            }
        }
        self.tab = tab;
        theme::set_page(self.hwnd, tab);
        text(
            self.note,
            if tab == 3 {
                self.lang.t(
                    "Experimental: pode reduzir desempenho, alterar a imagem ou fechar o jogo.",
                    "Experimental: may reduce performance, alter the picture, or close the game.",
                )
            } else if tab == 2 {
                self.lang.t(
                    "As opções de controle são compartilhadas com o menu F1 do jogo.",
                    "Control options are shared with the in-game F1 menu.",
                )
            } else {
                self.lang.t(
                    "Selecione uma opção para ver sua descrição.",
                    "Select an option to see its description.",
                )
            },
        );
        if tab == 5 {
            text(
                self.note,
                self.lang.t(
                    "Pastas: verde indica pronto; laranja indica pasta ou arquivo ausente. Copiar diagnóstico remove seu nome de usuário.",
                    "Folders: green means ready; orange means a missing folder or file. Copy diagnostic removes your username.",
                ),
            );
            for (i, f) in config::FOLDERS.iter().enumerate() {
                let y = 200 + i as i32 * 76;
                let val = config::folder_value(&self.root, &self.home, f.kind);
                let free = val.as_deref().and_then(config::free_space_gb);
                let check = config::folder_check_for(self.lang, f.kind, val.as_deref(), free);
                let set_in_local = config::local_raw(&self.root, f.key).is_some();
                let env_fixed = config::local_env_override(f.key).is_some();
                let path_display = match val.as_deref() {
                    Some(p) => {
                        let s = p.to_string_lossy().replace('/', "\\");
                        if !set_in_local && !env_fixed && f.kind != config::FolderKind::Game {
                            format!("{s}   {}", self.lang.t("(padrão)", "(default)"))
                        } else {
                            s
                        }
                    }
                    None => self.lang.t("(não definida)", "(not set)").into(),
                };
                let mut status_msg = check.message;
                if env_fixed {
                    status_msg.push_str(self.lang.t(
                        " Atenção: fixada por variável do Windows; trocar aqui só vale após apagá-la.",
                        " Note: fixed by a Windows environment variable; changing here only takes effect after removing it.",
                    ));
                }
                self.other.push(self.control(
                    "STATIC",
                    f.label(self.lang),
                    SS_LEFT,
                    0,
                    (312, y + 3, 438, 20),
                ));
                self.other.push(self.control(
                    "BUTTON",
                    self.lang.t("Trocar...", "Change..."),
                    WS_TABSTOP,
                    FOLDER_CHANGE_BASE + i as u16,
                    (758, y, 88, 26),
                ));
                let open_btn = self.control(
                    "BUTTON",
                    self.lang.t("Abrir pasta", "Open folder"),
                    WS_TABSTOP,
                    FOLDER_OPEN_BASE + i as u16,
                    (852, y, 100, 26),
                );
                if !val.as_deref().is_some_and(Path::is_dir) {
                    unsafe {
                        EnableWindow(open_btn, 0);
                    }
                }
                self.other.push(open_btn);
                if f.kind != config::FolderKind::Game {
                    let reset_btn = self.control(
                        "BUTTON",
                        self.lang.t("Voltar ao padrão", "Back to default"),
                        WS_TABSTOP,
                        FOLDER_RESET_BASE + i as u16,
                        (958, y, 118, 26),
                    );
                    if !set_in_local {
                        unsafe {
                            EnableWindow(reset_btn, 0);
                        }
                    }
                    self.other.push(reset_btn);
                }
                self.other.push(self.control(
                    "STATIC",
                    &path_display,
                    SS_LEFT,
                    0,
                    (312, y + 28, 764, 18),
                ));
                let status_id = if check.ok {
                    theme::STATUS_OK_BASE as u16 + i as u16
                } else {
                    theme::STATUS_WARN_BASE as u16 + i as u16
                };
                self.other.push(self.control(
                    "STATIC",
                    &status_msg,
                    SS_LEFT,
                    status_id,
                    (312, y + 47, 764, 18),
                ));
            }
            let card = config::fg_card(&self.root, &self.home, config::get(&self.settings, "card"));
            let no_unlocker = card.arch.needs_unlocker() && !card.unlocker && card.unlock != victory_policy::gpu::Unlock::Off;
            let sdk_ok = config::sdk(&self.root, &self.home).is_some() && !no_unlocker;
            let sdk_id = if sdk_ok {
                theme::STATUS_OK_BASE as u16 + 4
            } else {
                theme::STATUS_WARN_BASE as u16 + 4
            };
            let sdk_msg = if no_unlocker {
                self.lang.t(
                    "Geração de quadros em RTX 30/20: falta o MFG Unlocker (dashdogy, não oficial). Clique em Baixar arquivos da NVIDIA.",
                    "Frame generation on RTX 30/20: MFG Unlocker (dashdogy, unofficial) missing. Click Download NVIDIA files.",
                )
            } else if sdk_ok {
                self.lang.t(
                    "Arquivos da NVIDIA (DLSS / Streamline): instalados.",
                    "NVIDIA files (DLSS / Streamline): installed.",
                )
            } else {
                self.lang.t(
                    "Arquivos da NVIDIA (DLSS / Streamline): ausentes. Clique em Baixar arquivos da NVIDIA.",
                    "NVIDIA files (DLSS / Streamline): missing. Click Download NVIDIA files.",
                )
            };
            self.other.push(self.control(
                "STATIC",
                sdk_msg,
                SS_LEFT,
                sdk_id,
                (312, 508, 764, 20),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Copiar diagnóstico", "Copy diagnostic"),
                WS_TABSTOP,
                COPY_DIAG,
                (312, 538, 184, 36),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Baixar arquivos da NVIDIA", "Download NVIDIA files"),
                WS_TABSTOP,
                DOWNLOAD_NVIDIA,
                (504, 538, 224, 36),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Abrir pasta dos logs", "Open logs folder"),
                WS_TABSTOP,
                OPEN_LOGS_DIR,
                (736, 538, 170, 36),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Abrir AJUDA", "Open HELP"),
                WS_TABSTOP,
                HELP,
                (914, 538, 162, 36),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Editar local.cmd", "Edit local.cmd"),
                WS_TABSTOP,
                EDIT_LOCAL,
                (312, 582, 184, 36),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Abrir último log", "Open last log"),
                WS_TABSTOP,
                OPEN_LOG,
                (504, 582, 184, 36),
            ));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t("Atualizar status", "Refresh status"),
                WS_TABSTOP,
                REFRESH_FOLDERS,
                (696, 582, 170, 36),
            ));
            return;
        }
        for (n, (i, o)) in self
            .defs
            .iter()
            .enumerate()
            .filter(|(_, o)| o.tab == tab)
            .enumerate()
        {
            let x = 312 + (n % 2) as i32 * 392;
            let y = 204 + (n / 2) as i32 * 54;
            let label = self.control("STATIC", &o.label, SS_LEFT, 0, (x, y, 372, 19));
            let combo = self.control(
                "COMBOBOX",
                "",
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                FIELD + i as u16,
                (x, y + 19, 372, 250),
            );
            let fg_card = (o.id == "fg")
                .then(|| config::fg_card(&self.root, &self.home, config::get(&self.settings, "card")));
            let listed = listed_choices(o, &self.root, &self.home, &self.settings);
            for c in &listed {
                if o.id == "framewarp"
                    && c.key == "qualify"
                    && config::warp_runtime_for(self.lang, &self.root).is_err()
                {
                    add(
                        combo,
                        self.lang.t(
                            "Qualificação (indisponível)",
                            "Qualification (unavailable)",
                        ),
                    );
                } else if let Some(card) = &fg_card {
                    add(combo, &config::framegen_label(self.lang, card, c));
                } else {
                    add(combo, &config::choice_label_for(self.lang, &o.id, c));
                }
            }
            let selected = listed
                .iter()
                .position(|c| c.key == config::get(&self.settings, &o.id))
                .unwrap_or(0);
            send(combo, CB_SETCURSEL, selected, 0);
            self.fields.push((i, label, combo));
        }
        if tab == 3 {
            let status = match config::warp_runtime_for(self.lang, &self.root) {
                Ok(_) => self
                    .lang
                    .t(
                        "Frame Warp: arquivo local 310.7.0 confere. Suporte da GPU/driver será validado pelo NGX ao iniciar. Somente diagnóstico: imagem normal, sem Warp ou Reflex.",
                        "Frame Warp: local 310.7.0 file verified. GPU/driver support will be validated by NGX on launch. Diagnostics only: normal picture, no Warp or Reflex.",
                    )
                    .to_owned(),
                Err(e) => format!(
                    "{}: {e}",
                    self.lang
                        .t("Frame Warp indisponível", "Frame Warp unavailable")
                ),
            };
            self.other
                .push(self.control("STATIC", &status, SS_LEFT, 0, (312, 340, 760, 64)));
            self.other.push(self.control(
                "BUTTON",
                self.lang.t(
                    "Editar local.cmd (runtime local)",
                    "Edit local.cmd (local runtime)",
                ),
                WS_TABSTOP,
                EDIT_LOCAL,
                (312, 415, 310, 40),
            ));
        }
        if tab == 2 {
            self.other.push(self.control(
                "BUTTON",
                self.lang
                    .t("Remapear teclas do teclado...", "Remap keyboard keys..."),
                WS_TABSTOP,
                EDIT_KEYS,
                (312, 345, 365, 40),
            ));
            self.other.push(self.control(
                "STATIC",
                self.lang.t(
                    "Abre o editor de teclas do launcher. O menu F1 do jogo usa o mesmo controls.txt.",
                    "Opens the launcher key editor. The in-game F1 menu uses the same controls.txt.",
                ),
                SS_LEFT,
                0,
                (312, 398, 760, 36),
            ));
        }
        // Why the card stays at 2x, on the page that has the frame-generation list.
        if self.fields.iter().any(|(n, _, _)| self.defs[*n].id == "fg")
            && let Some(said) = config::held_note(
                self.lang,
                &config::fg_card(&self.root, &self.home, config::get(&self.settings, "card")),
            )
        {
            text(self.note, &said);
        }
    }
    fn choose(&mut self, i: usize) {
        let Some((_, _, combo)) = self.fields.iter().find(|(n, _, _)| *n == i).copied() else {
            return;
        };
        let Some(n) = current(combo) else {
            return;
        };
        unsafe {
            InvalidateRect(combo, null(), 0);
        }
        let o = &self.defs[i];
        let listed = listed_choices(o, &self.root, &self.home, &self.settings);
        let Some(&c) = listed.get(n) else {
            return;
        };
        let id = o.id.clone();
        let key = c.key.clone();
        let held = (o.id == "fg")
            .then(|| config::fg_card(&self.root, &self.home, config::get(&self.settings, "card")))
            .and_then(|card| config::held_note(self.lang, &card));
        text(
            self.note,
            &held.unwrap_or_else(|| format!("{} — {}", o.label, c.note.trim_start_matches(['!', '$']))),
        );
        if config::get(&self.settings, &id) == key {
            return;
        }
        if let Some(reason) = config::classic_only_reason_for(self.lang, &id, &key) {
            if self.probe {
                let previous = listed
                    .iter()
                    .position(|c| c.key == config::get(&self.settings, &id))
                    .unwrap_or(0);
                send(combo, CB_SETCURSEL, previous, 0);
                return;
            }
            let prompt = format!(
                "{reason}\n\n{}",
                self.lang.t(
                    "Deseja abrir o launcher clássico agora com esta opção selecionada?",
                    "Do you want to open the classic launcher now with this option selected?",
                )
            );
            if confirm(
                self.hwnd,
                self.lang.t("Launcher clássico", "Classic launcher"),
                &prompt,
                MB_ICONINFORMATION,
            ) {
                config::set(&mut self.settings, &id, &key);
                self.dirty = true;
                if let Err(e) = self.legacy() {
                    message(self.hwnd, &e.to_string());
                }
            } else {
                let previous = listed
                    .iter()
                    .position(|c| c.key == config::get(&self.settings, &id))
                    .unwrap_or(0);
                send(combo, CB_SETCURSEL, previous, 0);
                text(self.note, reason);
                text(
                    self.status,
                    self.lang.t(
                        "Opção mantida; requer launcher clássico.",
                        "Option kept; requires the classic launcher.",
                    ),
                );
            }
            return;
        }
        if id == "framewarp" && key == "qualify" {
            if let Err(e) = config::warp_runtime_for(self.lang, &self.root) {
                let previous = listed
                    .iter()
                    .position(|c| c.key == config::get(&self.settings, &id))
                    .unwrap_or(0);
                send(combo, CB_SETCURSEL, previous, 0);
                message(
                    self.hwnd,
                    &format!(
                        "{}: {e}",
                        self.lang
                            .t("Frame Warp indisponível", "Frame Warp unavailable")
                    ),
                );
                return;
            }
            message(
                self.hwnd,
                self.lang.t(
                    "Qualificação experimental: requer Series X, DLSS ativo, FG e Reflex desligados. A imagem continua normal; não há Warp no gameplay. Nenhuma opção gráfica será alterada automaticamente.",
                    "Experimental qualification: requires Series X, DLSS enabled, and FG and Reflex off. The picture stays normal; there is no Warp in gameplay. No graphics option will be changed automatically.",
                ),
            );
        }
        config::set(&mut self.settings, &id, &key);
        self.dirty = true;
        if !self.changed_settings.contains(&id) {
            self.changed_settings.push(id.clone());
        }
        if config::CONTROL_VARS.iter().any(|(k, _)| *k == id)
            && !self.changed_controls.contains(&id)
        {
            self.changed_controls.push(id.clone());
        }
        // Only change dependent values on an explicit console selection;
        // never normalize the saved preset merely by opening the launcher.
        if id == "console" {
            let is_1080 = config::get(&self.settings, "res") == "1080";
            if key == "series-s" && !is_1080 {
                config::set(&mut self.settings, "res", "1080");
                if !self.changed_settings.iter().any(|v| v == "res") {
                    self.changed_settings.push("res".to_owned());
                }
            }
            if (key == "series-x" || key == "ps5-pro") && is_1080 {
                config::set(&mut self.settings, "res", "1440");
                if !self.changed_settings.iter().any(|v| v == "res") {
                    self.changed_settings.push("res".to_owned());
                }
            }
            if let Some((n, _, h)) = self
                .fields
                .iter()
                .find(|(n, _, _)| self.defs[*n].id == "res")
            {
                let o = &self.defs[*n];
                if let Some(selected) = o
                    .values
                    .iter()
                    .position(|c| c.key == config::get(&self.settings, "res"))
                {
                    send(*h, CB_SETCURSEL, selected, 0);
                }
            }
        }
        text(
            self.status,
            self.lang.t("Alterações não salvas.", "Unsaved changes."),
        );
        if id == "fg" {
            config::note_framegen_choice(&self.home, &key);
        }
        if id == "card" {
            self.fit_framegen();
            self.refill_framegen();
        }
        self.refresh_summary();
    }
    /// The frame-generation list again, for the card now chosen (where its
    /// combo is on this page).
    fn refill_framegen(&mut self) {
        let Some(&(i, _, combo)) = self.fields.iter().find(|(n, _, _)| self.defs[*n].id == "fg") else {
            return;
        };
        let card = config::fg_card(&self.root, &self.home, config::get(&self.settings, "card"));
        send(combo, CB_RESETCONTENT, 0, 0);
        let listed = listed_choices(&self.defs[i], &self.root, &self.home, &self.settings);
        for c in &listed {
            add(combo, &config::framegen_label(self.lang, &card, c));
        }
        let selected = listed
            .iter()
            .position(|c| c.key == config::get(&self.settings, "fg"))
            .unwrap_or(0);
        send(combo, CB_SETCURSEL, selected, 0);
    }
    /// A saved frame-generation factor the card cannot do falls to its
    /// highest; said in the note.
    fn fit_framegen(&mut self) {
        let card = config::fg_card(&self.root, &self.home, config::get(&self.settings, "card"));
        if let Some(said) = config::fit_framegen(self.lang, &self.home, &card, &mut self.settings) {
            self.dirty = true;
            if !self.changed_settings.iter().any(|v| v == "fg") {
                self.changed_settings.push("fg".to_owned());
            }
            text(self.note, &said);
            self.refresh_summary();
        }
    }
    fn save(&mut self) -> Result<()> {
        if self.probe {
            return Ok(());
        }
        if !self.dirty {
            return Ok(());
        }
        let touches_menu = !self.changed_settings.is_empty()
            && config::menu_file(&self.home).is_file()
            && self
                .changed_settings
                .iter()
                .any(|id| !config::menu_vars_for_option(id).is_empty());
        if (!self.changed_controls.is_empty() || touches_menu) && game_running()? {
            return Err(self
                .lang
                .t(
                    "Feche o jogo antes de salvar; o menu F1 pode estar editando os mesmos arquivos.",
                    "Close the game before saving; the F1 menu may be editing the same files.",
                )
                .into());
        }
        config::save_controls(
            &self.home,
            &self.settings,
            &self.defs,
            &self.changed_controls,
        )?;
        config::reconcile_menu_file(&self.home, &self.changed_settings)?;
        config::save(&self.home, &self.settings)?;
        self.changed_controls.clear();
        self.changed_settings.clear();
        self.dirty = false;
        text(
            self.status,
            self.lang.t("Configurações salvas.", "Settings saved."),
        );
        Ok(())
    }
    fn edit_keys(&mut self) -> Result<()> {
        if self.probe {
            return Ok(());
        }
        if crate::keybinds_dialog::show(self.hwnd, self.lang, &self.home, &self.root)? {
            text(
                self.status,
                self.lang
                    .t("Teclas salvas em controls.txt.", "Keys saved to controls.txt."),
            );
        }
        Ok(())
    }
    fn open(&self, program: &str, path: &Path) -> Result<()> {
        Command::new(program)
            .arg(path)
            .current_dir(&self.root)
            .spawn()?;
        Ok(())
    }
    fn change_folder(&mut self, index: usize) -> Result<()> {
        let Some(f) = config::FOLDERS.get(index) else {
            return Ok(());
        };
        let current_val = config::folder_value(&self.root, &self.home, f.kind);
        let title = format!("{}: {}", f.label(self.lang), f.what(self.lang));
        let Some(picked) = pick_folder(self.hwnd, &title, current_val.as_deref()) else {
            return Ok(());
        };
        let check = config::validate_picked_folder_for(self.lang, f.kind, &picked);
        if !check.ok {
            message(self.hwnd, &check.message);
            return Ok(());
        }
        if matches!(f.kind, config::FolderKind::Data | config::FolderKind::Cache)
            && let Some(cur) = current_val.as_deref()
            && cur != picked
            && cur.is_dir()
            && !confirm(
                self.hwnd,
                f.label(self.lang),
                self.lang.t(
                    "O que já está na pasta antiga (saves incluídos) não é movido para a nova. Se quiser manter, copie a pasta antiga para a nova antes. Trocar mesmo assim?",
                    "Files already in the old folder (including saves) are not moved to the new one. If you want to keep them, copy the old folder to the new one first. Change anyway?",
                ),
                MB_ICONWARNING,
            )
        {
            return Ok(());
        }
        config::set_local(&self.root, f.key, &picked.to_string_lossy().replace('/', "\\"))?;
        self.page(5);
        text(
            self.status,
            self.lang
                .t("Pasta atualizada em local.cmd.", "Folder updated in local.cmd."),
        );
        Ok(())
    }
    fn open_folder(&self, index: usize) -> Result<()> {
        let Some(f) = config::FOLDERS.get(index) else {
            return Ok(());
        };
        if let Some(p) = config::folder_value(&self.root, &self.home, f.kind)
            && p.is_dir()
        {
            self.open("explorer.exe", &p)?;
        }
        Ok(())
    }
    fn reset_folder(&mut self, index: usize) -> Result<()> {
        let Some(f) = config::FOLDERS.get(index) else {
            return Ok(());
        };
        if f.kind == config::FolderKind::Game {
            return Ok(());
        }
        if matches!(f.kind, config::FolderKind::Data | config::FolderKind::Cache)
            && let Some(cur) = config::local_raw(&self.root, f.key).map(PathBuf::from)
            && cur.is_dir()
            && !confirm(
                self.hwnd,
                f.label(self.lang),
                self.lang.t(
                    "Voltar ao padrão não move os arquivos ou saves da pasta atual. Continuar?",
                    "Resetting to default does not move files or saves from the current folder. Continue?",
                ),
                MB_ICONWARNING,
            )
        {
            return Ok(());
        }
        config::clear_local(&self.root, f.key)?;
        self.page(5);
        text(
            self.status,
            self.lang
                .t("Pasta restaurada para o padrão.", "Folder restored to default."),
        );
        Ok(())
    }
    fn system_summary(&self) -> config::SystemSummary {
        let mut sys_info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        unsafe {
            GetSystemInfo(&mut sys_info);
        }
        let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        let ram_gib = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
            Some(mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0))
        } else {
            None
        };
        let gpus = self
            .defs
            .iter()
            .find(|o| o.id == "card")
            .map(|o| {
                o.values
                    .iter()
                    .filter(|c| !c.key.is_empty())
                    .map(|c| c.key.clone())
                    .collect()
            })
            .unwrap_or_default();
        config::SystemSummary {
            os: "Windows".into(),
            cpu: format!("{} logical processors", sys_info.dwNumberOfProcessors),
            ram_gib,
            gpus,
        }
    }
    fn copy_diagnostic(&self) -> Result<()> {
        let sys = self.system_summary();
        let ctx = config::RedactionContext::from_env();
        let report =
            config::diagnostic_report(&self.root, &self.home, &self.defs, &self.settings, &sys, &ctx);
        copy_to_clipboard(self.hwnd, &report)?;
        text(
            self.status,
            self.lang.t("Diagnóstico copiado.", "Diagnostic copied."),
        );
        let feedback = if let Some(zip) = self.crash_zip_name.as_deref() {
            match self.lang {
                Lang::Pt => format!(
                    "Diagnóstico copiado para a área de transferência (sem dados pessoais). Pacote de suporte na pasta de logs: {zip}."
                ),
                Lang::En => format!(
                    "Diagnostic copied to clipboard (no personal data). Support package in the logs folder: {zip}."
                ),
            }
        } else {
            self.lang
                .t(
                    "Diagnóstico copiado para a área de transferência (sem nome de usuário ou computador). Cole na conversa com quem está ajudando.",
                    "Diagnostic copied to clipboard (without username or computer name). Paste it in the chat with whoever is helping.",
                )
                .to_owned()
        };
        text(self.note, &feedback);
        if !self.log_status.is_null() {
            text(self.log_status, &feedback);
        }
        Ok(())
    }
    fn download_nvidia(&self) -> Result<()> {
        let script = self.root.join("scripts/get-nvidia-sdks.ps1");
        if !script.is_file() {
            return Err(self
                .lang
                .t(
                    "Script scripts\\get-nvidia-sdks.ps1 não encontrado.",
                    "Script scripts\\get-nvidia-sdks.ps1 not found.",
                )
                .into());
        }
        let escaped = script.to_string_lossy().replace('/', "\\").replace('\'', "''");
        // The unlocker is not NVIDIA's: only a yes that names it fetches it.
        let card = config::fg_card(&self.root, &self.home, config::get(&self.settings, "card"));
        let wants = card.arch.needs_unlocker() && card.unlock != victory_policy::gpu::Unlock::Off && !card.unlocker;
        let unlocker = wants
            && confirm(
                self.hwnd,
                "MFG Unlocker",
                self.lang.t(
                    "Para a geração de quadros nesta RTX 30/20 falta também o MFG Unlocker 1.7.3, de dashdogy (licença MIT, não oficial, não é da NVIDIA), do GitHub dele (6 MB). O menu dele abre com F8.\n\nBaixar o MFG Unlocker?",
                    "Frame generation on this RTX 30/20 card also needs MFG Unlocker 1.7.3, by dashdogy (MIT licence, unofficial, not NVIDIA's), from its GitHub (6 MB). Its menu opens with F8.\n\nDownload MFG Unlocker?",
                ),
                MB_ICONQUESTION | MB_DEFBUTTON2,
            );
        if wants {
            config::note_unlocker_answer(&self.home, unlocker);
        }
        let more = if unlocker { " -Unlocker" } else { "" };
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &format!("& '{escaped}'{more}; Read-Host 'Enter'"),
            ])
            .current_dir(&self.root)
            .spawn()?;
        text(
            self.status,
            self.lang
                .t("Baixando arquivos da NVIDIA...", "Downloading NVIDIA files..."),
        );
        text(
            self.note,
            if unlocker {
                self.lang.t(
                    "Baixando numa janela separada os arquivos da NVIDIA e o MFG Unlocker (de dashdogy, não é da NVIDIA; o menu dele abre com F8). Depois clique em Atualizar status.",
                    "Downloading in a separate window NVIDIA's files and MFG Unlocker (by dashdogy, not NVIDIA's; its menu opens with F8). Then click Refresh status.",
                )
            } else { self.lang.t(
                "Baixando os arquivos da NVIDIA numa janela separada. Quando terminar, clique em Atualizar status.",
                "Downloading NVIDIA files in a separate window. When it finishes, click Refresh status.",
            ) },
        );
        Ok(())
    }
    fn open_logs_dir(&self) -> Result<()> {
        let dir = self.home.join("logs");
        fs::create_dir_all(&dir)?;
        self.open("explorer.exe", &dir)
    }
    fn restore_defaults(&mut self) -> Result<()> {
        if !confirm(
            self.hwnd,
            self.lang.t("Restaurar padrão", "Restore defaults"),
            self.lang.t(
                "Voltar todas as configurações e controles para o padrão do launcher?\n\nAs pastas (local.cmd) e teclas personalizadas não mudam.",
                "Reset all settings and controls to the launcher defaults?\n\nFolders (local.cmd) and custom key bindings are not changed.",
            ),
            MB_ICONQUESTION,
        ) {
            return Ok(());
        }
        if game_running()? {
            return Err(self
                .lang
                .t(
                    "Feche o jogo antes de restaurar o padrão; o menu F1 pode estar editando controls.txt.",
                    "Close the game before restoring defaults; the F1 menu may be editing controls.txt.",
                )
                .into());
        }
        config::restore_defaults(&mut self.settings, &self.defs);
        for o in &self.defs {
            if !self.changed_settings.iter().any(|c| c == &o.id) {
                self.changed_settings.push(o.id.clone());
            }
        }
        for (id, _) in config::CONTROL_VARS {
            if !self.changed_controls.iter().any(|c| c == id) {
                self.changed_controls.push(id.to_owned());
            }
        }
        self.dirty = true;
        self.save()?;
        self.page(self.tab);
        self.refresh_summary();
        text(
            self.status,
            self.lang
                .t("Padrões restaurados. Pastas mantidas.", "Defaults restored. Folders kept."),
        );
        Ok(())
    }
    fn legacy(&mut self) -> Result<()> {
        self.save()?;
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-STA",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(self.root.join("scripts/panel.ps1"))
            .current_dir(&self.root)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        unsafe {
            DestroyWindow(self.hwnd);
        }
        Ok(())
    }
    fn start_update_check(&mut self, manual: bool) -> Result<()> {
        if self.probe {
            return Ok(());
        }
        if !update::is_prebuilt_install(&self.root) {
            if manual {
                text(
                    self.status,
                    self.lang.t(
                        "Instalação de desenvolvimento: atualização automática indisponível.",
                        "Development install: automatic updates are unavailable.",
                    ),
                );
            }
            return Ok(());
        }
        if self.checking_updates {
            if manual {
                text(
                    self.status,
                    self.lang
                        .t("Verificando atualizações...", "Checking for updates..."),
                );
            }
            return Ok(());
        }
        self.checking_updates = true;
        if manual {
            text(
                self.status,
                self.lang
                    .t("Verificando atualizações...", "Checking for updates..."),
            );
        }
        let root = self.root.clone();
        let hwnd_raw = self.hwnd as usize;
        std::thread::spawn(move || {
            let result = update::check_for_update(&root);
            let ptr = Box::into_raw(Box::new(result));
            // SAFETY: ownership of `ptr` transfers to `WM_UPDATE_CHECK_DONE` on
            // success; if posting fails (e.g. window closed), reclaim it here.
            unsafe {
                if PostMessageW(
                    hwnd_raw as HWND,
                    WM_UPDATE_CHECK_DONE,
                    usize::from(manual),
                    ptr as LPARAM,
                ) == 0
                {
                    drop(Box::from_raw(ptr));
                }
            }
        });
        Ok(())
    }
    fn finish_update_check(&mut self, manual: bool, result: UpdateCheckResult) {
        self.checking_updates = false;
        match result {
            UpdateCheckResult::Available(info) => {
                let sub = if info.summary.is_empty() {
                    self.lang.t(
                        "Clique para atualizar automaticamente",
                        "Click to update automatically",
                    )
                } else {
                    info.summary.as_str()
                };
                text(
                    self.update_btn,
                    &match self.lang {
                        Lang::Pt => format!("Atualizar para {}\n{}", info.tag, sub),
                        Lang::En => format!("Update to {}\n{}", info.tag, sub),
                    },
                );
                if self.log_edit.is_null() {
                    unsafe {
                        ShowWindow(self.update_btn, SW_SHOW);
                        InvalidateRect(self.update_btn, null(), 0);
                    }
                    if !info.summary.is_empty() {
                        text(
                            self.note,
                            &match self.lang {
                                Lang::Pt => format!("Nova versão {} — {}", info.tag, info.summary),
                                Lang::En => format!("New version {} — {}", info.tag, info.summary),
                            },
                        );
                    }
                }
                text(
                    self.status,
                    &match self.lang {
                        Lang::Pt => format!("Nova versão disponível: {}", info.tag),
                        Lang::En => format!("New version available: {}", info.tag),
                    },
                );
                self.available_update = Some(info);
            }
            UpdateCheckResult::UpToDate { current_tag } => {
                self.available_update = None;
                unsafe {
                    ShowWindow(self.update_btn, SW_HIDE);
                }
                if manual {
                    if current_tag.is_empty() {
                        text(
                            self.status,
                            self.lang.t(
                                "Você já está na versão mais recente.",
                                "You are already on the latest version.",
                            ),
                        );
                    } else {
                        text(
                            self.status,
                            &match self.lang {
                                Lang::Pt => {
                                    format!("Você já está na versão mais recente ({current_tag}).")
                                }
                                Lang::En => {
                                    format!("You are already on the latest version ({current_tag}).")
                                }
                            },
                        );
                    }
                }
            }
            UpdateCheckResult::Failed(_) => {
                if manual {
                    text(
                        self.status,
                        self.lang.t(
                            "Não foi possível verificar atualizações no GitHub.",
                            "Could not check for updates on GitHub.",
                        ),
                    );
                }
            }
        }
    }
    fn apply_update(&mut self) -> Result<()> {
        if self.probe {
            return Ok(());
        }
        let Some(rel) = self.available_update.clone() else {
            return Ok(());
        };
        if self.child.is_some() || game_running()? {
            return Err(self
                .lang
                .t(
                    "O jogo está aberto. Feche o jogo antes de atualizar.",
                    "The game is running. Close it before updating.",
                )
                .into());
        }
        self.save()?;
        let staged =
            update::stage_self_update_script(self.lang, &self.root, &std::env::temp_dir())?;
        let args = update::self_update_args(&staged, &self.root, &rel.tag, std::process::id());
        Command::new("powershell.exe")
            .args(args)
            .current_dir(&self.root)
            .spawn()?;
        self.available_update = None;
        unsafe {
            DestroyWindow(self.hwnd);
        }
        Ok(())
    }
    fn play(&mut self) -> Result<()> {
        if self.probe {
            return Err(self
                .lang
                .t(
                    "Modo de teste: nenhum jogo será iniciado.",
                    "Probe mode: no game will be launched.",
                )
                .into());
        }
        if self.child.is_some() || game_running()? {
            return Err(self
                .lang
                .t(
                    "Já existe um jogo ou preload em execução.",
                    "A game or preload is already running.",
                )
                .into());
        }
        if Path::new("D:/VIctory-data/capture.lock").exists() {
            return Err(self
                .lang
                .t(
                    "Há uma captura em andamento.",
                    "A capture is currently in progress.",
                )
                .into());
        }
        if config::get(&self.settings, "engine") != "victory" {
            return Err(self
                .lang
                .t(
                    "Use o launcher clássico para instalar ou iniciar Larp.",
                    "Use the classic launcher to install or launch Larp.",
                )
                .into());
        }
        config::validate_for(self.lang, &self.root, &self.home, &self.settings)?;
        let card = config::get(&self.settings, "card");
        let detected = self
            .defs
            .iter()
            .find(|o| o.id == "card")
            .and_then(|o| o.values.iter().find(|c| c.key.contains("RTX")))
            .map(|c| c.key.as_str())
            .unwrap_or("");
        let card = if card.is_empty() { detected } else { card };
        if !card.contains("RTX") {
            return Err(self
                .lang
                .t(
                    "Selecione uma placa NVIDIA RTX.",
                    "Select an NVIDIA RTX graphics card.",
                )
                .into());
        }
        // (Which factors the card can do was checked by `validate_for`.)
        if config::get(&self.settings, "fg") != "0" && !hags() {
            return Err(self
                .lang
                .t(
                    "DLSS FG exige agendamento de GPU por hardware.",
                    "DLSS FG requires hardware-accelerated GPU scheduling.",
                )
                .into());
        }
        let game = config::local(&self.root, "VICTORY_GAME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.root.join("game"));
        if !game.join("game_scarlett_master.exe").is_file() && !game.join("gta6.exe").is_file() {
            return Err(self
                .lang
                .t(
                    "Pasta do jogo inválida. Verifique a aba Pastas.",
                    "Invalid game folder. Check the Folders tab.",
                )
                .into());
        }
        let runner = if config::warp_requested(&self.settings) {
            self.root.join("target/diag/victory.exe")
        } else {
            config::local(&self.root, "VICTORY_RUNNER")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let p = self.root.join("victory-3d-rtx-pareto-residency.exe");
                    if p.is_file() {
                        p
                    } else {
                        self.root.join("target/release/victory.exe")
                    }
                })
        };
        if !runner.is_file() {
            return Err(self
                .lang
                .t(
                    "Executável VIctory não encontrado.",
                    "VIctory executable not found.",
                )
                .into());
        }
        if config::warp_requested(&self.settings) {
            let check = Command::new(&runner)
                .arg("frame-warp-capability")
                .current_dir(&self.root)
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            if !check.status.success()
                || !String::from_utf8_lossy(&check.stdout)
                    .lines()
                    .any(|line| line.trim() == "victory-frame-warp-qualification-v1")
            {
                return Err(self
                    .lang
                    .t(
                        "O executável de diagnóstico não contém a integração Frame Warp desta versão.",
                        "The diagnostic executable does not include this version's Frame Warp integration.",
                    )
                    .into());
            }
        }
        let vars = config::vars(&self.root, &self.home, &self.settings)?;
        let presentmon = if config::get(&self.settings, "measure") == "1" {
            let found = config::presentmon(&self.root, &self.home);
            if found.is_empty() {
                return Err(self
                    .lang
                    .t(
                        "PresentMon não encontrado. Coloque o PresentMon*.exe em C:\\Program Files\\PresentMon.",
                        "PresentMon not found. Place PresentMon*.exe in C:\\Program Files\\PresentMon.",
                    )
                    .into());
            }
            found
        } else {
            Vec::new()
        };
        self.save()?;
        fs::create_dir_all(self.home.join("logs"))?;
        // Use the same backend as the existing panel, with inherited settings
        // passed directly as an environment block, not interpolated into a
        // generated batch file. Preload, memory cleaning and cache selection
        // remain in the existing Play-VIctory.cmd.
        let script = self.root.join("Play-VIctory.cmd");
        let mut cmd = Command::new(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()));
        // Explicit OFF must not inherit a runtime admission from the parent.
        // The batch backend also enforces the launcher marker after local.cmd.
        cmd.env_remove(config::WARP_RUNTIME)
            .env_remove(config::WARP_DIR)
            .env_remove(config::WARP_MARKER)
            .env_remove("VICTORY_PRELOAD");
        cmd.args(["/d", "/s", "/c"])
            .raw_arg(config::play_command(&script, &self.settings))
            .current_dir(&self.root)
            .envs(vars)
            .env("VICTORY_LOG_FILE", &self.log_path)
            .env("VICTORY_LOG_WINDOW", "0")
            .creation_flags(CREATE_NO_WINDOW);
        if game_running()? {
            return Err(self
                .lang
                .t(
                    "Outro jogo/preload foi iniciado.",
                    "Another game or preload was started.",
                )
                .into());
        }
        if !presentmon.is_empty() {
            // The elevated recorder waits for the game by itself.
            let stamp = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let (folder, args) =
                config::measure_launch(&self.root, &self.home, &common_data(), &presentmon, stamp);
            // Not waited for: the question of Windows must not freeze the launcher. A refusal leaves a
            // CANCELLED note in the folder (see `measure_launch`) and the game runs unmeasured. When PowerShell itself
            // cannot start, Play stops with that reason: the player asked for a measurement and can try again,
            // instead of playing a session that nobody recorded.
            Command::new("powershell.exe")
                .args(args)
                .current_dir(&self.root)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| match self.lang {
                    Lang::Pt => format!(
                        "Medição NÃO iniciada: o PowerShell não abriu ({e}). O jogo não foi iniciado; desligue Medir para jogar sem gravar."
                    ),
                    Lang::En => format!(
                        "Measurement NOT started: PowerShell did not open ({e}). The game was not launched; turn off Measure to play without recording."
                    ),
                })?;
            self.measure = Some((folder, String::new()));
            self.show_measure();
        }
        self.launch_time = Some(SystemTime::now());
        self.finished = None;
        self.exit_code = None;
        self.crash_mode = false;
        self.crash_zip_name = None;
        self.child = Some(cmd.spawn()?);
        if config::get(&self.settings, "log") == "1" {
            self.log_mode();
        } else if self.measure.is_some() {
            // The window stays to say how the recording went; the timer watches the recorder's notes and the game.
            unsafe {
                SetTimer(self.hwnd, 1, 500, None);
            }
        } else {
            // Stay resident while hidden so tick() can read the exit status and restore a crash view on failure.
            unsafe {
                ShowWindow(self.hwnd, SW_HIDE);
                SetTimer(self.hwnd, 1, 500, None);
            }
        }
        Ok(())
    }
    fn log_mode(&mut self) {
        if !self.log_edit.is_null() {
            return;
        }
        theme::log_mode(self.hwnd);
        for h in self
            .permanent
            .iter()
            .copied()
            .chain(self.other.iter().copied())
            .chain(self.fields.iter().flat_map(|(_, a, b)| [*a, *b]))
        {
            unsafe {
                ShowWindow(h, SW_HIDE);
            }
        }
        text(
            self.hwnd,
            self.lang.t("VIctory | Log da partida", "VIctory | Session log"),
        );
        self.log_edit = self.control(
            "EDIT",
            self.lang.t("Iniciando VIctory...", "Starting VIctory..."),
            WS_TABSTOP
                | WS_VSCROLL
                | ES_MULTILINE as u32
                | ES_AUTOVSCROLL as u32
                | ES_READONLY as u32,
            0,
            (24, 82, 1052, 534),
        );
        send(self.log_edit, EM_SETLIMITTEXT, LOG_LIMIT as usize * 2, 0);
        self.log_status = self.control(
            "STATIC",
            self.lang.t(
                "Acompanhando execução em last-run.log.",
                "Following session output in last-run.log.",
            ),
            SS_LEFT,
            theme::LOG_STATUS as u16,
            (24, 626, 1052, 36),
        );
        self.control(
            "BUTTON",
            self.lang.t("Copiar diagnóstico", "Copy diagnostic"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            COPY_DIAG,
            (24, 668, 190, 36),
        );
        self.control(
            "BUTTON",
            self.lang.t("Abrir pasta dos logs", "Open logs folder"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            OPEN_LOGS_DIR,
            (224, 668, 190, 36),
        );
        self.control(
            "BUTTON",
            self.lang.t("Abrir último log", "Open latest log"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            OPEN_LOG,
            (424, 668, 170, 36),
        );
        self.control(
            "BUTTON",
            self.lang.t("Fechar", "Close"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            CLOSE,
            (946, 668, 130, 36),
        );
        unsafe {
            SetTimer(self.hwnd, 1, 500, None);
        }
    }
    /// Tells the player how the recording stands (what the recorder wrote, or why Windows refused it).
    fn show_measure(&mut self) {
        let Some((folder, shown)) = self.measure.as_mut() else {
            return;
        };
        let message =
            config::measure_message_for(self.lang, &config::measure_state_for(self.lang, folder), folder);
        if *shown != message {
            text(self.status, &message);
            if !self.log_status.is_null() && !self.crash_mode {
                text(self.log_status, &message);
            }
            *shown = message;
        }
    }
    fn enter_crash_mode(&mut self, exit_code: Option<i32>) {
        self.crash_mode = true;
        if self.log_edit.is_null() {
            self.log_mode();
        }
        self.tail_log();
        if self.log_bytes.is_empty() {
            text(
                self.log_edit,
                self.lang.t(
                    "Nenhum log foi gravado para esta execução.",
                    "No log was written for this session.",
                ),
            );
        }
        let zip = config::latest_support_zip(&self.home.join("logs"), self.launch_time);
        self.crash_zip_name = zip
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let title = match (exit_code, self.lang) {
            (Some(c), Lang::Pt) => format!("VIctory | Jogo encerrado com erro (código {c})"),
            (Some(c), Lang::En) => format!("VIctory | Game closed with an error (code {c})"),
            (None, Lang::Pt) => "VIctory | Jogo encerrado com erro".to_owned(),
            (None, Lang::En) => "VIctory | Game closed with an error".to_owned(),
        };
        text(self.hwnd, &title);
        theme::crash_mode(self.hwnd, exit_code);
        text(
            self.log_status,
            &config::crash_status_message(self.lang, exit_code, zip.as_deref()),
        );
        // SAFETY: hwnd is owned by this UI thread and remains valid until WM_DESTROY.
        unsafe {
            ShowWindow(self.hwnd, SW_SHOWNORMAL);
            SetForegroundWindow(self.hwnd);
        }
    }
    fn tail_log(&mut self) {
        // A bounded tail snapshot, only while a game is running and the user
        // requested a log. No unbounded text accumulation or PowerShell job.
        if let Ok(mut file) = fs::File::open(&self.log_path)
            && let Ok(metadata) = file.metadata()
        {
            let size = metadata.len();
            let fresh = self
                .launch_time
                .is_none_or(|t| metadata.modified().is_ok_and(|m| m >= t));
            let mut bytes = Vec::new();
            if fresh
                && file
                    .seek(SeekFrom::Start(size.saturating_sub(LOG_LIMIT)))
                    .is_ok()
                && file.take(LOG_LIMIT).read_to_end(&mut bytes).is_ok()
                && bytes != self.log_bytes
            {
                let mut content = String::from_utf8_lossy(&bytes)
                    .replace("\r\n", "\n")
                    .replace('\n', "\r\n");
                if size > LOG_LIMIT {
                    content.insert_str(
                        0,
                        self.lang.t("[Últimos 96 KiB]\r\n", "[Last 96 KiB]\r\n"),
                    );
                }
                text(self.log_edit, &content);
                send(self.log_edit, EM_SETSEL, usize::MAX, -1);
                send(self.log_edit, EM_SCROLLCARET, 0, 0);
                self.log_bytes = bytes;
            }
        }
    }
    fn tick(&mut self) {
        self.show_measure();
        if !self.log_edit.is_null() {
            self.tail_log();
        }
        if let Some(child) = self.child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            self.child = None;
            let code = status.code();
            self.finished = Some(Instant::now());
            self.exit_code = Some(code);
            let measure_state = self.measure.as_ref().map(|(f, _)| config::measure_state(f));
            let log_enabled = config::get(&self.settings, "log") == "1";
            match config::exit_action(code, log_enabled, measure_state.as_ref()) {
                config::ExitAction::CloseNow => {
                    unsafe {
                        DestroyWindow(self.hwnd);
                    }
                    return;
                }
                config::ExitAction::StayOpenForCrash => {
                    self.enter_crash_mode(code);
                    return;
                }
                config::ExitAction::CloseAfterGrace(_)
                | config::ExitAction::StayOpenForMeasureRefusal => {
                    text(
                        self.hwnd,
                        &match self.lang {
                            Lang::Pt => format!("VIctory | Partida encerrada ({status})"),
                            Lang::En => format!("VIctory | Session ended ({status})"),
                        },
                    );
                }
            }
        }
        if let (Some(finished), Some(code)) = (self.finished, self.exit_code) {
            let measure_state = self.measure.as_ref().map(|(f, _)| config::measure_state(f));
            let log_enabled = config::get(&self.settings, "log") == "1";
            match config::exit_action(code, log_enabled, measure_state.as_ref()) {
                config::ExitAction::CloseNow => {
                    unsafe {
                        DestroyWindow(self.hwnd);
                    }
                }
                config::ExitAction::CloseAfterGrace(grace)
                    if finished.elapsed().as_secs() >= grace =>
                {
                    unsafe {
                        DestroyWindow(self.hwnd);
                    }
                }
                config::ExitAction::CloseAfterGrace(_)
                | config::ExitAction::StayOpenForCrash
                | config::ExitAction::StayOpenForMeasureRefusal => {}
            }
        }
    }
    fn command(&mut self, id: u16, code: u16) -> Result<()> {
        if id >= FIELD && code == CBN_SELCHANGE as u16 {
            self.choose((id - FIELD) as usize);
            return Ok(());
        }
        if (PRESET..PRESET + 4).contains(&id) && code == BN_CLICKED as u16 {
            config::preset(&mut self.settings, &self.defs, (id - PRESET) as usize);
            for preset_id in config::PRESET_IDS {
                if !self.changed_settings.iter().any(|c| c == preset_id) {
                    self.changed_settings.push(preset_id.to_owned());
                }
            }
            self.dirty = true;
            self.page(self.tab);
            self.refresh_summary();
            text(
                self.status,
                self.lang.t(
                    "Preset selecionado. Revise antes de jogar.",
                    "Preset selected. Review before playing.",
                ),
            );
            return Ok(());
        }
        if code != BN_CLICKED as u16 {
            return Ok(());
        }
        if (TAB..TAB + TAB_COUNT as u16).contains(&id) {
            self.page((id - TAB) as usize);
            return Ok(());
        }
        if self.probe && id != SAVE {
            return Ok(());
        }
        if (FOLDER_CHANGE_BASE..FOLDER_CHANGE_BASE + config::FOLDERS.len() as u16).contains(&id) {
            return self.change_folder((id - FOLDER_CHANGE_BASE) as usize);
        }
        if (FOLDER_OPEN_BASE..FOLDER_OPEN_BASE + config::FOLDERS.len() as u16).contains(&id) {
            return self.open_folder((id - FOLDER_OPEN_BASE) as usize);
        }
        if (FOLDER_RESET_BASE..FOLDER_RESET_BASE + config::FOLDERS.len() as u16).contains(&id) {
            return self.reset_folder((id - FOLDER_RESET_BASE) as usize);
        }
        match id {
            PLAY => self.play(),
            LEGACY => self.legacy(),
            SAVE => self.save(),
            RESTORE_DEFAULTS => self.restore_defaults(),
            COPY_DIAG => self.copy_diagnostic(),
            DOWNLOAD_NVIDIA => self.download_nvidia(),
            OPEN_LOGS_DIR => self.open_logs_dir(),
            CHECK_UPDATES => self.start_update_check(true),
            UPDATE_APPLY => self.apply_update(),
            REFRESH_FOLDERS => {
                self.page(5);
                text(
                    self.status,
                    self.lang
                        .t("Status das pastas atualizado.", "Folder status refreshed."),
                );
                Ok(())
            }
            HELP => self.open("notepad.exe", &self.root.join(self.lang.help_file())),
            EDIT_LOCAL => self.open("notepad.exe", &self.root.join("local.cmd")),
            EDIT_KEYS => self.edit_keys(),
            OPEN_LOG => self.open("notepad.exe", &self.log_path),
            CLOSE => {
                // SAFETY: hwnd is owned by this UI thread.
                unsafe {
                    DestroyWindow(self.hwnd);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DRAWITEM => theme::draw(lp),
        WM_MEASUREITEM => theme::measure(lp),
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            theme::color_control(hwnd, wp as HDC, lp as HWND, msg)
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                theme::paint(hwnd, dc);
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_PRINTCLIENT => {
            theme::paint(hwnd, wp as HDC);
            0
        }
        WM_COMMAND => {
            STATE.with(|cell| {
                if let Ok(mut state) = cell.try_borrow_mut()
                    && let Some(s) = state.as_mut()
                    && let Err(e) = s.command(wp as u16, (wp >> 16) as u16)
                {
                    message(hwnd, &e.to_string());
                }
            });
            drain_pending_update_check();
            0
        }
        WM_TIMER => {
            STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut()
                    && let Some(s) = b.as_mut()
                {
                    s.tick();
                }
            });
            drain_pending_update_check();
            0
        }
        WM_UPDATE_CHECK_DONE => {
            if lp != 0 {
                // SAFETY: `lp` was created via `Box::into_raw` in `start_update_check`.
                let mut result = Some(*unsafe { Box::from_raw(lp as *mut UpdateCheckResult) });
                let manual = wp != 0;
                STATE.with(|cell| {
                    let busy = match cell.try_borrow_mut() {
                        Ok(mut b) => {
                            if let Some(s) = b.as_mut()
                                && let Some(r) = result.take()
                            {
                                s.finish_update_check(manual, r);
                            }
                            false
                        }
                        Err(_) => true,
                    };
                    // Queue instead of dropping when a modal loop holds STATE.
                    if busy && let Some(r) = result.take() {
                        PENDING_UPDATE_CHECK.with(|slot| {
                            let mut pending = slot.borrow_mut();
                            let prev_manual = pending.as_ref().is_some_and(|(m, _)| *m);
                            *pending = Some((prev_manual || manual, r));
                        });
                    }
                });
            }
            0
        }
        WM_CLOSE => {
            let can = STATE.with(|cell| {
                let Ok(mut b) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(s) = b.as_mut() else {
                    return true;
                };
                match s.save() {
                    Ok(()) => true,
                    Err(e) => {
                        message(hwnd, &e.to_string());
                        false
                    }
                }
            });
            if can {
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_DESTROY => {
            PENDING_UPDATE_CHECK.with(|slot| {
                slot.borrow_mut().take();
            });
            unsafe {
                KillTimer(hwnd, 1);
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

pub fn run(
    root: PathBuf,
    home: PathBuf,
    defs: Vec<OptionDef>,
    settings: Settings,
    probe: bool,
) -> Result<()> {
    // SAFETY: all window calls occur on this thread. The mutex is only a
    // single-instance sentinel and is closed after the message pump exits.
    unsafe {
        let mutex = CreateMutexW(null(), 0, w("Local\\VIctory.NativeLauncher").as_ptr());
        if mutex.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let lang = i18n::current();
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(mutex);
            return Err(lang
                .t(
                    "O launcher nativo já está aberto.",
                    "The native launcher is already open.",
                )
                .into());
        }
        let h = GetModuleHandleW(null());
        let area = theme::init();
        let class = w("VictoryNativeLauncher");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: h,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadIconW(h, std::ptr::without_provenance(1)),
            hbrBackground: null_mut(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            CloseHandle(mutex);
            return Err(std::io::Error::last_os_error().into());
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut bounds = RECT {
            left: 0,
            top: 0,
            right: theme::px(theme::WIDTH),
            bottom: theme::px(theme::HEIGHT),
        };
        AdjustWindowRectEx(&mut bounds, style, 0, 0);
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            w("Butuca's Build | VIctory").as_ptr(),
            style,
            area.left + (area.right - area.left - width) / 2,
            area.top + (area.bottom - area.top - height) / 2,
            width,
            height,
            null_mut(),
            null_mut(),
            h,
            null(),
        );
        if hwnd.is_null() {
            CloseHandle(mutex);
            return Err(std::io::Error::last_os_error().into());
        }
        theme::dark_frame(hwnd);
        let small = LoadImageW(
            h,
            std::ptr::without_provenance(1),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        if !small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small as isize);
        }
        let log_path = home.join("logs/last-run.log");
        let mut s = State {
            lang,
            root,
            home,
            defs,
            settings,
            changed_controls: Vec::new(),
            changed_settings: Vec::new(),
            dirty: false,
            hwnd,
            tab: 0,
            permanent: Vec::new(),
            fields: Vec::new(),
            other: Vec::new(),
            status: null_mut(),
            summary: null_mut(),
            note: null_mut(),
            update_btn: null_mut(),
            available_update: None,
            checking_updates: false,
            child: None,
            log_edit: null_mut(),
            log_status: null_mut(),
            log_path,
            log_bytes: Vec::new(),
            finished: None,
            exit_code: None,
            crash_mode: false,
            crash_zip_name: None,
            measure: None,
            launch_time: None,
            probe,
        };
        s.build();
        s.fit_framegen();
        s.refill_framegen();
        if !probe && update::is_prebuilt_install(&s.root) {
            let _ = s.start_update_check(false);
        }
        STATE.with(|c| *c.borrow_mut() = Some(s));
        ShowWindow(
            hwnd,
            if probe {
                SW_SHOWNOACTIVATE
            } else {
                SW_SHOWNORMAL
            },
        );
        let mut m: MSG = std::mem::zeroed();
        loop {
            let rc = GetMessageW(&mut m, null_mut(), 0, 0);
            if rc <= 0 {
                STATE.with(|c| c.borrow_mut().take());
                theme::release();
                CloseHandle(mutex);
                return if rc == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error().into())
                };
            }
            if IsDialogMessageW(hwnd, &m) == 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}
