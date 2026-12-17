use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    env, fs, io,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

pub type Settings = BTreeMap<String, serde_json::Value>;
pub type Vars = BTreeMap<String, String>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug, Deserialize)]
pub struct Choice {
    pub key: String,
    pub label: String,
    pub note: String,
}
#[derive(Clone, Debug, Deserialize)]
pub struct OptionDef {
    pub id: String,
    pub tab: usize,
    pub label: String,
    pub first: Option<String>,
    pub values: Vec<Choice>,
}
impl OptionDef {
    pub fn default(&self) -> &str {
        self.first.as_deref().unwrap_or(&self.values[0].key)
    }
}
pub fn schema() -> Result<Vec<OptionDef>> {
    Ok(serde_json::from_str(
        include_str!("../options.json").trim_start_matches('\u{feff}'),
    )?)
}
pub fn get<'a>(s: &'a Settings, k: &str) -> &'a str {
    s.get(k).and_then(serde_json::Value::as_str).unwrap_or("")
}
pub fn set(s: &mut Settings, k: &str, v: &str) {
    s.insert(k.into(), v.into());
}
pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA ausente")?).join("victory"))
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
    Err("Pasta do VIctory não encontrada.".into())
}
pub fn local(root: &Path, name: &str) -> Option<String> {
    if let Ok(v) = env::var(name)
        && !v.is_empty()
    {
        return Some(v);
    }
    let file = fs::read_to_string(root.join("local.cmd")).ok()?;
    let prefix = format!("set \"{name}=");
    file.lines()
        .filter(|l| !l.trim_start().trim_start_matches('@').starts_with("rem "))
        .find_map(|l| {
            let p = l.to_ascii_lowercase().find(&prefix.to_ascii_lowercase())?;
            let value = l[p + prefix.len()..].split('"').next()?;
            (!value.is_empty()).then(|| value.to_owned())
        })
}
pub const CONTROL_VARS: [(&str, &str); 4] = [
    ("prompts", "VICTORY_PROMPTS"),
    ("mouse", "VICTORY_MOUSE"),
    ("sens", "VICTORY_MOUSE_SENS"),
    ("inverty", "VICTORY_MOUSE_INVERT_Y"),
];
fn controls_file(home: &Path) -> PathBuf {
    env::var_os("VICTORY_CONTROLS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("controls.txt"))
}
pub fn load(home: &Path, defs: &mut [OptionDef]) -> Result<Settings> {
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
                note: "Seleção salva anteriormente.".into(),
            });
        }
        if !s.contains_key(&o.id) || !o.values.iter().any(|c| c.key == v) {
            set(&mut s, &o.id, o.default());
        }
    }
    let path = controls_file(home);
    if path.is_file() {
        let text = fs::read_to_string(path)?;
        for (id, var) in CONTROL_VARS {
            let o = defs
                .iter()
                .find(|o| o.id == id)
                .ok_or("schema incompleto")?;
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
    Ok(s)
}
// Atomic replacement on Windows, including an existing destination. Keep
// unknown JSON fields, and never erase key bindings or comments in controls.
fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let dir = path.parent().ok_or("arquivo sem pasta")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".victory-launcher-{}-{}.tmp",
        std::process::id(),
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    fs::write(&tmp, data)?;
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
    let old = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            "# Controls: VIctory launcher and F1 menu.\n".into()
        }
        Err(e) => return Err(e.into()),
    };
    let affected: Vec<_> = CONTROL_VARS
        .iter()
        .filter(|(id, _)| changed.iter().any(|v| v == id))
        .collect();
    let mut lines: Vec<String> = old
        .lines()
        .filter(|l| {
            !affected
                .iter()
                .any(|(_, var)| l.split_once('=').is_some_and(|(k, _)| k.trim() == *var))
        })
        .map(str::to_owned)
        .collect();
    for (id, var) in affected {
        let o = defs
            .iter()
            .find(|o| o.id == *id)
            .ok_or("schema incompleto")?;
        if get(s, id) != o.default() {
            lines.push(format!("{var}={}", get(s, id)));
        }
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
    // Windows' question is asked by a hidden PowerShell the launcher does not wait for; a refusal is written down
    // where the player will look for the result.
    let command = format!(
        "try {{ Start-Process -FilePath powershell.exe -Verb RunAs -WindowStyle Hidden -ErrorAction Stop -ArgumentList @({list}) }} catch {{ [void](New-Item -ItemType Directory -Force -Path {dir}); Set-Content -LiteralPath (Join-Path {dir} 'measure-status.txt') -Value 'CANCELLED: Windows did not give administrator rights; nothing was recorded' }}",
        dir = plain(&out)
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

pub fn measure_state(folder: &Path) -> MeasureState {
    let Ok(notes) = fs::read_to_string(folder.join("measure-status.txt")) else {
        return MeasureState::Asking;
    };
    // The recorder's notes are "<timestamp> <text>"; the summary spans several lines, so only the first words of a
    // line count. The launcher's refusal has no timestamp.
    let text = |l: &str| l.split_once(' ').map_or(String::new(), |(_, t)| t.to_owned());
    if notes.starts_with("CANCELLED") {
        return MeasureState::Refused("o Windows não deu permissão de administrador".into());
    }
    if let Some(why) = notes.lines().find_map(|l| text(l).strip_prefix("FAILED: ").map(str::to_owned)) {
        let reason = if why.starts_with("UNTRUSTED_PRESENTMON") {
            "o PresentMon não está numa pasta protegida; instale-o em C:\\Program Files\\PresentMon".to_owned()
        } else if why.starts_with("NOT_ELEVATED") {
            "o gravador não recebeu direitos de administrador".to_owned()
        } else if why.starts_with("OUTDIR_NOT_SAFE") {
            "a pasta de resultados não é segura".to_owned()
        } else if why.starts_with("NO_CSV") {
            "o PresentMon não viu quadros do jogo".to_owned()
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

/// What the status line of the window says about a recording.
pub fn measure_message(state: &MeasureState, folder: &Path) -> String {
    match state {
        MeasureState::Asking => format!("Medição pedida: confirme a permissão do Windows. Resultado em {}.", folder.display()),
        MeasureState::Running(step) => format!("Medindo ({step}). Resultado em {}.", folder.display()),
        MeasureState::Done => format!("Medição gravada em {}.", folder.display()),
        MeasureState::Refused(why) => format!("Medição NÃO gravada: {why}. Detalhes em {}\\measure-status.txt.", folder.display()),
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

pub fn warp_requested(s: &Settings) -> bool { get(s, "framewarp") == "qualify" }

fn warp_choices(s: &Settings) -> Result<()> {
    if get(s, "console") != "series-x" {
        return Err("A qualificação Frame Warp requer Series X. Escolha o console explicitamente.".into());
    }
    if get(s, "sr") != "dlss" || get(s, "dlss") == "off" {
        return Err("A qualificação requer DLSS SR nativo (NGX). Escolha DLSS e um modo de imagem.".into());
    }
    if get(s, "fg") != "0" || !matches!(get(s, "reflex"), "" | "off" | "0") {
        return Err("Desligue FG e Reflex antes da qualificação Frame Warp; nenhuma seleção será alterada automaticamente.".into());
    }
    if get(s, "tudo") == "1" {
        return Err("Desligue o conjunto experimental geral antes da qualificação Frame Warp.".into());
    }
    let card = get(s, "card");
    if !card.is_empty() && !card.contains("RTX") {
        return Err("Frame Warp requer NVIDIA RTX; o suporte exato será conferido pelo NGX ao iniciar.".into());
    }
    Ok(())
}

/// A local preflight only. The engine independently verifies the signature,
/// pinned file, actual adapter/driver support and selected NGX module.
pub fn warp_runtime(root: &Path) -> Result<PathBuf> {
    if root.join("target/release/PREBUILT").is_file() {
        return Err("Este pacote não inclui NGX nativo; a qualificação Frame Warp não está disponível.".into());
    }
    if !root.join("target/diag/victory.exe").is_file() {
        return Err("A qualificação Frame Warp requer o executável de diagnóstico (target/diag/victory.exe).".into());
    }
    let dir = local(root, WARP_LOCAL_DIR).or_else(|| local(root, WARP_RUNTIME)).map(PathBuf::from)
        .ok_or("Defina VICTORY_FRAME_WARP_LOCAL_DIR no local.cmd ou ambiente.")?;
    if !dir.is_absolute() || dir.to_str().is_none() {
        return Err("Use um caminho absoluto para o runtime Frame Warp local.".into());
    }
    // Preserve the user's DOS path spelling for cmd/NGX. The engine pins and
    // canonicalizes the actual DLL independently; no runtime is loaded here.
    let mut file = fs::File::open(dir.join(WARP_DLL))
        .map_err(|_| "Runtime Frame Warp local ausente (nvngx_latewarp.dll).")?;
    if file.metadata()?.len() != WARP_SIZE {
        return Err("Runtime Frame Warp incompatível: tamanho diferente do 310.7.0 qualificado.".into());
    }
    let mut bytes = Vec::with_capacity(WARP_SIZE as usize);
    (&mut file).take(WARP_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != WARP_SIZE || !warp_hash_matches(&bytes) {
        return Err("Runtime Frame Warp incompatível: SHA-256 diferente do 310.7.0 qualificado.".into());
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

fn warp_hash_matches(bytes: &[u8]) -> bool {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut digest = [0u8; 32];
    // SAFETY: Windows' SHA-256 pseudohandle, bounded live input and output.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0,
        bytes.as_ptr(), bytes.len() as u32, digest.as_mut_ptr(), 32) };
    status == 0 && digest == WARP_HASH
}

/// Apply only the selected experimental mode, after the ordinary Rune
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
    let warp = if warp_requested(s) { warp_choices(s)?; Some(warp_runtime(root)?) } else { None };
    // Rune's compiler/runtime are scoped to this operation, not the message
    // pump. No script engine, JIT, background polling or WPF in idle UI.
    let input: HashMap<String, String> = s
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect();
    let ctx = rune::Context::with_default_modules()?;
    let runtime = Arc::new(ctx.runtime()?);
    let mut sources = rune::Sources::new();
    sources.insert(rune::Source::memory(include_str!("launch.rn"))?)?;
    let mut diagnostics = rune::Diagnostics::new();
    let built = rune::prepare(&mut sources)
        .with_context(&ctx)
        .with_diagnostics(&mut diagnostics)
        .build();
    if !diagnostics.is_empty() {
        let mut output = rune::termcolor::Buffer::no_color();
        diagnostics.emit(&mut output, &sources)?;
        if built.is_err() {
            return Err(String::from_utf8_lossy(output.as_slice())
                .into_owned()
                .into());
        }
    }
    let mut vm = rune::Vm::new(runtime, Arc::new(built?));
    let result = vm.call(
        ["environment"],
        (input, root.join("target/release/PREBUILT").is_file()),
    )?;
    let pairs: Vec<(String, String)> = rune::from_value(result)?;
    let mut vars: Vars = pairs.into_iter().collect();
    let xe = get(s, "fg").starts_with("xess");
    let xs = get(s, "sr") == "xess" && get(s, "dlss") != "off";
    let prebuilt = root.join("target/release/PREBUILT").is_file();
    let sdk = sdk(root, home);
    if warp.is_none() && !xe
        && !xs
        && get(s, "dlss") != "off"
        && (get(s, "console") == "series-x" || prebuilt)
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
    Ok(vars)
}
pub fn validate(root: &Path, home: &Path, s: &Settings) -> Result<()> {
    let warp = warp_requested(s);
    if warp { warp_choices(s)?; warp_runtime(root)?; }
    let x = get(s, "console") == "series-x";
    if (get(s, "res") == "1080") == x {
        return Err("Escolha uma resolução compatível com o console.".into());
    }
    let fg = get(s, "fg");
    let sr = get(s, "sr");
    let mode = get(s, "dlss");
    if fg != "0" && (mode == "off" || (sr == "xess" && !fg.starts_with("xess"))) {
        return Err("Geração de quadros requer reconstrução compatível.".into());
    }
    if x && mode == "ultra" {
        return Err("Ultra Performance está disponível somente no Series S.".into());
    }
    if get(s, "vsync") == "1" && fg != "0" {
        return Err("Desative V-Sync ou a geração de quadros.".into());
    }
    if get(s, "screen") == "0" && get(s, "aspect") == "0" {
        return Err("Esticar a imagem requer borderless.".into());
    }
    let card = get(s, "card");
    if matches!(fg, "3" | "4") && !card.is_empty() && !card.contains("RTX 50") {
        return Err("DLSS 3×/4× requer RTX 50.".into());
    }
    // XeSS signature/driver eligibility and SDK downloads stay with the
    // existing qualified legacy workflow; do not silently bypass checks.
    if sr == "xess" || fg.starts_with("xess") {
        return Err("Use o launcher clássico para validar e iniciar XeSS nesta versão.".into());
    }
    if get(s, "res") == "monitor-native" {
        return Err("Use o launcher clássico para validar a resolução física do monitor.".into());
    }
    let prebuilt = root.join("target/release/PREBUILT").is_file();
    if !warp && mode != "off" && (x || prebuilt) && sdk(root, home).is_none() {
        return Err("SDK NVIDIA ausente. Use o launcher clássico para instalar.".into());
    }
    Ok(())
}
pub fn preset(s: &mut Settings, defs: &[OptionDef], index: usize) {
    let ids = [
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
    for o in defs.iter().filter(|o| ids.contains(&o.id.as_str())) {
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
        assert!(warp_choices(&s).is_ok());
        for (key, bad) in [("console", "series-s"), ("dlss", "off"), ("sr", "xess"), ("fg", "2"), ("reflex", "boost"), ("tudo", "1"), ("card", "AMD Radeon")] {
            let mut conflicting = s.clone();
            set(&mut conflicting, key, bad);
            assert!(warp_choices(&conflicting).is_err(), "{key}");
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
    fn rune_launch_policy_preserves_series_x_and_frame_generation() {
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
        assert!(c.contains(&format!(r"New-Item -ItemType Directory -Force -Path 'C:\ProgramData\VIctoryMeasure-1765800000-{}'", std::process::id())) && c.contains("CANCELLED"), "{c}");
        assert!(c.contains(r#"'"D:\VIctory folder\scripts\measure.ps1"'"#), "{c}");
        assert!(c.contains(r#"'"C:\Users\a b\AppData\Local\victory\panel.json"'"#), "{c}");
        assert!(c.contains(r#"'"D:\tools\PresentMon.exe|C:\Program Files\PresentMon\PresentMon.exe"'"#), "{c}");
        assert!(c.contains("'-SinceUnix','1765800000'"), "{c}");
        let (_, quoted) = measure_launch(root, Path::new("C:/it's"), common, &[PathBuf::from("D:/p.exe")], 1);
        assert!(quoted[2].contains("it''s"), "an apostrophe is doubled inside a single-quoted PowerShell string");
    }

    #[test]
    fn the_window_tells_the_player_why_a_recording_did_not_happen() {
        let dir = std::env::temp_dir().join(format!("victory-ms-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("measure-status.txt");
        assert_eq!(measure_state(&dir), MeasureState::Asking);
        fs::write(&file, "2026-01-01T12:00:00 waiting for the game\n").unwrap();
        assert_eq!(measure_state(&dir), MeasureState::Running("waiting for the game".into()));
        fs::write(&file, "2026-01-01T12:00:05 FAILED: UNTRUSTED_PRESENTMON: 'D:\\x' can be changed by S-1-5-32-545. Put PresentMon in C:\\Program Files\\PresentMon.\n").unwrap();
        let state = measure_state(&dir);
        let MeasureState::Refused(why) = &state else { panic!("{state:?}") };
        assert!(why.contains("PresentMon") && why.contains("Program Files"), "{why}");
        assert!(measure_message(&state, &dir).starts_with("Medição NÃO gravada"));
        fs::write(&file, "CANCELLED: Windows did not give administrator rights; nothing was recorded").unwrap();
        assert!(matches!(measure_state(&dir), MeasureState::Refused(w) if w.contains("administrador")));
        fs::write(&file, "2026-01-01T12:00:05 game pid 1\n2026-01-01T12:09:00 done\n2026-01-01T12:09:00 rows in the CSV: 10\nFAILED: not a note\n").unwrap();
        assert_eq!(measure_state(&dir), MeasureState::Done);
        assert!(measure_message(&MeasureState::Done, &dir).starts_with("Medição gravada"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn packaged_series_s_uses_streamline_not_ngx() {
        let defs = schema().unwrap();
        let mut settings = Settings::new();
        for o in &defs {
            set(&mut settings, &o.id, o.default());
        }
        let input: HashMap<String, String> = settings
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        let ctx = rune::Context::with_default_modules().unwrap();
        let mut sources = rune::Sources::new();
        sources
            .insert(rune::Source::memory(include_str!("launch.rn")).unwrap())
            .unwrap();
        let unit = rune::prepare(&mut sources)
            .with_context(&ctx)
            .build()
            .unwrap();
        let mut vm = rune::Vm::new(Arc::new(ctx.runtime().unwrap()), Arc::new(unit));
        let value = vm.call(["environment"], (input, true)).unwrap();
        let pairs: Vec<(String, String)> = rune::from_value(value).unwrap();
        let e: Vars = pairs.into_iter().collect();
        assert_eq!(e["VICTORY_CONSOLE"], "series-s");
        assert_eq!(e["VICTORY_DLSS"], "1");
        assert_eq!(e["VICTORY_STREAMLINE_PRESENT"], "1");
        assert_eq!(e["VICTORY_FRAMEGEN"], "0");
        assert!(!e.contains_key("VICTORY_NATIVE_1440P"));
    }
}
