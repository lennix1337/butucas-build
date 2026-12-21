//! Event-driven native GDI theme; no render thread or animation timer.
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    UI::{
        Controls::*,
        HiDpi::*,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub const WIDTH: i32 = 1100;
pub const HEIGHT: i32 = 724;
pub const SIDE: i32 = 288;
pub const PRESET: u32 = 300;
pub const TAB: u32 = 200;
pub const PLAY: u32 = 100;
pub const UPDATE_APPLY: u32 = 114;
pub const STATUS_OK_BASE: i32 = 600;
pub const STATUS_WARN_BASE: i32 = 620;
pub const LOG_STATUS: i32 = 640;
pub(crate) const BG: u32 = 0x0a0714;
const SIDEBG: u32 = 0x100b1d;
pub(crate) const CARD: u32 = 0x1b1432;
pub(crate) const BORDER: u32 = 0x392a56;
pub(crate) const WHITE: u32 = 0xf6f1fa;
pub(crate) const MUTED: u32 = 0xaba2bd;
pub(crate) const PINK: u32 = 0xff5a9a;
pub(crate) const TEAL: u32 = 0x55e7d1;
const GREEN: u32 = 0x5feab4;
pub(crate) const ORANGE: u32 = 0xff9d64;
pub(crate) const fn rgb(c: u32) -> COLORREF {
    ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff)
}
fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
thread_local! {
    static SCALE: Cell<f64> = const { Cell::new(1.0) };
    static PAGE: Cell<usize> = const { Cell::new(0) };
    static LOG: Cell<bool> = const { Cell::new(false) };
    static CRASH: Cell<Option<Option<i32>>> = const { Cell::new(None) };
    static ACTIVE_PRESET: Cell<Option<usize>> = const { Cell::new(None) };
    static STYLE: RefCell<Option<Style>> = const { RefCell::new(None) };
}
struct Style {
    fonts: [HFONT; 5],
    bg: HBRUSH,
    side: HBRUSH,
    edit: HBRUSH,
}
impl Drop for Style {
    fn drop(&mut self) {
        unsafe {
            for f in self.fonts {
                DeleteObject(f);
            }
            for b in [self.bg, self.side, self.edit] {
                DeleteObject(b);
            }
        }
    }
}
pub fn px(n: i32) -> i32 {
    SCALE.with(|s| (f64::from(n) * s.get()).round() as i32)
}
pub(crate) fn rect(x: i32, y: i32, width: i32, height: i32) -> RECT {
    RECT {
        left: px(x),
        top: px(y),
        right: px(x + width),
        bottom: px(y + height),
    }
}
pub fn init() -> RECT {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        let mut area = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0) == 0 {
            area.right = GetSystemMetrics(SM_CXSCREEN);
            area.bottom = GetSystemMetrics(SM_CYSCREEN);
        }
        let dpi = f64::from(GetDpiForSystem().max(96)) / 96.0;
        let sw = area.right - area.left;
        let sh = area.bottom - area.top;
        let scale = dpi
            .min(f64::from(sw - 32) / f64::from(WIDTH))
            .min(f64::from(sh - 52) / f64::from(HEIGHT))
            .max(0.55);
        SCALE.with(|s| s.set(scale));
        let font = |size, weight, name: &str| {
            CreateFontW(
                -px(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                DEFAULT_PITCH as u32,
                w(name).as_ptr(),
            )
        };
        STYLE.with(|s| {
            *s.borrow_mut() = Some(Style {
                fonts: [
                    font(14, 400, "Segoe UI"),
                    font(12, 400, "Segoe UI"),
                    font(17, 600, "Segoe UI"),
                    font(29, 700, "Bahnschrift"),
                    font(13, 400, "Consolas"),
                ],
                bg: CreateSolidBrush(rgb(BG)),
                side: CreateSolidBrush(rgb(SIDEBG)),
                edit: CreateSolidBrush(rgb(CARD)),
            })
        });
        PAGE.with(|p| p.set(0));
        LOG.with(|p| p.set(false));
        CRASH.with(|c| c.set(None));
        area
    }
}
pub fn font(index: usize) -> HFONT {
    STYLE.with(|s| {
        s.borrow()
            .as_ref()
            .map(|s| s.fonts[index])
            .unwrap_or(null_mut())
    })
}
pub(crate) fn bg_brush() -> HBRUSH {
    STYLE.with(|s| s.borrow().as_ref().map(|s| s.bg).unwrap_or(null_mut()))
}
pub fn release() {
    STYLE.with(|s| {
        s.borrow_mut().take();
    });
}
pub fn dark_frame(hwnd: HWND) {
    let dark: i32 = 1;
    let bg = rgb(BG);
    let fg = rgb(WHITE);
    unsafe {
        for (attr, value) in [
            (20, (&dark as *const i32).cast()),
            (35, (&bg as *const u32).cast()),
            (36, (&fg as *const u32).cast()),
        ] {
            DwmSetWindowAttribute(hwnd, attr, value, 4);
        }
    }
}
pub fn set_page(hwnd: HWND, p: usize) {
    PAGE.with(|v| v.set(p));
    unsafe {
        for i in 0..6 {
            let h = GetDlgItem(hwnd, (TAB + i) as i32);
            if !h.is_null() {
                InvalidateRect(h, null(), 0);
            }
        }
        let r = rect(SIDE, 0, WIDTH - SIDE, HEIGHT);
        InvalidateRect(hwnd, &r, 0);
    }
}
pub fn set_preset(hwnd: HWND, p: Option<usize>) {
    ACTIVE_PRESET.with(|v| v.set(p));
    unsafe {
        for i in 0..4 {
            let h = GetDlgItem(hwnd, (PRESET + i) as i32);
            if !h.is_null() {
                InvalidateRect(h, null(), 0);
            }
        }
    }
}
pub fn log_mode(hwnd: HWND) {
    LOG.with(|l| l.set(true));
    CRASH.with(|c| c.set(None));
    unsafe {
        InvalidateRect(hwnd, null(), 0);
    }
}
pub fn crash_mode(hwnd: HWND, exit_code: Option<i32>) {
    LOG.with(|l| l.set(true));
    CRASH.with(|c| c.set(Some(exit_code)));
    unsafe {
        InvalidateRect(hwnd, null(), 0);
    }
}
pub fn control_style(hwnd: HWND, class: &str, id: u16) {
    unsafe {
        let f = font(if class == "EDIT" {
            4
        } else if class == "STATIC" {
            1
        } else {
            0
        });
        SendMessageW(hwnd, WM_SETFONT, f as usize, 1);
        if class == "COMBOBOX" {
            SendMessageW(hwnd, CB_SETITEMHEIGHT, usize::MAX, px(27) as isize);
            SendMessageW(hwnd, CB_SETITEMHEIGHT, 0, px(31) as isize);
            SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_CLIENTEDGE as isize),
            );
            SetWindowLongPtrW(
                hwnd,
                GWL_STYLE,
                GetWindowLongPtrW(hwnd, GWL_STYLE) & !(WS_BORDER as isize),
            );
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            SetWindowSubclass(hwnd, Some(combo_proc), 2, 0);
        }
        if class == "BUTTON" {
            SetWindowSubclass(hwnd, Some(hover_proc), 1, id as usize);
        }
    }
}
// Keep the native combo's selection, accessibility and drop-down behavior;
// paint only its closed face to avoid legacy white arrows on the dark UI.
unsafe extern "system" fn combo_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                combo_face(hwnd, dc);
                EndPaint(hwnd, &ps);
                return 0;
            }
            WM_PRINTCLIENT | WM_PRINT => {
                combo_face(hwnd, wp as HDC);
                return 0;
            }
            WM_ERASEBKGND => return 1,
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(combo_proc), id);
            }
            _ => {}
        }
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if matches!(
            msg,
            WM_SETFOCUS
                | WM_KILLFOCUS
                | CB_SETCURSEL
                | CB_SHOWDROPDOWN
                | WM_KEYDOWN
                | WM_MOUSEWHEEL
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_ENABLE
        ) {
            InvalidateRect(hwnd, null(), 0);
        }
        result
    }
}
fn combo_face(hwnd: HWND, dc: HDC) {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
    }
    fill(dc, r, BG);
    let focus = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == hwnd };
    round(dc, r, CARD, if focus { TEAL } else { BORDER }, 9);
    let mut t = r;
    t.left += px(12);
    t.right -= px(32);
    label(
        dc,
        t,
        &caption(hwnd),
        WHITE,
        0,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    let x = r.right - px(16);
    let y = (r.top + r.bottom) / 2;
    unsafe {
        let p = CreatePen(
            PS_SOLID,
            px(2).max(1),
            rgb(if focus { TEAL } else { MUTED }),
        );
        let old = SelectObject(dc, p);
        MoveToEx(dc, x - px(4), y - px(2), null_mut());
        LineTo(dc, x, y + px(2));
        LineTo(dc, x + px(5), y - px(3));
        SelectObject(dc, old);
        DeleteObject(p);
    }
}
unsafe extern "system" fn hover_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // Native button behavior, including keyboard focus and accessibility,
    // stays intact. Only request repaint when the cursor enters/leaves.
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                    TME_LEAVE, TME_QUERY, TRACKMOUSEEVENT, TrackMouseEvent,
                };
                let mut ev = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_QUERY,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut ev);
                if ev.dwFlags & TME_LEAVE == 0 {
                    ev.dwFlags = TME_LEAVE;
                    ev.hwndTrack = hwnd;
                    TrackMouseEvent(&mut ev);
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            WM_MOUSELEAVE => {
                InvalidateRect(hwnd, null(), 0);
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(hover_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
pub(crate) fn hovered(hwnd: HWND) -> bool {
    unsafe {
        let mut p = POINT::default();
        let mut r = RECT::default();
        GetCursorPos(&mut p) != 0 && GetWindowRect(hwnd, &mut r) != 0 && PtInRect(&r, p) != 0
    }
}
pub(crate) fn fill(dc: HDC, r: RECT, color: u32) {
    unsafe {
        let b = CreateSolidBrush(rgb(color));
        FillRect(dc, &r, b);
        DeleteObject(b);
    }
}
pub(crate) fn round(dc: HDC, r: RECT, color: u32, stroke: u32, radius: i32) {
    unsafe {
        let b = CreateSolidBrush(rgb(color));
        let p = CreatePen(PS_SOLID, px(1).max(1), rgb(stroke));
        let ob = SelectObject(dc, b);
        let op = SelectObject(dc, p);
        RoundRect(dc, r.left, r.top, r.right, r.bottom, px(radius), px(radius));
        SelectObject(dc, op);
        SelectObject(dc, ob);
        DeleteObject(p);
        DeleteObject(b);
    }
}
fn gradient(dc: HDC, r: RECT, a: u32, b: u32, vertical: bool) {
    let v = |x, y, c: u32| TRIVERTEX {
        x,
        y,
        Red: (((c >> 16) & 255) << 8) as u16,
        Green: (((c >> 8) & 255) << 8) as u16,
        Blue: ((c & 255) << 8) as u16,
        Alpha: 0,
    };
    let verts = [v(r.left, r.top, a), v(r.right, r.bottom, b)];
    let mesh = GRADIENT_RECT {
        UpperLeft: 0,
        LowerRight: 1,
    };
    unsafe {
        GradientFill(
            dc,
            verts.as_ptr(),
            2,
            (&mesh as *const GRADIENT_RECT).cast(),
            1,
            if vertical {
                GRADIENT_FILL_RECT_V
            } else {
                GRADIENT_FILL_RECT_H
            },
        );
    }
}
pub(crate) fn pill_gradient(dc: HDC, r: RECT, a: u32, b: u32) {
    unsafe {
        let saved = SaveDC(dc);
        let region = CreateRoundRectRgn(r.left, r.top, r.right, r.bottom, px(12), px(12));
        SelectClipRgn(dc, region);
        gradient(dc, r, a, b, false);
        RestoreDC(dc, saved);
        DeleteObject(region);
    }
}
pub(crate) fn label(dc: HDC, r: RECT, s: &str, color: u32, f: usize, flags: u32) {
    let mut r = r;
    let words = w(s);
    unsafe {
        let old = SelectObject(dc, font(f));
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(color));
        DrawTextW(dc, words.as_ptr(), -1, &mut r, flags | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}
fn poly(dc: HDC, points: &[(i32, i32)], color: u32) {
    let points: Vec<_> = points
        .iter()
        .map(|&(x, y)| POINT { x: px(x), y: px(y) })
        .collect();
    unsafe {
        let b = CreateSolidBrush(rgb(color));
        let ob = SelectObject(dc, b);
        let op = SelectObject(dc, GetStockObject(NULL_PEN));
        Polygon(dc, points.as_ptr(), points.len() as i32);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        DeleteObject(b);
    }
}
fn disk(dc: HDC, r: RECT, color: u32) {
    unsafe {
        let b = CreateSolidBrush(rgb(color));
        let ob = SelectObject(dc, b);
        let op = SelectObject(dc, GetStockObject(NULL_PEN));
        Ellipse(dc, r.left, r.top, r.right, r.bottom);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        DeleteObject(b);
    }
}
fn hero(dc: HDC) {
    gradient(dc, rect(0, 0, SIDE, 88), 0x281148, 0x8a2869, true);
    gradient(dc, rect(0, 88, SIDE, 64), 0x8a2869, 0xfd9163, true);
    disk(dc, rect(150, 34, 88, 88), 0xffb58b);
    for (i, (x, y, width)) in [
        (0, 119, 28),
        (32, 98, 23),
        (58, 115, 22),
        (84, 85, 26),
        (114, 108, 22),
        (138, 93, 30),
        (173, 105, 22),
        (198, 75, 29),
        (231, 92, 28),
        (263, 111, 25),
    ]
    .into_iter()
    .enumerate()
    {
        fill(dc, rect(x, y, width, 152 - y), 0x24113e);
        for row in (y + 8..148).step_by(9) {
            if (row + i as i32) % 3 != 0 {
                fill(dc, rect(x + 5, row, 3, 3), 0xe281a6);
            }
        }
    }
    gradient(dc, rect(0, 152, SIDE, 31), 0x174052, SIDEBG, true);
    for (x, y, ww) in [
        (160, 155, 68),
        (170, 161, 48),
        (184, 167, 20),
        (40, 157, 35),
    ] {
        fill(dc, rect(x, y, ww, 1), 0xdd8197);
    }
    poly(dc, &[(11, 183), (18, 183), (28, 110), (24, 100)], 0x100a20);
    poly(
        dc,
        &[
            (25, 106),
            (0, 87),
            (0, 93),
            (11, 103),
            (25, 108),
            (44, 78),
            (58, 78),
            (46, 72),
            (31, 84),
            (25, 106),
            (64, 99),
            (76, 113),
            (58, 105),
            (25, 109),
            (4, 123),
            (0, 135),
            (13, 123),
            (25, 109),
        ],
        0x100a20,
    );
    label(
        dc,
        rect(22, 184, 250, 37),
        "BUTUCA'S BUILD",
        WHITE,
        3,
        DT_SINGLELINE | DT_VCENTER,
    );
    label(
        dc,
        rect(23, 221, 242, 20),
        "VICTORY  /  NATIVE EDITION",
        PINK,
        1,
        DT_SINGLELINE,
    );
}
pub fn paint(hwnd: HWND, dc: HDC) {
    let lang = crate::i18n::current();
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
    }
    fill(dc, r, BG);
    if LOG.with(Cell::get) {
        if let Some(code) = CRASH.with(Cell::get) {
            let title = match (code, lang) {
                (Some(c), crate::i18n::Lang::Pt) => format!("O jogo fechou com erro (código {c})"),
                (Some(c), crate::i18n::Lang::En) => format!("The game closed with an error (code {c})"),
                (None, _) => lang
                    .t("O jogo fechou com erro", "The game closed with an error")
                    .to_owned(),
            };
            label(
                dc,
                rect(24, 18, 1052, 30),
                &title,
                ORANGE,
                2,
                DT_SINGLELINE | DT_VCENTER,
            );
            label(
                dc,
                rect(25, 48, 1052, 24),
                lang.t(
                    "O launcher permaneceu aberto para você revisar o log e copiar o diagnóstico.",
                    "The launcher stayed open so you can review the log and copy the diagnostic.",
                ),
                MUTED,
                1,
                DT_SINGLELINE,
            );
        } else {
            label(
                dc,
                rect(24, 18, 1052, 30),
                lang.t("Log da partida", "Session log"),
                WHITE,
                2,
                DT_SINGLELINE | DT_VCENTER,
            );
            label(
                dc,
                rect(25, 48, 1052, 24),
                lang.t(
                    "Registro em tempo real  ·  O log completo é preservado em arquivo",
                    "Live output  ·  The full log is saved to disk",
                ),
                MUTED,
                1,
                DT_SINGLELINE,
            );
        }
        return;
    }
    fill(dc, rect(0, 0, SIDE, HEIGHT), SIDEBG);
    fill(dc, rect(SIDE - 1, 0, 1, HEIGHT), BORDER);
    hero(dc);
    label(
        dc,
        rect(22, 260, 244, 22),
        "PRESETS",
        MUTED,
        1,
        DT_SINGLELINE,
    );
    label(
        dc,
        rect(22, 502, 244, 20),
        lang.t("SEU PERFIL", "YOUR PROFILE"),
        MUTED,
        1,
        DT_SINGLELINE,
    );
    fill(dc, rect(22, 492, 244, 1), BORDER);
    label(
        dc,
        rect(312, 23, 240, 32),
        lang.t("Configurações", "Settings"),
        WHITE,
        3,
        DT_SINGLELINE,
    );
    label(
        dc,
        rect(312, 59, 240, 19),
        lang.t(
            "Personalize sua experiência antes de jogar.",
            "Customize your experience before playing.",
        ),
        MUTED,
        1,
        DT_SINGLELINE,
    );
    fill(dc, rect(312, 130, 764, 1), BORDER);
    let page = PAGE.with(Cell::get);
    let (title, subtitle) = [
        (
            lang.t("Imagem", "Picture"),
            lang.t(
                "Console, resolução, reconstrução e apresentação.",
                "Console, resolution, upscaling, and presentation.",
            ),
        ),
        (
            lang.t("Desempenho", "Performance"),
            lang.t(
                "Controle o ritmo, a geração de quadros e a distância de desenho.",
                "Control pacing, frame generation, and draw distance.",
            ),
        ),
        (
            lang.t("Controles", "Controls"),
            lang.t(
                "Configurações compartilhadas com o menu F1 dentro do jogo.",
                "Settings shared with the in-game F1 menu.",
            ),
        ),
        (
            lang.t("Experimental", "Experimental"),
            lang.t(
                "Recursos em validação: podem afetar estabilidade, desempenho ou imagem.",
                "Features under validation: may affect stability, performance, or visuals.",
            ),
        ),
        (
            lang.t("Diagnóstico", "Diagnostics"),
            lang.t(
                "Indicadores e registro da execução. Não alteram a qualidade visual.",
                "Indicators and run logging. Do not change visual quality.",
            ),
        ),
        (
            lang.t("Pastas", "Folders"),
            lang.t(
                "Caminhos em uso. Os dados do jogo permanecem fora do launcher.",
                "Paths in use. Game data stays outside the launcher.",
            ),
        ),
    ][page];
    label(dc, rect(312, 145, 760, 26), title, WHITE, 2, DT_SINGLELINE);
    label(
        dc,
        rect(312, 173, 760, 20),
        subtitle,
        if page == 3 { ORANGE } else { MUTED },
        1,
        DT_SINGLELINE,
    );
    fill(dc, rect(312, 643, 764, 1), BORDER);
}
pub fn color_control(parent: HWND, dc: HDC, child: HWND, msg: u32) -> LRESULT {
    let mut r = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        GetWindowRect(child, &mut r);
        ClientToScreen(parent, &mut origin);
        let ctl_id = GetDlgCtrlID(child);
        let static_color = if (STATUS_OK_BASE..STATUS_OK_BASE + 16).contains(&ctl_id) {
            GREEN
        } else if (STATUS_WARN_BASE..STATUS_WARN_BASE + 16).contains(&ctl_id)
            || (ctl_id == LOG_STATUS && CRASH.with(Cell::get).is_some())
        {
            ORANGE
        } else {
            MUTED
        };
        SetTextColor(
            dc,
            rgb(if msg == WM_CTLCOLORSTATIC {
                static_color
            } else {
                WHITE
            }),
        );
        let side = r.left - origin.x < px(SIDE) && !LOG.with(Cell::get);
        let edit = msg == WM_CTLCOLOREDIT
            || msg == WM_CTLCOLORLISTBOX
            || (LOG.with(Cell::get) && ctl_id != LOG_STATUS);
        SetBkColor(
            dc,
            rgb(if edit {
                CARD
            } else if side {
                SIDEBG
            } else {
                BG
            }),
        );
        SetBkMode(
            dc,
            if edit {
                OPAQUE as i32
            } else {
                TRANSPARENT as i32
            },
        );
        STYLE.with(|s| {
            s.borrow()
                .as_ref()
                .map(|s| {
                    if edit {
                        s.edit
                    } else if side {
                        s.side
                    } else {
                        s.bg
                    }
                })
                .unwrap_or(null_mut())
        }) as LRESULT
    }
}
pub fn measure(l: LPARAM) -> LRESULT {
    if l == 0 {
        return 0;
    }
    let d = unsafe { &mut *(l as *mut MEASUREITEMSTRUCT) };
    if d.CtlType == ODT_COMBOBOX {
        d.itemHeight = px(31) as u32;
        1
    } else {
        0
    }
}
pub(crate) fn caption(hwnd: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(hwnd);
        let mut b = vec![0u16; (n + 1) as usize];
        let count = GetWindowTextW(hwnd, b.as_mut_ptr(), n + 1);
        String::from_utf16_lossy(&b[..count.max(0) as usize])
    }
}
pub fn draw(l: LPARAM) -> LRESULT {
    if l == 0 {
        return 0;
    }
    let d = unsafe { &*(l as *const DRAWITEMSTRUCT) };
    let dc = d.hDC;
    let r = d.rcItem;
    let id = d.CtlID;
    let focused = d.itemState & ODS_FOCUS != 0;
    let selected = d.itemState & ODS_SELECTED != 0;
    if d.CtlType == ODT_COMBOBOX {
        let edit = d.itemState & ODS_COMBOBOXEDIT != 0;
        let bg = if selected && !edit { 0x422451 } else { CARD };
        fill(dc, r, bg);
        let mut t = r;
        t.left += px(12);
        t.right -= px(8);
        if d.itemID != u32::MAX {
            let n = unsafe { SendMessageW(d.hwndItem, CB_GETLBTEXTLEN, d.itemID as usize, 0) };
            if (0..2048).contains(&n) {
                let mut buf = vec![0u16; n as usize + 1];
                let got = unsafe {
                    SendMessageW(
                        d.hwndItem,
                        CB_GETLBTEXT,
                        d.itemID as usize,
                        buf.as_mut_ptr() as isize,
                    )
                };
                if got >= 0 {
                    label(
                        dc,
                        t,
                        &String::from_utf16_lossy(&buf[..got as usize]),
                        WHITE,
                        0,
                        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                }
            }
        }
        if focused && edit {
            unsafe {
                DrawFocusRect(dc, &r);
            }
        }
        return 1;
    }
    if d.CtlType != ODT_BUTTON {
        return 0;
    }
    let tab = (TAB..TAB + 6).contains(&id);
    let preset = (PRESET..PRESET + 4).contains(&id);
    let active = if tab {
        PAGE.with(Cell::get) == (id - TAB) as usize
    } else if preset {
        ACTIVE_PRESET.with(Cell::get) == Some((id - PRESET) as usize)
    } else {
        false
    };
    let hot = hovered(d.hwndItem);
    let disabled = d.itemState & ODS_DISABLED != 0;
    let accent = id == PLAY && !disabled;
    let update_card = id == UPDATE_APPLY;
    let bg = if preset || id == PLAY { SIDEBG } else { BG };
    fill(dc, r, bg);
    let outline = if focused {
        TEAL
    } else if update_card {
        if hot { TEAL } else { PINK }
    } else if hot || active {
        PINK
    } else {
        BORDER
    };
    if accent {
        pill_gradient(
            dc,
            r,
            if selected { 0xe04a81 } else { 0xff3d8b },
            if selected { 0xd77843 } else { 0xff9860 },
        );
    } else if update_card {
        round(
            dc,
            r,
            if selected {
                0x3f1e4c
            } else if hot {
                0x301b47
            } else {
                0x241538
            },
            outline,
            12,
        );
    } else {
        round(
            dc,
            r,
            if selected {
                0x38234d
            } else if active {
                0x42234c
            } else if hot {
                0x2c1c40
            } else {
                CARD
            },
            outline,
            12,
        );
    }
    let s = caption(d.hwndItem);
    if preset || update_card {
        let (title, desc) = s.split_once('\n').unwrap_or((&s, ""));
        let a = RECT {
            left: r.left + px(13),
            top: r.top + px(7),
            right: r.right - px(10),
            bottom: r.top + px(if update_card { 30 } else { 28 }),
        };
        let b = RECT {
            left: a.left,
            top: r.top + px(if update_card { 32 } else { 29 }),
            right: a.right,
            bottom: r.bottom - px(if update_card { 6 } else { 4 }),
        };
        label(
            dc,
            a,
            title,
            if update_card { TEAL } else { WHITE },
            0,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        label(
            dc,
            b,
            desc,
            if update_card { WHITE } else { MUTED },
            1,
            DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    } else {
        let mut a = r;
        a.left += px(6);
        a.right -= px(6);
        label(
            dc,
            a,
            &s,
            if accent {
                0x1a0612
            } else if disabled {
                MUTED
            } else if active {
                PINK
            } else {
                WHITE
            },
            if accent { 2 } else { 0 },
            DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }
    if focused {
        let f = RECT {
            left: r.left + px(3),
            top: r.top + px(3),
            right: r.right - px(3),
            bottom: r.bottom - px(3),
        };
        unsafe {
            DrawFocusRect(dc, &f);
        }
    }
    1
}
