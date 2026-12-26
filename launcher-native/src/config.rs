use victory_policy::gpu::{self, Arch, Unlock};
use crate::i18n::{self, Lang};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs, io,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub type Settings = BTreeMap<String, serde_json::Value>;
pub type Vars = BTreeMap<String, String>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug)]
pub struct Choice {
    pub key: String,
    pub label: String,
    pub note: String,
}
#[derive(Clone, Debug)]
pub struct OptionDef {
    pub id: String,
    pub tab: usize,
    pub label: String,
    pub first: Option<String>,
    pub values: Vec<Choice>,
}
#[derive(Clone, Debug, Deserialize)]
struct RawChoice {
    key: String,
    label: String,
    label_en: String,
    note: String,
    note_en: String,
}
#[derive(Clone, Debug, Deserialize)]
struct RawOptionDef {
    id: String,
    tab: usize,
    label: String,
    label_en: String,
    first: Option<String>,
    values: Vec<RawChoice>,
}
impl OptionDef {
    pub fn default(&self) -> &str {
        self.first.as_deref().unwrap_or(&self.values[0].key)
    }
}
fn raw_schema() -> Result<Vec<RawOptionDef>> {
    Ok(serde_json::from_str(
        include_str!("../options.json").trim_start_matches('\u{feff}'),
    )?)
}
pub fn schema_for(lang: Lang) -> Result<Vec<OptionDef>> {
    Ok(raw_schema()?
        .into_iter()
        .map(|o| OptionDef {
            id: o.id,
            tab: o.tab,
            label: match lang {
                Lang::Pt => o.label,
                Lang::En => o.label_en,
            },
            first: o.first,
            values: o
                .values
                .into_iter()
                .map(|c| Choice {
                    key: c.key,
                    label: match lang {
                        Lang::Pt => c.label,
                        Lang::En => c.label_en,
                    },
                    note: match lang {
                        Lang::Pt => c.note,
                        Lang::En => c.note_en,
                    },
                })
                .collect(),
        })
        .collect())
}
pub fn schema() -> Result<Vec<OptionDef>> {
    schema_for(i18n::current())
}
pub fn get<'a>(s: &'a Settings, k: &str) -> &'a str {
    s.get(k).and_then(serde_json::Value::as_str).unwrap_or("")
}
pub fn set(s: &mut Settings, k: &str, v: &str) {
    s.insert(k.into(), v.into());
}
pub fn home() -> Result<PathBuf> {
    let lang = i18n::current();
    Ok(PathBuf::from(
        env::var_os("LOCALAPPDATA")
            .ok_or(lang.t("LOCALAPPDATA ausente", "LOCALAPPDATA is missing"))?,
    )
    .join("victory"))
}
pub fn root() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    for p in exe
        .ancestors()
        .skip(1)
        .chain(env::current_dir()?.ancestors())
    {
        if p.join("Play-VIctory.cmd").is_file()
            && p.join("apps/victory/play-defaults.txt").is_file()
        {
            return Ok(p.to_path_buf());
        }
    }
    Err(i18n::current()
        .t(
            "Pasta do VIctory não encontrada.",
            "VIctory folder not found.",
        )
        .into())
}
pub fn local_env_override(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}
fn is_rem_comment(line: &str) -> bool {
    line.trim_start()
        .trim_start_matches('@')
        .to_ascii_lowercase()
        .starts_with("rem ")
}
pub fn local_raw(root: &Path, name: &str) -> Option<String> {
    let file = fs::read_to_string(root.join("local.cmd")).ok()?;
    let prefix = format!("set \"{name}=");
    file.lines()
        .filter(|l| !is_rem_comment(l))
        .find_map(|l| {
            let p = l.to_ascii_lowercase().find(&prefix.to_ascii_lowercase())?;
            let value = l[p + prefix.len()..].split('"').next()?;
            (!value.is_empty()).then(|| value.to_owned())
        })
}
pub fn local(root: &Path, name: &str) -> Option<String> {
    local_env_override(name).or_else(|| local_raw(root, name))
}
fn is_local_setting_line(line: &str, name: &str) -> bool {
    if is_rem_comment(line) {
        return false;
    }
    let prefix = format!("set \"{name}=").to_ascii_lowercase();
    line.to_ascii_lowercase().contains(&prefix)
}
pub fn clear_local(root: &Path, name: &str) -> Result<()> {
    let path = root.join("local.cmd");
    if !path.is_file() {
        return Ok(());
    }
    let old = fs::read_to_string(&path)?;
    let keep: Vec<&str> = old
        .lines()
        .filter(|l| !is_local_setting_line(l, name))
        .collect();
    let content = if keep.is_empty() {
        String::new()
    } else {
        format!("{}\r\n", keep.join("\r\n"))
    };
    atomic(&path, content.as_bytes())
}
pub fn set_local(root: &Path, name: &str, value: &str) -> Result<()> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(i18n::current()
            .t(
                "Nome inválido para local.cmd.",
                "Invalid variable name for local.cmd.",
            )
            .into());
    }
    if value.is_empty() || value.contains(['"', '\r', '\n', '%']) {
        return Err(i18n::current()
            .t(
                "Caminho inválido para local.cmd.",
                "Invalid path for local.cmd.",
            )
            .into());
    }
    let path = root.join("local.cmd");
    let old = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut keep: Vec<String> = old
        .lines()
        .filter(|l| !is_local_setting_line(l, name))
        .map(str::to_owned)
        .collect();
    keep.push(format!("@if not defined {name} set \"{name}={value}\""));
    atomic(&path, format!("{}\r\n", keep.join("\r\n")).as_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderKind {
    Game,
    Data,
    Cache,
}

#[derive(Clone, Copy, Debug)]
pub struct FolderSpec {
    pub key: &'static str,
    pub kind: FolderKind,
    pub label: &'static str,
    pub label_en: &'static str,
    pub what: &'static str,
    pub what_en: &'static str,
}

impl FolderSpec {
    pub const fn label(&self, lang: Lang) -> &'static str {
        lang.t(self.label, self.label_en)
    }

    pub const fn what(&self, lang: Lang) -> &'static str {
        lang.t(self.what, self.what_en)
    }
}

pub const FOLDERS: [FolderSpec; 3] = [
    FolderSpec {
        key: "VICTORY_GAME_DIR",
        kind: FolderKind::Game,
        label: "Pasta do jogo",
        label_en: "Game folder",
        what: "A pasta da sua cópia do jogo, com o executável.",
        what_en: "The folder of your copy of the game, with its executable.",
    },
    FolderSpec {
        key: "VICTORY_DATA_DIR",
        kind: FolderKind::Data,
        label: "Pasta de dados / saves",
        label_en: "Data / saves folder",
        what: "Onde ficam os seus saves e os dados do jogo.",
        what_en: "Where your saves and the game's data go.",
    },
    FolderSpec {
        key: "VICTORY_CACHE_DIR",
        kind: FolderKind::Cache,
        label: "Pasta de cache",
        label_en: "Cache folder",
        what: "Arquivos temporários dos shaders. Pode ocupar vários GB e pode ser apagada.",
        what_en: "Temporary shader files. They can take several GB and can be deleted.",
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderCheck {
    pub ok: bool,
    pub message: String,
}

pub fn game_there(dir: &Path) -> bool {
    dir.join("game_scarlett_master.exe").is_file() || dir.join("gta6.exe").is_file()
}

pub fn folder_default(root: &Path, home: &Path, kind: FolderKind) -> Option<PathBuf> {
    let prebuilt = root.join("target/release/PREBUILT").is_file();
    match kind {
        FolderKind::Game => None,
        FolderKind::Data => Some(if prebuilt {
            home.join("data")
        } else {
            PathBuf::from(r"D:\VIctory-data\data")
        }),
        FolderKind::Cache => Some(if prebuilt {
            home.join("cache")
        } else {
            PathBuf::from(r"D:\VIctory-data\cache-pareto")
        }),
    }
}

pub fn folder_value(root: &Path, home: &Path, kind: FolderKind) -> Option<PathBuf> {
    let key = match kind {
        FolderKind::Game => "VICTORY_GAME_DIR",
        FolderKind::Data => "VICTORY_DATA_DIR",
        FolderKind::Cache => "VICTORY_CACHE_DIR",
    };
    local(root, key)
        .map(PathBuf::from)
        .or_else(|| folder_default(root, home, kind))
}

#[cfg(windows)]
pub fn free_space_gb(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut avail = 0u64;
    // SAFETY: wide is NUL-terminated and avail is a valid writable u64 pointer.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some((avail as f64 / (1024.0 * 1024.0 * 1024.0)).round() as u64)
}

#[cfg(not(windows))]
pub fn free_space_gb(_path: &Path) -> Option<u64> {
    None
}

/// Matches the live validation rules in `scripts/folders.ps1:L79-L97`.
pub fn folder_check_for(
    lang: Lang,
    kind: FolderKind,
    path: Option<&Path>,
    free_gb: Option<u64>,
) -> FolderCheck {
    let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) else {
        return FolderCheck {
            ok: false,
            message: lang
                .t(
                    "Não definida. Aperte Trocar... e escolha a pasta.",
                    "Not set. Press Change... and pick the folder.",
                )
                .into(),
        };
    };
    if !path.is_dir() {
        if matches!(kind, FolderKind::Data | FolderKind::Cache) {
            return FolderCheck {
                ok: true,
                message: lang
                    .t(
                        "Ainda não existe; o launcher cria quando precisar.",
                        "Does not exist yet; the launcher creates it when needed.",
                    )
                    .into(),
            };
        }
        return FolderCheck {
            ok: false,
            message: lang
                .t(
                    "Esta pasta não existe (foi movida ou apagada?). Aperte Trocar...",
                    "This folder does not exist (moved or deleted?). Press Change...",
                )
                .into(),
        };
    }
    match kind {
        FolderKind::Game if !game_there(path) => {
            return FolderCheck {
                ok: false,
                message: lang
                    .t(
                        "Não achei o executável do jogo nesta pasta. Escolha a pasta onde ele está.",
                        "The game's executable is not in this folder. Pick the folder where it is.",
                    )
                    .into(),
            };
        }
        _ => {}
    }
    let free = free_gb
        .map(|gb| match lang {
            Lang::Pt => format!(" ({gb} GB livres)"),
            Lang::En => format!(" ({gb} GB free)"),
        })
        .unwrap_or_default();
    FolderCheck {
        ok: true,
        message: format!("{}{free}", lang.t("Tudo certo.", "All good.")),
    }
}

pub fn folder_check(kind: FolderKind, path: Option<&Path>, free_gb: Option<u64>) -> FolderCheck {
    folder_check_for(i18n::current(), kind, path, free_gb)
}

/// Validates a folder explicitly picked by the player in `Trocar...` / `Change...`.
pub fn validate_picked_folder_for(lang: Lang, kind: FolderKind, path: &Path) -> FolderCheck {
    folder_check_for(lang, kind, Some(path), free_space_gb(path))
}
pub const CONTROL_VARS: [(&str, &str); 4] = [
    ("prompts", "VICTORY_PROMPTS"),
    ("mouse", "VICTORY_MOUSE"),
    ("sens", "VICTORY_MOUSE_SENS"),
    ("inverty", "VICTORY_MOUSE_INVERT_Y"),
];
pub fn controls_file(home: &Path) -> PathBuf {
    env::var_os("VICTORY_CONTROLS_FILE")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("controls.txt"))
}
pub fn menu_file(home: &Path) -> PathBuf {
    env::var_os("VICTORY_MENU_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("victory-settings.txt"))
}
fn parse_menu_file(text: &str) -> Vec<(String, String)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| {
            k.starts_with("VICTORY_")
                && k.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .collect()
}
/// The card a choice of the launcher means, and what DLSS frame generation it
/// can be offered (`victory_policy::gpu`).
#[derive(Clone, Debug)]
pub struct FgCard {
    pub arch: Arch,
    pub unlock: Unlock,
    /// The MFG Unlocker is on this PC (RTX 30/20 only need it).
    pub unlocker: bool,
    /// The highest factor to offer (0: none).
    pub most: u32,
    /// Why the layer's last run held it at 2x (`mfg.txt`), if it did.
    pub held: Option<String>,
}

/// The PCI ids of the adapter Windows calls `name` (empty: the first NVIDIA one).
#[cfg(windows)]
fn adapter_ids(name: &str) -> Option<(u32, u32)> {
    use windows_sys::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
    let decode = |w: &[u16]| String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())]);
    for i in 0.. {
        // SAFETY: a plain structure of integers and arrays, its size set.
        let mut d: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        // SAFETY: the structure lives through the call.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut d, 0) } == 0 {
            break;
        }
        let ids = gpu::ids_of_pnp(&decode(&d.DeviceID));
        let wanted = if name.is_empty() { ids.is_some_and(|(v, _)| v == 0x10de) } else { decode(&d.DeviceString) == name };
        if wanted {
            return ids;
        }
    }
    None
}

#[cfg(not(windows))]
fn adapter_ids(_name: &str) -> Option<(u32, u32)> {
    None
}

/// A `VICTORY_MFG_*` setting as the game would get it: what the F1 menu's file
/// says (it is applied over the rest at every start; empty: unset), else the
/// environment's or `local.cmd`'s.
fn mfg_setting(root: &Path, home: &Path, name: &str) -> Option<String> {
    let menu = local(root, "VICTORY_MENU_FILE").map_or_else(|| menu_file(home), PathBuf::from);
    let text = fs::read_to_string(menu).unwrap_or_default();
    match parse_menu_file(&text).into_iter().rev().find(|(k, _)| k == name) {
        Some((_, value)) => Some(value).filter(|v| !v.is_empty()),
        None => local(root, name),
    }
}

