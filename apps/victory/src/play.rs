//! `victory play`, and `victory` started with no command at all (a double
//! click): the title with the settings this fork plays with, so that the
//! program alone, put beside the title's executable, is all
//! there is to start. What `Play-VIctory.cmd` does, built in (its speed defaults are the file `play-defaults.txt`).
//!
//! Nothing is written beside the program or into the title's folder: the
//! settings the F1 menu saves (`victory-settings.txt`), the logs and NVIDIA's
//! files are kept under `%LOCALAPPDATA%\victory`, where the caches and the
//! saves already are.
//!
//! NVIDIA's DLSS and frame generation files are NVIDIA's and are not part of
//! this program. Where they are missing, the first start asks once whether to
//! fetch them from NVIDIA's own GitHub (`victory get-dlss` does it later);
//! without them the title runs with its own upscaling.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The title's executable, looked for beside this program.
const GAME: &str = "game_scarlett_master.exe";

/// `scripts\get-nvidia-sdks.ps1`, run by Windows PowerShell.
const FETCH: &str = include_str!("../../../scripts/get-nvidia-sdks.ps1");

/// The speed defaults of every start, one file for this program and `Play-VIctory.cmd`
/// (`NAME=VALUE` lines, `#` comments), so that a start from any launcher runs the same layer.
const DEFAULTS: &str = include_str!("../play-defaults.txt");

/// The pairs of [`DEFAULTS`].
fn defaults() -> impl Iterator<Item = (&'static str, &'static str)> {
    DEFAULTS.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| l.split_once('='))
}

/// Path settings a start keeps from its surroundings; every other
/// `VICTORY_...` variable is cleared before the settings are put in (a
/// restart from the menu inherits the last run's).
const KEPT: &[&str] = &[
    "VICTORY_CONFIG",
    "VICTORY_GAME_DIR",
    "VICTORY_CACHE_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_STREAMLINE_DIR",
    "VICTORY_DLSS_DIR",
    "VICTORY_XESS_DIR",
    // The unlock of multi frame generation (`victory_gpu::mfg`).
    "VICTORY_MFG_UNLOCK",
    "VICTORY_MFG_UNLOCKER_DLL",
    "VICTORY_LOG",
    "VICTORY_PRELOAD_AUTO",
];

const RESOLUTIONS: [&str; 5] = ["1440", "1080to1440", "4k", "wide", "ultrawide"];
const DLSS_MODES: [&str; 5] = ["off", "dlaa", "quality", "balanced", "performance"];

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct Play {
    /// The title's executable. Without it: the file `GAME` names, beside
    /// this program, else in the current folder.
    exe: Option<PathBuf>,
    /// The Series S profile (1280x720 inside: faster, softer).
    #[arg(long)]
    series_s: bool,
    /// The PS5 Pro quality profile: Series X with more detail written to the title's settings (see `ps5_pro`;
    /// about 1 GiB more video memory, 12 GB cards and up).
    #[arg(long, conflicts_with = "series_s")]
    ps5_pro: bool,
    /// 1440: output and scene 2560x1440; 1080to1440: scene 1920x1080
    /// upscaled by the title; 4k: the stock 3840x2160 output; wide: the Series X
    /// output and scene made for 5120x1440 (32:9), the interface kept 16:9 in the
    /// middle (VICTORY_DISPLAY_WIDE; another size: --set VICTORY_DISPLAY_WIDE=2560x1080
    /// with --res 1440); ultrawide: the same at 3440x1440 (21:9).
    #[arg(long, default_value = "1440", value_parser = RESOLUTIONS)]
    res: String,
    /// DLSS in place of the title's upscaling (needs NVIDIA's files).
    #[arg(long, default_value = "quality", value_parser = DLSS_MODES)]
    dlss: String,
    /// DLSS frame generation on from the start: frames shown for each one
    /// rendered, 2 to 6. Without it, it is ready and the F1 menu switches it.
    #[arg(long, value_parser = clap::value_parser!(u32).range(2..=6))]
    framegen: Option<u32>,
    /// Use Intel XeSS SR instead of DLSS, at the --dlss mode's input extent.
    #[arg(long, conflicts_with = "framegen")]
    xess_sr: bool,
    /// Intel XeSS-FG 2x instead of NVIDIA frame generation.
    #[arg(long, conflicts_with_all = ["framegen", "xess_adaptive"])]
    xess_fg: bool,
    /// Experimental adaptive XeSS frame generation.
    #[arg(long, conflicts_with = "framegen")]
    xess_adaptive: bool,
    /// XeSS-FG HUD treatment (interpolate may affect the HUD).
    #[arg(long, value_parser = ["auto", "interpolate"])]
    xess_ui: Option<String>,
    /// Experimental deferred XeSS-FG resource tagging.
    #[arg(long)]
    xess_defer_tag: bool,
    /// Frame generation not made ready at the start.
    #[arg(long)]
    no_framegen_ready: bool,
    /// Frames a second at most (60: the pace of the defaults; 30: the title's own rate; 1000: no cap).
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=1000))]
    fps: u32,
    /// Add or override a switch, as often as needed: `--set VICTORY_X=1`.
    #[arg(long = "set", value_name = "NAME=VALUE")]
    more: Vec<String>,
    /// Make every shader before the title starts (`victory preload`, as the
    /// F1 menu's "PRELOAD SHADERS" does): a while, maybe long.
    #[arg(long)]
    pub(crate) preload: bool,
    /// Print the settings this start would use, and stop: nothing is
    /// written and the title is not started.
    #[arg(long)]
    dry_run: bool,
}

/// What a preload is, said before it begins.
pub(crate) fn explain_preload() {
    println!();
    println!("Preloading shaders: every shader of the title is translated, then the pipelines the game");
    println!("made in earlier runs are built, and those it needs while loading are stored where it loads");
    println!("them from at the start, so it does not stop to make them while you play.");
    println!("At the end the graphics driver is given time for its own best code of them.");
    println!("This takes a while, and possibly a long time, depending on your hardware (CPU above all).");
    println!("What is done is kept: stopped (close this window), the next preload goes on from there.");
    println!("A later update of this build, or a new graphics driver, may need a new preload.");
    println!();
}

