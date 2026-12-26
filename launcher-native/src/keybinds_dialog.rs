//! Modal Win32 GDI dialog for interactive keyboard control remapping.

use crate::{
    config,
    i18n::{self, Lang},
    keybinds::{self, KEY_BTN_W, LABEL_W, RESET_BTN_W},
    theme, ui,
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::Once,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::*,
        Input::KeyboardAndMouse::{
            EnableWindow, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW,
        },
        WindowsAndMessaging::*,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const DLG_WIDTH: i32 = 1040;
const DLG_HEIGHT: i32 = 660;
const COL_LEFT_X: i32 = 24;
const COL_RIGHT_X: i32 = 530;
const ROW_PITCH: i32 = 32;
const ROW_H: i32 = 26;
const NOTE_W: i32 = 156;

const KEY_BTN_BASE: u16 = 2000;
const RESET_BTN_BASE: u16 = 2100;
const NOTE_BASE: u16 = 2200;
const BANNER_ID: u16 = 2300;
const BTN_RESET_ALL: u16 = 2400;
const BTN_NOTEPAD: u16 = 2401;
const BTN_CANCEL: u16 = 2402;
const BTN_SAVE: u16 = 2403;

const SS_LEFT: u32 = 0;
const SS_ENDELLIPSIS: u32 = 0x0000_4000;
const VK_ESC: u32 = 0x1B;

static REGISTER_CLASS: Once = Once::new();
thread_local! {
    static DIALOG: RefCell<Option<DialogState>> = const { RefCell::new(None) };
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn set_text(hwnd: HWND, s: &str) {
    unsafe {
        SetWindowTextW(hwnd, w(s).as_ptr());
    }
}

/// Logical `(x, y)` origin for each of the 24 control rows in the 2-column grid.
fn row_origin(index: usize) -> (i32, i32) {
    match index {
        0..=3 => (COL_LEFT_X, 118 + index as i32 * ROW_PITCH),
        4..=7 => (COL_LEFT_X, 278 + (index as i32 - 4) * ROW_PITCH),
        8..=17 => (COL_RIGHT_X, 118 + (index as i32 - 8) * ROW_PITCH),
        18..=21 => (COL_LEFT_X, 438 + (index as i32 - 18) * ROW_PITCH),
        22..=23 => (COL_RIGHT_X, 470 + (index as i32 - 22) * ROW_PITCH),
        _ => (COL_LEFT_X, 118),
    }
}

const GROUP_HEADERS: [(usize, i32, i32); 5] = [
    (0, COL_LEFT_X, 96),
    (1, COL_LEFT_X, 256),
    (3, COL_LEFT_X, 416),
    (2, COL_RIGHT_X, 96),
    (4, COL_RIGHT_X, 448),
];

struct DialogState {
    lang: Lang,
    root: PathBuf,
    controls_path: PathBuf,
    keys: [u8; keybinds::COUNT],
    conflicts: [bool; keybinds::COUNT],
    capturing: Option<usize>,
    swallow_keyup: Option<u32>,
    banner: HWND,
    banner_warn: bool,
    key_btns: [HWND; keybinds::COUNT],
    reset_btns: [HWND; keybinds::COUNT],
    notes: [HWND; keybinds::COUNT],
    reset_all_btn: HWND,
    done: bool,
    saved: bool,
}

impl DialogState {
    fn control(
        hwnd: HWND,
        class: &str,
        caption: &str,
        style: u32,
        id: u16,
        rect: (i32, i32, i32, i32),
    ) -> HWND {
        let (x, y, cx, cy) = rect;
        unsafe {
            let style = if class == "BUTTON" {
                (style & !BS_TYPEMASK as u32) | BS_OWNERDRAW as u32
            } else {
                style
            };
            let child = CreateWindowExW(
                0,
                w(class).as_ptr(),
                w(caption).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                theme::px(x),
                theme::px(y),
                theme::px(cx),
                theme::px(cy),
                hwnd,
                id as usize as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            if !child.is_null() {
                theme::control_style(child, class, id);
            }
            child
        }
    }

    fn build(
        hwnd: HWND,
        lang: Lang,
        root: PathBuf,
        controls_path: PathBuf,
        keys: [u8; keybinds::COUNT],
    ) -> Self {
        let banner = Self::control(
            hwnd,
            "STATIC",
            "",
            SS_LEFT | SS_ENDELLIPSIS,
            BANNER_ID,
            (24, 63, DLG_WIDTH - 48, 18),
        );
        let mut key_btns = [null_mut(); keybinds::COUNT];
        let mut reset_btns = [null_mut(); keybinds::COUNT];
        let mut notes = [null_mut(); keybinds::COUNT];

        for i in 0..keybinds::COUNT {
            let (x, y) = row_origin(i);
            let btn_x = x + LABEL_W + 6;
            let rst_x = btn_x + KEY_BTN_W + 4;
            let note_x = rst_x + RESET_BTN_W + 6;
            key_btns[i] = Self::control(
                hwnd,
                "BUTTON",
                "",
                WS_TABSTOP | BS_PUSHBUTTON as u32,
                KEY_BTN_BASE + i as u16,
                (btn_x, y, KEY_BTN_W, ROW_H),
            );
            reset_btns[i] = Self::control(
                hwnd,
                "BUTTON",
                keybinds::reset_btn_label(lang),
                WS_TABSTOP | BS_PUSHBUTTON as u32,
                RESET_BTN_BASE + i as u16,
                (rst_x, y, RESET_BTN_W, ROW_H),
            );
            notes[i] = Self::control(
                hwnd,
                "STATIC",
                "",
                SS_LEFT | SS_ENDELLIPSIS,
                NOTE_BASE + i as u16,
                (note_x, y + 4, NOTE_W, 18),
            );
        }

        let footer_y = 602;
        let reset_all_btn = Self::control(
            hwnd,
            "BUTTON",
            lang.t("Restaurar teclas", "Restore keys"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            BTN_RESET_ALL,
            (24, footer_y, 152, 38),
        );
        Self::control(
            hwnd,
            "BUTTON",
            lang.t("Abrir controls.txt", "Open controls.txt"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            BTN_NOTEPAD,
            (184, footer_y, 160, 38),
        );
        Self::control(
            hwnd,
            "BUTTON",
            lang.t("Cancelar", "Cancel"),
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            BTN_CANCEL,
            (DLG_WIDTH - 272, footer_y, 116, 38),
        );
        Self::control(
            hwnd,
            "BUTTON",
            lang.t("Salvar", "Save"),
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            BTN_SAVE,
            (DLG_WIDTH - 148, footer_y, 124, 38),
        );

        let mut s = Self {
            lang,
            root,
            controls_path,
            keys,
            conflicts: [false; keybinds::COUNT],
            capturing: None,
            swallow_keyup: None,
            banner,
            banner_warn: false,
            key_btns,
            reset_btns,
            notes,
            reset_all_btn,
            done: false,
            saved: false,
        };
        s.refresh(None, false);
        s
    }

    fn set_banner(&mut self, text: &str, warn: bool) {
        self.banner_warn = warn;
        set_text(self.banner, text);
        unsafe {
            InvalidateRect(self.banner, null(), 1);
        }
    }

    fn refresh(&mut self, banner_msg: Option<&str>, warn: bool) {
        let mut any_conflict = false;
        for i in 0..keybinds::COUNT {
            let is_capturing = self.capturing == Some(i);
            let label = if is_capturing {
                keybinds::capture_btn_label(self.lang).to_owned()
            } else {
                keybinds::key_name(self.keys[i], self.lang)
            };
            set_text(self.key_btns[i], &label);
            let is_modified = self.keys[i] != keybinds::BINDS[i].default;
            let (note_text, has_conflict) = keybinds::row_note(&self.keys, i, self.lang);
            self.conflicts[i] = has_conflict;
            if has_conflict {
                any_conflict = true;
            }
            set_text(self.notes[i], &note_text);
            unsafe {
                EnableWindow(self.reset_btns[i], i32::from(is_modified));
                InvalidateRect(self.key_btns[i], null(), 0);
                InvalidateRect(self.reset_btns[i], null(), 0);
                InvalidateRect(self.notes[i], null(), 1);
            }
        }
        unsafe {
            EnableWindow(
                self.reset_all_btn,
                i32::from(keybinds::any_non_default(&self.keys)),
            );
            InvalidateRect(self.reset_all_btn, null(), 0);
        }

        if let Some(idx) = self.capturing {
            let action = keybinds::action_name(idx, self.lang);
            let msg = match self.lang {
                Lang::Pt => format!("Capturando \"{action}\": aperte a nova tecla agora (Esc cancela)."),
                Lang::En => format!("Capturing \"{action}\": press the new key now (Esc cancels)."),
            };
            self.set_banner(&msg, false);
        } else if let Some(msg) = banner_msg {
            self.set_banner(msg, warn);
        } else if any_conflict {
            self.set_banner(
                self.lang.t(
                    "Atenção: há teclas duplicadas destacadas em laranja (as duas ações ocorrem juntas).",
                    "Warning: duplicate keys are highlighted in orange (both actions trigger together).",
                ),
                true,
            );
        } else {
            self.set_banner("", false);
        }
    }

    fn cancel_capture(&mut self, msg: Option<&str>, warn: bool) {
        if self.capturing.take().is_some() {
            self.refresh(msg, warn);
        }
    }

    fn handle_captured_key(&mut self, raw_vk: u32, lp: LPARAM) {
        let Some(idx) = self.capturing else {
            return;
        };
        if raw_vk == VK_ESC {
            self.capturing = None;
            self.refresh(
                Some(self.lang.t("Captura cancelada.", "Capture canceled.")),
                false,
            );
            return;
        }
        let scancode = ((lp >> 16) & 0xFF) as u32;
        let extended = (lp & (1 << 24)) != 0;
        let mapped_shift = if raw_vk == 0x10 {
            unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK_EX) }
        } else {
            0
        };
        let vk = keybinds::resolve_modifier_vk(raw_vk, scancode, extended, mapped_shift);
        if let Some(reason) = keybinds::rejection_reason(vk, self.lang) {
            self.capturing = None;
            self.refresh(Some(reason), true);
            return;
        }
        self.keys[idx] = vk;
        self.capturing = None;
        self.refresh(None, false);
    }

    fn handle_command(&mut self, id: u16, code: u16) -> Option<String> {
        if code != BN_CLICKED as u16 {
            return None;
        }
        if (KEY_BTN_BASE..KEY_BTN_BASE + keybinds::COUNT as u16).contains(&id) {
            let idx = (id - KEY_BTN_BASE) as usize;
            if self.capturing == Some(idx) {
                self.capturing = None;
                self.refresh(
                    Some(self.lang.t("Captura cancelada.", "Capture canceled.")),
                    false,
                );
            } else {
                self.capturing = Some(idx);
                self.refresh(None, false);
            }
            return None;
        }
        if (RESET_BTN_BASE..RESET_BTN_BASE + keybinds::COUNT as u16).contains(&id) {
            let idx = (id - RESET_BTN_BASE) as usize;
            self.capturing = None;
            self.keys[idx] = keybinds::BINDS[idx].default;
            self.refresh(None, false);
            return None;
        }
        match id {
            BTN_RESET_ALL => {
                self.capturing = None;
                self.keys = keybinds::defaults();
                self.refresh(
                    Some(self.lang.t(
                        "Todas as teclas restauradas para o padrão.",
                        "All keys restored to default.",
                    )),
                    false,
                );
            }
            BTN_NOTEPAD => {
                self.cancel_capture(None, false);
                if let Err(e) = Command::new("notepad.exe")
                    .arg(&self.controls_path)
                    .current_dir(&self.root)
                    .spawn()
                {
                    let msg = match self.lang {
                        Lang::Pt => format!("Não foi possível abrir o Bloco de Notas: {e}"),
                        Lang::En => format!("Could not open Notepad: {e}"),
                    };
                    self.set_banner(&msg, true);
                }
            }
            BTN_CANCEL => {
                self.capturing = None;
                self.done = true;
            }
            BTN_SAVE => {
                self.cancel_capture(None, false);
                match ui::game_running() {
                    Ok(true) => {
                        let msg = self.lang.t(
                            "Feche o jogo antes de salvar controles; o menu F1 pode estar editando o mesmo arquivo.",
                            "Close the game before saving controls; the F1 menu may be editing the same file.",
                        );
                        self.set_banner(msg, true);
                        return Some(msg.to_owned());
                    }
                    Ok(false) => match keybinds::save_to_file(&self.controls_path, &self.keys) {
                        Ok(()) => {
                            self.saved = true;
                            self.done = true;
                        }
                        Err(e) => {
                            let msg = match self.lang {
                                Lang::Pt => format!("Erro ao salvar controls.txt: {e}"),
                                Lang::En => format!("Error saving controls.txt: {e}"),
                            };
                            self.set_banner(&msg, true);
                            return Some(msg);
                        }
                    },
                    Err(e) => {
                        let msg = match self.lang {
                            Lang::Pt => format!("Não foi possível verificar se o jogo está aberto: {e}"),
                            Lang::En => format!("Could not check if the game is running: {e}"),
                        };
                        self.set_banner(&msg, true);
                    }
                }
            }
            _ => {}
        }
        None
    }
}

fn paint_dialog(hwnd: HWND, dc: HDC) {
    let lang = DIALOG
        .with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(|s| s.lang)))
        .unwrap_or_else(i18n::current);
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
    }
    theme::fill(dc, r, theme::BG);
    theme::label(
        dc,
        theme::rect(24, 14, 520, 26),
        lang.t("Teclas do teclado", "Keyboard keys"),
        theme::WHITE,
        2,
        DT_SINGLELINE | DT_VCENTER,
    );
    theme::label(
        dc,
        theme::rect(24, 41, DLG_WIDTH - 48, 18),
        lang.t(
            "Clique na tecla de uma ação e aperte a nova. Duas ações na mesma tecla ficam em laranja.",
            "Click an action's key and press the new one. Two actions on the same key are shown in orange.",
        ),
        theme::MUTED,
        1,
        DT_SINGLELINE,
    );
    theme::fill(dc, theme::rect(24, 86, DLG_WIDTH - 48, 1), theme::BORDER);

    for (group, x, y) in GROUP_HEADERS {
        theme::label(
            dc,
            theme::rect(x, y, 460, 18),
            keybinds::group_label(group, lang),
            theme::PINK,
            1,
            DT_SINGLELINE,
        );
    }

    for (i, bind) in keybinds::BINDS.iter().enumerate() {
        let (x, y) = row_origin(i);
        theme::label(
            dc,
            theme::rect(x, y, LABEL_W, ROW_H),
            bind.label_for(lang),
            theme::WHITE,
            0,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    theme::fill(dc, theme::rect(24, 588, DLG_WIDTH - 48, 1), theme::BORDER);
}

fn draw_button(l: LPARAM) -> LRESULT {
    if l == 0 {
        return 0;
    }
    let d = unsafe { &*(l as *const DRAWITEMSTRUCT) };
    if d.CtlType != ODT_BUTTON {
        return 0;
    }
    let dc = d.hDC;
    let r = d.rcItem;
    let id = d.CtlID as u16;
    let focused = d.itemState & ODS_FOCUS != 0;
    let selected = d.itemState & ODS_SELECTED != 0;
    let disabled = d.itemState & ODS_DISABLED != 0;
    let hot = theme::hovered(d.hwndItem);

    let (is_capturing, is_conflict) = DIALOG.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|guard| {
                guard.as_ref().map(|s| {
                    if (KEY_BTN_BASE..KEY_BTN_BASE + keybinds::COUNT as u16).contains(&id) {
                        let idx = (id - KEY_BTN_BASE) as usize;
                        (s.capturing == Some(idx), s.conflicts[idx])
                    } else {
                        (false, false)
                    }
                })
            })
            .unwrap_or((false, false))
    });

    theme::fill(dc, r, theme::BG);

    let accent = id == BTN_SAVE && !disabled;
    if accent {
        theme::pill_gradient(
            dc,
            r,
            if selected { 0xe04a81 } else { 0xff3d8b },
            if selected { 0xd77843 } else { 0xff9860 },
        );
    } else {
        let outline = if is_capturing {
            theme::TEAL
        } else if is_conflict {
            theme::ORANGE
        } else if focused {
            theme::TEAL
        } else if hot && !disabled {
            theme::PINK
        } else {
            theme::BORDER
        };
        let fill_color = if is_capturing {
            0x163138
        } else if is_conflict {
            if hot { 0x452a1e } else { 0x342119 }
        } else if selected {
            0x38234d
        } else if hot && !disabled {
            0x2c1c40
        } else {
            theme::CARD
        };
        theme::round(dc, r, fill_color, outline, 10);
    }

    let mut text_rect = r;
    text_rect.left += theme::px(5);
    text_rect.right -= theme::px(5);
    let text_color = if accent {
        0x1a0612
    } else if disabled {
        theme::MUTED
    } else if is_capturing {
        theme::TEAL
    } else if is_conflict {
        theme::ORANGE
    } else {
        theme::WHITE
    };
    let font_idx = if accent {
        0
    } else if (RESET_BTN_BASE..RESET_BTN_BASE + keybinds::COUNT as u16).contains(&id) {
        1
    } else {
        0
    };
    theme::label(
        dc,
        text_rect,
        &theme::caption(d.hwndItem),
        text_color,
        font_idx,
        DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
    );

    if focused {
        let f = RECT {
            left: r.left + theme::px(3),
            top: r.top + theme::px(3),
            right: r.right - theme::px(3),
            bottom: r.bottom - theme::px(3),
        };
        unsafe {
            DrawFocusRect(dc, &f);
        }
    }
    1
}