pub fn fg_card(root: &Path, home: &Path, name: &str) -> FgCard {
    let (vendor, device) = adapter_ids(name).unwrap_or_default();
    let unlock = Unlock::parse(mfg_setting(root, home, "VICTORY_MFG_UNLOCK").as_deref());
    let unlocker = mfg_setting(root, home, "VICTORY_MFG_UNLOCKER_DLL")
        .map_or_else(|| home.join("mfg-unlocker/MFGUnlocker.dll"), PathBuf::from)
        .is_file();
    let report = fs::read_to_string(home.join("mfg.txt")).unwrap_or_default();
    let reported = gpu::reported_most(&report, device, unlock);
    let held = gpu::held_reason(&report, device, unlock).map(str::to_owned);
    let arch = gpu::arch_of(vendor, device);
    FgCard { arch, unlock, unlocker, most: gpu::most_offered(arch, unlock, unlocker, reported), held }
}

/// The factors above 2 chosen since the unlock exists, one a line (the layer
/// and the panel read and write it too).
fn chosen_file(home: &Path) -> PathBuf {
    home.join("mfg-chosen")
}

/// Keeps a no to the unlocker (a yes forgets it), where `victory` and the
/// scripts look for it.
pub fn note_unlocker_answer(home: &Path, yes: bool) {
    let file = home.join("nvidia-sdk").join("unlocker-declined");
    // Without the file the question is asked again, nothing worse.
    let _ = if yes {
        fs::remove_file(file)
    } else {
        fs::create_dir_all(home.join("nvidia-sdk")).and_then(|()| fs::write(file, "the player said no\r\n"))
    };
}

/// The player picked this frame-generation choice now.
pub fn note_framegen_choice(home: &Path, key: &str) {
    let text = fs::read_to_string(chosen_file(home)).unwrap_or_default();
    if let Ok(factor @ 3..) = key.parse::<u32>()
        && !gpu::was_chosen(&text, factor)
    {
        // Without the file the factor is asked for again, nothing worse.
        let _ = fs::create_dir_all(home).and_then(|()| fs::write(chosen_file(home), format!("{text}{factor}\r\n")));
    }
}

/// A saved DLSS factor the card cannot do falls to the highest it can, and one
/// above 2 saved before the unlock existed falls to 2
/// (`victory_policy::gpu::kept_factor`); what is said of it, once, or `None`
/// when the choice stands.
pub fn fit_framegen(lang: Lang, home: &Path, card: &FgCard, s: &mut Settings) -> Option<String> {
    let factor: u32 = get(s, "fg").parse().ok()?;
    let chosen = gpu::was_chosen(&fs::read_to_string(chosen_file(home)).unwrap_or_default(), factor);
    if card.most >= 2 && gpu::kept_factor(card.arch, factor, chosen) != factor {
        set(s, "fg", "2");
        return Some(match lang {
            Lang::Pt => format!("Geração de quadros {factor}× foi salva antes do desbloqueio; ficou em 2×. Escolha de novo para usar (não oficial)."),
            Lang::En => format!("Frame generation {factor}× was saved before the unlock; 2× is used. Pick it again to use it (unofficial)."),
        });
    }
    if card.most < 2 || factor <= card.most {
        return None;
    }
    set(s, "fg", &card.most.to_string());
    Some(match lang {
        Lang::Pt => format!("Geração de quadros {factor}× não é possível nesta placa; ficou em {}×.", card.most),
        Lang::En => format!("Frame generation {factor}× is not possible on this card; {}× is used.", card.most),
    })
}

/// The label of a frame-generation choice on this card.
pub fn framegen_label(lang: Lang, card: &FgCard, choice: &Choice) -> String {
    let label = choice_label_for(lang, "fg", choice);
    if choice.key.parse().is_ok_and(|f| gpu::unofficial(card.arch, f)) {
        format!("{label} ({})", lang.t("não oficial", "unofficial"))
    } else {
        label
    }
}

/// Whether a choice is listed for this card: no DLSS factor above its highest
/// (a card with none keeps the list, and the start says why).
pub fn framegen_listed(card: &FgCard, key: &str) -> bool {
    card.most < 2 || key.parse::<u32>().is_ok_and(|f| f <= card.most) || key.parse::<u32>().is_err()
}

/// What is shown where the last run held the card at 2x, or, on an RTX 30/20
/// whose unlocker did not load, had no frame generation at all.
pub fn held_note(lang: Lang, card: &FgCard) -> Option<String> {
    let why = card.held.as_deref()?;
    if why.starts_with("external MFG Unlocker not loaded") {
        return Some(match lang {
            Lang::Pt => format!("Sem geração de quadros DLSS nesta placa: {why}"),
            Lang::En => format!("No DLSS frame generation on this card: {why}"),
        });
    }
    Some(match lang {
        Lang::Pt => format!("Geração de quadros travada em 2× nesta placa: {why}"),
        Lang::En => format!("Frame generation is held at 2× on this card: {why}"),
    })
}

/// Why this card cannot start with `factor` (0: off).
pub fn framegen_refusal(lang: Lang, card: &FgCard, factor: u32) -> Option<String> {
    if factor == 0 || factor <= card.most || card.arch == Arch::Other {
        return None;
    }
    Some(match (card.most, card.arch.needs_unlocker(), card.unlock) {
        (0, true, Unlock::Off) => lang
            .t(
                "Geração de quadros DLSS em RTX 30/20 exige o desbloqueio; VICTORY_MFG_UNLOCK=0 o desliga.",
                "DLSS frame generation on RTX 30/20 needs the unlock; VICTORY_MFG_UNLOCK=0 turns it off.",
            )
            .into(),
        (0, true, _) => lang
            .t(
                "Geração de quadros DLSS em RTX 30/20 precisa do MFG Unlocker: clique em Baixar arquivos da NVIDIA (aba Pastas).",
                "DLSS frame generation on RTX 30/20 needs the MFG Unlocker: click Download NVIDIA files (Folders tab).",
            )
            .into(),
        (most, ..) => match lang {
            Lang::Pt => format!("Nesta placa o máximo é {most}×."),
            Lang::En => format!("The highest on this card is {most}×."),
        },
    })
}