/// Runs `victory preload` over the title's folder with this start's settings
/// (the translations depend on them), then lets the start go on, whatever came of it.
/// With `if_needed`, skips when already preloaded and keeps preload warnings in `logs\preload.log`.
pub(crate) fn preload(exe: &Path, if_needed: bool) {
    let folder = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let began = std::time::Instant::now();
    let stderr = if if_needed {
        home()
            .ok()
            .and_then(|h| {
                let logs = h.join("logs");
                std::fs::create_dir_all(&logs).ok()?;
                std::fs::File::create(logs.join("preload.log")).ok()
            })
            .map_or_else(std::process::Stdio::inherit, std::process::Stdio::from)
    } else {
        std::process::Stdio::inherit()
    };
    let done = std::env::current_exe().and_then(|program| {
        let mut cmd = std::process::Command::new(program);
        cmd.arg("preload");
        if if_needed {
            cmd.arg("--if-needed");
        }
        cmd.arg(&folder)
            // Its own lines in this window; the start's log is the title's.
            .env_remove("VICTORY_LOG_FILE")
            .stderr(stderr)
            .status()
    });
    let minutes = began.elapsed().as_secs_f64() / 60.0;
    match done {
        Ok(s) if s.success() => {
            if !if_needed || minutes >= 0.05 {
                println!("Shaders preloaded in {minutes:.1} min. Starting the game.");
            }
        }
        Ok(s) => println!("The preload stopped ({s}) after {minutes:.1} min; what it did is kept. Starting the game."),
        Err(e) => println!("The preload did not start ({e}). Starting the game."),
    }
}

/// `%LOCALAPPDATA%\victory`.
fn home() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").context("no %LOCALAPPDATA% to keep settings and logs in")?;
    Ok(PathBuf::from(base).join("victory"))
}

/// Where `victory get-dlss` puts NVIDIA's files.
fn nvidia_home() -> Result<PathBuf> {
    Ok(home()?.join("nvidia-sdk"))
}

fn has_streamline(dir: &Path) -> bool {
    dir.join("sl.interposer.dll").is_file()
}