fn color_static(dc: HDC, child: HWND) -> LRESULT {
    let ctl_id = unsafe { GetDlgCtrlID(child) } as u16;
    let color = DIALOG.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|guard| {
                guard.as_ref().map(|s| {
                    if ctl_id == BANNER_ID {
                        if s.capturing.is_some() {
                            theme::TEAL
                        } else if s.banner_warn {
                            theme::ORANGE
                        } else {
                            theme::MUTED
                        }
                    } else if (NOTE_BASE..NOTE_BASE + keybinds::COUNT as u16).contains(&ctl_id) {
                        let idx = (ctl_id - NOTE_BASE) as usize;
                        if s.conflicts[idx] {
                            theme::ORANGE
                        } else {
                            theme::MUTED
                        }
                    } else {
                        theme::MUTED
                    }
                })
            })
            .unwrap_or(theme::MUTED)
    });
    unsafe {
        SetTextColor(dc, theme::rgb(color));
        SetBkColor(dc, theme::rgb(theme::BG));
        SetBkMode(dc, OPAQUE as i32);
    }
    theme::bg_brush() as LRESULT
}

unsafe extern "system" fn dlg_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_DRAWITEM => draw_button(lp),
        WM_CTLCOLORSTATIC => color_static(wp as HDC, lp as HWND),
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                paint_dialog(hwnd, dc);
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_PRINTCLIENT => {
            paint_dialog(hwnd, wp as HDC);
            0
        }
        WM_COMMAND => {
            // Drop the DIALOG borrow before showing a modal MessageBoxW, whose nested
            // message loop dispatches WM_DRAWITEM and WM_CTLCOLORSTATIC on this thread.
            let modal_warn = DIALOG.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(s) = guard.as_mut()
                {
                    s.handle_command(wp as u16, (wp >> 16) as u16)
                } else {
                    None
                }
            });
            if let Some(msg) = modal_warn {
                unsafe {
                    MessageBoxW(
                        hwnd,
                        w(&msg).as_ptr(),
                        w("VIctory | Launcher").as_ptr(),
                        MB_OK | MB_ICONWARNING,
                    );
                }
            }
            0
        }
        WM_CLOSE => {
            DIALOG.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(s) = guard.as_mut()
                {
                    s.capturing = None;
                    s.done = true;
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Opens the modal keybinding dialog owned by `owner`.
/// Returns `Ok(true)` if the player saved changes, or `Ok(false)` if canceled.
pub fn show(owner: HWND, lang: Lang, home: &Path, root: &Path) -> Result<bool> {
    let controls_path = config::controls_file(home);
    let keys = keybinds::load_from_file(&controls_path)?;

    unsafe {
        let h = GetModuleHandleW(null());
        let class_name = w("VictoryKeybindsDialog");
        let mut reg_err: Option<std::io::Error> = None;
        REGISTER_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(dlg_wndproc),
                hInstance: h,
                lpszClassName: class_name.as_ptr(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hIcon: LoadIconW(h, std::ptr::without_provenance(1)),
                hbrBackground: null_mut(),
                ..std::mem::zeroed()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                reg_err = Some(std::io::Error::last_os_error());
            }
        });
        if let Some(err) = reg_err {
            return Err(err.into());
        }

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let mut bounds = RECT {
            left: 0,
            top: 0,
            right: theme::px(DLG_WIDTH),
            bottom: theme::px(DLG_HEIGHT),
        };
        AdjustWindowRectEx(&mut bounds, style, 0, 0);
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;

        let mut owner_rect = RECT::default();
        GetWindowRect(owner, &mut owner_rect);
        let mut area = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0) == 0 {
            area.right = GetSystemMetrics(SM_CXSCREEN);
            area.bottom = GetSystemMetrics(SM_CYSCREEN);
        }
        let x = (owner_rect.left + (owner_rect.right - owner_rect.left - width) / 2)
            .clamp(area.left, (area.right - width).max(area.left));
        let y = (owner_rect.top + (owner_rect.bottom - owner_rect.top - height) / 2)
            .clamp(area.top, (area.bottom - height).max(area.top));

        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            class_name.as_ptr(),
            w(lang.t("VIctory | Teclas do teclado", "VIctory | Keyboard keys")).as_ptr(),
            style,
            x,
            y,
            width,
            height,
            owner,
            null_mut(),
            h,
            null(),
        );
        if hwnd.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }

        theme::dark_frame(hwnd);
        let state = DialogState::build(hwnd, lang, root.to_path_buf(), controls_path, keys);
        DIALOG.with(|cell| *cell.borrow_mut() = Some(state));

        EnableWindow(owner, 0);
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        let mut repost_quit: Option<i32> = None;

        loop {
            let done = DIALOG.with(|cell| cell.borrow().as_ref().is_none_or(|s| s.done));
            if done {
                break;
            }
            let rc = GetMessageW(&mut msg, null_mut(), 0, 0);
            if rc <= 0 {
                if rc == 0 {
                    repost_quit = Some(msg.wParam as i32);
                }
                break;
            }

            let consumed = DIALOG.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(s) = guard.as_mut() else {
                    return false;
                };
                if s.capturing.is_some() {
                    match msg.message {
                        WM_KEYDOWN | WM_SYSKEYDOWN => {
                            let is_repeat = (msg.lParam & (1 << 30)) != 0;
                            if !is_repeat {
                                s.swallow_keyup = Some(msg.wParam as u32);
                                s.handle_captured_key(msg.wParam as u32, msg.lParam);
                            }
                            true
                        }
                        WM_CHAR | WM_SYSCHAR => true,
                        WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                            s.cancel_capture(
                                Some(s.lang.t(
                                    "Botões do mouse não podem ser vinculados como tecla.",
                                    "Mouse buttons cannot be bound as a key.",
                                )),
                                true,
                            );
                            true
                        }
                        WM_LBUTTONDOWN if msg.hwnd == hwnd => {
                            s.cancel_capture(
                                Some(s.lang.t(
                                    "Captura cancelada. Botões do mouse não podem ser vinculados como tecla.",
                                    "Capture canceled. Mouse buttons cannot be bound as a key.",
                                )),
                                true,
                            );
                            true
                        }
                        _ => false,
                    }
                } else {
                    match msg.message {
                        WM_KEYUP | WM_SYSKEYUP if s.swallow_keyup == Some(msg.wParam as u32) => {
                            s.swallow_keyup = None;
                            true
                        }
                        WM_KEYDOWN if msg.wParam as u32 == VK_ESC => {
                            s.done = true;
                            true
                        }
                        _ => false,
                    }
                }
            });

            if !consumed && IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let saved = DIALOG.with(|cell| cell.borrow_mut().take().is_some_and(|s| s.saved));
        EnableWindow(owner, 1);
        DestroyWindow(hwnd);
        SetForegroundWindow(owner);
        if let Some(code) = repost_quit {
            PostQuitMessage(code);
        }
        Ok(saved)
    }
}