pub fn menu_vars_for_option(id: &str) -> &'static [&'static str] {
    match id {
        "console" => &["VICTORY_MENU_CONSOLE", "VICTORY_CONSOLE"],
        "res" => &[
            "VICTORY_MENU_RES",
            "VICTORY_NATIVE_1440P",
            "VICTORY_RENDER_1080P",
            "VICTORY_DISPLAY_WIDE",
        ],
        "sr" => &["VICTORY_MENU_SR", "VICTORY_XESS_SR"],
        "dlss" => &["VICTORY_MENU_DLSS", "VICTORY_DLSS", "VICTORY_DLSS_MODE"],
        "fg" => &[
            "VICTORY_MENU_FRAMEGEN",
            "VICTORY_FRAMEGEN",
            "VICTORY_FRAMEGEN_X",
            "VICTORY_FRAME_GEN",
            "VICTORY_FRAME_GEN_FRAMES",
            "VICTORY_XESS_FG",
            "VICTORY_XESS_ADAPTIVE",
        ],
        "xessui" => &["VICTORY_XESS_UI"],
        "xessdefer" => &["VICTORY_XESS_DEFER_TAG"],
        "fgui" => &["VICTORY_FRAME_GEN_UI"],
        "cap" => &[
            "VICTORY_MENU_FPS",
            "VICTORY_FRAME_INTERVAL_MS",
            "VICTORY_FRAME_INTERVAL_US",
        ],
        "fps" => &["VICTORY_FPS_LINE"],
        "pacer" => &["VICTORY_FRAME_PACER"],
        "stats" => &["VICTORY_PANEL"],
        "screen" => &["VICTORY_FULLSCREEN"],
        "hdr" => &["VICTORY_HDR"],
        "model" => &["VICTORY_DLSS_PRESET"],
        "mip" => &["VICTORY_UPSCALE_MIP_BIAS"],
        "aniso" => &["VICTORY_FORCE_ANISO"],
        "light" => &["VICTORY_AMBIENT"],
        "water" => &["VICTORY_WATER_LIGHT"],
        "reflex" => &["VICTORY_REFLEX"],
        "rt" => &["VICTORY_BVH_BUILDER", "VICTORY_RT_NATIVE"],
        _ => &[],
    }
}
fn menu_res_for_panel(res: &str) -> &'static str {
    match res {
        "3440x1440" => "ultrawide",
        "5120x1440" => "wide",
        "4k" => "4k",
        _ => "1440",
    }
}
fn menu_fps_for_cap(cap: &str) -> &'static str {
    match cap {
        "33.333" => "30",
        "8.333" => "120",
        _ => "60",
    }
}
fn apply_menu_overrides(s: &mut Settings, defs: &[OptionDef], entries: &[(String, String)]) {
    let saved = |k: &str| {
        entries
            .iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    let set_if_valid = |s: &mut Settings, id: &str, value: &str| {
        if defs
            .iter()
            .find(|o| o.id == id)
            .is_some_and(|o| o.values.iter().any(|c| c.key == value))
        {
            set(s, id, value);
        }
    };
    if let Some(console) = saved("VICTORY_MENU_CONSOLE") {
        set_if_valid(s, "console", console);
    }
    if let Some(res) = saved("VICTORY_MENU_RES") {
        let mapped = match res {
            "1440" => Some("1440"),
            "4k" => Some("4k"),
            "wide" => Some("5120x1440"),
            "ultrawide" => Some("3440x1440"),
            _ => None,
        };
        if let Some(mapped) = mapped {
            set_if_valid(s, "res", mapped);
        }
    }
    if saved("VICTORY_MENU_CONSOLE").is_some() {
        if get(s, "console") == "series-s" {
            set_if_valid(s, "res", "1080");
        } else if get(s, "res") == "1080" {
            set_if_valid(s, "res", "1440");
        }
    }
    if let Some(sr) = saved("VICTORY_MENU_SR") {
        set_if_valid(s, "sr", sr);
    }
    if let Some(dlss) = saved("VICTORY_MENU_DLSS") {
        set_if_valid(s, "dlss", dlss);
    }
    if let Some(fg) = saved("VICTORY_MENU_FRAMEGEN") {
        let mapped = if fg == "1" { "2" } else { fg };
        set_if_valid(s, "fg", mapped);
    }
    if let Some(v) = saved("VICTORY_XESS_UI") {
        set_if_valid(s, "xessui", v);
    }
    if let Some(v) = saved("VICTORY_XESS_DEFER_TAG") {
        set_if_valid(s, "xessdefer", v);
    }
    if let Some(v) = saved("VICTORY_FRAME_GEN_UI") {
        set_if_valid(s, "fgui", v);
    }
    if let Some(fps) = saved("VICTORY_MENU_FPS") {
        let mapped = match fps {
            "60" => Some("16.667"),
            "30" => Some("33.333"),
            "120" => Some("8.333"),
            _ => None,
        };
        if let Some(mapped) = mapped {
            set_if_valid(s, "cap", mapped);
        }
    }
    if let Some(v) = saved("VICTORY_FPS_LINE") {
        set_if_valid(s, "fps", v);
    }
    if let Some(v) = saved("VICTORY_FRAME_PACER") {
        set_if_valid(s, "pacer", if v == "1" { "1" } else { "" });
    }
    if let Some(v) = saved("VICTORY_PANEL") {
        set_if_valid(s, "stats", if v == "1" { "1" } else { "" });
    }
    if let Some(v) = saved("VICTORY_FULLSCREEN") {
        set_if_valid(s, "screen", if v == "1" { "1" } else { "0" });
    }
    if let Some(v) = saved("VICTORY_HDR") {
        set_if_valid(s, "hdr", if v == "1" { "1" } else { "" });
    }
    if let Some(v) = saved("VICTORY_DLSS_PRESET") {
        set_if_valid(s, "model", v);
    }
    if let Some(v) = saved("VICTORY_UPSCALE_MIP_BIAS") {
        set_if_valid(s, "mip", v);
    }
    if let Some(v) = saved("VICTORY_FORCE_ANISO") {
        set_if_valid(s, "aniso", v);
    }
    if let Some(v) = saved("VICTORY_AMBIENT") {
        set_if_valid(s, "light", v);
    }
    if let Some(v) = saved("VICTORY_WATER_LIGHT") {
        set_if_valid(s, "water", if v == "1" { "1" } else { "0" });
    }
    if let Some(v) = saved("VICTORY_REFLEX") {
        let mapped = match v {
            "" | "0" | "off" => "",
            other => other,
        };
        set_if_valid(s, "reflex", mapped);
    }
    if saved("VICTORY_BVH_BUILDER").is_some() || saved("VICTORY_RT_NATIVE").is_some() {
        let rt = if saved("VICTORY_RT_NATIVE") == Some("1") {
            "native"
        } else if saved("VICTORY_BVH_BUILDER") == Some("1") {
            "1"
        } else {
            "0"
        };
        set_if_valid(s, "rt", rt);
    }
}
pub fn reconcile_menu_file(home: &Path, changed: &[String]) -> Result<()> {
    let drop_vars: Vec<&str> = changed
        .iter()
        .flat_map(|id| menu_vars_for_option(id).iter().copied())
        .collect();
    if drop_vars.is_empty() {
        return Ok(());
    }
    let path = menu_file(home);
    if !path.is_file() {
        return Ok(());
    }
    let old = fs::read_to_string(&path)?;
    let kept: Vec<&str> = old
        .lines()
        .filter(|l| {
            !l.split_once('=')
                .is_some_and(|(k, _)| drop_vars.iter().any(|var| k.trim() == *var))
        })
        .collect();
    let has_entries = kept.iter().any(|l| {
        !l.trim_start().starts_with('#')
            && l.split_once('=')
                .is_some_and(|(k, _)| k.trim().starts_with("VICTORY_"))
    });
    if !has_entries {
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    } else {
        atomic(&path, format!("{}\r\n", kept.join("\r\n")).as_bytes())
    }
}
pub fn load_for(lang: Lang, home: &Path, defs: &mut [OptionDef]) -> Result<Settings> {
    let path = home.join("panel.json");
    let mut s: Settings = match fs::read_to_string(&path) {
        Ok(data) => serde_json::from_str(data.trim_start_matches('\u{feff}'))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Settings::new(),
        Err(e) => return Err(e.into()),
    };
    for o in defs.iter_mut() {
        let v = get(&s, &o.id).to_owned();
        // Preserve explicitly selected devices even if Windows is temporarily
        // not enumerating them. Never silently choose a different adapter.
        if matches!(o.id.as_str(), "card" | "monitor")
            && !v.is_empty()
            && !o.values.iter().any(|c| c.key == v)
        {
            o.values.push(Choice {
                key: v.clone(),
                label: v.clone(),
                note: lang
                    .t("Seleção salva anteriormente.", "Previously saved selection.")
                    .into(),
            });
        }
        if !s.contains_key(&o.id) || !o.values.iter().any(|c| c.key == v) {
            set(&mut s, &o.id, o.default());
        }
    }
    let path = controls_file(home);
    if path.is_file() {
        let bytes = fs::read(path)?;
        let text = crate::keybinds::decode_controls_bytes(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        for (id, var) in CONTROL_VARS {
            let o = defs
                .iter()
                .find(|o| o.id == id)
                .ok_or(lang.t("schema incompleto", "incomplete schema"))?;
            let v = text
                .lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == var)
                .map(|(_, v)| v.trim())
                .unwrap_or(o.default());
            set(
                &mut s,
                id,
                if o.values.iter().any(|c| c.key == v) {
                    v
                } else {
                    o.default()
                },
            );
        }
    }
    let menu_path = menu_file(home);
    if menu_path.is_file() {
        let text = fs::read_to_string(menu_path)?;
        let entries = parse_menu_file(&text);
        apply_menu_overrides(&mut s, defs, &entries);
    }
    Ok(s)
}
pub fn load(home: &Path, defs: &mut [OptionDef]) -> Result<Settings> {
    load_for(i18n::current(), home, defs)
}
// Atomic replacement on Windows, including an existing destination. Keep
// unknown JSON fields, and never erase key bindings or comments in controls.
pub(crate) fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or(
        i18n::current().t("arquivo sem pasta", "file has no parent directory"),
    )?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".victory-launcher-{}-{}.tmp",
        std::process::id(),
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    fs::write(&tmp, data)?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let a = wide(&tmp);
        let b = wide(path);
        // SAFETY: both paths are NUL-terminated and live through the call.
        if unsafe {
            MoveFileExW(
                a.as_ptr(),
                b.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            let _ = fs::remove_file(&tmp);
            return Err(error.into());
        }
    }
    #[cfg(not(windows))]
    {
        if let Err(error) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(error.into());
        }
    }
    Ok(())
}
pub fn save(home: &Path, s: &Settings) -> Result<()> {
    atomic(&home.join("panel.json"), &serde_json::to_vec_pretty(s)?)
}
pub fn save_controls(
    home: &Path,
    s: &Settings,
    defs: &[OptionDef],
    changed: &[String],
) -> Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    let path = controls_file(home);
    let affected: Vec<_> = CONTROL_VARS
        .iter()
        .filter(|(id, _)| changed.iter().any(|v| v == id))
        .collect();
    let existed = path.is_file();
    let old = match fs::read(&path) {
        Ok(bytes) => {
            let decoded = crate::keybinds::decode_controls_bytes(&bytes);
            decoded
                .strip_prefix('\u{feff}')
                .unwrap_or(&decoded)
                .to_owned()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            "# Controls: VIctory launcher and F1 menu.\n".into()
        }
        Err(e) => return Err(e.into()),
    };
    let mut lines: Vec<String> = old
        .lines()
        .filter(|l| {
            !affected
                .iter()
                .any(|(_, var)| l.split_once('=').is_some_and(|(k, _)| k.trim() == *var))
        })
        .map(str::to_owned)
        .collect();
    let mut wrote_any = false;
    let lang = i18n::current();
    for (id, var) in affected {
        let o = defs
            .iter()
            .find(|o| o.id == *id)
            .ok_or(lang.t("schema incompleto", "incomplete schema"))?;
        if get(s, id) != o.default() {
            lines.push(format!("{var}={}", get(s, id)));
            wrote_any = true;
        }
    }
    if !existed && !wrote_any {
        return Ok(());
    }
    atomic(&path, format!("{}\r\n", lines.join("\r\n")).as_bytes())
}
pub fn sdk(root: &Path, home: &Path) -> Option<PathBuf> {
    [
        root.join("nvidia-sdk/Streamline/bin/x64"),
        home.join("nvidia-sdk/Streamline/bin/x64"),
    ]
    .into_iter()
    .find(|p| p.join("sl.dlss.dll").is_file())
}
/// PresentMon for the "Medir" switch: the newest `PresentMon*.exe` of each folder that has one, in the order the
/// panel searches (the capture helper's folder and Program Files too). The recorder runs one with administrator
/// rights, so it takes the first that no ordinary user can rewrite (scripts/trusted-path.ps1, checked there with the
/// file held open): the launcher only lists them and never waits on that check.
pub fn presentmon(root: &Path, home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = local(root, "VICTORY_PRESENTMON_DIR").map(PathBuf::from).into_iter().collect();
    dirs.push(home.join("tools/presentmon"));
    dirs.push(root.join("tools/presentmon"));
    dirs.push(PathBuf::from("D:/VIctory-data/tools/presentmon"));
    dirs.extend(env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("PresentMon")));
    presentmon_in(&dirs)
}
fn presentmon_in(dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter()
        .filter_map(|d| {
            fs::read_dir(d)
                .ok()?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
                    p.is_file() && name.starts_with("presentmon") && name.ends_with(".exe")
                })
                .max_by_key(|p| version_key(p))
        })
        .collect()
}
/// The numbers of a file name in order, so 2.10 comes after 2.6.
fn version_key(p: &Path) -> Vec<u64> {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}
/// The elevated PowerShell that records the game's presents (scripts/measure.ps1). The player's account is not
/// an administrator in general, and PresentMon needs one for its trace, so Windows asks once, before the game starts.
/// `common` is the machine's shared data folder (ProgramData). Returns the folder the CSV and the summary go to, and the arguments of the (not elevated) `powershell.exe` that asks;
/// a refusal writes `measure-status.txt` there.
pub fn measure_launch(root: &Path, home: &Path, common: &Path, presentmon: &[PathBuf], stamp: u64) -> (PathBuf, Vec<String>) {
    // The elevated recorder writes only in a new folder directly under the machine's shared data folder, where an
    // ordinary account cannot plant a link for it to follow (measure.ps1 refuses any other place).
    // The process id keeps two requests of the same second apart.
    let out = common.join(format!("VIctoryMeasure-{stamp}-{}", std::process::id()));
    let quoted = |p: &Path| format!("'\"{}\"'", windows_path(p).replace('\'', "''"));
    let script = root.join("scripts/measure.ps1");
    let trusted = root.join("scripts/trusted-path.ps1");
    let timing = root.join("scripts/measure-timing.ps1");
    let panel = home.join("panel.json");
    let list = [
        "'-NoProfile'".to_owned(),
        "'-ExecutionPolicy'".to_owned(),
        "'Bypass'".to_owned(),
        "'-File'".to_owned(),
        quoted(&script),
        "'-OutDir'".to_owned(),
        quoted(&out),
        "'-PresentMonPath'".to_owned(),
        // Candidates in order of preference; a path cannot hold a bar, so it separates them.
        quoted(Path::new(&presentmon.iter().map(|p| windows_path(p)).collect::<Vec<_>>().join("|"))),
        "'-Settings'".to_owned(),
        quoted(&panel),
        "'-SinceUnix'".to_owned(),
        format!("'{stamp}'"),
    ]
    .join(",");
    let plain = |p: &Path| format!("'{}'", windows_path(p).replace('\'', "''"));
    // Verify that measure.ps1 and its dot-sourced helpers live in an admin-only path before prompting for UAC.
    // The check is inlined rather than dot-sourcing trusted-path.ps1 so an untrusted scripts folder cannot
    // override Test-TrustedExecutable, and so it runs cleanly under default PowerShell execution policies.
    // Windows' question is asked by a hidden PowerShell the launcher does not wait for; a refusal is written down
    // where the player will look for the result.
    let command = format!(
        concat!(
            "$ErrorActionPreference = 'Stop'; ",
            "$ts = @('S-1-5-18','S-1-5-32-544','S-1-3-0','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'); ",
            "$fm = 0x500D0116; $dm = 0x500D0040; ",
            "function Test-ScriptTrust([string]$p) {{ ",
            "$f = [IO.Path]::GetFullPath($p); ",
            "if (-not (Test-Path -LiteralPath $f -PathType Leaf)) {{ return \"the file is missing: $f\" }}; ",
            "$o = $f; $m = $fm; ",
            "while ($o) {{ ",
            "$i = Get-Item -LiteralPath $o -Force; ",
            "if ($i.Attributes -band [IO.FileAttributes]::ReparsePoint) {{ return \"'$o' is a link, so it can point anywhere\" }}; ",
            "$acl = Get-Acl -LiteralPath $o; ",
            "$ow = try {{ $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value }} catch {{ '' }}; ",
            "if (-not $ow) {{ return \"the owner of '$o' is unknown\" }}; ",
            "if ($ts -notcontains $ow) {{ return \"'$o' can be changed by $ow, not only by administrators\" }}; ",
            "foreach ($a in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {{ ",
            "if ($a.AccessControlType -eq 'Allow' -and -not ($a.PropagationFlags -band 2) -and ([int]$a.FileSystemRights -band $m) -and $ts -notcontains $a.IdentityReference.Value) {{ ",
            "return \"'$o' can be changed by $($a.IdentityReference.Value), not only by administrators\" ",
            "}} }}; ",
            "$m = $dm; $o = [IO.Path]::GetDirectoryName($o) ",
            "}}; $null }}; ",
            "$why = try {{ $r = $null; foreach ($s in @({script_p},{trusted_p},{timing_p})) {{ $r = Test-ScriptTrust $s; if ($r) {{ break }} }}; $r }} catch {{ $_.Exception.Message }}; ",
            "if ($why) {{ [void](New-Item -ItemType Directory -Force -Path {dir}); Set-Content -LiteralPath (Join-Path {dir} 'measure-status.txt') -Value \"$(Get-Date -Format o) FAILED: UNTRUSTED_SCRIPT: $why\"; return }}; ",
            "$psExe = Join-Path $env:SystemRoot 'System32\\WindowsPowerShell\\v1.0\\powershell.exe'; ",
            "try {{ Start-Process -FilePath $psExe -Verb RunAs -WindowStyle Hidden -ErrorAction Stop -ArgumentList @({list}) }} catch {{ [void](New-Item -ItemType Directory -Force -Path {dir}); Set-Content -LiteralPath (Join-Path {dir} 'measure-status.txt') -Value 'CANCELLED: Windows did not give administrator rights; nothing was recorded' }}"
        ),
        script_p = plain(&script),
        trusted_p = plain(&trusted),
        timing_p = plain(&timing),
        dir = plain(&out),
        list = list,
    );
    (out, vec!["-NoProfile".into(), "-Command".into(), command])
}
/// Where a recording stands, read from the notes `measure.ps1` writes in its folder (or the one the launcher writes
/// when Windows refuses administrator rights). The player is told in the window, not left to open a file.
#[derive(Debug, PartialEq, Eq)]
pub enum MeasureState {
    /// Nothing written yet: Windows' question has not been answered.
    Asking,
    /// The recorder runs; the text says in what step.
    Running(String),
    Done,
    /// It will not record; the text says why, for the player.
    Refused(String),
}

pub fn measure_state_for(lang: Lang, folder: &Path) -> MeasureState {
    let Ok(notes) = fs::read_to_string(folder.join("measure-status.txt")) else {
        return MeasureState::Asking;
    };
    // The recorder's notes are "<timestamp> <text>"; the summary spans several lines, so only the first words of a
    // line count. The launcher's refusal has no timestamp.
    let text = |l: &str| l.split_once(' ').map_or(String::new(), |(_, t)| t.to_owned());
    if notes.starts_with("CANCELLED") {
        return MeasureState::Refused(
            lang.t(
                "o Windows não deu permissão de administrador",
                "Windows did not grant administrator rights",
            )
            .into(),
        );
    }
    if let Some(why) = notes.lines().find_map(|l| text(l).strip_prefix("FAILED: ").map(str::to_owned)) {
        let reason = if why.starts_with("UNTRUSTED_PRESENTMON") {
            lang.t(
                "o PresentMon não está numa pasta protegida; instale-o em C:\\Program Files\\PresentMon",
                "PresentMon is not in a protected folder; install it in C:\\Program Files\\PresentMon",
            )
            .to_owned()
        } else if why.starts_with("UNTRUSTED_SCRIPT") {
            lang.t(
                "os scripts de medição não estão numa pasta protegida por administradores; instale o launcher em C:\\Program Files ou restrinja as permissões da pasta scripts",
                "the measurement scripts are not in an administrator-protected folder; install the launcher in C:\\Program Files or restrict permissions on the scripts folder",
            )
            .to_owned()
        } else if why.starts_with("NOT_ELEVATED") {
            lang.t(
                "o gravador não recebeu direitos de administrador",
                "the recorder did not receive administrator rights",
            )
            .to_owned()
        } else if why.starts_with("OUTDIR_NOT_SAFE") {
            lang.t(
                "a pasta de resultados não é segura",
                "the results folder is not safe",
            )
            .to_owned()
        } else if why.starts_with("NO_CSV") {
            lang.t(
                "o PresentMon não viu quadros do jogo",
                "PresentMon did not see any game frames",
            )
            .to_owned()
        } else {
            why
        };
        return MeasureState::Refused(reason);
    }
    if notes.lines().any(|l| text(l) == "done") {
        return MeasureState::Done;
    }
    MeasureState::Running(notes.lines().rev().map(text).find(|t| !t.is_empty()).unwrap_or_default())
}