/// The folder with NVIDIA's files: the one `VICTORY_STREAMLINE_DIR` names,
/// where `get-dlss` puts them, or beside this program (a repository's
/// `nvidia-sdk`, or the files themselves).
fn streamline_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("VICTORY_STREAMLINE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = nvidia_home().ok().map(|d| d.join("Streamline").join("bin").join("x64"));
    let beside = [here.join("nvidia-sdk").join("Streamline").join("bin").join("x64"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_streamline(d))
}

/// The lines `NAME=value` of the menu's file.
fn parse_menu(text: &str) -> Vec<(String, String)> {
    victory_policy::parse_menu_lines(text)
}

/// The settings of a start and whether it is the Series S profile: the
/// options, what the menu saved over them (`menu`), `--set` over both.
/// `streamline`: the folder with NVIDIA's files, if there is one.
fn settings(o: &Play, menu: &[(String, String)], streamline: Option<&Path>) -> (BTreeMap<String, String>, bool) {
    let saved = |k: &str| menu.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let series_s = saved("VICTORY_MENU_CONSOLE").map_or(o.series_s, |c| c == "series-s");
    let ps5_pro = !series_s && saved("VICTORY_MENU_CONSOLE").map_or(o.ps5_pro, |c| c == "ps5-pro");
    let res = saved("VICTORY_MENU_RES").filter(|r| RESOLUTIONS.contains(r)).unwrap_or(&o.res);
    let dlss = saved("VICTORY_MENU_DLSS").filter(|d| DLSS_MODES.contains(d)).unwrap_or(&o.dlss);
    let raw = |key: &str| o.more.iter().filter_map(|m| m.split_once('=')).rev().find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim());
    let saved_fg = saved("VICTORY_MENU_FRAMEGEN");
    let adaptive = raw("VICTORY_XESS_ADAPTIVE").map_or(o.xess_adaptive || (!o.xess_fg && o.framegen.is_none() && saved_fg == Some("xess-adaptive")), |v| v == "1");
    let xess_requested = raw("VICTORY_XESS_FG").map_or(o.xess_fg || adaptive || (o.framegen.is_none() && saved_fg.is_some_and(|v| v.starts_with("xess"))), |v| v == "1");
    let selected_xess_sr = raw("VICTORY_XESS_SR").map_or(o.xess_sr || (o.framegen.is_none() && saved("VICTORY_MENU_SR") == Some("xess")), |v| v == "1");
    let xess_sr = selected_xess_sr && dlss != "off";
    // 0: off; 2 to 6: that many frames shown for each one rendered (1, from an older file: 2).
    let (mut framegen, mut times) = (o.framegen.is_some(), o.framegen.unwrap_or(2));
    if let Some(saved) = saved_fg.filter(|v| !v.starts_with("xess")) {
        let n = saved.parse::<u32>().ok().filter(|n| (1..=6).contains(n));
        framegen = n.is_some();
        if let Some(n) = n.filter(|n| *n >= 2) {
            times = n;
        }
    }
    let fps = saved("VICTORY_MENU_FPS")
        .and_then(|f| f.parse::<u32>().ok())
        .filter(|f| (1..=1000).contains(f))
        .unwrap_or(o.fps);

    let mut s: BTreeMap<String, String> = defaults().map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    // The defaults pace the title at 60 (VICTORY_FRAME_INTERVAL_MS, which wins over the _US below and patches the
    // title's own rate): another rate takes that out and the clock of ours below alone sets it.
    if fps != 60 {
        s.remove("VICTORY_FRAME_INTERVAL_MS");
    }
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    if !series_s {
        match res {
            "1440" => set("VICTORY_NATIVE_1440P", "1"),
            "1080to1440" => set("VICTORY_RENDER_1080P", "1"),
            "wide" => {
                set("VICTORY_NATIVE_1440P", "1");
                set("VICTORY_DISPLAY_WIDE", "5120x1440");
            }
            // 21:9, made the same way as 32:9
            "ultrawide" => {
                set("VICTORY_NATIVE_1440P", "1");
                set("VICTORY_DISPLAY_WIDE", "3440x1440");
            }
            _ => {}
        }
    }
    let (mut dlss_on, mut framegen_x) = (false, None);
    if xess_sr {
        dlss_on = true;
        set("VICTORY_DLSS", "0");
        set("VICTORY_DLSS_MODE", dlss);
    } else if xess_requested && dlss != "off" {
        dlss_on = true;
        set("VICTORY_DLSS", "ngx");
        set("VICTORY_DLSS_MODE", dlss);
    } else if dlss != "off"
        && let Some(dir) = streamline
    {
        dlss_on = true;
        set("VICTORY_DLSS", "1");
        set("VICTORY_DLSS_MODE", dlss);
        set("VICTORY_STREAMLINE_DIR", &dir.to_string_lossy());
        if framegen {
            framegen_x = Some(times);
        } else if !o.no_framegen_ready {
            framegen_x = Some(0); // ready, off
        }
        if let Some(x) = framegen_x {
            set("VICTORY_FRAMEGEN", "1");
            set("VICTORY_FRAMEGEN_X", &x.to_string());
            // Frame generation takes 1.5 to 2 GB of the card's memory, which the layer
            // otherwise fills with textures: on from the start it is left a fifth of the
            // budget; ready but off, a little less is held back.
            set("VICTORY_TEXTURE_ROOM_PERCENT", if framegen { "80" } else { "86" });
        }
    }
    set("VICTORY_FRAME_INTERVAL_US", &(1_000_000.0 / f64::from(fps)).round().to_string());
    set("VICTORY_XESS_FG", if xess_requested { "1" } else { "0" });
    set("VICTORY_XESS_SR", if xess_sr { "1" } else { "0" });
    set("VICTORY_XESS_ADAPTIVE", if adaptive { "1" } else { "0" });
    set("VICTORY_XESS_UI", o.xess_ui.as_deref().or(saved("VICTORY_XESS_UI")).unwrap_or("auto"));
    set("VICTORY_XESS_DEFER_TAG", if o.xess_defer_tag || saved("VICTORY_XESS_DEFER_TAG") == Some("1") { "1" } else { "0" });
    for (k, v) in menu.iter().filter(|(k, _)| !k.starts_with("VICTORY_MENU_") && !["VICTORY_XESS_FG", "VICTORY_XESS_SR", "VICTORY_XESS_ADAPTIVE", "VICTORY_XESS_UI", "VICTORY_XESS_DEFER_TAG"].contains(&k.as_str())) {
        if v.is_empty() {
            s.remove(k);
        } else {
            s.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in o.more.iter().filter_map(|m| m.split_once('=')) {
        s.insert(k.trim().to_owned(), v.trim().to_owned());
    }
    // `--set VICTORY_TITLE_DIR` is not passed on either (`drop_title_dir`): a start uses what the executable holds.
    s.remove("VICTORY_TITLE_DIR");
    // After the saved switches and explicit overrides: only one present proxy can own the swap chain.
    let xess = s.get("VICTORY_XESS_FG").is_some_and(|v| v == "1");
    let xess_sr = s.get("VICTORY_XESS_SR").is_some_and(|v| v == "1") && dlss != "off";
    s.insert("VICTORY_XESS_SR".to_owned(), if xess_sr { "1" } else { "0" }.to_owned());
    if xess_sr {
        dlss_on = true;
        s.insert("VICTORY_DLSS".to_owned(), "0".to_owned());
        s.entry("VICTORY_DLSS_MODE".to_owned()).or_insert_with(|| dlss.to_owned());
    } else if xess {
        dlss_on = s.get("VICTORY_DLSS").map_or(dlss != "off", |v| v == "1" || v == "ngx");
        s.insert("VICTORY_DLSS".to_owned(), if dlss_on { "ngx" } else { "0" }.to_owned());
        if dlss_on {
            s.entry("VICTORY_DLSS_MODE".to_owned()).or_insert_with(|| dlss.to_owned());
        }
    }
    if xess || xess_sr {
        for key in ["VICTORY_FRAMEGEN", "VICTORY_FRAME_GEN", "VICTORY_REFLEX", "VICTORY_STREAMLINE_PRESENT", "VICTORY_DLSS_RR"] {
            s.insert(key.to_owned(), "0".to_owned());
        }
    }
    // For the menu: what it shows as the current choices.
    if !xess {
        s.insert("VICTORY_XESS_ADAPTIVE".to_owned(), "0".to_owned());
        s.insert("VICTORY_XESS_DEFER_TAG".to_owned(), "0".to_owned());
        s.insert("VICTORY_XESS_UI".to_owned(), "auto".to_owned());
    }
    let adaptive = s.get("VICTORY_XESS_ADAPTIVE").is_some_and(|v| v == "1");
    let menu_dlss = if (xess || xess_sr) && dlss_on {
        s.get("VICTORY_DLSS_MODE").filter(|v| DLSS_MODES.contains(&v.as_str())).cloned().unwrap_or_else(|| dlss.to_owned())
    } else if dlss_on { dlss.to_owned() } else { "off".to_owned() };
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("VICTORY_MENU_CONSOLE", if series_s { "series-s" } else if ps5_pro { "ps5-pro" } else { "series-x" });
    set("VICTORY_MENU_RES", res);
    set("VICTORY_MENU_SR", if selected_xess_sr { "xess" } else { "dlss" });
    set("VICTORY_MENU_DLSS", &menu_dlss);
    set("VICTORY_MENU_FRAMEGEN", &if xess { if adaptive { "xess-adaptive" } else { "xess" }.to_owned() } else { framegen_x.unwrap_or(0).to_string() });
    set("VICTORY_MENU_FPS", &fps.to_string());
    (s, series_s)
}

fn validate_xess_settings(s: &BTreeMap<String, String>, ngx_built_in: bool) -> Result<()> {
    if s.get("VICTORY_XESS_FG").is_some_and(|v| v == "1") && !s.get("VICTORY_XESS_SR").is_some_and(|v| v == "1") {
        anyhow::ensure!(ngx_built_in, "XeSS-FG with DLSS SR needs standalone NGX; this build has none. Choose XeSS SR instead");
        anyhow::ensure!(s.get("VICTORY_DLSS").is_some_and(|v| v == "ngx"), "XeSS-FG requires super resolution; choose a mode instead of off");
    }
    Ok(())
}

/// `year-month-day-hour-minute-second` (UTC) of `seconds` since 1970.
fn stamp(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // (Howard Hinnant's civil-from-days.)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// A new log file's name under `logs`, the ten newest of ours kept. The
/// process id is part of it: two starts in one second (a test beside a
/// player's own start, 2026-11-26) had the same name, and one of them was
/// left without a log.
fn log_file(logs: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(logs).with_context(|| format!("creating {}", logs.display()))?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("play-")))
        .collect();
    old.sort();
    for gone in old.iter().rev().skip(9) {
        let _ = std::fs::remove_file(gone);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Ok(logs.join(format!("play-{}-{}.log", stamp(now), std::process::id())))
}

/// Runs the fetcher: NVIDIA's files from NVIDIA's GitHub into `to`.
fn fetch(to: &Path, adapter: Option<&str>) -> Result<()> {
    run_fetcher(to, adapter, &[])?;
    anyhow::ensure!(
        has_streamline(&to.join("Streamline").join("bin").join("x64")),
        "NVIDIA's files did not arrive (see above); the title runs without DLSS and frame generation"
    );
    Ok(())
}

/// What the fetch script dot-sources: the unlocker's rules and the card table.
const FETCH_ARCH: &str = include_str!("../../../scripts/gpu-arch.ps1");
const FETCH_TABLE: &str = include_str!("../../../scripts/gpu-arch.txt");

/// The fetch script, run with `more` after its folder and the card. It fetches
/// nothing that is not NVIDIA's unless `more` says `-Unlocker`.
fn run_fetcher(to: &Path, adapter: Option<&str>, more: &[&str]) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-nvidia-sdks.ps1");
    let beside = [(to.join("gpu-arch.ps1"), FETCH_ARCH), (to.join("gpu-arch.txt"), FETCH_TABLE)];
    for (file, text) in std::iter::once(&(script.clone(), FETCH)).chain(&beside) {
        std::fs::write(file, text).with_context(|| format!("writing {}", file.display()))?;
    }
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        // The card `VICTORY_ADAPTER` names: the script would take the first one.
        .arg("-Card")
        .arg(card_arch(adapter).name())
        .args(more)
        .status()
        .context("starting Windows PowerShell")?;
    for file in std::iter::once(&script).chain(beside.iter().map(|(file, _)| file)) {
        let _ = std::fs::remove_file(file);
    }
    anyhow::ensure!(status.success(), "the download script failed (see above)");
    Ok(())
}

/// The generation of the NVIDIA card, or of the one `adapter` names
/// (`victory_gpu::mfg::nvidia_card`; nothing is kept).
fn card_arch(adapter: Option<&str>) -> victory_policy::gpu::Arch {
    #[cfg(windows)]
    return victory_gpu::mfg::nvidia_card(adapter).arch;
    #[cfg(not(windows))]
    {
        let _ = adapter;
        victory_policy::gpu::Arch::Other
    }
}

/// What a start's settings say of `key`: the computed ones (the menu's file,
/// `--set`), else the environment's where a start keeps it.
fn said(s: &BTreeMap<String, String>, key: &str) -> Option<String> {
    s.get(key)
        .cloned()
        .or_else(|| KEPT.contains(&key).then(|| std::env::var(key).ok()).flatten())
        .filter(|v| !v.is_empty())
}

/// Whether the card needs the MFG Unlocker (`victory_gpu::mfg`), the unlock is
/// not off and the unlocker is not here.
fn unlocker_wanted(s: &BTreeMap<String, String>) -> bool {
    use victory_policy::gpu::Unlock;
    // The player's own file as it is; ours only if it is the pinned release's.
    let there = match said(s, "VICTORY_MFG_UNLOCKER_DLL") {
        Some(own) => PathBuf::from(own).is_file(),
        None => home().is_ok_and(|h| pinned_unlocker(&h.join("mfg-unlocker").join("MFGUnlocker.dll"))),
    };
    !there
        && Unlock::parse(said(s, "VICTORY_MFG_UNLOCK").as_deref()) != Unlock::Off
        && card_arch(said(s, "VICTORY_ADAPTER").as_deref()).needs_unlocker()
}

fn pinned_unlocker(file: &Path) -> bool {
    #[cfg(windows)]
    return victory_gpu::mfg::is_pinned_unlocker(file);
    #[cfg(not(windows))]
    {
        let _ = file;
        false
    }
}

/// Asks for the one file that is not NVIDIA's, naming it; only a typed yes
/// fetches it. A no is kept and not asked again at a start (`asked_for`:
/// `get-dlss`, which the player ran to fetch, asks all the same).
fn offer_unlocker(s: &BTreeMap<String, String>, asked_for: bool) {
    let Ok(to) = nvidia_home() else { return };
    let declined = to.join("unlocker-declined");
    if !unlocker_wanted(s) || (declined.exists() && !asked_for) || !std::io::stdin().is_terminal() {
        return;
    }
    println!("For this RTX 30/20 card, DLSS frame generation needs one more file, which is not NVIDIA's:");
    println!("MFG Unlocker 1.7.3 by dashdogy (MIT licence, unofficial), from github.com/dashdogy/MFG-Unlocker (6 MB).");
    print!("Download MFG Unlocker now? Frame generation stays off until you choose it. [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if !answer.trim().to_ascii_lowercase().starts_with('y') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `victory get-dlss` asks again\r\n");
        return;
    }
    let adapter = said(s, "VICTORY_ADAPTER");
    match run_fetcher(&to, adapter.as_deref(), &["-UnlockerOnly", "-Unlocker"]) {
        Ok(()) => drop(std::fs::remove_file(&declined)),
        Err(e) => println!("{e:#}"),
    }
}

