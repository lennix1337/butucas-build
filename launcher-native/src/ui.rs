use crate::config::{self, Choice, OptionDef, Settings};
use crate::theme;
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
        Diagnostics::ToolHelp::*,
        LibraryLoader::GetModuleHandleW,
        Registry::*,
        Threading::{CREATE_NO_WINDOW, CreateMutexW},
    },
    UI::{Controls::*, WindowsAndMessaging::*},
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
const TAB: u16 = 200;
const FIELD: u16 = 1000;
// Win32 static-control left-aligned text is style zero.
const SS_LEFT: u32 = 0;
const TABS: [&str; 6] = [
    "Imagem",
    "Desempenho",
    "Controles",
    "Experimental",
    "Diagnóstico",
    "Pastas",
];
const LOG_LIMIT: u64 = 96 * 1024;
thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }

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

pub fn add_devices(defs: &mut [OptionDef]) {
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
                note: "Adaptador enumerado pelo Windows.".into(),
            });
        }
        if d.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0
            && !monitor.is_empty()
            && let Some(o) = defs.iter_mut().find(|o| o.id == "monitor")
        {
            o.values.push(Choice {
                key: monitor.clone(),
                label: monitor,
                note: "Monitor ativo.".into(),
            });
        }
    }
}

/// The machine's shared data folder: the one place the elevated recorder may write (see `config::measure_launch`).
fn common_data() -> PathBuf {
    std::env::var_os("ProgramData").map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from)
}
fn game_running() -> Result<bool> {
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
    root: PathBuf,
    home: PathBuf,
    defs: Vec<OptionDef>,
    settings: Settings,
    changed_controls: Vec<String>,
    dirty: bool,
    hwnd: HWND,
    tab: usize,
    permanent: Vec<HWND>,
    fields: Vec<(usize, HWND, HWND)>,
    other: Vec<HWND>,
    status: HWND,
    summary: HWND,
    note: HWND,
    child: Option<Child>,
    log_edit: HWND,
    log_path: PathBuf,
    log_bytes: Vec<u8>,
    finished: Option<Instant>,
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
        for (i, name) in [
            "Padrão\nSeries S · DLSS Performance",
            "Qualidade\nDLSS Quality · efeitos experimentais",
            "Desempenho\nGeração de quadros 2×",
            "Ultrawide\nSeries X · 3440 × 1440",
        ]
        .iter()
        .enumerate()
        {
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
        for (i, name) in TABS.iter().enumerate() {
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
            "Launcher clássico",
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            LEGACY,
            (906, 28, 170, 35),
        ));
        self.note = self.control("STATIC", "", SS_LEFT, 0, (312, 657, 630, 54));
        self.permanent.push(self.note);
        self.status = self.control(
            "STATIC",
            "Pronto. Configurações preservadas.",
            SS_LEFT,
            0,
            (22, 589, 244, 35),
        );
        self.permanent.push(self.status);
        self.permanent.push(self.control(
            "BUTTON",
            "Salvar",
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            SAVE,
            (956, 654, 120, 42),
        ));
        self.permanent.push(self.control(
            "BUTTON",
            "▶   JOGAR",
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
            "Warp: diagnóstico"
        } else if config::get(&self.settings, "fg") == "0" {
            "FG desligado"
        } else {
            v("fg")
        };
        text(
            self.summary,
            &format!(
                "{}  ·  {}\r\n{}  ·  {}\r\n{} FPS de base (limite)",
                v("console"),
                v("res"),
                v("dlss"),
                fg,
                v("cap")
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
                "Experimental: pode reduzir desempenho, alterar a imagem ou fechar o jogo."
            } else if tab == 2 {
                "As opções de controle são compartilhadas com o menu F1 do jogo."
            } else {
                "Selecione uma opção para ver sua descrição."
            },
        );
        if tab == 5 {
            for (i, (key, label)) in [
                ("VICTORY_GAME_DIR", "Jogo"),
                ("VICTORY_TITLE_DIR", "Compatibilidade"),
                ("VICTORY_DATA_DIR", "Dados / saves"),
                ("VICTORY_CACHE_DIR", "Cache"),
            ]
            .iter()
            .enumerate()
            {
                let y = 211 + i as i32 * 82;
                let value = config::local(&self.root, key)
                    .unwrap_or_else(|| "Padrão do Play-VIctory.cmd".into());
                self.other
                    .push(self.control("STATIC", label, SS_LEFT, 0, (312, y, 760, 20)));
                self.other
                    .push(self.control("STATIC", &value, SS_LEFT, 0, (312, y + 24, 760, 36)));
            }
            self.other.push(self.control(
                "BUTTON",
                "Editar local.cmd",
                WS_TABSTOP,
                EDIT_LOCAL,
                (312, 552, 215, 40),
            ));
            self.other.push(self.control(
                "BUTTON",
                "Abrir último log",
                WS_TABSTOP,
                OPEN_LOG,
                (540, 552, 215, 40),
            ));
            self.other
                .push(self.control("BUTTON", "Ajuda", WS_TABSTOP, HELP, (768, 552, 130, 40)));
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
            for c in &o.values {
                if o.id == "framewarp" && c.key == "qualify" && config::warp_runtime(&self.root).is_err() {
                    add(combo, "Qualificação (indisponível)");
                } else {
                    add(combo, &c.label);
                }
            }
            let selected = o
                .values
                .iter()
                .position(|c| c.key == config::get(&self.settings, &o.id))
                .unwrap_or(0);
            send(combo, CB_SETCURSEL, selected, 0);
            self.fields.push((i, label, combo));
        }
        if tab == 3 {
            let status = match config::warp_runtime(&self.root) {
                Ok(_) => "Frame Warp: arquivo local 310.7.0 confere. Suporte da GPU/driver será validado pelo NGX ao iniciar. Somente diagnóstico: imagem normal, sem Warp ou Reflex.".to_owned(),
                Err(e) => format!("Frame Warp indisponível: {e}"),
            };
            self.other.push(self.control("STATIC", &status, SS_LEFT, 0, (312, 340, 760, 64)));
            self.other.push(self.control("BUTTON", "Editar local.cmd (runtime local)", WS_TABSTOP, EDIT_LOCAL, (312, 415, 310, 40)));
        }
        if tab == 2 {
            self.other.push(self.control(
                "BUTTON",
                "Editar teclas (arquivo compartilhado)",
                WS_TABSTOP,
                EDIT_KEYS,
                (312, 345, 365, 40),
            ));
            self.other.push(self.control(
                "STATIC",
                "O menu F1 e o launcher clássico também permitem remapear teclas.",
                SS_LEFT,
                0,
                (312, 398, 760, 36),
            ));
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
        let Some(c) = o.values.get(n) else {
            return;
        };
        let id = o.id.clone();
        let key = c.key.clone();
        text(
            self.note,
            &format!("{} — {}", o.label, c.note.trim_start_matches(['!', '$'])),
        );
        if config::get(&self.settings, &id) == key {
            return;
        }
        if id == "framewarp" && key == "qualify" {
            if let Err(e) = config::warp_runtime(&self.root) {
                let previous = o.values.iter().position(|c| c.key == config::get(&self.settings, &id)).unwrap_or(0);
                send(combo, CB_SETCURSEL, previous, 0);
                message(self.hwnd, &format!("Frame Warp indisponível: {e}"));
                return;
            }
            message(self.hwnd, "Qualificação experimental: requer Series X, DLSS ativo, FG e Reflex desligados. A imagem continua normal; não há Warp no gameplay. Nenhuma opção gráfica será alterada automaticamente.");
        }
        config::set(&mut self.settings, &id, &key);
        self.dirty = true;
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
            }
            if key == "series-x" && is_1080 {
                config::set(&mut self.settings, "res", "1440");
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
        text(self.status, "Alterações não salvas.");
        self.refresh_summary();
    }
    fn save(&mut self) -> Result<()> {
        if self.probe {
            return Ok(());
        }
        if !self.dirty {
            return Ok(());
        }
        if !self.changed_controls.is_empty() && game_running()? {
            return Err("Feche o jogo antes de salvar controles; o menu F1 pode estar editando o mesmo arquivo.".into());
        }
        config::save_controls(
            &self.home,
            &self.settings,
            &self.defs,
            &self.changed_controls,
        )?;
        config::save(&self.home, &self.settings)?;
        self.changed_controls.clear();
        self.dirty = false;
        text(self.status, "Configurações salvas.");
        Ok(())
    }
    fn open(&self, program: &str, path: &Path) -> Result<()> {
        Command::new(program)
            .arg(path)
            .current_dir(&self.root)
            .spawn()?;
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
    fn play(&mut self) -> Result<()> {
        if self.probe {
            return Err("Modo de teste: nenhum jogo será iniciado.".into());
        }
        if self.child.is_some() || game_running()? {
            return Err("Já existe um jogo ou preload em execução.".into());
        }
        if Path::new("D:/VIctory-data/capture.lock").exists() {
            return Err("Há uma captura em andamento.".into());
        }
        if config::get(&self.settings, "engine") != "victory" {
            return Err("Use o launcher clássico para instalar ou iniciar Larp.".into());
        }
        config::validate(&self.root, &self.home, &self.settings)?;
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
            return Err("Selecione uma placa NVIDIA RTX.".into());
        }
        if config::get(&self.settings, "fg") != "0"
            && (!hags()
                || !(card.contains("RTX 40")
                    || card.contains("RTX 50")
                    || card.contains("RTX PRO 40")
                    || card.contains("RTX PRO 50")))
        {
            return Err("DLSS FG exige RTX compatível e agendamento de GPU por hardware.".into());
        }
        if matches!(config::get(&self.settings, "fg"), "3" | "4") && !card.contains("RTX 50") {
            return Err("DLSS 3×/4× exige RTX 50.".into());
        }
        let game = config::local(&self.root, "VICTORY_GAME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.root.join("game"));
        if !game.join("game_scarlett_master.exe").is_file() && !game.join("gta6.exe").is_file() {
            return Err("Pasta do jogo inválida. Verifique a aba Pastas.".into());
        }
        let runner = if config::warp_requested(&self.settings) {
            self.root.join("target/diag/victory.exe")
        } else { config::local(&self.root, "VICTORY_RUNNER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let p = self.root.join("victory-3d-rtx-pareto-residency.exe");
                if p.is_file() {
                    p
                } else {
                    self.root.join("target/release/victory.exe")
                }
            }) };
        if !runner.is_file() {
            return Err("Executável VIctory não encontrado.".into());
        }
        if config::warp_requested(&self.settings) {
            let check = Command::new(&runner)
                .arg("frame-warp-capability")
                .current_dir(&self.root)
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            if !check.status.success() || !String::from_utf8_lossy(&check.stdout).lines()
                .any(|line| line.trim() == "victory-frame-warp-qualification-v1") {
                return Err("O executável de diagnóstico não contém a integração Frame Warp desta versão.".into());
            }
        }
        let vars = config::vars(&self.root, &self.home, &self.settings)?;
        let presentmon = if config::get(&self.settings, "measure") == "1" {
            let found = config::presentmon(&self.root, &self.home);
            if found.is_empty() {
                return Err("PresentMon não encontrado. Coloque o PresentMon*.exe em C:\\Program Files\\PresentMon.".into());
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
        cmd.env_remove(config::WARP_RUNTIME).env_remove(config::WARP_DIR).env_remove(config::WARP_MARKER);
        cmd.args(["/d", "/s", "/c"])
            .raw_arg(config::play_command(&script, &self.settings))
            .current_dir(&self.root)
            .envs(vars)
            .env("VICTORY_LOG_FILE", &self.log_path)
            .env("VICTORY_LOG_WINDOW", "0")
            .creation_flags(CREATE_NO_WINDOW);
        if game_running()? {
            return Err("Outro jogo/preload foi iniciado.".into());
        }
        if !presentmon.is_empty() {
            // The elevated recorder waits for the game by itself.
            let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let (folder, args) = config::measure_launch(&self.root, &self.home, &common_data(), &presentmon, stamp);
            // Not waited for: the question of Windows must not freeze the launcher. A refusal leaves a
            // CANCELLED note in the folder (see `measure_launch`) and the game runs unmeasured. When PowerShell itself
            // cannot start, Play stops with that reason: the player asked for a measurement and can try again,
            // instead of playing a session that nobody recorded.
            Command::new("powershell.exe")
                .args(args)
                .current_dir(&self.root)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Medição NÃO iniciada: o PowerShell não abriu ({e}). O jogo não foi iniciado; desligue Medir para jogar sem gravar."))?;
            self.measure = Some((folder, String::new()));
            self.show_measure();
        }
        self.launch_time = Some(SystemTime::now());
        self.child = Some(cmd.spawn()?);
        if config::get(&self.settings, "log") == "1" {
            self.log_mode();
        } else if self.measure.is_some() {
            // The window stays to say how the recording went; the timer watches the recorder's notes and the game.
            unsafe {
                SetTimer(self.hwnd, 1, 500, None);
            }
        } else {
            // The child is not killed when its handle is dropped.
            unsafe {
                DestroyWindow(self.hwnd);
            }
        }
        Ok(())
    }
    fn log_mode(&mut self) {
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
        text(self.hwnd, "VIctory | Log da partida");
        self.log_edit = self.control(
            "EDIT",
            "Iniciando VIctory...",
            WS_TABSTOP
                | WS_VSCROLL
                | ES_MULTILINE as u32
                | ES_AUTOVSCROLL as u32
                | ES_READONLY as u32,
            0,
            (24, 82, 1052, 618),
        );
        send(self.log_edit, EM_SETLIMITTEXT, LOG_LIMIT as usize * 2, 0);
        unsafe {
            SetTimer(self.hwnd, 1, 500, None);
        }
    }
    /// Tells the player how the recording stands (what the recorder wrote, or why Windows refused it).
    fn show_measure(&mut self) {
        let Some((folder, shown)) = self.measure.as_mut() else { return };
        let message = config::measure_message(&config::measure_state(folder), folder);
        if *shown != message {
            text(self.status, &message);
            *shown = message;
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
                    content.insert_str(0, "[Últimos 96 KiB]\r\n");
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
            self.finished = Some(Instant::now());
            text(
                self.hwnd,
                &format!("VIctory | Partida encerrada ({status})"),
            );
        }
        // A recording still waiting for Windows' answer or closing its files keeps the window (and its answer) up for a little longer.
        let closing = self.measure.as_ref().is_some_and(|(f, _)| matches!(config::measure_state(f), config::MeasureState::Asking | config::MeasureState::Running(_)));
        let grace = if closing { 30 } else { 3 };
        // A refusal stays on the screen until the player closes the window: it is the only place that says why
        // nothing was recorded.
        let refused = self.measure.as_ref().is_some_and(|(f, _)| matches!(config::measure_state(f), config::MeasureState::Refused(_)));
        if !refused && self.finished.is_some_and(|t| t.elapsed().as_secs() >= grace) {
            unsafe {
                DestroyWindow(self.hwnd);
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
            self.dirty = true;
            self.page(self.tab);
            self.refresh_summary();
            text(self.status, "Preset selecionado. Revise antes de jogar.");
            return Ok(());
        }
        if code != BN_CLICKED as u16 {
            return Ok(());
        }
        if (TAB..TAB + TABS.len() as u16).contains(&id) {
            self.page((id - TAB) as usize);
            return Ok(());
        }
        if self.probe && id != SAVE {
            return Ok(());
        }
        match id {
            PLAY => self.play(),
            LEGACY => self.legacy(),
            SAVE => self.save(),
            HELP => self.open("notepad.exe", &self.root.join("AJUDA.md")),
            EDIT_LOCAL => self.open("notepad.exe", &self.root.join("local.cmd")),
            EDIT_KEYS => self.open(
                "notepad.exe",
                &std::env::var_os("VICTORY_CONTROLS_FILE")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.home.join("controls.txt")),
            ),
            OPEN_LOG => self.open("notepad.exe", &self.log_path),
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
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(mutex);
            return Err("O launcher nativo já está aberto.".into());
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
            root,
            home,
            defs,
            settings,
            changed_controls: Vec::new(),
            dirty: false,
            hwnd,
            tab: 0,
            permanent: Vec::new(),
            fields: Vec::new(),
            other: Vec::new(),
            status: null_mut(),
            summary: null_mut(),
            note: null_mut(),
            child: None,
            log_edit: null_mut(),
            log_path,
            log_bytes: Vec::new(),
            finished: None,
            measure: None,
            launch_time: None,
            probe,
        };
        s.build();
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