pub fn measure_state(folder: &Path) -> MeasureState {
    measure_state_for(i18n::current(), folder)
}

/// What the status line of the window says about a recording.
pub fn measure_message_for(lang: Lang, state: &MeasureState, folder: &Path) -> String {
    match (lang, state) {
        (Lang::Pt, MeasureState::Asking) => format!("Medição pedida: confirme a permissão do Windows. Resultado em {}.", folder.display()),
        (Lang::En, MeasureState::Asking) => format!("Measurement requested: confirm the Windows permission prompt. Output in {}.", folder.display()),
        (Lang::Pt, MeasureState::Running(step)) => format!("Medindo ({step}). Resultado em {}.", folder.display()),
        (Lang::En, MeasureState::Running(step)) => format!("Measuring ({step}). Output in {}.", folder.display()),
        (Lang::Pt, MeasureState::Done) => format!("Medição gravada em {}.", folder.display()),
        (Lang::En, MeasureState::Done) => format!("Measurement saved to {}.", folder.display()),
        (Lang::Pt, MeasureState::Refused(why)) => format!("Medição NÃO gravada: {why}. Detalhes em {}\\measure-status.txt.", folder.display()),
        (Lang::En, MeasureState::Refused(why)) => format!("Measurement NOT recorded: {why}. Details in {}\\measure-status.txt.", folder.display()),
    }
}

/// What the native launcher should do once `Play-VIctory.cmd` exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitAction {
    CloseNow,
    CloseAfterGrace(u64),
    StayOpenForMeasureRefusal,
    StayOpenForCrash,
}

/// Maps the child exit status, log-view toggle, and PresentMon recorder state to
/// the launcher's post-exit window policy.
pub fn exit_action(
    exit_code: Option<i32>,
    log_mode: bool,
    measure: Option<&MeasureState>,
) -> ExitAction {
    if exit_code != Some(0) {
        return ExitAction::StayOpenForCrash;
    }
    match measure {
        Some(MeasureState::Refused(_)) => ExitAction::StayOpenForMeasureRefusal,
        Some(MeasureState::Asking | MeasureState::Running(_)) => ExitAction::CloseAfterGrace(30),
        Some(MeasureState::Done) => ExitAction::CloseAfterGrace(3),
        None if log_mode => ExitAction::CloseAfterGrace(3),
        None => ExitAction::CloseNow,
    }
}

/// Finds the newest redacted `support-*.zip` created in `logs_dir` at or after `launch_time`.
pub fn latest_support_zip(logs_dir: &Path, launch_time: Option<SystemTime>) -> Option<PathBuf> {
    let entries = fs::read_dir(logs_dir).ok()?;
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            let lower = name.to_ascii_lowercase();
            if !lower.starts_with("support-") || !lower.ends_with(".zip") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().ok()?;
            if launch_time.is_some_and(|t| modified < t) {
                return None;
            }
            Some((modified, path))
        })
        .max_by(|(t1, p1), (t2, p2)| t1.cmp(t2).then_with(|| p1.cmp(p2)))
        .map(|(_, path)| path)
}

/// Status line shown in the crash recovery view; omits the support archive when
/// `Play-VIctory.cmd` exited before `zip-logs.ps1` ran.
pub fn crash_status_message(
    lang: Lang,
    exit_code: Option<i32>,
    support_zip: Option<&Path>,
) -> String {
    let head = match (exit_code, lang) {
        (Some(code), Lang::Pt) => format!("O jogo fechou com erro (código {code})."),
        (Some(code), Lang::En) => format!("The game closed with an error (code {code})."),
        (None, Lang::Pt) => "O jogo fechou de forma inesperada.".to_owned(),
        (None, Lang::En) => "The game closed unexpectedly.".to_owned(),
    };
    if let Some(name) = support_zip
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy())
        .filter(|n| !n.is_empty())
    {
        match lang {
            Lang::Pt => format!(
                "{head} Pacote de suporte: {name}. Use Copiar diagnóstico ou Abrir pasta dos logs."
            ),
            Lang::En => format!(
                "{head} Support package: {name}. Use Copy diagnostic or Open logs folder."
            ),
        }
    } else {
        match lang {
            Lang::Pt => format!(
                "{head} Revise last-run.log e use Copiar diagnóstico para compartilhar o erro."
            ),
            Lang::En => format!(
                "{head} Review last-run.log and use Copy diagnostic to share the error."
            ),
        }
    }
}
fn windows_path(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\")
}

pub const WARP_RUNTIME: &str = "VICTORY_FRAME_WARP_RUNTIME_DIR";
pub const WARP_LOCAL_DIR: &str = "VICTORY_FRAME_WARP_LOCAL_DIR";
pub const WARP_MARKER: &str = "VICTORY_LAUNCHER_FRAME_WARP";
pub const WARP_DIR: &str = "VICTORY_LAUNCHER_FRAME_WARP_DIR";
const WARP_DLL: &str = "nvngx_latewarp.dll";
const WARP_SIZE: u64 = 931_952;
const WARP_HASH: [u8; 32] = [
    0x4c, 0xd0, 0x75, 0xc1, 0x60, 0x24, 0x58, 0xf7, 0x31, 0x48, 0x0d, 0xb3, 0x9c, 0x8c, 0x84, 0x96,
    0x5f, 0xb1, 0x5c, 0x36, 0xe7, 0x7c, 0x5e, 0xcc, 0x33, 0x04, 0xa6, 0xc1, 0x99, 0xa8, 0x93, 0xd2,
];

/// The Series X render path: the Series X and the PS5 Pro profile (Series X with more detail).
pub fn is_x(s: &Settings) -> bool { matches!(get(s, "console"), "series-x" | "ps5-pro") }

pub fn warp_requested(s: &Settings) -> bool { get(s, "framewarp") == "qualify" }

fn warp_choices_for(lang: Lang, s: &Settings) -> Result<()> {
    if get(s, "console") != "series-x" {
        return Err(lang
            .t(
                "A qualificação Frame Warp requer Series X. Escolha o console explicitamente.",
                "Frame Warp qualification requires Series X. Select the console explicitly.",
            )
            .into());
    }
    if get(s, "sr") != "dlss" || get(s, "dlss") == "off" {
        return Err(lang
            .t(
                "A qualificação requer DLSS SR nativo (NGX). Escolha DLSS e um modo de imagem.",
                "Qualification requires native DLSS SR (NGX). Select DLSS and an image mode.",
            )
            .into());
    }
    if get(s, "fg") != "0" || !matches!(get(s, "reflex"), "" | "off" | "0") {
        return Err(lang
            .t(
                "Desligue FG e Reflex antes da qualificação Frame Warp; nenhuma seleção será alterada automaticamente.",
                "Turn off FG and Reflex before Frame Warp qualification; no selection will be changed automatically.",
            )
            .into());
    }
    if get(s, "tudo") == "1" {
        return Err(lang
            .t(
                "Desligue o conjunto experimental geral antes da qualificação Frame Warp.",
                "Turn off the not-yet-run experimental set before Frame Warp qualification.",
            )
            .into());
    }
    let card = get(s, "card");
    if !card.is_empty() && !card.contains("RTX") {
        return Err(lang
            .t(
                "Frame Warp requer NVIDIA RTX; o suporte exato será conferido pelo NGX ao iniciar.",
                "Frame Warp requires NVIDIA RTX; exact support will be checked by NGX on launch.",
            )
            .into());
    }
    Ok(())
}

/// A local preflight only. The engine independently verifies the signature,
/// pinned file, actual adapter/driver support and selected NGX module.
pub fn warp_runtime_for(lang: Lang, root: &Path) -> Result<PathBuf> {
    if root.join("target/release/PREBUILT").is_file() {
        return Err(lang
            .t(
                "Este pacote não inclui NGX nativo; a qualificação Frame Warp não está disponível.",
                "This package does not include native NGX; Frame Warp qualification is unavailable.",
            )
            .into());
    }
    if !root.join("target/diag/victory.exe").is_file() {
        return Err(lang
            .t(
                "A qualificação Frame Warp requer o executável de diagnóstico (target/diag/victory.exe).",
                "Frame Warp qualification requires the diagnostic executable (target/diag/victory.exe).",
            )
            .into());
    }
    let dir = local(root, WARP_LOCAL_DIR)
        .or_else(|| local(root, WARP_RUNTIME))
        .map(PathBuf::from)
        .ok_or(lang.t(
            "Defina VICTORY_FRAME_WARP_LOCAL_DIR no local.cmd ou ambiente.",
            "Set VICTORY_FRAME_WARP_LOCAL_DIR in local.cmd or the environment.",
        ))?;
    if !dir.is_absolute() || dir.to_str().is_none() {
        return Err(lang
            .t(
                "Use um caminho absoluto para o runtime Frame Warp local.",
                "Use an absolute path for the local Frame Warp runtime.",
            )
            .into());
    }
    // Preserve the user's DOS path spelling for cmd/NGX. The engine pins and
    // canonicalizes the actual DLL independently; no runtime is loaded here.
    let mut file = fs::File::open(dir.join(WARP_DLL)).map_err(|_| {
        lang.t(
            "Runtime Frame Warp local ausente (nvngx_latewarp.dll).",
            "Local Frame Warp runtime missing (nvngx_latewarp.dll).",
        )
    })?;
    if file.metadata()?.len() != WARP_SIZE {
        return Err(lang
            .t(
                "Runtime Frame Warp incompatível: tamanho diferente do 310.7.0 qualificado.",
                "Incompatible Frame Warp runtime: size does not match qualified 310.7.0.",
            )
            .into());
    }
    let mut bytes = Vec::with_capacity(WARP_SIZE as usize);
    (&mut file).take(WARP_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != WARP_SIZE || !warp_hash_matches(&bytes) {
        return Err(lang
            .t(
                "Runtime Frame Warp incompatível: SHA-256 diferente do 310.7.0 qualificado.",
                "Incompatible Frame Warp runtime: SHA-256 does not match qualified 310.7.0.",
            )
            .into());
    }
    Ok(dir)
}

/// Same backend for both modes; only qualification uses the diagnostic
/// binary (camera/UI proof is not included in the release build).
pub fn play_command(script: &Path, s: &Settings) -> String {
    if warp_requested(s) {
        format!("\"\"{}\" diag\"", script.display())
    } else {
        format!("\"\"{}\"\"", script.display())
    }
}

#[cfg(windows)]
fn warp_hash_matches(bytes: &[u8]) -> bool {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut digest = [0u8; 32];
    // SAFETY: Windows' SHA-256 pseudohandle, bounded live input and output.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0,
        bytes.as_ptr(), bytes.len() as u32, digest.as_mut_ptr(), 32) };
    status == 0 && digest == WARP_HASH
}

#[cfg(not(windows))]
fn warp_hash_matches(_bytes: &[u8]) -> bool {
    false
}

/// Apply only the selected experimental mode, after the ordinary launch
/// policy. OFF never changes the normal FG/Reflex/SR or picture choices.
fn warp_env(vars: &mut Vars, runtime: Option<&Path>) {
    vars.remove(WARP_RUNTIME);
    vars.remove(WARP_DIR);
    vars.insert(WARP_MARKER.into(), if runtime.is_some() { "qualify" } else { "off" }.into());
    for key in ["VICTORY_FRAME_WARP_CAMERA_RECEIPTS", "VICTORY_FRAME_WARP_UI_PROBE"] {
        vars.insert(key.into(), if runtime.is_some() { "1" } else { "0" }.into());
    }
    if let Some(dir) = runtime {
        let path = windows_path(dir);
        vars.insert(WARP_RUNTIME.into(), path.clone());
        vars.insert(WARP_DIR.into(), path);
        vars.insert("VICTORY_DLSS".into(), "ngx".into());
        for key in ["VICTORY_FRAMEGEN", "VICTORY_FRAME_GEN", "VICTORY_DLSS_G", "VICTORY_STREAMLINE_PRESENT",
            "VICTORY_DLSS_RR", "VICTORY_XESS_FG", "VICTORY_XESS_SR", "VICTORY_XESS_ADAPTIVE", "VICTORY_XESS_DEFER_TAG"] {
            vars.insert(key.into(), "0".into());
        }
        vars.insert("VICTORY_REFLEX".into(), "off".into());
        vars.remove("VICTORY_STREAMLINE_DIR");
        vars.remove("VICTORY_FRAMEGEN_X");
        // Keep the existing selected resolution, DLSS mode, LOD, effects,
        // FPS cap, HDR and VSync unchanged. No quality/performance claims.
        vars.insert("VICTORY_LOG".into(), "warn,victory_gpu::dlss::sdk::latewarp=info,victory_gpu::fg_cam=info,victory_gpu::draw::interface=info".into());
    }
}