/// `victory get-dlss`.
pub(crate) fn get_dlss() -> Result<()> {
    let to = nvidia_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    // What a start would use: the menu's file, else the environment.
    let mut s: BTreeMap<String, String> = std::env::vars().filter(|(k, _)| k.starts_with("VICTORY_")).collect();
    s.extend(parse_menu(&std::fs::read_to_string(home()?.join("victory-settings.txt")).unwrap_or_default()));
    fetch(&to, said(&s, "VICTORY_ADAPTER").as_deref())?;
    offer_unlocker(&s, true);
    Ok(())
}

/// Asks once, at a start without NVIDIA's files, whether to fetch them.
fn offer_dlss() {
    let Ok(to) = nvidia_home() else { return };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No NVIDIA files: running without DLSS and frame generation (`victory get-dlss` fetches them).");
        return;
    }
    println!("NVIDIA's DLSS and frame generation files are not on this PC yet. They are NVIDIA's own,");
    println!("under NVIDIA's licences, and come from github.com/NVIDIA-RTX/Streamline (about 70 MB, once).");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `victory get-dlss` fetches them\r\n");
        println!("Not downloaded. `victory get-dlss` does it later; the title runs with its own upscaling.");
    } else if let Err(e) = fetch(&to, None) {
        println!("{e:#}");
    }
}