pub fn vars(root: &Path, home: &Path, s: &Settings) -> Result<Vars> {
    let lang = i18n::current();
    let warp = if warp_requested(s) {
        warp_choices_for(lang, s)?;
        Some(warp_runtime_for(lang, root)?)
    } else {
        None
    };
    let input: BTreeMap<String, String> = s
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect();
    let prebuilt = root.join("target/release/PREBUILT").is_file();
    let pairs = victory_policy::launcher_environment(&input, prebuilt);
    let mut vars: Vars = pairs.into_iter().collect();
    let xe = get(s, "fg").starts_with("xess");
    let xs = get(s, "sr") == "xess" && get(s, "dlss") != "off";
    let sdk = sdk(root, home);
    if warp.is_none() && !xe
        && !xs
        && get(s, "dlss") != "off"
        && (is_x(s) || prebuilt)
        && let Some(p) = &sdk
    {
        vars.insert("VICTORY_STREAMLINE_DIR".into(), windows_path(p));
    }
    if xe || xs {
        let mut p = local(root, "VICTORY_XESS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("third_party/xess/bin"));
        if p.is_relative() {
            p = root.join(p);
        }
        vars.insert("VICTORY_XESS_DIR".into(), windows_path(&p));
        if !xs && get(s, "dlss") != "off" {
            let ngx = local(root, "VICTORY_DLSS_DIR")
                .map(PathBuf::from)
                .or_else(|| {
                    [
                        Some(root.join("third_party/dlss/lib/Windows_x86_64/rel")),
                        Some(root.join("third_party/streamline/bin/x64")),
                        sdk,
                    ]
                    .into_iter()
                    .flatten()
                    .find(|p| p.join("nvngx_dlss.dll").is_file())
                });
            if let Some(p) = ngx {
                vars.insert("VICTORY_DLSS_DIR".into(), windows_path(&p));
            }
        }
    }
    warp_env(&mut vars, warp.as_deref());
    if warp.is_some() {
        // Explicit SR SDK path remains independent of the local warp DLL.
        if let Some(p) = local(root, "VICTORY_DLSS_DIR").map(PathBuf::from)
            .or_else(|| [root.join("third_party/dlss/lib/Windows_x86_64/rel"), root.join("third_party/streamline/bin/x64")]
                .into_iter().find(|p| p.join("nvngx_dlss.dll").is_file()))
        {
            let p = if p.is_absolute() { p } else { root.join(p) };
            vars.insert("VICTORY_DLSS_DIR".into(), windows_path(&p));
        }
    }
    // A recorded run judges the frames as they are ready: PresentMon sees only the presents, which
    // the frame pacer evens out. (Not a menu setting, so the saved F1 choices cannot put it back.)
    if get(s, "measure") == "1" {
        vars.insert("VICTORY_FRAME_PACER_OFF".into(), "1".into());
    }
    vars.insert("VICTORY_MENU_FILE".into(), windows_path(&menu_file(home)));
    vars.insert(
        "VICTORY_MENU_PLAY".into(),
        windows_path(&root.join("Play-VIctory.cmd")),
    );
    vars.insert(
        "VICTORY_MENU_ARGS".into(),
        if warp.is_some() { "diag" } else { "" }.into(),
    );
    vars.insert("VICTORY_MENU_CONSOLE".into(), get(s, "console").into());
    vars.insert(
        "VICTORY_MENU_RES".into(),
        menu_res_for_panel(get(s, "res")).into(),
    );
    vars.insert("VICTORY_MENU_SR".into(), get(s, "sr").into());
    vars.insert("VICTORY_MENU_DLSS".into(), get(s, "dlss").into());
    vars.insert(
        "VICTORY_MENU_FRAMEGEN".into(),
        if warp.is_some() { "0" } else { get(s, "fg") }.into(),
    );
    vars.insert(
        "VICTORY_MENU_FPS".into(),
        menu_fps_for_cap(get(s, "cap")).into(),
    );
    Ok(vars)
}
pub fn validate_for(lang: Lang, root: &Path, home: &Path, s: &Settings) -> Result<()> {
    let warp = warp_requested(s);
    if warp {
        warp_choices_for(lang, s)?;
        warp_runtime_for(lang, root)?;
    }
    let x = is_x(s);
    if (get(s, "res") == "1080") == x {
        return Err(lang
            .t(
                "Escolha uma resolução compatível com o console.",
                "Choose a resolution compatible with the console.",
            )
            .into());
    }
    let fg = get(s, "fg");
    let sr = get(s, "sr");
    let mode = get(s, "dlss");
    if fg != "0" && (mode == "off" || (sr == "xess" && !fg.starts_with("xess"))) {
        return Err(lang
            .t(
                "Geração de quadros requer reconstrução compatível.",
                "Frame generation requires a compatible upscaler.",
            )
            .into());
    }
    if x && mode == "ultra" {
        return Err(lang
            .t(
                "Ultra Performance está disponível somente no Series S.",
                "Ultra Performance is only available on Series S.",
            )
            .into());
    }
    if get(s, "vsync") == "1" && fg != "0" {
        return Err(lang
            .t(
                "Desative V-Sync ou a geração de quadros.",
                "Turn off V-Sync or frame generation.",
            )
            .into());
    }
    if get(s, "screen") == "0" && get(s, "aspect") == "0" {
        return Err(lang
            .t(
                "Esticar a imagem requer borderless.",
                "Stretching the picture requires borderless mode.",
            )
            .into());
    }
    if let Ok(factor) = fg.parse()
        && let Some(why) = framegen_refusal(lang, &fg_card(root, home, get(s, "card")), factor)
    {
        return Err(why.into());
    }
    // XeSS signature/driver eligibility and SDK downloads stay with the
    // existing qualified legacy workflow; do not silently bypass checks.
    if sr == "xess" || fg.starts_with("xess") {
        return Err(lang
            .t(
                "Use o launcher clássico para validar e iniciar XeSS nesta versão.",
                "Use the classic launcher to validate and launch XeSS in this version.",
            )
            .into());
    }
    if get(s, "res") == "monitor-native" {
        return Err(lang
            .t(
                "Use o launcher clássico para validar a resolução física do monitor.",
                "Use the classic launcher to validate the monitor's physical resolution.",
            )
            .into());
    }
    let prebuilt = root.join("target/release/PREBUILT").is_file();
    if !warp && mode != "off" && (x || prebuilt) && sdk(root, home).is_none() {
        return Err(lang
            .t(
                "SDK NVIDIA ausente. Use o launcher clássico para instalar.",
                "NVIDIA SDK missing. Use the classic launcher to install it.",
            )
            .into());
    }
    Ok(())
}

pub fn classic_only_reason_for(lang: Lang, id: &str, key: &str) -> Option<&'static str> {
    match (id, key) {
        ("engine", "larp") => Some(lang.t(
            "Instalar ou iniciar o motor Larp requer o launcher clássico.",
            "Installing or launching the Larp engine requires the classic launcher.",
        )),
        ("res", "monitor-native") => Some(lang.t(
            "Validar a resolução física do monitor (1440p) requer o launcher clássico.",
            "Validating the monitor's physical resolution (1440p) requires the classic launcher.",
        )),
        ("sr", "xess") => Some(lang.t(
            "Validar e iniciar Intel XeSS requer o launcher clássico.",
            "Validating and launching Intel XeSS requires the classic launcher.",
        )),
        ("fg", "xess" | "xess-adaptive") => Some(lang.t(
            "Validar e iniciar geração de quadros XeSS requer o launcher clássico.",
            "Validating and launching XeSS frame generation requires the classic launcher.",
        )),
        _ => None,
    }
}

pub fn choice_label_for(lang: Lang, id: &str, choice: &Choice) -> String {
    if classic_only_reason_for(lang, id, &choice.key).is_some() {
        format!(
            "{} ({})",
            choice.label,
            lang.t("launcher clássico", "classic launcher")
        )
    } else {
        choice.label.clone()
    }
}

/// Resets every schema-defined option to its default while preserving unknown
/// JSON keys in `panel.json` and without touching `local.cmd`.
pub fn restore_defaults(s: &mut Settings, defs: &[OptionDef]) {
    for o in defs {
        set(s, &o.id, o.default());
    }
}

#[derive(Clone, Debug, Default)]
pub struct RedactionContext {
    pub userprofile: Option<String>,
    pub username: Option<String>,
    pub computername: Option<String>,
}

impl RedactionContext {
    pub fn from_env() -> Self {
        Self {
            userprofile: env::var("USERPROFILE").ok().filter(|v| !v.is_empty()),
            username: env::var("USERNAME").ok().filter(|v| !v.is_empty()),
            computername: env::var("COMPUTERNAME").ok().filter(|v| !v.is_empty()),
        }
    }
}

fn replace_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let hay_chars: Vec<(usize, char)> = text.char_indices().collect();
    let needle_lower: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_lower.is_empty() {
        return text.to_owned();
    }
    let hay_lower: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    if hay_lower.len() != hay_chars.len() {
        // Fallback for characters whose lowercase expands to multiple codepoints.
        return text.replace(needle, replacement);
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let n = needle_lower.len();
    while i < hay_chars.len() {
        if i + n <= hay_chars.len() && hay_lower[i..i + n] == needle_lower[..] {
            out.push_str(replacement);
            i += n;
        } else {
            out.push(hay_chars[i].1);
            i += 1;
        }
    }
    out
}

fn replace_profile_path(text: &str, profile: &str) -> String {
    let trimmed = profile.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return text.to_owned();
    }
    let backslash = trimmed.replace('/', "\\");
    let slash = trimmed.replace('\\', "/");
    let mut s = replace_case_insensitive(text, &backslash, "%USERPROFILE%");
    if slash != backslash {
        s = replace_case_insensitive(&s, &slash, "%USERPROFILE%");
    }
    s
}

/// Removes Windows user profile paths, usernames, and computer names from
/// diagnostic text before copying to the clipboard.
pub fn mask_text(input: &str, ctx: &RedactionContext) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut s = input.to_owned();
    if let Some(profile) = ctx.userprofile.as_deref() {
        s = replace_profile_path(&s, profile);
    }
    if let Some(user) = ctx.username.as_deref()
        && user.len() >= 3
    {
        s = replace_case_insensitive(&s, user, "<usuario>");
    }
    if let Some(pc) = ctx.computername.as_deref()
        && !pc.is_empty()
    {
        s = replace_case_insensitive(&s, pc, "<pc>");
    }
    s
}

#[derive(Clone, Debug, Default)]
pub struct SystemSummary {
    pub os: String,
    pub cpu: String,
    pub ram_gib: Option<f64>,
    pub gpus: Vec<String>,
}

fn is_diag_log_line(line: &str) -> bool {
    line.contains("panicked")
        || line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| matches!(tok, "WARN" | "ERROR" | "PANIC"))
}

/// Builds a redacted diagnostic report matching `scripts/folders.ps1:L147-L182`,
/// never including Windows usernames, computer names, game files, or private title paths.
pub fn diagnostic_report(
    root: &Path,
    home: &Path,
    defs: &[OptionDef],
    settings: &Settings,
    sys: &SystemSummary,
    ctx: &RedactionContext,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let pre = root.join("target/release/PREBUILT");
    let rel = fs::read_to_string(&pre)
        .ok()
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "source checkout".into());

    lines.push("Butuca's Build - diagnostic (native launcher)".into());
    lines.push(format!("release: {rel}"));
    if !sys.os.is_empty() {
        lines.push(format!("windows: {}", sys.os));
    }
    if !sys.cpu.is_empty() {
        lines.push(format!("cpu: {}", sys.cpu));
    }
    if let Some(ram) = sys.ram_gib {
        lines.push(format!("ram: {ram:.2} GiB visible"));
    }
    for gpu in &sys.gpus {
        lines.push(format!("gpu: {gpu}"));
    }

    for f in FOLDERS {
        let is_set = local(root, f.key).is_some();
        let val = folder_value(root, home, f.kind);
        let check = folder_check(f.kind, val.as_deref(), val.as_deref().and_then(free_space_gb));
        let path_display = val
            .as_deref()
            .map(|p| mask_text(&windows_path(p), ctx))
            .unwrap_or_else(|| "(not set)".into());
        lines.push(format!(
            "{}: set={} valid={} path={}",
            f.key,
            if is_set { "yes" } else { "no (default)" },
            if check.ok { "yes" } else { "NO" },
            path_display
        ));
    }

    let exe_present = root.join("target/release/victory.exe").is_file();
    let nv_present = sdk(root, home).is_some();
    lines.push(format!(
        "program: victory.exe present={}, nvidia files present={}",
        if exe_present { "yes" } else { "NO" },
        if nv_present { "yes" } else { "no" }
    ));

    let off_default: Vec<String> = defs
        .iter()
        .filter(|o| get(settings, &o.id) != o.default())
        .map(|o| format!("{}={}", o.id, get(settings, &o.id)))
        .collect();
    lines.push(format!(
        "panel choices off default: {}",
        if off_default.is_empty() {
            "none".into()
        } else {
            off_default.join(", ")
        }
    ));

    let run_log = home.join("logs/last-run.log");
    if let Ok(log_text) = fs::read_to_string(&run_log) {
        let hits: Vec<&str> = log_text.lines().filter(|l| is_diag_log_line(l)).collect();
        lines.push(format!(
            "last run log: {}, {} WARN/ERROR lines, last 25:",
            mask_text(&windows_path(&run_log), ctx),
            hits.len()
        ));
        let start = hits.len().saturating_sub(25);
        for line in &hits[start..] {
            let truncated = if line.chars().count() > 220 {
                let head: String = line.chars().take(220).collect();
                format!("{head}...")
            } else {
                (*line).to_owned()
            };
            lines.push(format!("  {}", mask_text(&truncated, ctx)));
        }
    } else {
        lines.push("last run log: none yet (it is made when the game is started from the panel)".into());
    }

    mask_text(&lines.join("\r\n"), ctx)
}