/// What a start needs once its settings are in the environment.
pub(crate) struct Ready {
    pub(crate) exe: PathBuf,
    pub(crate) series_s: bool,
    pub(crate) ps5_pro: bool,
}

/// A `VICTORY_TITLE_DIR` saved by an earlier launcher must not put an older copy of the title's facts or files in
/// place of the executable's own: as `Play-VIctory.cmd` does, a start drops it.
fn drop_title_dir() {
    if std::env::var_os("VICTORY_TITLE_DIR").is_none() {
        return;
    }
    // SAFETY: the first thing this process does: no other thread of ours runs yet.
    unsafe { std::env::remove_var("VICTORY_TITLE_DIR") };
    println!("VICTORY_TITLE_DIR is not passed on: the title facts are the executable's own.");
}

/// Finds the title, puts the settings into the environment and names the
/// log file (`VICTORY_LOG_FILE`). Called first thing, before any thread of
/// ours is started and before logging is set up.
pub(crate) fn prepare(o: &Play) -> Result<Ready> {
    // Before anything reads the title facts: they are chosen once.
    drop_title_dir();
    let program = std::env::current_exe().context("this program's own path")?;
    let here = program.parent().map(Path::to_path_buf).unwrap_or_default();
    let in_game_dir = std::env::var_os("VICTORY_GAME_DIR").filter(|v| !v.is_empty()).map(|d| PathBuf::from(d).join(GAME));
    let exe = match &o.exe {
        Some(exe) => exe.clone(),
        None => [here.join(GAME), PathBuf::from(GAME)].into_iter().chain(in_game_dir).find(|p| p.is_file()).with_context(|| {
            format!(
                "no {GAME} beside this program ({}): put the program into your own dump's folder, \
                 set VICTORY_GAME_DIR to it, or name the title's executable (`victory play <path to {GAME}>`)",
                here.display()
            )
        })?,
    };
    anyhow::ensure!(exe.is_file(), "no {}", exe.display());
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    // (Windows' own long form `\\?\C:\...` back to the plain one.)
    let exe = PathBuf::from(exe.to_string_lossy().trim_start_matches(r"\\?\").to_owned());

    let home = home()?;
    let menu_file = home.join("victory-settings.txt");
    let menu = parse_menu(&std::fs::read_to_string(&menu_file).unwrap_or_default());
    let wants_dlss = menu
        .iter()
        .rev()
        .find(|(k, _)| k == "VICTORY_MENU_DLSS")
        .map_or(o.dlss.as_str(), |(_, v)| v.as_str())
        != "off";
    // The selected XeSS provider uses NGX SR instead of the Streamline download.
    let (probe, _) = settings(o, &menu, None);
    let xess_fg = probe.get("VICTORY_XESS_FG").is_some_and(|v| v == "1");
    let xess_sr = probe.get("VICTORY_XESS_SR").is_some_and(|v| v == "1");
    let xess = xess_fg || xess_sr;
    if wants_dlss && !xess && !o.dry_run && streamline_dir(&here).is_none() {
        offer_dlss();
    }
    let streamline = streamline_dir(&here);
    let (mut s, series_s) = settings(o, &menu, streamline.as_deref());
    let with_streamline = streamline.is_some();
    validate_xess_settings(&s, victory_gpu::dlss::built_in())?;
    if xess {
        let repo = here.parent().and_then(Path::parent).unwrap_or(&here);
        let cwd = std::env::current_dir()?;
        let has_xess = |d: &Path| (!xess_fg || (d.join("libxess_fg.dll").is_file() && d.join("libxell.dll").is_file())) && (!xess_sr || d.join("libxess.dll").is_file());
        let path = s.get("VICTORY_XESS_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)
            .or_else(|| std::env::var_os("VICTORY_XESS_DIR").filter(|v| !v.is_empty()).map(PathBuf::from))
            .or_else(|| [here.clone(), repo.join("third_party/xess/bin"), cwd.join("third_party/xess/bin")].into_iter().find(|d| has_xess(d)))
            .unwrap_or_else(|| cwd.join("third_party/xess/bin"));
        let path = cwd.join(path);
        anyhow::ensure!(has_xess(&path), "XeSS SDK 3.0.2 DLLs missing in {}; run scripts/xess/fetch.ps1 or set VICTORY_XESS_DIR", path.display());
        s.insert("VICTORY_XESS_DIR".to_owned(), path.to_string_lossy().into_owned());
        if s.get("VICTORY_DLSS").is_some_and(|v| v == "ngx") && !s.contains_key("VICTORY_DLSS_DIR") {
            let path = std::env::var_os("VICTORY_DLSS_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)
                .or_else(|| [here.clone(), repo.join("third_party/dlss/lib/Windows_x86_64/rel"), repo.join("third_party/streamline/bin/x64"), cwd.join("third_party/dlss/lib/Windows_x86_64/rel"), cwd.join("third_party/streamline/bin/x64")].into_iter().chain(streamline).find(|d| d.join("nvngx_dlss.dll").is_file()));
            if let Some(path) = path {
                s.insert("VICTORY_DLSS_DIR".to_owned(), path.to_string_lossy().into_owned());
            }
        }
        if let Some(dir) = s.get("VICTORY_DLSS_DIR").filter(|_| !xess_sr) {
            let path = cwd.join(dir);
            anyhow::ensure!(path.join("nvngx_dlss.dll").is_file(), "DLSS SR DLL missing in {}; check VICTORY_DLSS_DIR", path.display());
            s.insert("VICTORY_DLSS_DIR".to_owned(), path.to_string_lossy().into_owned());
        }
    }
    if o.dry_run {
        for (k, v) in &s {
            println!("{k}={v}");
        }
        std::process::exit(0);
    }
    // After the settings: the menu's file and `--set` say the card and the switch.
    if wants_dlss && !xess && with_streamline {
        offer_unlocker(&s, false);
    }
    // A factor given on this command line is a choice made now (`victory_gpu::mfg`).
    let set_factor = o.more.iter().filter_map(|m| m.split_once('=')).rev().find(|(k, _)| k.trim() == "VICTORY_FRAMEGEN_X");
    if let Some(factor) = set_factor.and_then(|(_, v)| v.trim().parse().ok()).or(o.framegen) {
        #[cfg(windows)]
        victory_gpu::mfg::chose(factor);
        #[cfg(not(windows))]
        let _: u32 = factor;
    }
    crate::title_check::run(&exe)?;
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    // Where the menu saves, and how it starts the title again (`--set` is not carried over).
    let mut menu_args = vec!["play".to_owned(), exe.to_string_lossy().into_owned()];
    if o.no_framegen_ready {
        menu_args.push("--no-framegen-ready".to_owned());
    }
    s.insert("VICTORY_MENU_FILE".to_owned(), menu_file.to_string_lossy().into_owned());
    s.insert("VICTORY_MENU_PLAY".to_owned(), program.to_string_lossy().into_owned());
    s.insert("VICTORY_MENU_ARGS".to_owned(), json_string_array(&menu_args));
    let log = log_file(&home.join("logs"))?;
    let ps5_pro = s.get("VICTORY_MENU_CONSOLE").is_some_and(|c| c == "ps5-pro");
    let console = if series_s { "series-s" } else if ps5_pro { "ps5-pro" } else { "series-x" };
    let line: Vec<String> = s.iter().map(|(k, v)| format!("{k}={v}")).collect();
    std::fs::write(&log, format!("# console={console} build=release switches: {}\n", line.join(" ")))
        .with_context(|| format!("writing {}", log.display()))?;
    println!("Log: {}", log.display());
    s.insert("VICTORY_LOG_FILE".to_owned(), log.to_string_lossy().into_owned());

    let leftover: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| k.starts_with("VICTORY_") && !KEPT.contains(&k.as_str()))
        .collect();
    // SAFETY: the first thing this process does: no other thread of ours runs yet.
    unsafe {
        for k in leftover {
            std::env::remove_var(k);
        }
        for (k, v) in &s {
            std::env::set_var(k, v);
        }
    }
    Ok(Ready { exe, series_s, ps5_pro })
}

/// Encodes `items` as a compact JSON string array without pulling in `serde_json`.
fn json_string_array(items: &[String]) -> String {
    use std::fmt::Write;
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        for ch in item.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\x08' => out.push_str("\\b"),
                '\x0c' => out.push_str("\\f"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
    out.push(']');
    out
}

/// After a start that went wrong in a window of its own (a double click):
/// the text stays until a key is pressed.
pub(crate) fn hold_window() {
    if std::io::stdin().is_terminal() {
        print!("Press Enter to close this window.");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Play {
        Play {
            exe: None,
            series_s: false,
            ps5_pro: false,
            res: "1440".to_owned(),
            dlss: "quality".to_owned(),
            framegen: None,
            xess_sr: false,
            xess_fg: false,
            xess_adaptive: false,
            xess_ui: None,
            xess_defer_tag: false,
            no_framegen_ready: false,
            fps: 60,
            more: Vec::new(),
            preload: false,
            dry_run: false,
        }
    }

    #[test]
    fn a_plain_start_is_the_launchers() {
        let dir = Path::new(r"C:\nvidia");
        let (s, series_s) = settings(&options(), &[], Some(dir));
        assert!(!series_s);
        // (frame generation ready holds a little card memory back: the one default it changes)
        for (k, v) in defaults().filter(|(k, _)| *k != "VICTORY_TEXTURE_ROOM_PERCENT") {
            assert_eq!(s.get(k).map(String::as_str), Some(v), "{k}");
        }
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("VICTORY_NATIVE_1440P"), Some("1"));
        assert_eq!((get("VICTORY_DLSS"), get("VICTORY_DLSS_MODE")), (Some("1"), Some("quality")));
        assert_eq!(get("VICTORY_STREAMLINE_DIR"), Some(r"C:\nvidia"));
        // frame generation ready, off, with a little memory held back for it
        assert_eq!((get("VICTORY_FRAMEGEN"), get("VICTORY_FRAMEGEN_X")), (Some("1"), Some("0")));
        assert_eq!(get("VICTORY_TEXTURE_ROOM_PERCENT"), Some("86"));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_US"), Some("16667"));
        assert_eq!((get("VICTORY_MENU_DLSS"), get("VICTORY_MENU_FRAMEGEN")), (Some("quality"), Some("0")));
        assert_eq!((get("VICTORY_MENU_CONSOLE"), get("VICTORY_MENU_FPS")), (Some("series-x"), Some("60")));
    }

    #[test]
    fn cumulative_performance_trial_defaults_can_be_disabled_individually() {
        let switches = [
            "VICTORY_ALLOCATOR_THREAD_AFFINITY",
            "VICTORY_SHADOW_DROP_UNLOCKED",
            "VICTORY_MIPS_RETIRE_UNIQUE",
            "VICTORY_LAZY_FAULT_INDEX",
            "VICTORY_THIN_SUBMITTED_FIRST",
            "VICTORY_THIN_PARK_CLOSE",
            "VICTORY_WATCH_SCAN_REUSE",
        ];
        let (s, _) = settings(&options(), &[], Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_THIN_VERIFY").map(String::as_str), Some("1"));
        for switch in switches {
            assert_eq!(s.get(switch).map(String::as_str), Some("1"), "{switch}");
            let mut o = options();
            o.more.push(format!("{switch}=0"));
            let (overridden, _) = settings(&o, &[], Some(Path::new("x")));
            for other in switches {
                assert_eq!(overridden.get(other).map(String::as_str), Some(if other == switch { "0" } else { "1" }), "{other}");
            }
        }
    }

    #[test]
    fn dlss_without_framegen_keeps_streamline_presents_and_allows_an_override() {
        let mut options = options();
        options.no_framegen_ready = true;
        let (s, _) = settings(&options, &[], Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DLSS").map(String::as_str), Some("1"));
        assert!(!s.contains_key("VICTORY_FRAMEGEN"));
        assert_eq!(s.get("VICTORY_STREAMLINE_PRESENT").map(String::as_str), Some("1"));

        options.more.push("VICTORY_STREAMLINE_PRESENT=0".to_owned());
        let (s, _) = settings(&options, &[], Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_STREAMLINE_PRESENT").map(String::as_str), Some("0"));
    }

    #[test]
    fn xess_owns_the_present_even_with_old_nvidia_settings() {
        let mut o = options();
        o.xess_fg = true;
        o.more.push("VICTORY_FRAMEGEN=1".to_owned());
        let menu = parse_menu("VICTORY_MENU_FRAMEGEN=6\nVICTORY_REFLEX=boost\nVICTORY_FRAME_GEN=1\nVICTORY_STREAMLINE_PRESENT=1\nVICTORY_DLSS_RR=1\n");
        let (s, _) = settings(&o, &menu, None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_XESS_FG"), get("VICTORY_MENU_FRAMEGEN")), (Some("1"), Some("xess")));
        assert_eq!((get("VICTORY_DLSS"), get("VICTORY_DLSS_MODE")), (Some("ngx"), Some("quality")));
        assert!(validate_xess_settings(&s, true).is_ok());
        assert!(validate_xess_settings(&s, false).is_err());
        assert_eq!(get("VICTORY_NATIVE_1440P"), Some("1"));
        for k in ["VICTORY_FRAMEGEN", "VICTORY_FRAME_GEN", "VICTORY_REFLEX", "VICTORY_STREAMLINE_PRESENT", "VICTORY_DLSS_RR"] {
            assert_eq!(get(k), Some("0"), "{k}");
        }
    }

    #[test]
    fn saved_xess_requires_dlss_and_can_be_switched_back() {
        let menu = parse_menu("VICTORY_MENU_FRAMEGEN=xess\nVICTORY_MENU_DLSS=off\n");
        let (s, _) = settings(&options(), &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_XESS_FG").map(String::as_str), Some("1"));
        assert_eq!(s.get("VICTORY_DLSS").map(String::as_str), Some("0"));
        assert!(validate_xess_settings(&s, true).is_err());
        let mut o = options();
        o.framegen = Some(2);
        let menu = parse_menu("VICTORY_MENU_FRAMEGEN=xess\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_XESS_FG").map(String::as_str), Some("0"));
        assert_eq!(s.get("VICTORY_FRAMEGEN_X").map(String::as_str), Some("2"));
        assert!(validate_xess_settings(&s, false).is_ok());
    }

    #[test]
    fn explicit_xess_off_restores_the_streamline_path() {
        let mut o = options();
        o.more.push("VICTORY_XESS_FG=0".to_owned());
        let menu = parse_menu("VICTORY_MENU_FRAMEGEN=xess\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DLSS").map(String::as_str), Some("1"));
        assert_eq!(s.get("VICTORY_STREAMLINE_PRESENT").map(String::as_str), Some("1"));
        assert_eq!(s.get("VICTORY_FRAMEGEN_X").map(String::as_str), Some("0"));
    }

    #[test]
    fn xess_sr_is_independent_of_ng_x_and_generation() {
        let mut o = options();
        o.xess_sr = true;
        let (s, _) = settings(&o, &[], None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_XESS_SR"), get("VICTORY_DLSS")), (Some("1"), Some("0")));
        assert_eq!((get("VICTORY_XESS_FG"), get("VICTORY_XESS_ADAPTIVE")), (Some("0"), Some("0")));
        assert_eq!((get("VICTORY_MENU_SR"), get("VICTORY_MENU_DLSS")), (Some("xess"), Some("quality")));
        assert!(validate_xess_settings(&s, false).is_ok());
        for key in ["VICTORY_FRAMEGEN", "VICTORY_FRAME_GEN", "VICTORY_REFLEX", "VICTORY_STREAMLINE_PRESENT", "VICTORY_DLSS_RR"] { assert_eq!(get(key), Some("0"), "{key}"); }
    }

    #[test]
    fn saved_xess_adaptive_hud_and_defer_survive_restart() {
        let menu = parse_menu("VICTORY_MENU_SR=xess\nVICTORY_MENU_DLSS=performance\nVICTORY_MENU_FRAMEGEN=xess-adaptive\nVICTORY_XESS_UI=interpolate\nVICTORY_XESS_DEFER_TAG=1\n");
        let (s, _) = settings(&options(), &menu, None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_XESS_SR"), get("VICTORY_XESS_FG")), (Some("1"), Some("1")));
        assert_eq!((get("VICTORY_XESS_ADAPTIVE"), get("VICTORY_MENU_FRAMEGEN")), (Some("1"), Some("xess-adaptive")));
        assert_eq!((get("VICTORY_XESS_UI"), get("VICTORY_XESS_DEFER_TAG")), (Some("interpolate"), Some("1")));
        assert!(validate_xess_settings(&s, false).is_ok());
        let mut o = options();
        o.more.push("VICTORY_XESS_FG=0".to_owned());
        let (s, _) = settings(&o, &menu, None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_XESS_SR"), get("VICTORY_XESS_FG")), (Some("1"), Some("0")));
        assert_eq!((get("VICTORY_XESS_ADAPTIVE"), get("VICTORY_XESS_DEFER_TAG"), get("VICTORY_XESS_UI")), (Some("0"), Some("0"), Some("auto")));
    }

    #[test]
    fn without_nvidias_files_there_is_no_dlss() {
        let (s, _) = settings(&options(), &[], None);
        assert!(!s.contains_key("VICTORY_DLSS") && !s.contains_key("VICTORY_FRAMEGEN"));
        assert_eq!(s.get("VICTORY_MENU_DLSS").map(String::as_str), Some("off"));
    }

    #[test]
    fn what_the_menu_saved_goes_over_the_options() {
        let menu = parse_menu(
            "# Saved by the F1 menu\r\nVICTORY_MENU_FRAMEGEN=6\r\nVICTORY_MENU_CONSOLE=series-s\r\n\
             VICTORY_MENU_DLSS=performance\r\nVICTORY_MENU_FPS=60\r\nVICTORY_BVH_BUILDER=\r\n\
             VICTORY_AMBIENT=0.5\r\nVICTORY_EARLY_DEPTH=\r\nnot a setting=1\r\n",
        );
        let (s, series_s) = settings(&options(), &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(series_s);
        // the Series S profile has no picture size of its own
        assert_eq!(get("VICTORY_NATIVE_1440P"), None);
        assert_eq!((get("VICTORY_DLSS_MODE"), get("VICTORY_FRAMEGEN_X")), (Some("performance"), Some("6")));
        assert_eq!(get("VICTORY_TEXTURE_ROOM_PERCENT"), Some("80"));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_US"), Some("16667"));
        // a switch with a value is set, an empty one unset; the menu's own choices are not switches
        assert_eq!((get("VICTORY_AMBIENT"), get("VICTORY_EARLY_DEPTH")), (Some("0.5"), None));
        assert_eq!(get("VICTORY_BVH_BUILDER"), None);
        assert_eq!(get("VICTORY_MENU_FRAMEGEN"), Some("6"));
    }

    #[test]
    fn options_and_set_are_applied() {
        let mut o = options();
        (o.res, o.dlss, o.framegen, o.fps) = ("1080to1440".to_owned(), "off".to_owned(), Some(4), 30);
        o.more = vec!["VICTORY_AMBIENT=0".to_owned(), "VICTORY_NEW = 2".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_RENDER_1080P"), get("VICTORY_NATIVE_1440P")), (Some("1"), None));
        // no DLSS, so no frame generation either
        assert_eq!((get("VICTORY_DLSS"), get("VICTORY_FRAMEGEN")), (None, None));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_US"), Some("33333"));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_MS"), None);
        assert_eq!((get("VICTORY_AMBIENT"), get("VICTORY_NEW")), (Some("0"), Some("2")));
        // a title folder named there does not reach the run
        o.more = vec!["VICTORY_TITLE_DIR=t".to_owned()];
        let (s, _) = settings(&o, &[], None);
        assert_eq!(s.get("VICTORY_TITLE_DIR"), None);
    }

    #[test]
    fn the_wide_picture_sets_the_display_size() {
        let mut o = options();
        o.res = "wide".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_NATIVE_1440P"), get("VICTORY_DISPLAY_WIDE")), (Some("1"), Some("5120x1440")));
        assert_eq!((get("VICTORY_MENU_RES"), get("VICTORY_RENDER_1080P")), (Some("wide"), None));
        // the Series S profile has no picture size of its own, wide included
        o.series_s = true;
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        assert_eq!((s.get("VICTORY_DISPLAY_WIDE"), s.get("VICTORY_NATIVE_1440P")), (None, None));
        // the picture the F1 menu saved is accepted too
        let menu = parse_menu("VICTORY_MENU_RES=wide\r\n");
        let (s, _) = settings(&options(), &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("5120x1440"));
        // and 21:9, from the command line or the menu
        let mut o = options();
        o.res = "ultrawide".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_NATIVE_1440P"), get("VICTORY_DISPLAY_WIDE")), (Some("1"), Some("3440x1440")));
        let menu = parse_menu("VICTORY_MENU_RES=ultrawide\r\n");
        let (s, _) = settings(&options(), &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("3440x1440"));
    }

    #[test]
    fn stamps_are_dates() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_795_753_200), "20261127-042000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
    }

    #[test]
    fn json_string_array_escapes_paths_and_quotes() {
        let args = vec![
            "play".to_owned(),
            r#"C:\Games\Title's Folder\a "quoted"\exe.exe"#.to_owned(),
            "--no-framegen-ready".to_owned(),
            "line1\n\t\x01".to_owned(),
        ];
        assert_eq!(
            json_string_array(&args),
            r#"["play","C:\\Games\\Title's Folder\\a \"quoted\"\\exe.exe","--no-framegen-ready","line1\n\t\u0001"]"#
        );
        assert_eq!(json_string_array(&[]), "[]");
    }
}