pub const PRESET_IDS: [&str; 19] = [
    "console",
    "res",
    "sr",
    "dlss",
    "model",
    "water",
    "mip",
    "aniso",
    "light",
    "cap",
    "fg",
    "fgui",
    "xessui",
    "xessdefer",
    "lod",
    "rt",
    "reflex",
    "framewarp",
    "tudo",
];

pub fn preset(s: &mut Settings, defs: &[OptionDef], index: usize) {
    for o in defs.iter().filter(|o| PRESET_IDS.contains(&o.id.as_str())) {
        set(s, &o.id, o.default());
    }
    match index {
        1 => {
            for (k, v) in [
                ("dlss", "quality"),
                ("water", "1"),
                ("lod", "1"),
                ("mip", "auto"),
                ("aniso", "16"),
            ] {
                set(s, k, v);
            }
        }
        2 => set(s, "fg", "2"),
        3 => {
            set(s, "console", "series-x");
            set(s, "res", "3440x1440");
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults_for_test() -> Settings {
        let mut s = Settings::new();
        for o in schema().unwrap() { set(&mut s, &o.id, o.default()); }
        s
    }

    #[test]
    fn frame_warp_is_opt_in_and_off_preserves_normal_fg_and_reflex() {
        let mut s = defaults_for_test();
        assert!(!warp_requested(&s));
        let script = Path::new(r"D:\VIctory folder\Play-VIctory.cmd");
        assert_eq!(play_command(script, &s), r#"""D:\VIctory folder\Play-VIctory.cmd"""#);
        let mut v = Vars::from([
            ("VICTORY_DLSS".into(), "1".into()),
            ("VICTORY_FRAMEGEN".into(), "1".into()),
            ("VICTORY_FRAMEGEN_X".into(), "2".into()),
            ("VICTORY_REFLEX".into(), "boost".into()),
            (WARP_RUNTIME.into(), "old".into()),
            (WARP_DIR.into(), "old".into()),
        ]);
        warp_env(&mut v, None);
        assert_eq!(v[WARP_MARKER], "off");
        assert!(!v.contains_key(WARP_RUNTIME) && !v.contains_key(WARP_DIR));
        assert_eq!(v["VICTORY_FRAMEGEN"], "1");
        assert_eq!(v["VICTORY_FRAMEGEN_X"], "2");
        assert_eq!(v["VICTORY_REFLEX"], "boost");
        assert_eq!(v["VICTORY_FRAME_WARP_CAMERA_RECEIPTS"], "0");
        set(&mut s, "framewarp", "qualify");
        let encoded = serde_json::to_string(&s).unwrap();
        let saved: Settings = serde_json::from_str(&encoded).unwrap();
        assert!(warp_requested(&saved));
        assert_eq!(play_command(script, &saved), r#"""D:\VIctory folder\Play-VIctory.cmd" diag""#);
        preset(&mut s, &schema().unwrap(), 2);
        assert!(!warp_requested(&s));
    }

    #[test]
    fn qualification_preserves_quality_and_rejects_conflicts() {
        let mut s = defaults_for_test();
        for (key, value) in [("framewarp", "qualify"), ("console", "series-x"), ("sr", "dlss"), ("dlss", "quality"), ("fg", "0"), ("reflex", ""), ("tudo", "")] {
            set(&mut s, key, value);
        }
        assert!(warp_choices_for(Lang::Pt, &s).is_ok());
        assert!(warp_choices_for(Lang::En, &s).is_ok());
        for (key, bad) in [("console", "series-s"), ("dlss", "off"), ("sr", "xess"), ("fg", "2"), ("reflex", "boost"), ("tudo", "1"), ("card", "AMD Radeon")] {
            let mut conflicting = s.clone();
            set(&mut conflicting, key, bad);
            assert!(warp_choices_for(Lang::Pt, &conflicting).is_err(), "{key}");
            assert!(warp_choices_for(Lang::En, &conflicting).is_err(), "{key}");
        }
        let mut v = Vars::from([
            ("VICTORY_DLSS_MODE".into(), "quality".into()),
            ("VICTORY_NATIVE_1440P".into(), "1".into()),
            ("VICTORY_LOD_SCALE".into(), "1".into()),
            ("VICTORY_FRAME_INTERVAL_MS".into(), "16".into()),
        ]);
        let path = Path::new(r"D:\private runtime\310.7.0");
        warp_env(&mut v, Some(path));
        assert_eq!(v[WARP_MARKER], "qualify");
        assert_eq!(v[WARP_RUNTIME], windows_path(path));
        assert_eq!(v[WARP_DIR], windows_path(path));
        assert_eq!(v["VICTORY_DLSS"], "ngx");
        assert_eq!(v["VICTORY_REFLEX"], "off");
        for key in ["VICTORY_FRAMEGEN", "VICTORY_FRAME_GEN", "VICTORY_DLSS_G", "VICTORY_STREAMLINE_PRESENT", "VICTORY_DLSS_RR", "VICTORY_XESS_FG", "VICTORY_XESS_SR"] { assert_eq!(v[key], "0", "{key}"); }
        for (key, value) in [("VICTORY_DLSS_MODE", "quality"), ("VICTORY_NATIVE_1440P", "1"), ("VICTORY_LOD_SCALE", "1"), ("VICTORY_FRAME_INTERVAL_MS", "16"), ("VICTORY_FRAME_WARP_CAMERA_RECEIPTS", "1"), ("VICTORY_FRAME_WARP_UI_PROBE", "1")] { assert_eq!(v[key], value, "{key}"); }
        assert!(!warp_hash_matches(b"not a qualified runtime"));
    }

    #[test]
    fn local_raw_ignores_uppercase_rem_comments() {
        let dir = env::temp_dir().join(format!("victory-launcher-rem-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("local.cmd"),
            "REM set \"VICTORY_GAME_DIR=X:\\Commented\"\n@Rem set \"VICTORY_GAME_DIR=X:\\AlsoCommented\"\n@if not defined VICTORY_GAME_DIR set \"VICTORY_GAME_DIR=X:\\Real\"\n",
        )
        .unwrap();
        assert_eq!(local_raw(&dir, "VICTORY_GAME_DIR").as_deref(), Some("X:\\Real"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_policy_preserves_series_x_and_frame_generation() {
        let defs = schema().unwrap();
        let mut settings = Settings::new();
        for o in &defs {
            assert!(!o.values.is_empty());
            set(&mut settings, &o.id, o.default());
        }
        for (k, v) in [
            ("console", "series-x"),
            ("res", "1440"),
            ("screen", "0"),
            ("dlss", "performance"),
            ("fg", "2"),
            ("reflex", "boost"),
        ] {
            set(&mut settings, k, v);
        }
        let root = Path::new("nonexistent-test-root");
        let e = vars(root, root, &settings).unwrap();
        for (k, v) in [
            ("VICTORY_CONSOLE", "series-x"),
            ("VICTORY_NATIVE_1440P", "1"),
            ("VICTORY_FULLSCREEN", "0"),
            ("VICTORY_DLSS", "1"),
            ("VICTORY_DLSS_MODE", "performance"),
            ("VICTORY_FRAMEGEN", "1"),
            ("VICTORY_FRAMEGEN_X", "2"),
            ("VICTORY_FRAME_GEN", "0"),
            ("VICTORY_REFLEX", "boost"),
        ] {
            assert_eq!(e.get(k).map(String::as_str), Some(v), "{k}");
        }
        set(&mut settings, "fg", "0");
        let e = vars(root, root, &settings).unwrap();
        assert_eq!(e["VICTORY_FRAMEGEN"], "0");
        assert_eq!(e["VICTORY_STREAMLINE_PRESENT"], "1");
        assert!(!e.contains_key("VICTORY_FRAMEGEN_X"));
        assert_eq!(e["VICTORY_REFLEX"], "boost", "Reflex by itself with frame generation off");
    }

    /// The table is the panel's too (scripts/test-panel-compatibility.ps1): both must give the same answer.
    #[test]
    fn reflex_is_asked_only_where_streamline_is_loaded() {
        #[derive(serde::Deserialize)]
        struct Case {
            name: String,
            console: String,
            sr: String,
            fg: String,
            dlss: String,
            prebuilt: bool,
            reflex: String,
            expect: Option<String>,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!("../../scripts/reflex-cases.json")).unwrap();
        assert!(cases.len() >= 7);
        let defs = schema().unwrap();
        for (index, case) in cases.into_iter().enumerate() {
            let mut settings = Settings::new();
            for o in &defs {
                set(&mut settings, &o.id, o.default());
            }
            for (k, v) in [("console", &case.console), ("sr", &case.sr), ("fg", &case.fg), ("dlss", &case.dlss), ("reflex", &case.reflex)] {
                set(&mut settings, k, v);
            }
            let root = std::env::temp_dir().join(format!("victory-reflex-{}-{}", std::process::id(), index));
            let _ = fs::remove_dir_all(&root);
            if case.prebuilt {
                fs::create_dir_all(root.join("target/release")).unwrap();
                fs::write(root.join("target/release/PREBUILT"), b"").unwrap();
            }
            let e = vars(&root, &root, &settings).unwrap();
            assert_eq!(e.get("VICTORY_REFLEX").map(String::as_str), case.expect.as_deref(), "{}", case.name);
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn measure_needs_presentmon_and_asks_for_administrator_once() {
        let dir = std::env::temp_dir().join(format!("victory-pm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(presentmon_in(std::slice::from_ref(&dir)).is_empty());
        for name in ["PresentMon-2.5.0-x64.exe", "PresentMon-2.10.0-x64.exe", "PresentMon-2.6.0-x64.exe", "notes.txt"] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        assert_eq!(presentmon_in(&[dir.join("missing"), dir.clone()]), [dir.join("PresentMon-2.10.0-x64.exe")]);
        fs::remove_dir_all(&dir).unwrap();

        let root = Path::new(r"D:\VIctory folder");
        let home = Path::new(r"C:\Users\a b\AppData\Local\victory");
        let common = Path::new(r"C:\ProgramData");
        let (out, args) = measure_launch(root, home, common, &[PathBuf::from(r"D:\tools\PresentMon.exe"), PathBuf::from(r"C:\Program Files\PresentMon\PresentMon.exe")], 1765800000);
        assert_eq!(out, common.join(format!("VIctoryMeasure-1765800000-{}", std::process::id())));
        assert_eq!(&args[..2], ["-NoProfile", "-Command"]);
        let c = &args[2];
        assert!(c.contains("-Verb RunAs") && c.contains("-ErrorAction Stop"), "{c}");
        assert!(
            c.contains(r"System32\WindowsPowerShell\v1.0\powershell.exe")
                && c.contains("-FilePath $psExe -Verb RunAs"),
            "{c}"
        );
        assert!(c.contains(&format!(r"New-Item -ItemType Directory -Force -Path 'C:\ProgramData\VIctoryMeasure-1765800000-{}'", std::process::id())) && c.contains("CANCELLED"), "{c}");
        assert!(c.contains(r#"'"D:\VIctory folder\scripts\measure.ps1"'"#), "{c}");
        assert!(c.contains(r#"'"C:\Users\a b\AppData\Local\victory\panel.json"'"#), "{c}");
        assert!(c.contains(r#"'"D:\tools\PresentMon.exe|C:\Program Files\PresentMon\PresentMon.exe"'"#), "{c}");
        assert!(c.contains("'-SinceUnix','1765800000'"), "{c}");
        let runas = c.find("-Verb RunAs").unwrap();
        // Windows PowerShell cannot resolve `Split-Path -LiteralPath .. -Parent`: the check would refuse every run.
        assert!(!c.contains("Split-Path"), "{c}");
        // A rule that only the children inherit (Authenticated Users on C:\) does not apply to the folder itself.
        assert!(c.contains("-not ($a.PropagationFlags -band 2)"), "{c}");
        assert!(c.contains("[IO.Path]::GetDirectoryName($o)"), "{c}");
        for helper in [
            r"'D:\VIctory folder\scripts\measure.ps1'",
            r"'D:\VIctory folder\scripts\trusted-path.ps1'",
            r"'D:\VIctory folder\scripts\measure-timing.ps1'",
            "0x500D0116",
            "0x500D0040",
            "if (-not $ow)",
            "the owner of '$o' is unknown",
            "FAILED: UNTRUSTED_SCRIPT:",
        ] {
            let pos = c.find(helper).unwrap_or_else(|| panic!("missing {helper} in {c}"));
            assert!(pos < runas, "{helper} must run before -Verb RunAs in {c}");
        }
        let (_, quoted) = measure_launch(Path::new("D:/it's"), Path::new("C:/it's"), common, &[PathBuf::from("D:/p.exe")], 1);
        assert!(quoted[2].contains(r"'D:\it''s\scripts\measure.ps1'"), "an apostrophe in root is doubled inside a single-quoted PowerShell string");
        assert!(quoted[2].contains("it''s"), "an apostrophe is doubled inside a single-quoted PowerShell string");
    }

    #[test]
    fn the_window_tells_the_player_why_a_recording_did_not_happen() {
        let dir = std::env::temp_dir().join(format!("victory-ms-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("measure-status.txt");
        assert_eq!(measure_state_for(Lang::Pt, &dir), MeasureState::Asking);
        assert_eq!(measure_state_for(Lang::En, &dir), MeasureState::Asking);
        assert!(measure_message_for(Lang::En, &MeasureState::Asking, &dir).starts_with("Measurement requested"));
        fs::write(&file, "2026-01-01T12:00:00 waiting for the game\n").unwrap();
        assert_eq!(measure_state_for(Lang::Pt, &dir), MeasureState::Running("waiting for the game".into()));
        assert_eq!(measure_state_for(Lang::En, &dir), MeasureState::Running("waiting for the game".into()));
        assert!(measure_message_for(Lang::En, &MeasureState::Running("waiting for the game".into()), &dir).starts_with("Measuring (waiting for the game)"));
        fs::write(&file, "2026-01-01T12:00:05 FAILED: UNTRUSTED_PRESENTMON: 'D:\\x' can be changed by S-1-5-32-545. Put PresentMon in C:\\Program Files\\PresentMon.\n").unwrap();
        let state = measure_state_for(Lang::Pt, &dir);
        let MeasureState::Refused(why) = &state else { panic!("{state:?}") };
        assert!(why.contains("PresentMon") && why.contains("Program Files"), "{why}");
        assert!(measure_message_for(Lang::Pt, &state, &dir).starts_with("Medição NÃO gravada"));
        let state_en = measure_state_for(Lang::En, &dir);
        let MeasureState::Refused(why_en) = &state_en else { panic!("{state_en:?}") };
        assert!(why_en.contains("PresentMon") && why_en.contains("protected folder"), "{why_en}");
        assert!(measure_message_for(Lang::En, &state_en, &dir).starts_with("Measurement NOT recorded"));
        fs::write(&file, "2026-01-01T12:00:05 FAILED: UNTRUSTED_SCRIPT: 'D:\\x\\scripts\\measure.ps1' can be changed by S-1-5-32-545, not only by administrators\n").unwrap();
        let state = measure_state_for(Lang::Pt, &dir);
        let MeasureState::Refused(why) = &state else { panic!("{state:?}") };
        assert!(why.contains("scripts") && why.contains("Program Files"), "{why}");
        assert!(measure_message_for(Lang::Pt, &state, &dir).starts_with("Medição NÃO gravada"));
        let state_en = measure_state_for(Lang::En, &dir);
        let MeasureState::Refused(why_en) = &state_en else { panic!("{state_en:?}") };
        assert!(why_en.contains("scripts") && why_en.contains("Program Files"), "{why_en}");
        assert!(measure_message_for(Lang::En, &state_en, &dir).starts_with("Measurement NOT recorded"));
        fs::write(&file, "CANCELLED: Windows did not give administrator rights; nothing was recorded").unwrap();
        assert!(matches!(measure_state_for(Lang::Pt, &dir), MeasureState::Refused(w) if w.contains("administrador")));
        assert!(matches!(measure_state_for(Lang::En, &dir), MeasureState::Refused(w) if w.contains("administrator")));
        fs::write(&file, "2026-01-01T12:00:05 game pid 1\n2026-01-01T12:09:00 done\n2026-01-01T12:09:00 rows in the CSV: 10\nFAILED: not a note\n").unwrap();
        assert_eq!(measure_state_for(Lang::Pt, &dir), MeasureState::Done);
        assert_eq!(measure_state_for(Lang::En, &dir), MeasureState::Done);
        assert!(measure_message_for(Lang::Pt, &MeasureState::Done, &dir).starts_with("Medição gravada"));
        assert!(measure_message_for(Lang::En, &MeasureState::Done, &dir).starts_with("Measurement saved"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn packaged_series_s_uses_streamline_not_ngx() {
        let defs = schema().unwrap();
        let mut settings = Settings::new();
        for o in &defs {
            set(&mut settings, &o.id, o.default());
        }
        let input: BTreeMap<String, String> = settings
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        let pairs = victory_policy::launcher_environment(&input, true);
        let e: Vars = pairs.into_iter().collect();
        assert_eq!(e["VICTORY_CONSOLE"], "series-s");
        assert_eq!(e["VICTORY_DLSS"], "1");
        assert_eq!(e["VICTORY_STREAMLINE_PRESENT"], "1");
        assert_eq!(e["VICTORY_FRAMEGEN"], "0");
        assert!(!e.contains_key("VICTORY_NATIVE_1440P"));
    }

    #[test]
    fn restore_defaults_resets_every_schema_key_and_preserves_unknown_keys_and_keybindings() {
        let defs = schema().unwrap();
        let dir = std::env::temp_dir().join(format!("victory-restore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("root");
        let home = dir.join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();

        let local_cmd = root.join("local.cmd");
        let local_before = "@if not defined VICTORY_GAME_DIR set \"VICTORY_GAME_DIR=D:\\Games\\MyCopy\"\r\n";
        fs::write(&local_cmd, local_before).unwrap();

        let controls_path = home.join("controls.txt");
        fs::write(
            &controls_path,
            "# Controls\r\nVICTORY_KEY_A=0x41\r\nVICTORY_MOUSE=0\r\nVICTORY_MOUSE_SENS=5\r\nVICTORY_PROMPTS=xbox\r\nVICTORY_MOUSE_INVERT_Y=1\r\n",
        )
        .unwrap();

        let mut s = defaults_for_test();
        // Mutate keys outside preset()'s 19-key subset as well as inside it.
        for (k, v) in [
            ("engine", "larp"),
            ("hdr", "1"),
            ("screen", "0"),
            ("monitor", r"\\.\DISPLAY2"),
            ("vsync", "1"),
            ("aspect", "0"),
            ("card", "NVIDIA GeForce RTX 4090"),
            ("prompts", "xbox"),
            ("mouse", "0"),
            ("sens", "5"),
            ("inverty", "1"),
            ("fps", "0"),
            ("stats", "1"),
            ("measure", "1"),
            ("log", "0"),
            ("console", "series-x"),
            ("dlss", "quality"),
        ] {
            set(&mut s, k, v);
        }
        s.insert("custom_unknown_key".into(), serde_json::json!("keep-me"));

        restore_defaults(&mut s, &defs);
        for o in &defs {
            assert_eq!(get(&s, &o.id), o.default(), "key {} was not restored", o.id);
        }
        assert_eq!(
            s.get("custom_unknown_key").and_then(serde_json::Value::as_str),
            Some("keep-me")
        );

        let all_controls: Vec<String> = CONTROL_VARS.iter().map(|(id, _)| (*id).to_owned()).collect();
        save_controls(&home, &s, &defs, &all_controls).unwrap();
        save(&home, &s).unwrap();

        let controls_after = fs::read_to_string(&controls_path).unwrap();
        assert!(controls_after.contains("VICTORY_KEY_A=0x41"));
        for (_, var) in CONTROL_VARS {
            assert!(!controls_after.contains(&format!("{var}=")), "{var} should be cleared");
        }
        assert_eq!(fs::read_to_string(&local_cmd).unwrap(), local_before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_cmd_read_write_updates_safely_and_preserves_other_lines() {
        let dir = std::env::temp_dir().join(format!("victory-local-cmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(
            dir.join("local.cmd"),
            "rem player notes\r\n@if not defined VICTORY_OTHER set \"VICTORY_OTHER=1\"\r\n",
        )
        .unwrap();

        set_local(&dir, "VICTORY_GAME_DIR", r"D:\Games\Copy1").unwrap();
        assert_eq!(local_raw(&dir, "VICTORY_GAME_DIR").as_deref(), Some(r"D:\Games\Copy1"));
        assert_eq!(local_raw(&dir, "VICTORY_OTHER").as_deref(), Some("1"));

        set_local(&dir, "VICTORY_GAME_DIR", r"E:\Games\Copy2").unwrap();
        let text = fs::read_to_string(dir.join("local.cmd")).unwrap();
        assert_eq!(text.matches("VICTORY_GAME_DIR").count(), 2); // if not defined X set "X=..."
        assert!(text.contains("rem player notes"));
        assert_eq!(local_raw(&dir, "VICTORY_GAME_DIR").as_deref(), Some(r"E:\Games\Copy2"));

        assert!(set_local(&dir, "VICTORY_GAME_DIR", "bad\"quote").is_err());
        assert!(set_local(&dir, "VICTORY_GAME_DIR", "bad\nline").is_err());
        assert!(set_local(&dir, "VICTORY_GAME_DIR", "bad\rline").is_err());
        assert!(set_local(&dir, "VICTORY_GAME_DIR", "%TEMP%\\Copy").is_err());
        assert!(set_local(&dir, "FOO-BAR", r"D:\Games\Copy3").is_err());
        assert!(set_local(&dir, "", r"D:\Games\Copy3").is_err());

        clear_local(&dir, "VICTORY_GAME_DIR").unwrap();
        assert_eq!(local_raw(&dir, "VICTORY_GAME_DIR"), None);
        assert_eq!(local_raw(&dir, "VICTORY_OTHER").as_deref(), Some("1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn controls_txt_decodes_utf8_bom_utf16_le_and_non_utf8_comments() {
        let dir = std::env::temp_dir().join(format!("victory-controls-enc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let controls = dir.join("controls.txt");

        // UTF-8 BOM with setting on the first line must be parsed.
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(b"VICTORY_PROMPTS=xbox\r\n");
        fs::write(&controls, &utf8_bom).unwrap();
        let mut defs = schema().unwrap();
        let loaded = load_for(Lang::En, &dir, &mut defs).unwrap();
        assert_eq!(get(&loaded, "prompts"), "xbox");

        // UTF-16 LE with BOM loads and save_controls preserves unrelated settings.
        let utf16_text = "VICTORY_PROMPTS=xbox\r\nVICTORY_KEY_A=0x41\r\n";
        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in utf16_text.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&controls, &utf16_le).unwrap();
        let mut defs = schema().unwrap();
        let mut loaded = load_for(Lang::En, &dir, &mut defs).unwrap();
        assert_eq!(get(&loaded, "prompts"), "xbox");
        set(&mut loaded, "mouse", "0");
        save_controls(&dir, &loaded, &defs, &["mouse".into()]).unwrap();
        let saved = fs::read_to_string(&controls).unwrap();
        assert!(!saved.starts_with('\u{feff}'));
        assert!(saved.contains("VICTORY_PROMPTS=xbox"));
        assert!(saved.contains("VICTORY_KEY_A=0x41"));
        assert!(saved.contains("VICTORY_MOUSE=0"));

        // Non-UTF-8 (Windows-1252) byte inside a comment must not fail load_for.
        let mut cp1252 = b"# Caf\xe9 comment\r\nVICTORY_PROMPTS=xbox\r\n".to_vec();
        cp1252.extend_from_slice(b"VICTORY_MOUSE=0\r\n");
        fs::write(&controls, &cp1252).unwrap();
        let mut defs = schema().unwrap();
        let loaded = load_for(Lang::En, &dir, &mut defs).unwrap();
        assert_eq!(get(&loaded, "prompts"), "xbox");
        assert_eq!(get(&loaded, "mouse"), "0");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_validation_matches_folders_ps1_rules() {
        let dir = std::env::temp_dir().join(format!("victory-fcheck-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(!folder_check_for(Lang::Pt, FolderKind::Game, None, None).ok);
        assert!(!folder_check_for(Lang::En, FolderKind::Game, None, None).ok);
        assert!(!folder_check_for(Lang::Pt, FolderKind::Game, Some(&dir), None).ok);
        fs::write(dir.join("game_scarlett_master.exe"), b"").unwrap();
        let ok_game = folder_check_for(Lang::Pt, FolderKind::Game, Some(&dir), Some(120));
        assert!(ok_game.ok);
        assert!(ok_game.message.contains("120 GB livres"));
        let ok_game_en = folder_check_for(Lang::En, FolderKind::Game, Some(&dir), Some(120));
        assert!(ok_game_en.ok);
        assert!(ok_game_en.message.contains("120 GB free"));

        // Data/Cache nonexistent directories are valid (created on demand).
        let future_data = dir.join("does-not-exist-yet");
        assert!(folder_check_for(Lang::Pt, FolderKind::Data, Some(&future_data), None).ok);
        assert!(folder_check_for(Lang::En, FolderKind::Cache, Some(&future_data), None).ok);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostic_redaction_never_exposes_username_or_computername() {
        let dir = std::env::temp_dir().join(format!("victory-diag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let home = dir.join("home");
        fs::create_dir_all(home.join("logs")).unwrap();
        fs::create_dir_all(&root).unwrap();

        set_local(&root, "VICTORY_GAME_DIR", r"C:\Users\AliceSmith\Games\Copy").unwrap();
        set_local(&root, "VICTORY_TITLE_DIR", r"D:\SecretPrivateTitle\v9").unwrap();
        fs::write(
            home.join("logs/last-run.log"),
            "INFO startup\nWARN user C:\\Users\\AliceSmith\\AppData on DESKTOP-ALICE99 failed\nERROR AliceSmith hit issue\n",
        )
        .unwrap();

        let defs = schema().unwrap();
        let s = defaults_for_test();
        let sys = SystemSummary {
            os: "Windows 11".into(),
            cpu: "16 logical processors".into(),
            ram_gib: Some(32.0),
            gpus: vec!["NVIDIA GeForce RTX 4070".into()],
        };
        let ctx = RedactionContext {
            userprofile: Some(r"C:\Users\AliceSmith".into()),
            username: Some("AliceSmith".into()),
            computername: Some("DESKTOP-ALICE99".into()),
        };

        let report = diagnostic_report(&root, &home, &defs, &s, &sys, &ctx);
        assert!(!report.contains("AliceSmith"), "username leaked:\n{report}");
        assert!(!report.contains("alicesmith"), "username leaked:\n{report}");
        assert!(!report.contains("DESKTOP-ALICE99"), "computername leaked:\n{report}");
        assert!(!report.contains("SecretPrivateTitle"), "private title path leaked:\n{report}");
        assert!(report.contains("%USERPROFILE%"));
        assert!(report.contains("<usuario>"));
        assert!(report.contains("<pc>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classic_only_choices_are_labeled_and_gated() {
        let defs_pt = schema_for(Lang::Pt).unwrap();
        let defs_en = schema_for(Lang::En).unwrap();
        for (id, key) in [
            ("engine", "larp"),
            ("res", "monitor-native"),
            ("sr", "xess"),
            ("fg", "xess"),
            ("fg", "xess-adaptive"),
        ] {
            assert!(classic_only_reason_for(Lang::Pt, id, key).is_some(), "{id}={key}");
            assert!(classic_only_reason_for(Lang::En, id, key).is_some(), "{id}={key}");
            let o_pt = defs_pt.iter().find(|o| o.id == id).unwrap();
            let c_pt = o_pt.values.iter().find(|c| c.key == key).unwrap();
            assert!(
                choice_label_for(Lang::Pt, id, c_pt).contains("launcher clássico"),
                "{id}={key} PT label missing indicator"
            );
            let o_en = defs_en.iter().find(|o| o.id == id).unwrap();
            let c_en = o_en.values.iter().find(|c| c.key == key).unwrap();
            assert!(
                choice_label_for(Lang::En, id, c_en).contains("classic launcher"),
                "{id}={key} EN label missing indicator"
            );
        }
        assert!(classic_only_reason_for(Lang::Pt, "engine", "victory").is_none());
        assert!(classic_only_reason_for(Lang::En, "sr", "dlss").is_none());
        assert!(classic_only_reason_for(Lang::En, "fg", "2").is_none());
    }

    #[test]
    fn bilingual_catalog_is_complete_for_every_option_and_choice() {
        let raw = raw_schema().unwrap();
        assert!(!raw.is_empty());
        for o in &raw {
            assert!(!o.label.trim().is_empty(), "missing PT label for {}", o.id);
            assert!(!o.label_en.trim().is_empty(), "missing EN label for {}", o.id);
            assert!(!o.values.is_empty(), "no choices for {}", o.id);
            for c in &o.values {
                assert!(
                    !c.label.trim().is_empty(),
                    "missing PT choice label for {}={}",
                    o.id,
                    c.key
                );
                assert!(
                    !c.label_en.trim().is_empty(),
                    "missing EN choice label for {}={}",
                    o.id,
                    c.key
                );
                assert_eq!(
                    c.note.is_empty(),
                    c.note_en.is_empty(),
                    "note emptiness mismatch for {}={}",
                    o.id,
                    c.key
                );
                for prefix in ['!', '$'] {
                    assert_eq!(
                        c.note.starts_with(prefix),
                        c.note_en.starts_with(prefix),
                        "note prefix '{prefix}' mismatch for {}={}",
                        o.id,
                        c.key
                    );
                }
            }
        }
        let pt = schema_for(Lang::Pt).unwrap();
        let en = schema_for(Lang::En).unwrap();
        assert_eq!(pt.len(), en.len());
        assert_eq!(pt.iter().find(|o| o.id == "engine").unwrap().label, "Motor");
        assert_eq!(en.iter().find(|o| o.id == "engine").unwrap().label, "Engine");
        assert_eq!(pt.iter().find(|o| o.id == "res").unwrap().label, "Resolução");
        assert_eq!(en.iter().find(|o| o.id == "res").unwrap().label, "Resolution");
    }

    #[test]
    fn validation_errors_are_localized_in_both_languages() {
        let root = Path::new("nonexistent-validate-root");
        let mut s = defaults_for_test();
        set(&mut s, "console", "series-x");
        set(&mut s, "res", "1080");
        let pt_err = validate_for(Lang::Pt, root, root, &s).unwrap_err().to_string();
        let en_err = validate_for(Lang::En, root, root, &s).unwrap_err().to_string();
        assert!(pt_err.contains("resolução compatível"), "{pt_err}");
        assert!(en_err.contains("resolution compatible"), "{en_err}");

        set(&mut s, "res", "1440");
        set(&mut s, "dlss", "ultra");
        let pt_err = validate_for(Lang::Pt, root, root, &s).unwrap_err().to_string();
        let en_err = validate_for(Lang::En, root, root, &s).unwrap_err().to_string();
        assert!(pt_err.contains("somente no Series S"), "{pt_err}");
        assert!(en_err.contains("only available on Series S"), "{en_err}");

        let mut s = defaults_for_test();
        set(&mut s, "vsync", "1");
        set(&mut s, "fg", "2");
        let pt_err = validate_for(Lang::Pt, root, root, &s).unwrap_err().to_string();
        let en_err = validate_for(Lang::En, root, root, &s).unwrap_err().to_string();
        assert!(pt_err.contains("V-Sync"), "{pt_err}");
        assert!(en_err.contains("Turn off V-Sync"), "{en_err}");

        let mut s = defaults_for_test();
        set(&mut s, "sr", "xess");
        let pt_err = validate_for(Lang::Pt, root, root, &s).unwrap_err().to_string();
        let en_err = validate_for(Lang::En, root, root, &s).unwrap_err().to_string();
        assert!(pt_err.contains("launcher clássico"), "{pt_err}");
        assert!(en_err.contains("classic launcher"), "{en_err}");
    }

    #[test]
    fn exit_action_handles_clean_crash_and_measure_states() {
        // Clean exits in default and log modes.
        assert_eq!(exit_action(Some(0), false, None), ExitAction::CloseNow);
        assert_eq!(exit_action(Some(0), true, None), ExitAction::CloseAfterGrace(3));

        // Non-zero crash exits stay open in both default and log modes, and even with measure active.
        assert_eq!(exit_action(Some(1), false, None), ExitAction::StayOpenForCrash);
        assert_eq!(exit_action(Some(2), true, None), ExitAction::StayOpenForCrash);
        assert_eq!(
            exit_action(Some(-1073741819), false, Some(&MeasureState::Done)),
            ExitAction::StayOpenForCrash
        );
        assert_eq!(exit_action(None, false, None), ExitAction::StayOpenForCrash);

        // PresentMon refusal retention on clean exit, plus active/done measure grace windows.
        let refused = MeasureState::Refused("negado".into());
        assert_eq!(
            exit_action(Some(0), false, Some(&refused)),
            ExitAction::StayOpenForMeasureRefusal
        );
        assert_eq!(
            exit_action(Some(0), true, Some(&refused)),
            ExitAction::StayOpenForMeasureRefusal
        );
        assert_eq!(
            exit_action(Some(0), false, Some(&MeasureState::Asking)),
            ExitAction::CloseAfterGrace(30)
        );
        assert_eq!(
            exit_action(Some(0), false, Some(&MeasureState::Running("capturing".into()))),
            ExitAction::CloseAfterGrace(30)
        );
        assert_eq!(
            exit_action(Some(0), false, Some(&MeasureState::Done)),
            ExitAction::CloseAfterGrace(3)
        );
    }

    #[test]
    fn latest_support_zip_filters_by_launch_time_and_picks_newest() {
        let dir = std::env::temp_dir().join(format!("victory-support-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let old_zip = dir.join("support-20260101-000000-aaaaaaaa.zip");
        fs::write(&old_zip, b"old").unwrap();
        let old_mtime = fs::metadata(&old_zip).unwrap().modified().unwrap();

        // A launch_time strictly after old_zip excludes it.
        let after_old = old_mtime + std::time::Duration::from_secs(2);
        assert_eq!(latest_support_zip(&dir, Some(after_old)), None);

        // Non-matching files (tmp or non-support prefix) are ignored.
        fs::write(dir.join("support-20261220-120000-bbbbbbbb.zip.tmp"), b"tmp").unwrap();
        fs::write(dir.join("other-20261220-120000.zip"), b"other").unwrap();
        assert_eq!(latest_support_zip(&dir, Some(after_old)), None);

        // Creating new zips after launch_time returns the newest one.
        let launch_time = old_mtime;
        let first = dir.join("support-20261220-120001-11111111.zip");
        let second = dir.join("support-20261220-120002-22222222.zip");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        assert_eq!(latest_support_zip(&dir, Some(launch_time)), Some(second.clone()));
        assert_eq!(latest_support_zip(&dir, None), Some(second));

        // Missing directory returns None cleanly.
        assert_eq!(latest_support_zip(&dir.join("missing"), None), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_status_message_surfaces_zip_when_present_and_omits_when_absent() {
        let zip = Path::new("logs/support-20261220-120002-22222222.zip");
        let with_zip_pt = crash_status_message(Lang::Pt, Some(2), Some(zip));
        assert!(with_zip_pt.contains("código 2"), "{with_zip_pt}");
        assert!(with_zip_pt.contains("support-20261220-120002-22222222.zip"), "{with_zip_pt}");
        assert!(with_zip_pt.contains("Copiar diagnóstico"), "{with_zip_pt}");
        assert!(with_zip_pt.contains("Abrir pasta dos logs"), "{with_zip_pt}");

        let without_zip_pt = crash_status_message(Lang::Pt, Some(2), None);
        assert!(without_zip_pt.contains("código 2"), "{without_zip_pt}");
        assert!(!without_zip_pt.contains("support-"), "{without_zip_pt}");
        assert!(without_zip_pt.contains("last-run.log"), "{without_zip_pt}");
        assert!(without_zip_pt.contains("Copiar diagnóstico"), "{without_zip_pt}");

        let with_zip_en = crash_status_message(Lang::En, Some(1), Some(zip));
        assert_eq!(
            with_zip_en,
            "The game closed with an error (code 1). Support package: support-20261220-120002-22222222.zip. Use Copy diagnostic or Open logs folder."
        );

        let without_zip_en = crash_status_message(Lang::En, Some(2), None);
        assert_eq!(
            without_zip_en,
            "The game closed with an error (code 2). Review last-run.log and use Copy diagnostic to share the error."
        );

        let no_code_pt = crash_status_message(Lang::Pt, None, None);
        assert!(no_code_pt.starts_with("O jogo fechou de forma inesperada."), "{no_code_pt}");
        let no_code_en = crash_status_message(Lang::En, None, None);
        assert!(no_code_en.starts_with("The game closed unexpectedly."), "{no_code_en}");
    }

    #[test]
    fn vars_exports_menu_contract_and_reconciles_f1_overrides() {
        let dir = std::env::temp_dir().join(format!("victory-menu-reconcile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let home = dir.join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();

        let mut defs = schema().unwrap();
        let mut s = defaults_for_test();
        save(&home, &s).unwrap();

        // F1 saved overrides in victory-settings.txt should be reflected when the launcher reloads.
        let settings_path = home.join("victory-settings.txt");
        fs::write(
            &settings_path,
            "# Saved by the F1 menu\r\nVICTORY_MENU_CONSOLE=series-x\r\nVICTORY_MENU_RES=ultrawide\r\nVICTORY_MENU_DLSS=quality\r\nVICTORY_MENU_FPS=120\r\nVICTORY_HDR=1\r\nVICTORY_HDR_WHITE=250\r\n",
        )
        .unwrap();

        s = load(&home, &mut defs).unwrap();
        assert_eq!(get(&s, "console"), "series-x");
        assert_eq!(get(&s, "res"), "3440x1440");
        assert_eq!(get(&s, "dlss"), "quality");
        assert_eq!(get(&s, "cap"), "8.333");
        assert_eq!(get(&s, "hdr"), "1");

        // vars() exports the F1 persistence and restart contract.
        let env_vars = vars(&root, &home, &s).unwrap();
        assert_eq!(env_vars["VICTORY_MENU_FILE"], windows_path(&settings_path));
        assert_eq!(
            env_vars["VICTORY_MENU_PLAY"],
            windows_path(&root.join("Play-VIctory.cmd"))
        );
        assert_eq!(env_vars["VICTORY_MENU_ARGS"], "");
        assert_eq!(env_vars["VICTORY_MENU_CONSOLE"], "series-x");
        assert_eq!(env_vars["VICTORY_MENU_RES"], "ultrawide");
        assert_eq!(env_vars["VICTORY_MENU_DLSS"], "quality");
        assert_eq!(env_vars["VICTORY_MENU_FPS"], "120");

        // Editing dlss in the launcher removes the stale VICTORY_MENU_DLSS override
        // while preserving F1-only overrides like VICTORY_HDR_WHITE.
        reconcile_menu_file(&home, &["dlss".into()]).unwrap();
        let after = fs::read_to_string(&settings_path).unwrap();
        assert!(!after.contains("VICTORY_MENU_DLSS="), "{after}");
        assert!(after.contains("VICTORY_HDR_WHITE=250"), "{after}");
        assert!(after.contains("VICTORY_MENU_CONSOLE=series-x"), "{after}");

        // Removing every remaining mapped key leaves only F1-only entries intact.
        reconcile_menu_file(
            &home,
            &["console".into(), "res".into(), "cap".into(), "hdr".into()],
        )
        .unwrap();
        let after_all = fs::read_to_string(&settings_path).unwrap();
        assert_eq!(
            after_all
                .lines()
                .filter(|l| l.starts_with("VICTORY_"))
                .collect::<Vec<_>>(),
            vec!["VICTORY_HDR_WHITE=250"]
        );

        // When no VICTORY_* overrides remain, victory-settings.txt is removed cleanly.
        fs::write(&settings_path, "# Saved\r\nVICTORY_HDR=1\r\n").unwrap();
        reconcile_menu_file(&home, &["hdr".into()]).unwrap();
        assert!(!settings_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
